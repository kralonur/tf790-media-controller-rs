//! Asynchronous MPRIS state and control, with PipeWire default-sink volume.

use std::{
    collections::{HashMap, hash_map::DefaultHasher},
    hash::{Hash, Hasher},
    num::NonZeroUsize,
    process::Stdio,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU8, Ordering},
    },
    time::Duration,
};

use crate::lyrics;
use anyhow::{Context, Result, bail};
use futures_util::StreamExt;
use media_protocol::{ClientCommand, PlayerSnapshot, Repeat, StateSnapshot};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::Command,
    sync::Notify,
    task::{AbortHandle, JoinSet},
    time::{Instant, timeout},
};
use tracing::warn;
use zbus::{
    Connection, MatchRule, MessageStream, OwnedObjectPath, OwnedVariant, Proxy, message::Type,
    proxy::CacheProperties,
};

// Object, interface and bus-name prefix defined by MPRIS 2.
const PLAYER_INTERFACE: &str = "org.mpris.MediaPlayer2.Player";
const PLAYER_PATH: &str = "/org/mpris/MediaPlayer2";
const PLAYER_PREFIX: &str = "org.mpris.MediaPlayer2.";
// playerctl's daemon mirrors whichever real player was active last; listing it would show that
// player twice, the second time under the daemon's name.
const PLAYER_MIRROR: &str = "org.mpris.MediaPlayer2.playerctld";
// PipeWire's symbolic default audio sink, resolved by wpctl.
const DEFAULT_SINK: &str = "@DEFAULT_AUDIO_SINK@";
// A hung player or volume helper must not hold the control worker indefinitely.
const CONTROL_TIMEOUT: Duration = Duration::from_secs(2);
// Missing PipeWire is retried slowly while MPRIS playback remains usable.
const VOLUME_RETRY: Duration = Duration::from_secs(5);
// Reading the volume starts a process. While `pactl` reports changes, read it only after one, and
// now and then in case a report was missed.
const VOLUME_RECHECK: Duration = Duration::from_secs(30);
// Dragging a volume slider reports dozens of changes per second.
const VOLUME_EVENT_INTERVAL: Duration = Duration::from_millis(100);
// `pactl` says nothing when it is ready, so keep polling for a moment after starting it.
const VOLUME_WATCH_SETTLE: Duration = Duration::from_secs(2);
// Without `pactl`, or while the sound server restarts, look again now and then.
const VOLUME_WATCH_RETRY: Duration = Duration::from_secs(30);
// A player that stopped answering is left alone for a while: each attempt to reach it holds up every
// control on the panel for the whole timeout.
const UNRESPONSIVE_RETRY: Duration = Duration::from_secs(10);
// The whole state has to fit in one protocol message, whatever a web page calls its music. None of
// these limits is near anything real.
const MAX_PLAYERS: usize = 50;
const MAX_TRACK_ID_BYTES: usize = 4096;
// Coalesced signal flags; no unbounded queue of redundant D-Bus notifications.
const PROPERTIES_CHANGED: u8 = 1;
const SEEKED: u8 = 2;
const NAMES_CHANGED: u8 = 4;
const VOLUME_CHANGED: u8 = 8;
// zbus bounds each signal stream to 32 pending messages before applying backpressure.
const SIGNAL_QUEUE_CAPACITY: NonZeroUsize = NonZeroUsize::new(32).unwrap();

#[derive(Default)]
enum Policy {
    #[default]
    Follow,
    Chosen(String),
}

#[derive(Default)]
struct BusEvents {
    flags: AtomicU8,
    wake: Notify,
    // Whether volume changes are reported, so that they need no polling.
    volume_watched: AtomicBool,
}

impl BusEvents {
    fn report(&self, flag: u8) {
        self.flags.fetch_or(flag, Ordering::Relaxed);
        self.wake.notify_one();
    }
}

pub struct Players {
    bus: Connection,
    events: Arc<BusEvents>,
    watchers: JoinSet<()>,
    volume_watcher: AbortHandle,
    policy: Policy,
    current: Option<String>,
    names: Option<Vec<String>>,
    unresponsive: HashMap<String, Instant>,
    volume: u32,
    muted: bool,
    volume_available: bool,
    volume_retry_at: Option<Instant>,
    volume_read_at: Option<Instant>,
}

impl Drop for Players {
    fn drop(&mut self) {
        self.volume_watcher.abort();
    }
}

