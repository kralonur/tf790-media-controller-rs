//! The QUIC side: authenticate one client, stream state and artwork, apply its commands.

use std::{
    fs::File,
    io::BufReader,
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use media_protocol::{ArtworkHeader, AuthRequest, ClientCommand, ServerMessage, StateSnapshot};
use quinn::{Connection, RecvStream, SendStream};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader as AsyncBufReader, Lines},
    time::timeout,
};
use tracing::{error, info, warn};

use super::{
    artwork,
    config::Config,
    credentials::Credentials,
    players::{Events, Players, Poll},
};

// A client authenticates first and then talks; if the first frame does not arrive, the connection
// is not worth keeping.
const AUTH_TIMEOUT: Duration = Duration::from_secs(5);
// How long the connection waits on the client between polls, so a command is applied promptly
// without spinning.
const COMMAND_POLL: Duration = Duration::from_millis(100);
// How often the position is re-asserted even when nothing changed, so a client that missed a
// frame or drifted cannot stay wrong; a client advances the position locally in between.
const POSITION_RESYNC: Duration = Duration::from_secs(30);
// A client asks for the pixel size it will draw covers at; outside this range the request is not
// one this host can serve.
const ARTWORK_SIZE_RANGE: std::ops::RangeInclusive<u32> = 32..=2048;
// Players round their own reported position; a difference under this is not a seek.
const POSITION_SLACK_US: i64 = 1_000_000;

pub fn server_config(credentials: &Credentials) -> Result<quinn::ServerConfig> {
    let certificates = rustls_pemfile::certs(&mut BufReader::new(
        File::open(&credentials.cert)
            .with_context(|| format!("cannot read {}", credentials.cert.display()))?,
    ))
    .collect::<std::result::Result<Vec<_>, _>>()
    .context("cannot parse the certificate")?;
    if certificates.is_empty() {
        bail!("{} contains no certificates", credentials.cert.display());
    }
    let key = rustls_pemfile::private_key(&mut BufReader::new(
        File::open(&credentials.key)
            .with_context(|| format!("cannot read {}", credentials.key.display()))?,
    ))?
    .context("the private key file contains no key")?;

    let mut tls = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(certificates, key)?;
    // The ALPN the client offers; nothing else is accepted.
    tls.alpn_protocols = vec![b"tf790-media/2".to_vec()];
    let crypto = quinn::crypto::rustls::QuicServerConfig::try_from(tls)?;
    Ok(quinn::ServerConfig::with_crypto(Arc::new(crypto)))
}

pub async fn serve(config: Config, credentials: Credentials, mut players: Players) -> Result<()> {
    let endpoint = quinn::Endpoint::server(server_config(&credentials)?, config.bind)?;
    info!(address = %config.bind, "listening");

    // One client at a time: the player selection is shared state.
    while let Some(incoming) = endpoint.accept().await {
        let connection = match incoming.await {
            Ok(connection) => connection,
            Err(error) => {
                warn!(%error, "handshake failed");
                continue;
            }
        };
        match Client::connect(connection, &credentials.token).await {
            Ok(client) => {
                if let Err(error) = client.serve(&mut players, &config).await {
                    warn!(%error, "client disconnected");
                }
            }
            Err(error) => warn!(%error, "client rejected"),
        }
    }
    Ok(())
}

/// One connected client: its streams, what it has already been told, and the size it asked for.
struct Client {
    connection: Connection,
    send: SendStream,
    lines: Lines<AsyncBufReader<RecvStream>>,
    artwork_size: (u32, u32),
    sync: Sync,
}

