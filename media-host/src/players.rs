//! Player state and control, over MPRIS on the session D-Bus.
//!
//! Everything a client shows, and everything it can do, comes from here: the players are ordinary
//! MPRIS services, and the volume is PipeWire's default sink.

use std::{
    collections::{HashMap, hash_map::DefaultHasher},
    hash::{Hash, Hasher},
    process::Command,
    sync::mpsc::{self, Receiver, Sender},
    thread,
};

use anyhow::{Context, Result, bail};
use media_protocol::{ClientCommand, PlayerSnapshot, StateSnapshot};
use zbus::{
    MatchRule,
    blocking::{Connection, MessageIterator, Proxy},
    message::Type,
    zvariant::OwnedValue,
};

// The MPRIS object every player exposes, per the MPRIS specification.
const PLAYER_INTERFACE: &str = "org.mpris.MediaPlayer2.Player";
const PLAYER_PATH: &str = "/org/mpris/MediaPlayer2";
// Player names are bus names under this prefix; the suffix is the player's own.
const PLAYER_PREFIX: &str = "org.mpris.MediaPlayer2.";
// PipeWire's placeholder for "whatever the user is listening on" — `wpctl` resolves it.
const DEFAULT_SINK: &str = "@DEFAULT_AUDIO_SINK@";

/// How the player to show is decided.
enum Policy {
    /// Follow the music: whichever player is playing, so a client sees what you can hear.
    Follow,
    /// A client picked a player by hand; keep it until it goes away.
    Chosen(String),
}

pub struct Players {
    bus: Connection,
    events: Receiver<BusEvent>,
    policy: Policy,
    /// The player the client was last told about, so a command can be checked against it.
    current: Option<String>,
}

/// One poll of the session: what to send, plus the artwork source, which is host-side detail.
pub struct Poll {
    pub state: StateSnapshot,
    pub art_source: Option<String>,
}

/// What the bus told us since the last poll.
#[derive(Clone, Copy)]
pub struct Events {
    pub changed: bool,
    pub seeked: bool,
}

#[derive(Clone, Copy)]
enum BusEvent {
    PropertiesChanged,
    Seeked,
}

impl Players {
    pub fn new() -> Result<Self> {
        let bus = Connection::session().context("cannot connect to the session bus")?;
        let (sender, events) = mpsc::channel();
        watch(
            bus.clone(),
            "org.freedesktop.DBus.Properties",
            "PropertiesChanged",
            BusEvent::PropertiesChanged,
            sender.clone(),
        )?;
        watch(
            bus.clone(),
            PLAYER_INTERFACE,
            "Seeked",
            BusEvent::Seeked,
            sender,
        )?;
        Ok(Self {
            bus,
            events,
            policy: Policy::Follow,
            current: None,
        })
    }

    /// A seek or a property change is worth reacting to before the next poll, so a client does
    /// not sit on a stale position bar.
    pub fn take_events(&self) -> Events {
        let mut events = Events {
            changed: false,
            seeked: false,
        };
        while let Ok(event) = self.events.try_recv() {
            events.changed = true;
            events.seeked |= matches!(event, BusEvent::Seeked);
        }
        events
    }

