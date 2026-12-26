//! Concurrent QUIC sessions backed by one serialized, asynchronous player worker.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use aws_lc_rs::digest::{SHA256, digest};
use media_protocol::{
    ArtworkHeader, AuthRequest, ClientCommand, HostClock, LyricLine, PlayerSnapshot, ServerMessage,
    StateSnapshot,
    discovery::Discovery,
    framing::{
        ALPN_PROTOCOL, HOST_STOPPED, JsonReader, MAX_ARTWORK_DIMENSION, MIN_ARTWORK_DIMENSION,
        write_json,
    },
};
use quinn::{Connection, RecvStream, SendStream};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
use tokio::{
    sync::{Mutex, Notify, mpsc, oneshot, watch},
    task::JoinSet,
    time::timeout,
};
use tracing::{info, warn};

use super::{
    artwork,
    config::Config,
    credentials::Credentials,
    lyrics::{self, Library},
    players::{Players, Poll},
    update::Offer,
};

// Bound the complete handshake, first stream and authentication record, not just its last read.
const AUTH_TIMEOUT: Duration = Duration::from_secs(5);
// Eight sessions (including pending handshakes) bound task and artwork memory use.
const MAX_CLIENTS: usize = 8;
// Serialize short command bursts against the shared player selection with bounded backpressure.
const COMMAND_QUEUE_CAPACITY: usize = 32;
// Quiet playback needs only a fresh clock anchor every thirty seconds.
const POSITION_RESYNC: Duration = Duration::from_secs(30);
// Artwork dimensions accepted by the existing host protocol.
const ARTWORK_SIZE_RANGE: std::ops::RangeInclusive<u32> =
    MIN_ARTWORK_DIMENSION..=MAX_ARTWORK_DIMENSION;
// Player rounding within one second does not indicate a seek.
const POSITION_SLACK_US: u64 = 1_000_000;
// A blocked peer must not retain an application write indefinitely.
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
// Telling the panels that the host ends takes one round trip.
const FAREWELL_TIMEOUT: Duration = Duration::from_millis(500);
// Try each cover at once, then a few more times in case its download or file was not ready yet.
const ARTWORK_ATTEMPT_DELAYS: [Duration; 4] = [
    Duration::ZERO,
    Duration::from_secs(1),
    Duration::from_secs(4),
    Duration::from_secs(15),
];

// Ask the online library only for a track that is still there after a moment, not for each one that
// is skipped, and a few more times if it cannot be reached.
const LYRICS_ATTEMPT_DELAYS: [Duration; 3] = [
    Duration::from_millis(700),
    Duration::from_secs(4),
    Duration::from_secs(20),
];

fn server_config(credentials: &Credentials) -> Result<(quinn::ServerConfig, [u8; 32])> {
    let certificates = CertificateDer::pem_file_iter(&credentials.cert)
        .and_then(Iterator::collect::<std::result::Result<Vec<_>, _>>)
        .with_context(|| format!("cannot read {}", credentials.cert.display()))?;
    if certificates.is_empty() {
        bail!("{} contains no certificates", credentials.cert.display());
    }
    let fingerprint = digest(&SHA256, certificates[0].as_ref())
        .as_ref()
        .try_into()?;
    let key = PrivateKeyDer::from_pem_file(&credentials.key)
        .with_context(|| format!("cannot read {}", credentials.key.display()))?;
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let mut tls = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_no_client_auth()
        .with_single_cert(certificates, key)?;
    tls.alpn_protocols = vec![ALPN_PROTOCOL.to_vec()];
    let crypto = quinn::crypto::rustls::QuicServerConfig::try_from(tls)?;
    let mut config = quinn::ServerConfig::with_crypto(Arc::new(crypto));
    let mut transport = quinn::TransportConfig::default();
    // Clients open only a control stream. The optional update stream is server-initiated.
    transport.max_concurrent_bidi_streams(quinn::VarInt::from_u32(1));
    transport.max_concurrent_uni_streams(quinn::VarInt::from_u32(0));
    config.transport_config(Arc::new(transport));
    Ok((config, fingerprint))
}