impl Client {
    async fn connect(connection: Connection, token: &str) -> Result<Self> {
        let (send, receive) = connection.accept_bi().await?;
        let mut lines = AsyncBufReader::new(receive).lines();
        let auth_line = timeout(AUTH_TIMEOUT, lines.next_line())
            .await
            .context("the client did not authenticate in time")?
            .context("the client hung up while authenticating")?
            .context("the client sent no auth frame")?;
        let auth: AuthRequest = serde_json::from_str(&auth_line)?;
        if auth.token != token {
            // Tell the client why before dropping it: it shows the message, which beats waiting for
            // a timeout that looks like a network problem.
            let mut send = send;
            let message = serde_json::to_string(&ServerMessage::Error {
                message: "unauthorized".to_owned(),
            })?;
            let _ = send.write_all(message.as_bytes()).await;
            let _ = send.write_all(b"\n").await;
            let _ = send.finish();
            connection.close(quinn::VarInt::from_u32(1), b"unauthorized");
            bail!("the token does not match");
        }

        // The client is the authority on its own screen: it sends the size it will draw covers at,
        // so the host never has to guess or keep a default in step with it.
        let artwork_size = (auth.artwork_width, auth.artwork_height);
        if !ARTWORK_SIZE_RANGE.contains(&artwork_size.0)
            || !ARTWORK_SIZE_RANGE.contains(&artwork_size.1)
        {
            bail!(
                "the client asked for {}x{} artwork, outside {}..={}",
                artwork_size.0,
                artwork_size.1,
                ARTWORK_SIZE_RANGE.start(),
                ARTWORK_SIZE_RANGE.end()
            );
        }
        info!(
            remote = %connection.remote_address(),
            width = artwork_size.0,
            height = artwork_size.1,
            "client authenticated"
        );

        Ok(Self {
            connection,
            send,
            lines,
            artwork_size,
            sync: Sync::default(),
        })
    }

    async fn serve(mut self, players: &mut Players, config: &Config) -> Result<()> {
        loop {
            let events = players.take_events();
            let now = Instant::now();
            let poll_due = self.sync.poll_due(now, config.interval);
            if self.sync.should_poll(events, poll_due) {
                let poll = players.poll()?;
                self.send_state(poll, events, now, poll_due).await?;
            }
            if !self.read_command(players).await? {
                return Ok(());
            }
        }
    }

    async fn send_state(
        &mut self,
        poll: Poll,
        events: Events,
        now: Instant,
        poll_due: bool,
    ) -> Result<()> {
        let Some(state) = self.sync.decide(poll.state, events, now, poll_due) else {
            return Ok(());
        };
        self.send_frame(&ServerMessage::State(Box::new(state.clone())))
            .await?;

        let art_key = art_key(&state);
        if self.sync.artwork_changed(&art_key) {
            let (width, height) = self.artwork_size;
            send_artwork_later(&self.connection, art_key, poll.art_source, width, height);
        }
        Ok(())
    }

    /// Read one command if the client sent one. Returns false when it hung up.
    async fn read_command(&mut self, players: &mut Players) -> Result<bool> {
        let line = match timeout(COMMAND_POLL, self.lines.next_line()).await {
            Ok(Ok(Some(line))) => line,
            Ok(Ok(None)) | Ok(Err(_)) => return Ok(false),
            Err(_) => return Ok(true),
        };
        let command: ClientCommand = match serde_json::from_str(&line) {
            Ok(command) => command,
            Err(error) => {
                self.send_error(&error.to_string()).await?;
                return Ok(true);
            }
        };
        // A command that moves playback invalidates the position the client is drawing.
        let sync_position = !matches!(
            command,
            ClientCommand::Volume { .. } | ClientCommand::Mute { .. }
        );
        match players.apply(&command) {
            Ok(()) => self.sync.after_command(sync_position),
            Err(error) => self.send_error(&error.to_string()).await?,
        }
        Ok(true)
    }

    async fn send_error(&mut self, message: &str) -> Result<()> {
        warn!(%message, "command rejected");
        self.send_frame(&ServerMessage::Error {
            message: message.to_owned(),
        })
        .await
    }

    async fn send_frame(&mut self, message: &ServerMessage) -> Result<()> {
        self.send
            .write_all(serde_json::to_string(message)?.as_bytes())
            .await?;
        self.send.write_all(b"\n").await?;
        self.send.flush().await?;
        Ok(())
    }
}

/// What to send, and when.
#[derive(Default)]
struct Sync {
    last_state: Option<StateSnapshot>,
    last_state_at: Option<Instant>,
    last_position_sync: Option<Instant>,
    last_art: String,
    last_poll: Option<Instant>,
    force_refresh: bool,
    force_sync: bool,
}

impl Sync {
    fn poll_due(&self, now: Instant, interval: Duration) -> bool {
        self.last_poll
            .is_none_or(|last| now.duration_since(last) >= interval)
    }

    fn should_poll(&mut self, events: Events, poll_due: bool) -> bool {
        if events.changed || poll_due || self.force_refresh {
            self.last_poll = Some(Instant::now());
            return true;
        }
        false
    }