    pub fn poll(&mut self) -> Result<Poll> {
        let available = self.available()?;
        self.current = self.resolve(&available);

        let Some(name) = self.current.clone() else {
            return Ok(Poll {
                state: self.state(None, available)?,
                art_source: None,
            });
        };
        let proxy = player(&self.bus, &name)?;
        let metadata: HashMap<String, OwnedValue> =
            proxy.get_property("Metadata").unwrap_or_default();
        let artists = metadata
            .get("xesam:artist")
            .and_then(|value| Vec::<String>::try_from(value.try_clone().ok()?).ok())
            .unwrap_or_default();
        let art_source = string(&metadata, "mpris:artUrl");

        let snapshot = PlayerSnapshot {
            id: name.clone(),
            status: proxy
                .get_property::<String>("PlaybackStatus")
                .unwrap_or_default(),
            title: string(&metadata, "xesam:title").unwrap_or_default(),
            artist: artists.join(", "),
            album: string(&metadata, "xesam:album").filter(|album| !album.is_empty()),
            // The client is told a stable key rather than the source URL: a player may hand out a
            // one-shot URL for the same cover, and re-sending the image for it would be wasteful.
            art_url: art_source.as_ref().map(|source| {
                let mut hash = DefaultHasher::new();
                source.hash(&mut hash);
                format!("{:016x}", hash.finish())
            }),
            track_id: metadata
                .get("mpris:trackid")
                .and_then(|value| {
                    zbus::zvariant::OwnedObjectPath::try_from(value.try_clone().ok()?).ok()
                })
                .map(|path| path.to_string()),
            duration_us: number(&metadata, "mpris:length"),
            position_us: proxy.get_property::<i64>("Position").ok(),
            can_seek: proxy.get_property::<bool>("CanSeek").unwrap_or(false),
            can_next: proxy.get_property::<bool>("CanGoNext").unwrap_or(false),
            can_previous: proxy.get_property::<bool>("CanGoPrevious").unwrap_or(false),
        };

        let state = self.state(Some(snapshot), available)?;
        Ok(Poll { state, art_source })
    }

    pub fn apply(&mut self, command: &ClientCommand) -> Result<()> {
        match command {
            ClientCommand::Select { id } => self.choose(id),
            ClientCommand::Volume { percent } => set_volume(*percent),
            ClientCommand::Mute { muted } => set_mute(*muted),
            ClientCommand::Previous { player_id } => {
                let proxy = self.player_for(player_id)?;
                if !proxy.get_property::<bool>("CanGoPrevious")? {
                    bail!("this player cannot go back");
                }
                proxy.call::<_, _, ()>("Previous", &())?;
                Ok(())
            }
            ClientCommand::PlayPause { player_id } => {
                let proxy = self.player_for(player_id)?;
                let method = match proxy.get_property::<String>("PlaybackStatus")?.as_str() {
                    "Playing" => "Pause",
                    _ => "Play",
                };
                proxy.call::<_, _, ()>(method, &())?;
                Ok(())
            }
            ClientCommand::Next { player_id } => {
                let proxy = self.player_for(player_id)?;
                if !proxy.get_property::<bool>("CanGoNext")? {
                    bail!("this player cannot skip forward");
                }
                proxy.call::<_, _, ()>("Next", &())?;
                Ok(())
            }
            ClientCommand::Seek {
                player_id,
                track_id,
                position_us,
            } => self.seek(player_id, track_id, *position_us),
        }
    }

    fn seek(&self, player_id: &str, track_id: &str, position_us: i64) -> Result<()> {
        if position_us < 0 {
            bail!("position cannot be negative");
        }
        let proxy = self.player_for(player_id)?;
        if !proxy.get_property::<bool>("CanSeek")? {
            bail!("this player cannot seek");
        }
        let metadata: HashMap<String, OwnedValue> = proxy.get_property("Metadata")?;
        let track = metadata
            .get("mpris:trackid")
            .context("player has no track id")?;
        let track: zbus::zvariant::OwnedObjectPath = track.try_clone()?.try_into()?;
        if track_id != track.as_str() {
            // The client is working from a track that has already ended; the next state it gets
            // will carry the new one.
            bail!("the track changed; refresh the state");
        }
        proxy.call::<_, _, ()>("SetPosition", &(track, position_us))?;
        Ok(())
    }