struct CommandRequest {
    command: ClientCommand,
    reply: oneshot::Sender<std::result::Result<(), String>>,
}

pub async fn serve(
    config: Config,
    credentials: Credentials,
    players: Players,
    offer: Option<Offer>,
) -> Result<()> {
    let (server, fingerprint) = server_config(&credentials)?;
    let endpoint = quinn::Endpoint::server(server, config.bind)?;
    let address = endpoint.local_addr()?;
    let _discovery = if address.is_ipv4() && std::env::var("TF790_FIND_HOST").as_deref() != Ok("0")
    {
        Discovery::announce(address, &fingerprint)
            .inspect_err(|error| warn!(%error, "mDNS unavailable; direct connections still work"))
            .ok()
    } else {
        None
    };
    info!(%address, "listening");
    let (commands, receiver) = mpsc::channel(COMMAND_QUEUE_CAPACITY);
    let (states, initial) = watch::channel(None::<Arc<Poll>>);
    drop(initial);
    let subscribed = Arc::new(Notify::new());
    let mut worker = JoinSet::new();
    worker.spawn(run_players(
        players,
        config.interval,
        states.clone(),
        Arc::clone(&subscribed),
        receiver,
    ));
    let mut clients = JoinSet::new();
    let token: Arc<str> = credentials.token.into();
    let pending = Arc::new(Mutex::new(
        offer.map(|offer| (offer, credentials.directory)),
    ));
    let library = Arc::new(Library::default());
    let shutdown = shutdown_signal();
    tokio::pin!(shutdown);
    loop {
        tokio::select! {
            result = &mut shutdown => { result?; break; },
            incoming = endpoint.accept() => {
                let Some(incoming) = incoming else { break; };
                if clients.len() >= MAX_CLIENTS { incoming.refuse(); continue; }
                let token = Arc::clone(&token);
                let commands = commands.clone();
                let states = states.clone();
                let subscribed = Arc::clone(&subscribed);
                let library = Arc::clone(&library);
                let pending = Arc::clone(&pending);
                clients.spawn(async move {
                    let client = timeout(AUTH_TIMEOUT, async {
                        let connection = incoming.await?;
                        Client::connect(connection, &token).await
                    }).await.context("client authentication timed out")??;
                    // Consume the offer even on failure. A retry requires another --update.
                    let mut update = JoinSet::new();
                    if client.ota && let Some((offer, directory)) = pending.lock().await.take() {
                        update.spawn(offer.run(client.connection.clone(), directory));
                    }
                    // Subscribe before waking the worker. Wait for a new state rather than
                    // replaying a snapshot that may predate a long stretch with no panels.
                    let updates = states.subscribe();
                    subscribed.notify_one();
                    client.serve(updates, commands, library).await
                });
            },
            result = clients.join_next(), if !clients.is_empty() => {
                match result {
                    Some(Ok(Err(error))) => warn!(%error, "client disconnected"),
                    Some(Err(error)) => warn!(%error, "client task failed"),
                    _ => {},
                }
            },
            result = worker.join_next() => {
                result.context("player worker stopped")???;
                bail!("player worker stopped");
            },
        }
    }
    endpoint.close(quinn::VarInt::from_u32(0), HOST_STOPPED);
    // Without this the program would end before the message leaves, and every panel would keep
    // showing the last song until the link times out.
    clients.shutdown().await;
    let _ = timeout(FAREWELL_TIMEOUT, endpoint.wait_idle()).await;
    // JoinSet aborts and drops every client, artwork worker and D-Bus watcher on exit.
    Ok(())
}

async fn shutdown_signal() -> Result<()> {
    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    tokio::select! {
        result = tokio::signal::ctrl_c() => { result?; },
        _ = terminate.recv() => {},
    }
    Ok(())
}