    fn after_command(&mut self, sync_position: bool) {
        self.force_refresh = true;
        self.force_sync |= sync_position;
    }

    fn artwork_changed(&mut self, key: &str) -> bool {
        if self.last_art == key {
            return false;
        }
        self.last_art = key.to_owned();
        true
    }

    /// The state to send, or nothing when the client already has this one.
    fn decide(
        &mut self,
        state: StateSnapshot,
        events: Events,
        now: Instant,
        poll_due: bool,
    ) -> Option<StateSnapshot> {
        let periodic_sync = self
            .last_position_sync
            .is_none_or(|last| now.duration_since(last) >= POSITION_RESYNC);
        let drifted = self
            .last_state
            .as_ref()
            .zip(self.last_state_at)
            .is_some_and(|(previous, at)| drifted(previous, &state, at, now));
        let changed = self
            .last_state
            .as_ref()
            .is_none_or(|previous| without_position(previous) != without_position(&state));
        let sync_position = self.last_state.is_none()
            || events.seeked
            || self.force_sync
            || periodic_sync
            || drifted
            || self
                .last_state
                .as_ref()
                .is_some_and(|previous| anchor_changed(previous, &state));

        self.force_refresh = false;
        self.force_sync = false;
        if !changed && !sync_position && !poll_due {
            return None;
        }

        let mut state = state;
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
    match state.player.as_ref() {
        Some(player) => format!(
            "{}:{}",
            player.id,
            player.art_url.as_deref().unwrap_or_default()
        ),
        None => String::new(),
    }
}

/// Everything except the fields that move on their own, for deciding whether anything changed.
fn without_position(state: &StateSnapshot) -> StateSnapshot {
    let mut state = state.clone();
    state.position_sync = false;
    if let Some(player) = state.player.as_mut() {
        player.position_us = None;
    }
    state
}

/// A track change, or a player appearing or disappearing, means the client needs a fresh position.
fn anchor_changed(previous: &StateSnapshot, current: &StateSnapshot) -> bool {
    match (&previous.player, &current.player) {
        (None, None) => false,
        (Some(_), None) | (None, Some(_)) => true,
        (Some(old), Some(new)) => {
            old.id != new.id
                || old.status != new.status
                || old.title != new.title
                || old.artist != new.artist
                || old.track_id != new.track_id
                || old.duration_us != new.duration_us
                || old.position_us.is_some() != new.position_us.is_some()
        }
    }
}

/// A player reporting a position far from where local playback would have taken it — a seek we
/// were not told about, so the client's progress bar has to be corrected.
fn drifted(
    previous: &StateSnapshot,
    current: &StateSnapshot,
    previous_at: Instant,
    now: Instant,
) -> bool {
    if anchor_changed(previous, current) {
        return false;
    }
    let (Some(old), Some(new)) = (previous.player.as_ref(), current.player.as_ref()) else {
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
    new_position.abs_diff(old_position.saturating_add(elapsed)) > POSITION_SLACK_US as u64
}

/// Artwork is fetched off the async runtime and sent on its own stream, so a slow URL or a large
/// cover never holds up the state the client is waiting for.
fn send_artwork_later(
    connection: &Connection,
    key: String,
    source: Option<String>,
    width: u32,
    height: u32,
) {
    let connection = connection.clone();
    tokio::spawn(async move {
        let image = tokio::task::spawn_blocking(move || {
            source
                .as_deref()
                .and_then(|url| artwork::fetch(url, width, height).ok())
        })
        .await
        .unwrap_or(None);
        if let Err(error) = send_artwork(&connection, &key, image).await {
            error!(%error, "artwork stream failed");
        }
    });
}

async fn send_artwork(connection: &Connection, key: &str, image: Option<Vec<u8>>) -> Result<()> {
    let image = image.unwrap_or_default();
    let header = serde_json::to_vec(&ArtworkHeader::Artwork {
        key: key.to_owned(),
        length: image.len() as u64,
    })?;
    let mut stream = connection.open_uni().await?;
    stream
        .write_all(&(header.len() as u32).to_be_bytes())
        .await?;
    stream.write_all(&header).await?;
    stream.write_all(&image).await?;
    stream.finish()?;
    Ok(())
}