pub struct Poll {
    pub state: StateSnapshot,
    pub art_source: Option<String>,
    pub lyrics_source: lyrics::Source,
}

#[derive(Clone, Copy, Default)]
pub struct Events {
    pub seeked: bool,
}

impl Players {
    pub async fn new() -> Result<Self> {
        let bus = zbus::connection::Builder::session()
            .method_timeout(CONTROL_TIMEOUT)
            .build()
            .await
            .context("cannot connect to the session bus")?;
        let events = Arc::new(BusEvents::default());
        let mut watchers = JoinSet::new();
        for (interface, member, path, flag) in [
            (
                "org.freedesktop.DBus.Properties",
                "PropertiesChanged",
                PLAYER_PATH,
                PROPERTIES_CHANGED,
            ),
            (PLAYER_INTERFACE, "Seeked", PLAYER_PATH, SEEKED),
            (
                "org.freedesktop.DBus",
                "NameOwnerChanged",
                "/org/freedesktop/DBus",
                NAMES_CHANGED,
            ),
        ] {
            let rule = MatchRule::builder()
                .msg_type(Type::Signal)
                .interface(interface)
                .member(member)
                .path(path)
                .build()?;
            let mut messages =
                MessageStream::for_match_rule(rule, &bus, Some(SIGNAL_QUEUE_CAPACITY)).await?;
            let events = Arc::clone(&events);
            watchers.spawn(async move {
                while let Some(Ok(message)) = messages.next().await {
                    if flag == NAMES_CHANGED {
                        let Ok((name, _, _)) =
                            message.body().deserialize::<(String, String, String)>()
                        else {
                            continue;
                        };
                        if !name.starts_with(PLAYER_PREFIX) {
                            continue;
                        }
                    } else if flag == PROPERTIES_CHANGED {
                        let Ok((interface, _, _)) = message.body().deserialize::<(
                            String,
                            HashMap<String, OwnedVariant>,
                            Vec<String>,
                        )>() else {
                            continue;
                        };
                        if interface != PLAYER_INTERFACE {
                            continue;
                        }
                    }
                    events.report(flag);
                }
            });
        }
        // Not one of the watchers above: those end only with the session bus.
        let volume_watcher = tokio::spawn(watch_volume(Arc::clone(&events))).abort_handle();
        Ok(Self {
            bus,
            events,
            watchers,
            volume_watcher,
            policy: Policy::Follow,
            current: None,
            names: None,
            unresponsive: HashMap::new(),
            volume: 0,
            muted: false,
            volume_available: false,
            volume_retry_at: None,
            volume_read_at: None,
        })
    }

    /// Wait for a player signal. Signal streams only end with the bus connection, which cannot be
    /// re-established for a desktop session that is gone, so that is an error.
    pub async fn changed(&mut self) -> Result<()> {
        tokio::select! {
            () = self.events.wake.notified() => Ok(()),
            _ = self.watchers.join_next() => bail!("the session D-Bus connection closed"),
        }
    }

    pub fn take_events(&mut self) -> Events {
        let flags = self.events.flags.swap(0, Ordering::Relaxed);
        if flags & NAMES_CHANGED != 0 {
            self.names = None;
            // A restarted player has the same name, but nothing in common with the frozen one.
            self.unresponsive.clear();
        }
        if flags & VOLUME_CHANGED != 0 {
            self.volume_read_at = None;
            self.volume_retry_at = None;
        }
        Events {
            seeked: flags & SEEKED != 0,
        }
    }