async fn run_players(
    mut players: Players,
    interval: Duration,
    states: watch::Sender<Option<Arc<Poll>>>,
    subscribed: Arc<Notify>,
    mut commands: mpsc::Receiver<CommandRequest>,
) -> Result<()> {
    let mut ticks = tokio::time::interval(interval);
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        let mut force_sync = false;
        tokio::select! {
            _ = ticks.tick() => {},
            _ = subscribed.notified() => {},
            result = players.changed() => result?,
            request = commands.recv() => {
                let Some(request) = request else { return Ok(()); };
                let result = players.apply(&request.command).await.map_err(|error| error.to_string());
                force_sync = result.is_ok() && !matches!(request.command, ClientCommand::Volume { .. } | ClientCommand::Mute { .. });
                let _ = request.reply.send(result);
            },
        }
        let events = players.take_events();
        if states.receiver_count() == 0 {
            // Don't spawn wpctl or query players when no screen is connected.
            states.send_replace(None);
            continue;
        }
        match players.poll().await {
            Ok(mut poll) => {
                poll.state.position_sync = force_sync || events.seeked;
                states.send_replace(Some(Arc::new(poll)));
            }
            Err(error) => warn!(%error, "cannot refresh player state"),
        }
    }
}

struct Client {
    connection: Connection,
    send: SendStream,
    receive: JsonReader<RecvStream>,
    artwork_size: (u32, u32),
    wants_lyrics: bool,
    jpeg: bool,
    ota: bool,
    // What lyrics were asked for last, and a number that tells its answer from late ones.
    lyrics_track: Option<(PlayerSnapshot, lyrics::Source)>,
    lyrics_number: u64,
    sync: Sync,
}

impl Client {
    async fn connect(connection: Connection, token: &str) -> Result<Self> {
        let (mut send, receive) = connection.accept_bi().await?;
        // On a slow link, the name of a new song must not wait for the cover of the one before.
        send.set_priority(1)?;
        let mut receive = JsonReader::new(receive);
        let auth: AuthRequest = receive
            .receive()
            .await?
            .context("client sent no authentication")?;
        if auth.token != token {
            write_json(
                &mut send,
                &ServerMessage::Error {
                    message: "unauthorized: the PC does not know this panel's token; build its card again".to_owned(),
                },
            )
            .await?;
            send.finish()?;
            // Let the error reach the panel instead of racing it with CONNECTION_CLOSE.
            let _ = send.stopped().await;
            bail!("client token does not match");
        }
        let artwork_size = (auth.artwork_width, auth.artwork_height);
        if !ARTWORK_SIZE_RANGE.contains(&artwork_size.0)
            || !ARTWORK_SIZE_RANGE.contains(&artwork_size.1)
        {
            bail!(
                "requested artwork dimensions are outside {}..={}",
                ARTWORK_SIZE_RANGE.start(),
                ARTWORK_SIZE_RANGE.end()
            );
        }
        info!(remote = %connection.remote_address(), width = artwork_size.0, height = artwork_size.1, "client authenticated");
        Ok(Self {
            connection,
            send,
            receive,
            artwork_size,
            wants_lyrics: auth.lyrics,
            jpeg: auth.jpeg,
            ota: auth.ota,
            lyrics_track: None,
            lyrics_number: 0,
            sync: Sync::default(),
        })
    }