    /// Resolve the player a command is acting on, and refuse if it is not the one the client saw.
    fn player_for(&self, player_id: &str) -> Result<Proxy<'_>> {
        let current = self.current.as_deref().context("no player is selected")?;
        if current != player_id {
            bail!("the player changed; refresh the state");
        }
        player(&self.bus, current)
    }

    /// Which player a client should be shown, given what is running right now.
    fn resolve(&mut self, available: &[String]) -> Option<String> {
        match &self.policy {
            Policy::Chosen(name) if available.iter().any(|candidate| candidate == name) => {
                Some(name.clone())
            }
            Policy::Chosen(_) => {
                self.policy = Policy::Follow;
                self.resolve(available)
            }
            Policy::Follow => available
                .iter()
                .find(|name| {
                    playback_status(&self.bus, name).is_some_and(|status| status == "Playing")
                })
                .or_else(|| available.first())
                .cloned(),
        }
    }

    fn choose(&mut self, id: &str) -> Result<()> {
        if !self.available()?.iter().any(|name| name == id) {
            bail!("that player is not running");
        }
        self.policy = Policy::Chosen(id.to_owned());
        Ok(())
    }

    fn available(&self) -> Result<Vec<String>> {
        let proxy = Proxy::new(
            &self.bus,
            "org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
        )?;
        let names: Vec<String> = proxy.call("ListNames", &())?;
        let mut players: Vec<String> = names
            .into_iter()
            .filter(|name| name.starts_with(PLAYER_PREFIX))
            .collect();
        players.sort();
        Ok(players)
    }

    /// The state a client receives, with the volume of the default sink and the list of players
    /// it can switch to.
    fn state(&self, player: Option<PlayerSnapshot>, players: Vec<String>) -> Result<StateSnapshot> {
        let output = Command::new("wpctl")
            .args(["get-volume", DEFAULT_SINK])
            .output()
            .context("cannot run wpctl; volume control needs PipeWire")?;
        if !output.status.success() {
            bail!("wpctl get-volume failed; volume control needs PipeWire");
        }
        let text = String::from_utf8(output.stdout)?;
        let level = text
            .split_whitespace()
            .nth(1)
            .and_then(|number| number.parse::<f32>().ok())
            .unwrap_or(0.0);

        Ok(StateSnapshot {
            player,
            players,
            volume: (level * 100.0).round() as u32,
            muted: text.contains("MUTED"),
            position_sync: false,
        })
    }
}

fn set_volume(percent: u32) -> Result<()> {
    if percent > 100 {
        bail!("volume must be between 0 and 100");
    }
    run_wpctl(&["set-volume", DEFAULT_SINK, &format!("{percent}%")])
}

fn set_mute(muted: bool) -> Result<()> {
    run_wpctl(&["set-mute", DEFAULT_SINK, if muted { "1" } else { "0" }])
}

fn run_wpctl(args: &[&str]) -> Result<()> {
    let status = Command::new("wpctl")
        .args(args)
        .status()
        .context("cannot run wpctl; volume control needs PipeWire")?;
    if !status.success() {
        bail!("wpctl {} failed", args.first().unwrap_or(&""));
    }
    Ok(())
}

fn watch(
    bus: Connection,
    interface: &'static str,
    member: &'static str,
    event: BusEvent,
    events: Sender<BusEvent>,
) -> Result<()> {
    let rule = MatchRule::builder()
        .msg_type(Type::Signal)
        .interface(interface)?
        .member(member)?
        .path(PLAYER_PATH)?
        .build();
    let mut messages = MessageIterator::for_match_rule(rule, &bus, Some(32))?;
    thread::spawn(move || {
        for message in messages.by_ref() {
            if message.is_err() || events.send(event).is_err() {
                break;
            }
        }
    });
    Ok(())
}

fn player<'a>(bus: &'a Connection, name: &'a str) -> Result<Proxy<'a>> {
    Ok(Proxy::new(bus, name, PLAYER_PATH, PLAYER_INTERFACE)?)
}

fn playback_status(bus: &Connection, name: &str) -> Option<String> {
    player(bus, name)
        .ok()?
        .get_property::<String>("PlaybackStatus")
        .ok()
}

fn string(map: &HashMap<String, OwnedValue>, key: &str) -> Option<String> {
    map.get(key)
        .and_then(|value| String::try_from(value.try_clone().ok()?).ok())
}

fn number(map: &HashMap<String, OwnedValue>, key: &str) -> Option<i64> {
    map.get(key)
        .and_then(|value| i64::try_from(value.try_clone().ok()?).ok())
}