    pub async fn poll(&mut self) -> Result<Poll> {
        let available = self.available().await?;
        if matches!(&self.policy, Policy::Chosen(name) if !available.contains(name)) {
            self.policy = Policy::Follow;
        }
        // Try a manual choice first, but keep the usual follow order ready if GetAll fails.
        // Prefer the player on screen to another idle player that merely sorts earlier.
        let mut candidates: Vec<_> = available.iter().collect();
        candidates.sort_by_key(|&name| {
            let manual = matches!(&self.policy, Policy::Chosen(id) if id == name);
            (!manual, Some(name) != self.current.as_ref())
        });
        let mut chosen = None;
        for name in candidates {
            if self
                .unresponsive
                .get(name)
                .is_some_and(|retry_at| Instant::now() < *retry_at)
            {
                continue;
            }
            let asked_at = Instant::now();
            // GetAll reads a player's metadata, position and capabilities in one round trip.
            // In particular, Position is never cached: MPRIS does not signal ordinary progress.
            let properties = zbus::fdo::PropertiesProxy::new(&self.bus, name.as_str(), PLAYER_PATH)
                .await?
                .get_all(PLAYER_INTERFACE.try_into()?)
                .await;
            let mut properties = match properties {
                Ok(properties) => properties,
                Err(error) => {
                    self.names = None;
                    // A player can keep its bus name after losing its controls. Don't send
                    // the very next tap straight back to a failed selection.
                    if asked_at.elapsed() >= CONTROL_TIMEOUT
                        || matches!(self.policy, Policy::Chosen(_))
                    {
                        self.unresponsive
                            .insert(name.clone(), Instant::now() + UNRESPONSIVE_RETRY);
                    }
                    // Holding on to it would leave the panel without any player to control.
                    self.policy = Policy::Follow;
                    warn!(%name, %error, "player is unavailable");
                    continue;
                }
            };
            let metadata = properties
                .remove("Metadata")
                .and_then(|value| HashMap::<String, OwnedVariant>::try_from(value).ok())
                .unwrap_or_default();
            let artists = metadata
                .get("xesam:artist")
                .and_then(|value| Vec::<String>::try_from(value.try_clone().ok()?).ok())
                .unwrap_or_default();
            let art_source = string(&metadata, "mpris:artUrl");
            let lyrics_source = lyrics::Source::new(
                string(&metadata, "xesam:asText"),
                string(&metadata, "xesam:url"),
            );
            // Both settings are optional in MPRIS, and useless in a player that takes no commands.
            let controllable = properties
                .get("CanControl")
                .and_then(|value| bool::try_from(value).ok())
                .unwrap_or(true);
            let snapshot = PlayerSnapshot {
                id: name.clone(),
                status: label(&properties, "PlaybackStatus"),
                title: label(&metadata, "xesam:title"),
                artist: lyrics::cut(artists.join(", ")),
                album: Some(label(&metadata, "xesam:album")).filter(|album| !album.is_empty()),
                art_url: art_source.as_ref().map(|source| {
                    let mut hash = DefaultHasher::new();
                    source.hash(&mut hash);
                    format!("{:016x}", hash.finish())
                }),
                track_id: track_path(&metadata)
                    .map(|path| path.to_string())
                    .filter(|id| id.len() <= MAX_TRACK_ID_BYTES),
                duration_us: number(&metadata, "mpris:length"),
                position_us: number(&properties, "Position"),
                can_seek: boolean(&properties, "CanSeek"),
                can_next: boolean(&properties, "CanGoNext"),
                can_previous: boolean(&properties, "CanGoPrevious"),
                shuffle: properties
                    .get("Shuffle")
                    .filter(|_| controllable)
                    .and_then(|value| bool::try_from(value).ok()),
                repeat: string(&properties, "LoopStatus")
                    .filter(|_| controllable)
                    .and_then(|status| match status.as_str() {
                        "None" => Some(Repeat::Off),
                        "Track" => Some(Repeat::Track),
                        "Playlist" => Some(Repeat::Playlist),
                        _ => None,
                    }),
            };
            let playing = snapshot.status == "Playing";
            if chosen.is_none() || playing {
                chosen = Some((snapshot, art_source, lyrics_source));
            }
            if playing || matches!(self.policy, Policy::Chosen(_)) {
                break;
            }
        }
        let (player, art_source, lyrics_source) = match chosen {
            Some((player, art, lyrics)) => (Some(player), art, lyrics),
            None => (None, None, lyrics::Source::default()),
        };
        self.current = player.as_ref().map(|player| player.id.clone());
        self.refresh_volume().await;
        // Choosing a player that does not answer leads nowhere, so do not offer it.
        let now = Instant::now();
        let players = available
            .into_iter()
            .filter(|name| self.unresponsive.get(name).is_none_or(|at| *at <= now))
            .collect();
        Ok(Poll {
            state: StateSnapshot {
                player,
                players,
                volume: self.volume,
                muted: self.muted,
                volume_available: self.volume_available,
                position_sync: false,
                clock: None,
            },
            art_source,
            lyrics_source,
        })
    }