    async fn serve(
        mut self,
        mut states: watch::Receiver<Option<Arc<Poll>>>,
        commands: mpsc::Sender<CommandRequest>,
        library: Arc<Library>,
    ) -> Result<()> {
        let (lyrics_requests, lyrics_receiver) = watch::channel(None);
        let (lyrics_sender, mut found_lyrics) = mpsc::channel(1);
        let mut lyrics_worker = JoinSet::new();
        lyrics_worker.spawn(run_lyrics(library, lyrics_receiver, lyrics_sender));
        let (artwork_requests, receiver) = watch::channel(None);
        let mut artwork_worker = JoinSet::new();
        artwork_worker.spawn(run_artwork(
            self.connection.clone(),
            receiver,
            self.artwork_size,
            self.jpeg,
        ));
        loop {
            tokio::select! {
                changed = states.changed() => {
                    changed.context("player worker stopped")?;
                    let poll = states.borrow_and_update().clone();
                    if let Some(poll) = poll {
                        self.send_state(&poll, &artwork_requests, &lyrics_requests).await?;
                    }
                },
                Some((number, lines)) = found_lyrics.recv() => {
                    // The client applies lyrics to the last state it received, so an answer for an
                    // earlier track must not follow a newer one.
                    if number == self.lyrics_number {
                        self.send_frame(&ServerMessage::Lyrics { lines }).await?;
                    }
                },
                command = self.receive.receive::<ClientCommand>() => {
                    let command = match command {
                        Ok(Some(command)) => command,
                        Ok(None) => return Ok(()),
                        Err(error) => {
                            self.send_error("invalid or oversized command frame").await?;
                            return Err(error.into());
                        },
                    };
                    let (reply, response) = oneshot::channel();
                    match commands.try_send(CommandRequest { command, reply }) {
                        Ok(()) => {
                            if let Err(message) = response.await.context("player worker stopped")? {
                                self.send_error(&message).await?;
                            }
                        },
                        Err(mpsc::error::TrySendError::Full(_)) => self.send_error("host control queue is full; try again").await?,
                        Err(mpsc::error::TrySendError::Closed(_)) => bail!("player worker stopped"),
                    }
                },
            }
        }
    }

    async fn send_state(
        &mut self,
        poll: &Poll,
        artwork: &watch::Sender<Option<ArtworkRequest>>,
        lyrics: &watch::Sender<Option<LyricsRequest>>,
    ) -> Result<()> {
        if let Some(state) = self.sync.decide(&poll.state, Instant::now()) {
            self.send_changed_state(state, poll, artwork).await?;
        }
        // Not only with a state: a player may name the file or the lyrics after the track.
        let wanted = poll.state.player.as_ref();
        let known = match (&self.lyrics_track, wanted) {
            (Some((track, source)), Some(player)) => {
                track.same_track(player) && *source == poll.lyrics_source
            }
            (known, wanted) => known.is_none() && wanted.is_none(),
        };
        if self.wants_lyrics && !known {
            self.lyrics_number += 1;
            self.lyrics_track = wanted.map(|player| (player.clone(), poll.lyrics_source.clone()));
            lyrics.send_replace(
                self.lyrics_track
                    .clone()
                    .map(|(track, source)| LyricsRequest {
                        number: self.lyrics_number,
                        track,
                        source,
                    }),
            );
        }
        Ok(())
    }

    async fn send_changed_state(
        &mut self,
        mut state: StateSnapshot,
        poll: &Poll,
        artwork: &watch::Sender<Option<ArtworkRequest>>,
    ) -> Result<()> {
        state.clock = Some(clock());
        self.send_frame(&ServerMessage::State(Box::new(state.clone())))
            .await?;
        let key = art_key(&state);
        if self.sync.last_art != key {
            self.sync.last_art = key.clone();
            artwork.send_replace(Some(ArtworkRequest {
                key,
                source: poll.art_source.clone(),
            }));
        }
        Ok(())
    }

    async fn send_error(&mut self, message: &str) -> Result<()> {
        // A command error is not a connection failure; authenticated clients keep streaming.
        self.send_frame(&ServerMessage::Error {
            // Players word some of these.
            message: lyrics::cut(message.to_owned()),
        })
        .await
    }

    async fn send_frame(&mut self, message: &ServerMessage) -> Result<()> {
        timeout(WRITE_TIMEOUT, write_json(&mut self.send, message))
            .await
            .context("client write timed out")??;
        Ok(())
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        self.connection
            .close(quinn::VarInt::from_u32(0), b"session ended");
    }
}

// Every state carries the time: one is sent at least every thirty seconds, which also covers a
// computer that was suspended or moved to another time zone.
fn clock() -> HostClock {
    let now = chrono::Local::now();
    HostClock {
        unix_ms: now.timestamp_millis(),
        utc_offset_s: now.offset().local_minus_utc(),
    }
}

#[derive(Default)]
struct Sync {
    last_state: Option<StateSnapshot>,
    last_state_at: Option<Instant>,
    last_position_sync: Option<Instant>,
    last_art: String,
}

impl Sync {
    fn decide(&mut self, state: &StateSnapshot, now: Instant) -> Option<StateSnapshot> {
        let periodic_sync = self
            .last_position_sync
            .is_none_or(|at| now.duration_since(at) >= POSITION_RESYNC);
        let drifted = self
            .last_state
            .as_ref()
            .zip(self.last_state_at)
            .is_some_and(|(previous, at)| drifted(previous, state, at, now));
        let changed = self
            .last_state
            .as_ref()
            .is_none_or(|previous| !previous.same_content(state));
        let sync_position = self.last_state.is_none()
            || state.position_sync
            || periodic_sync
            || drifted
            || self
                .last_state
                .as_ref()
                .is_some_and(|previous| previous.position_context_changed(state));
        if !changed && !sync_position {
            return None;
        }
        let mut state = state.clone();
        state.position_sync = sync_position;
        self.last_state = Some(state.clone());
        self.last_state_at = Some(now);
        if sync_position {
            self.last_position_sync = Some(now);
        }
        Some(state)
    }
}

fn art_key(state: &StateSnapshot) -> String {
    state
        .player
        .as_ref()
        .map(|player| {
            format!(
                "{}:{}",
                player.id,
                player.art_url.as_deref().unwrap_or_default()
            )
        })
        .unwrap_or_default()
}

fn drifted(
    previous: &StateSnapshot,
    current: &StateSnapshot,
    previous_at: Instant,
    now: Instant,
) -> bool {
    if previous.position_context_changed(current) {
        return false;
    }
    let (Some(old), Some(new)) = (&previous.player, &current.player) else {
        return false;
    };
    if old.status != "Playing" {
        return false;
    }
    let (Some(old_position), Some(new_position)) = (old.position_us, new.position_us) else {
        return false;
    };
    let elapsed = now
        .duration_since(previous_at)
        .as_micros()
        .min(i64::MAX as u128) as i64;
    new_position.abs_diff(old_position.saturating_add(elapsed)) > POSITION_SLACK_US
}

#[derive(Clone)]
struct ArtworkRequest {
    key: String,
    source: Option<String>,
}

async fn run_artwork(
    connection: Connection,
    mut requests: watch::Receiver<Option<ArtworkRequest>>,
    size: (u32, u32),
    jpeg: bool,
) {
    while requests.changed().await.is_ok() {
        let Some(ArtworkRequest { key, source }) = requests.borrow_and_update().clone() else {
            continue;
        };
        let mut answered = false;
        for delay in ARTWORK_ATTEMPT_DELAYS {
            if let Ok(changed) = timeout(delay, requests.changed()).await {
                if changed.is_err() {
                    return;
                }
                // A newer track needs its cover now; leave it for the outer loop to pick up.
                requests.mark_changed();
                break;
            }
            // One fetch per client at a time; newer track requests replace queued obsolete work.
            let (image, mut retry) = match source.clone() {
                Some(url) => {
                    tokio::task::spawn_blocking(move || match artwork::fetch(&url, size, jpeg) {
                        Ok(image) => (Some(image), false),
                        Err(error) => {
                            info!(%error, "no cover art for this track");
                            (None, artwork::may_recover(&url, &error))
                        }
                    })
                    .await
                    .unwrap_or_default()
                }
                None => (None, false),
            };
            if requests.has_changed().unwrap_or(true) {
                break;
            }
            // One answer has to arrive, because even an empty one takes the previous track's cover
            // off the panel.
            if !answered || image.is_some() {
                // A newer track has more use for a slow link than the rest of this cover.
                let outdated = jpeg.then(|| requests.changed());
                match send_artwork(&connection, &key, image, outdated).await {
                    Ok(true) => answered = true,
                    Ok(false) => {
                        requests.mark_changed();
                        break;
                    }
                    Err(_) if connection.close_reason().is_some() => return,
                    Err(error) => {
                        warn!(%error, "cover art was not delivered");
                        retry = true;
                    }
                }
            }
            if !retry {
                break;
            }
        }
    }
}