    pub async fn apply(&mut self, command: &ClientCommand) -> Result<()> {
        match command {
            ClientCommand::Select { id } => {
                if !self.available().await?.iter().any(|name| name == id) {
                    bail!("that player is not running");
                }
                self.policy = Policy::Chosen(id.to_owned());
                self.unresponsive.remove(id);
            }
            ClientCommand::Volume { percent } => {
                if *percent > 100 {
                    bail!("volume must be between 0 and 100");
                }
                run_wpctl(&["set-volume", DEFAULT_SINK, &format!("{percent}%")]).await?;
                self.volume_retry_at = None;
                self.volume_read_at = None;
            }
            ClientCommand::Mute { muted } => {
                run_wpctl(&["set-mute", DEFAULT_SINK, if *muted { "1" } else { "0" }]).await?;
                self.volume_retry_at = None;
                self.volume_read_at = None;
            }
            ClientCommand::Shuffle { player_id, enabled } => {
                let proxy = self.player_for(player_id).await?;
                proxy.set_property("Shuffle", *enabled).await?;
            }
            ClientCommand::Repeat { player_id, mode } => {
                let proxy = self.player_for(player_id).await?;
                let status = match mode {
                    Repeat::Off => "None",
                    Repeat::Track => "Track",
                    Repeat::Playlist => "Playlist",
                };
                proxy.set_property("LoopStatus", status).await?;
            }
            ClientCommand::Previous { player_id } | ClientCommand::Next { player_id } => {
                let proxy = self.player_for(player_id).await?;
                let (capability, method) = if matches!(command, ClientCommand::Previous { .. }) {
                    ("CanGoPrevious", "Previous")
                } else {
                    ("CanGoNext", "Next")
                };
                if !proxy.get_property::<bool>(capability).await? {
                    bail!("this player cannot skip in that direction");
                }
                proxy.call::<_, _, ()>(method, &()).await?;
            }
            ClientCommand::PlayPause { player_id } => {
                let proxy = self.player_for(player_id).await?;
                let method = if proxy.get_property::<String>("PlaybackStatus").await? == "Playing" {
                    "Pause"
                } else {
                    "Play"
                };
                proxy.call::<_, _, ()>(method, &()).await?;
            }
            ClientCommand::Seek {
                player_id,
                track_id,
                position_us,
            } => {
                if *position_us < 0 {
                    bail!("position cannot be negative");
                }
                let proxy = self.player_for(player_id).await?;
                if !proxy.get_property::<bool>("CanSeek").await? {
                    bail!("this player cannot seek");
                }
                let metadata: HashMap<String, OwnedVariant> =
                    proxy.get_property("Metadata").await?;
                let track = track_path(&metadata).context("player has no track id")?;
                if track_id != track.as_str() {
                    bail!("the track changed; refresh the state");
                }
                proxy
                    .call::<_, _, ()>("SetPosition", &(track, position_us))
                    .await?;
            }
        }
        Ok(())
    }

    async fn player_for<'a>(&'a self, player_id: &'a str) -> Result<Proxy<'a>> {
        let current = self.current.as_deref().context("no player is selected")?;
        if current != player_id {
            bail!("the player changed; refresh the state");
        }
        Ok(zbus::proxy::Builder::new(&self.bus)
            .destination(current)
            .path(PLAYER_PATH)
            .interface(PLAYER_INTERFACE)
            .cache_properties(CacheProperties::No)
            .build()
            .await?)
    }

    async fn available(&mut self) -> Result<Vec<String>> {
        if let Some(names) = &self.names {
            return Ok(names.clone());
        }
        let names = zbus::fdo::DBusProxy::new(&self.bus)
            .await?
            .list_names()
            .await?;
        let mut names: Vec<String> = names
            .into_iter()
            .map(|name| name.to_string())
            .filter(|name| name.starts_with(PLAYER_PREFIX) && name != PLAYER_MIRROR)
            .collect();
        names.sort();
        names.truncate(MAX_PLAYERS);
        self.names = Some(names.clone());
        Ok(names)
    }

    async fn refresh_volume(&mut self) {
        if self.volume_retry_at.is_some_and(|at| Instant::now() < at) {
            return;
        }
        if self.events.volume_watched.load(Ordering::Relaxed)
            && self
                .volume_read_at
                .is_some_and(|at| at.elapsed() < VOLUME_RECHECK)
        {
            return;
        }
        match run_wpctl(&["get-volume", DEFAULT_SINK])
            .await
            .and_then(|text| {
                let level = text
                    .split_whitespace()
                    .nth(1)
                    .context("wpctl returned no volume")?
                    .parse::<f32>()?;
                if !level.is_finite() || level < 0.0 {
                    bail!("wpctl returned an invalid volume");
                }
                Ok(((level * 100.0).round() as u32, text.contains("MUTED")))
            }) {
            Ok((percent, muted)) => {
                self.volume = percent;
                self.muted = muted;
                self.volume_available = true;
                self.volume_retry_at = None;
                self.volume_read_at = Some(Instant::now());
            }
            Err(error) => {
                if self.volume_retry_at.is_none() {
                    warn!(%error, "host volume unavailable; playback control remains active");
                }
                self.volume_available = false;
                self.volume_retry_at = Some(Instant::now() + VOLUME_RETRY);
            }
        }
    }
}

// Report changes of the default sink. PipeWire's own tools have no command for that, but `pactl`,
// which works with PipeWire too, does. Without it the volume is polled, as `volume_watched` says.
async fn watch_volume(events: Arc<BusEvents>) {
    loop {
        let child = Command::new("pactl")
            .arg("subscribe")
            // The reports are translated otherwise.
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn();
        if let Ok(mut child) = child
            && let Some(output) = child.stdout.take()
        {
            let mut lines = BufReader::new(output).lines();
            let settled = tokio::time::sleep(VOLUME_WATCH_SETTLE);
            tokio::pin!(settled);
            // Keep reading between two reports, so that a burst ends when the changes do.
            let next_report = tokio::time::sleep(Duration::ZERO);
            tokio::pin!(next_report);
            let mut changed = false;
            loop {
                tokio::select! {
                    line = lines.next_line() => {
                        let Ok(Some(line)) = line else { break; };
                        // The server's own change event is a new default sink.
                        changed |= line.contains(" on sink #") || line.contains(" on server");
                    },
                    () = &mut next_report, if changed => {
                        changed = false;
                        events.report(VOLUME_CHANGED);
                        next_report.as_mut().reset(Instant::now() + VOLUME_EVENT_INTERVAL);
                    },
                    () = &mut settled, if !settled.is_elapsed() => {
                        events.volume_watched.store(true, Ordering::Relaxed);
                        events.report(VOLUME_CHANGED);
                    },
                }
            }
        }
        events.volume_watched.store(false, Ordering::Relaxed);
        tokio::time::sleep(VOLUME_WATCH_RETRY).await;
    }
}

async fn run_wpctl(args: &[&str]) -> Result<String> {
    let output = timeout(
        CONTROL_TIMEOUT,
        Command::new("wpctl").args(args).kill_on_drop(true).output(),
    )
    .await
    .context("wpctl timed out")?
    .context("cannot run wpctl; volume control needs PipeWire")?;
    if !output.status.success() {
        bail!(
            "wpctl {} failed; check the default PipeWire sink",
            args.first().unwrap_or(&"")
        );
    }
    Ok(String::from_utf8(output.stdout)?)
}

fn string(map: &HashMap<String, OwnedVariant>, key: &str) -> Option<String> {
    map.get(key)
        .and_then(|value| <&str>::try_from(value).ok())
        .map(str::to_owned)
}

// A text that the panel shows.
fn label(map: &HashMap<String, OwnedVariant>, key: &str) -> String {
    lyrics::cut(string(map, key).unwrap_or_default())
}

// MPRIS specifies signed microseconds, but some players report unsigned ones.
fn number(map: &HashMap<String, OwnedVariant>, key: &str) -> Option<i64> {
    let value = map.get(key)?;
    i64::try_from(value)
        .ok()
        .or_else(|| u64::try_from(value).ok()?.try_into().ok())
}

// MPRIS specifies an object path, but many players send the same path as a plain string. An id
// that is no path at all is useless: SetPosition, the only thing it is for, requires a path.
fn track_path(metadata: &HashMap<String, OwnedVariant>) -> Option<OwnedObjectPath> {
    let value = metadata.get("mpris:trackid")?;
    OwnedObjectPath::try_from(value.try_clone().ok()?)
        .ok()
        .or_else(|| <&str>::try_from(value).ok()?.try_into().ok())
}

fn boolean(map: &HashMap<String, OwnedVariant>, key: &str) -> bool {
    map.get(key)
        .and_then(|value| bool::try_from(value).ok())
        .unwrap_or(false)
}