#[derive(Clone)]
struct LyricsRequest {
    number: u64,
    track: PlayerSnapshot,
    source: lyrics::Source,
}

async fn run_lyrics(
    library: Arc<Library>,
    mut requests: watch::Receiver<Option<LyricsRequest>>,
    found: mpsc::Sender<(u64, Vec<LyricLine>)>,
) {
    // The track whose lyrics the panel may be showing.
    let mut shown: Option<PlayerSnapshot> = None;
    while requests.changed().await.is_ok() {
        let Some(request) = requests.borrow_and_update().clone() else {
            continue;
        };
        // A new track takes the old lyrics off the panel by itself. But a player that names the
        // file after the track had the previous song's file for a moment.
        let replaces = shown
            .take()
            .is_some_and(|track| track.same_track(&request.track));
        if replaces && found.send((request.number, Vec::new())).await.is_err() {
            return;
        }
        // A newer track needs its lyrics now, however long this one's still take.
        let lines = tokio::select! {
            changed = requests.changed() => {
                if changed.is_err() {
                    return;
                }
                requests.mark_changed();
                continue;
            },
            lines = search(&library, &request) => lines,
        };
        if !lines.is_empty() {
            shown = Some(request.track);
            if found.send((request.number, lines)).await.is_err() {
                return;
            }
        }
    }
}

async fn search(library: &Arc<Library>, request: &LyricsRequest) -> Vec<LyricLine> {
    let blocking = |online: bool| {
        let library = Arc::clone(library);
        let LyricsRequest { track, source, .. } = request.clone();
        tokio::task::spawn_blocking(move || {
            if online {
                library.fetch(&track).map(Some)
            } else {
                Ok(library.find(&track, &source))
            }
        })
    };
    if let Ok(Ok(Some(lines))) = blocking(false).await {
        return lines;
    }
    if !lyrics::may_fetch() {
        return Vec::new();
    }
    for delay in LYRICS_ATTEMPT_DELAYS {
        tokio::time::sleep(delay).await;
        match blocking(true).await {
            Ok(Ok(lines)) => return lines.unwrap_or_default(),
            Ok(Err(error)) => info!(%error, "cannot look up the lyrics"),
            Err(error) => {
                warn!(%error, "the lyrics search failed");
                break;
            }
        }
    }
    Vec::new()
}

// Send a cover. With `outdated`, see it arrive, unless that future ends first: then the rest is not
// sent, and the answer is `false`.
async fn send_artwork<T>(
    connection: &Connection,
    key: &str,
    image: Option<Vec<u8>>,
    outdated: Option<impl Future<Output = T>>,
) -> Result<bool> {
    let image = image.unwrap_or_default();
    let header = serde_json::to_vec(&ArtworkHeader::Artwork {
        key: key.to_owned(),
        length: image.len() as u64,
    })?;
    let mut stream = timeout(WRITE_TIMEOUT, connection.open_uni())
        .await
        .context("no stream became available for the cover")??;
    let watched = outdated.is_some();
    let sent = tokio::select! {
        sent = async {
            timeout(WRITE_TIMEOUT, async {
                stream
                    .write_all(&(header.len() as u32).to_be_bytes())
                    .await?;
                stream.write_all(&header).await?;
                stream.write_all(&image).await
            })
            .await
            .context("cover art write timed out")??;
            stream.finish()?;
            // Finishing only queues the cover. A stop before acknowledgement is a failed send.
            if watched && let Some(code) = stream.stopped().await? {
                bail!("panel stopped the cover stream with code {code}");
            }
            Ok(true)
        } => sent,
        Some(_) = async { Some(outdated?.await) } => Ok(false),
    };
    if !matches!(sent, Ok(true)) {
        if watched {
            // Dropping the stream would finish it, passing a partial cover off as a whole one.
            let _ = stream.reset(quinn::VarInt::from_u32(0));
        } else {
            // A partial cover ends an older panel's artwork loop until it reconnects.
            connection.close(quinn::VarInt::from_u32(0), b"cover transfer failed");
        }
    }
    sent
}
