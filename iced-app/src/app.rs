use std::{
    borrow::Cow,
    io::{self, Cursor},
    time::{Duration, Instant},
};

use iced_renderer::Renderer;
use iced_runtime::core::{Alignment, Color, Element, Font, Length};
use iced_widget::{
    Button, Column, Container, Row, Slider, Stack, Text, Theme,
    image::{Handle, Image},
};
use media_client::ArtworkFrame;
use media_model::{MediaState, PlaybackStatus, Track};
use media_protocol::{ClientCommand, StateSnapshot};
use png::{ColorType, Decoder, Limits, Transformations};

// Request artwork at the TF790 panel's square cover size.
pub const ARTWORK_SIZE: u32 = 372;
const ARTWORK_WIDTH: f32 = ARTWORK_SIZE as f32;
const ARTWORK_HEIGHT: f32 = ARTWORK_SIZE as f32;
const PRIMARY_BUTTON_SIZE: f32 = 100.0;
const SECONDARY_BUTTON_SIZE: f32 = 86.0;
// The target seek slider provides one-tenth-of-a-percent precision.
pub const SEEK_STEPS: u32 = 1000;
// The target brightness control clamps the panel to a visible minimum of five percent.
pub const MIN_BRIGHTNESS_PERCENT: u32 = 5;
// Leave the target panel's lower-right transport and volume area unobstructed.
const SETTINGS_BOTTOM_OFFSET: f32 = 144.0;
// target settings popover dimensions at the TF790 panel's 1600×600 layout.
const SETTINGS_CARD_WIDTH: f32 = 390.0;
const SETTINGS_CARD_HEIGHT: f32 = 152.0;
const SETTINGS_TRANSPORT_HEIGHT: f32 = 32.0;
const SETTINGS_USB_WIDTH: f32 = 78.0;
const SETTINGS_WIFI_WIDTH: f32 = 86.0;
// Pending seek and volume commands follow the target client's three-second acknowledgement window.
const PENDING_COMMAND_TIMEOUT: Duration = Duration::from_secs(3);
// Position updates within 1.5 seconds count as acknowledged to tolerate network timing jitter.
const SEEK_ACK_TOLERANCE: Duration = Duration::from_millis(1500);

pub fn load_fonts() -> io::Result<()> {
    iced_renderer::graphics::text::font_system()
        .write()
        .map_err(|_| io::Error::other("font system lock is poisoned"))?
        .load_font(Cow::Borrowed(include_bytes!("../assets/NotoSans-Bold.ttf")));
    Ok(())
}

fn title_font() -> Font {
    Font {
        family: iced_runtime::core::font::Family::Name("Noto Sans"),
        weight: iced_runtime::core::font::Weight::Bold,
        ..Font::DEFAULT
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportMode {
    Usb,
    Wifi,
}

impl TransportMode {
    pub const fn index(self) -> usize {
        match self {
            Self::Usb => 0,
            Self::Wifi => 1,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Message {
    Previous,
    PlayPause,
    Next,
    SeekChanged(u32),
    SeekReleased,
    VolumeChanged(u32),
    VolumeReleased,
    ToggleMute,
    SelectNextPlayer,
    ToggleSettings,
    SelectTransport(TransportMode),
    BrightnessChanged(u32),
}

#[derive(Clone, Copy)]
struct PositionAnchor {
    position: Duration,
    at: Instant,
}

#[derive(Clone)]
struct PendingSeek {
    position: Duration,
    track_id: String,
    at: Instant,
    previous_anchor: PositionAnchor,
}

#[derive(Clone, Copy)]
struct PendingVolume {
    percent: u32,
    at: Instant,
}

pub struct App {
    state: MediaState,
    connected: bool,
    position_anchor: PositionAnchor,
    seek_draft: Option<u32>,
    seek_draft_previous_anchor: Option<PositionAnchor>,
    seek_pending: Option<PendingSeek>,
    volume_draft: Option<u32>,
    volume_pending: Option<PendingVolume>,
    players: Vec<String>,
    settings_open: bool,
    transport: TransportMode,
    available_transports: [bool; 2],
    brightness_percent: u32,
    brightness_available: bool,
    accent: Accent,
    player_id: Option<String>,
    track_id: Option<String>,
    artwork_key: Option<String>,
    artwork: Option<Handle>,
}

impl App {
    pub fn new(state: MediaState) -> Self {
        let position_anchor = PositionAnchor {
            position: state.position,
            at: Instant::now(),
        };
        Self {
            state,
            connected: true,
            position_anchor,
            seek_draft: None,
            seek_draft_previous_anchor: None,
            seek_pending: None,
            volume_draft: None,
            volume_pending: None,
            players: Vec::new(),
            settings_open: false,
            transport: TransportMode::Wifi,
            available_transports: [false; 2],
            brightness_percent: 100,
            brightness_available: false,
            accent: Accent::default(),
            player_id: None,
            track_id: None,
            artwork_key: None,
            artwork: None,
        }
    }

    pub fn from_snapshot(snapshot: StateSnapshot) -> Self {
        let (current_track, playback_status, position, player_id, track_id, artwork_key) =
            match snapshot.player {
                Some(player) => {
                    let player_id = player.id;
                    let track_id = player.track_id;
                    let artwork_key = player.art_url;
                    let status = match player.status.as_str() {
                        "Playing" => PlaybackStatus::Playing,
                        "Paused" => PlaybackStatus::Paused,
                        _ => PlaybackStatus::Stopped,
                    };
                    let track = Track {
                        title: player.title,
                        artist: player.artist,
                        album: player.album,
                        duration: duration_from_microseconds(player.duration_us),
                        can_seek: player.can_seek,
                        can_previous: player.can_previous,
                        can_next: player.can_next,
                    };
                    let position =
                        duration_from_microseconds(player.position_us).unwrap_or_default();
                    (
                        Some(track),
                        status,
                        position,
                        Some(player_id),
                        track_id,
                        artwork_key,
                    )
                }
                None => (
                    None,
                    PlaybackStatus::Stopped,
                    Duration::ZERO,
                    None,
                    None,
                    None,
                ),
            };

        let position_anchor = PositionAnchor {
            position,
            at: Instant::now(),
        };
        Self {
            state: MediaState {
                current_track,
                playback_status,
                position,
                volume_percent: snapshot.volume,
                muted: snapshot.muted,
            },
            connected: true,
            position_anchor,
            seek_draft: None,
            seek_draft_previous_anchor: None,
            seek_pending: None,
            volume_draft: None,
            volume_pending: None,
            players: snapshot.players,
            settings_open: false,
            transport: TransportMode::Wifi,
            available_transports: [false; 2],
            brightness_percent: 100,
            brightness_available: false,
            accent: Accent::default(),
            player_id,
            track_id,
            artwork_key,
            artwork: None,
        }
    }

    pub fn set_connected(&mut self, connected: bool) {
        self.connected = connected;
    }

    pub fn is_connected(&self) -> bool {
        self.connected
    }

    pub fn set_transports(&mut self, selected: TransportMode, available: [bool; 2]) {
        self.transport = selected;
        self.available_transports = available;
    }

    pub fn clear_media(&mut self) {
        self.state = MediaState::default();
        self.players.clear();
        self.player_id = None;
        self.track_id = None;
        self.artwork_key = None;
        self.artwork = None;
        self.accent = Accent::default();
        self.position_anchor = PositionAnchor {
            position: Duration::ZERO,
            at: Instant::now(),
        };
        self.seek_draft = None;
        self.seek_draft_previous_anchor = None;
        self.seek_pending = None;
        self.volume_draft = None;
        self.volume_pending = None;
    }

    pub fn apply_snapshot(&mut self, snapshot: StateSnapshot) {
        let now = Instant::now();
        let position_sync = snapshot.position_sync;
        let server_position_available = snapshot
            .player
            .as_ref()
            .and_then(|player| player.position_us)
            .is_some();
        let mut updated = Self::from_snapshot(snapshot);
        let context_changed = self.player_id != updated.player_id
            || self.track_id != updated.track_id
            || self.state.playback_status != updated.state.playback_status;
        let local_position = self.position_at(now);

        updated.connected = self.connected;
        updated.settings_open = self.settings_open;
        updated.transport = self.transport;
        updated.available_transports = self.available_transports;
        updated.brightness_percent = self.brightness_percent;
        updated.brightness_available = self.brightness_available;

        if context_changed {
            if !server_position_available {
                updated.state.position = Duration::ZERO;
                updated.position_anchor = PositionAnchor {
                    position: Duration::ZERO,
                    at: now,
                };
            }
        } else if let Some(pending) = &self.seek_pending {
            let expected = if updated.state.playback_status == PlaybackStatus::Playing {
                pending
                    .position
                    .saturating_add(now.duration_since(pending.at))
            } else {
                pending.position
            };
            let acknowledged = updated.track_id.as_deref() != Some(pending.track_id.as_str())
                || (server_position_available
                    && duration_difference(updated.state.position, expected) <= SEEK_ACK_TOLERANCE);
            if acknowledged {
                updated.seek_pending = None;
            } else {
                updated.seek_pending = self.seek_pending.clone();
                updated.position_anchor = self.position_anchor;
            }
        } else if let Some(draft) = self.seek_draft {
            updated.seek_draft = Some(draft);
            updated.seek_draft_previous_anchor = self.seek_draft_previous_anchor;
            updated.state.position = self.state.position;
            updated.position_anchor = self.position_anchor;
        } else if !server_position_available
            || (!position_sync
                && duration_difference(updated.state.position, local_position)
                    <= SEEK_ACK_TOLERANCE)
        {
            updated.state.position = local_position;
            updated.position_anchor = PositionAnchor {
                position: local_position,
                at: now,
            };
        }

        updated.volume_draft = self.volume_draft;
        updated.volume_pending = self.volume_pending.filter(|pending| {
            now.duration_since(pending.at) < PENDING_COMMAND_TIMEOUT
                && updated.state.volume_percent.abs_diff(pending.percent) > 1
        });
        if updated.artwork_key == self.artwork_key {
            updated.artwork = self.artwork.clone();
            updated.accent = self.accent;
        }
        *self = updated;
    }

    pub fn expire_pending(&mut self, now: Instant) -> bool {
        let mut changed = false;
        if self
            .seek_pending
            .as_ref()
            .is_some_and(|pending| now.duration_since(pending.at) >= PENDING_COMMAND_TIMEOUT)
        {
            if let Some(pending) = self.seek_pending.take() {
                self.position_anchor = pending.previous_anchor;
                self.state.position = pending.previous_anchor.position;
            }
            changed = true;
        }
        if self
            .volume_pending
            .is_some_and(|pending| now.duration_since(pending.at) >= PENDING_COMMAND_TIMEOUT)
        {
            self.volume_pending = None;
            changed = true;
        }
        changed
    }

    pub fn selected_transport(&self) -> TransportMode {
        self.transport
    }

    pub fn set_brightness(&mut self, brightness_percent: Option<u32>) {
        self.brightness_available = brightness_percent.is_some();
        if let Some(percent) = brightness_percent {
            self.brightness_percent = percent.clamp(MIN_BRIGHTNESS_PERCENT, 100);
        }
    }

    pub fn brightness_available(&self) -> bool {
        self.brightness_available
    }

    pub fn is_playing(&self) -> bool {
        self.connected && self.state.playback_status == PlaybackStatus::Playing
    }

    fn position_at(&self, now: Instant) -> Duration {
        let anchor = self
            .seek_pending
            .as_ref()
            .map_or(self.position_anchor, |pending| PositionAnchor {
                position: pending.position,
                at: pending.at,
            });
        let position = if self.state.playback_status == PlaybackStatus::Playing {
            anchor
                .position
                .saturating_add(now.duration_since(anchor.at))
        } else {
            anchor.position
        };
        self.state
            .current_track
            .as_ref()
            .and_then(|track| track.duration)
            .map(|duration| position.min(duration))
            .unwrap_or(position)
    }

    fn volume_percent(&self) -> u32 {
        self.volume_draft
            .or_else(|| self.volume_pending.map(|pending| pending.percent))
            .unwrap_or(self.state.volume_percent)
            .min(100)
    }

    pub fn apply_artwork(&mut self, frame: ArtworkFrame) -> bool {
        if self.artwork_key.as_deref() != Some(frame.key.as_str()) {
            return false;
        }
        let Some((artwork, accent)) = rounded_artwork(&frame.bytes) else {
            return false;
        };
        self.artwork = Some(artwork);
        self.accent = accent;
        true
    }

    pub fn command_for(&self, message: Message) -> Option<ClientCommand> {
        if !self.connected {
            return None;
        }

        match message {
            Message::VolumeChanged(percent) => Some(ClientCommand::Volume {
                percent: percent.min(100),
            }),
            Message::VolumeReleased => Some(ClientCommand::Volume {
                percent: self
                    .volume_draft
                    .unwrap_or(self.state.volume_percent)
                    .min(100),
            }),
            Message::ToggleMute => Some(ClientCommand::Mute {
                muted: !self.state.muted,
            }),
            Message::SelectNextPlayer => {
                if self.players.len() < 2 {
                    return None;
                }
                let current = self.player_id.as_deref();
                let index = self
                    .players
                    .iter()
                    .position(|player| Some(player.as_str()) == current)
                    .unwrap_or(0);
                Some(ClientCommand::Select {
                    id: self.players[(index + 1) % self.players.len()].clone(),
                })
            }
            Message::ToggleSettings
            | Message::SelectTransport(_)
            | Message::BrightnessChanged(_) => None,
            Message::Previous => {
                let track = self.state.current_track.as_ref()?;
                if !track.can_previous {
                    return None;
                }
                Some(ClientCommand::Previous {
                    player_id: self.player_id.as_ref()?.clone(),
                })
            }
            Message::PlayPause => Some(ClientCommand::PlayPause {
                player_id: self.player_id.as_ref()?.clone(),
            }),
            Message::Next => {
                let track = self.state.current_track.as_ref()?;
                if !track.can_next {
                    return None;
                }
                Some(ClientCommand::Next {
                    player_id: self.player_id.as_ref()?.clone(),
                })
            }
            Message::SeekReleased => {
                let duration = self.state.current_track.as_ref()?.duration?;
                let value = self.seek_draft.unwrap_or_else(|| {
                    progress_value(self.position_at(Instant::now()), Some(duration))
                });
                self.command_for(Message::SeekChanged(value))
            }
            Message::SeekChanged(value) => {
                let track = self.state.current_track.as_ref()?;
                if !track.can_seek {
                    return None;
                }
                let duration = track.duration.filter(|duration| !duration.is_zero())?;
                let player_id = self.player_id.as_ref()?.clone();
                let track_id = self.track_id.as_ref()?.clone();
                let position_us = duration
                    .as_micros()
                    .checked_mul(u128::from(value.min(SEEK_STEPS)))?
                    / u128::from(SEEK_STEPS);
                Some(ClientCommand::Seek {
                    player_id,
                    track_id,
                    position_us: i64::try_from(position_us).ok()?,
                })
            }
        }
    }

    pub fn apply_local_message(&mut self, message: Message) {
        match message {
            Message::SeekChanged(value) => {
                let value = value.min(SEEK_STEPS);
                if let Some(track) = self.state.current_track.as_ref()
                    && track.can_seek
                    && let Some(duration) = track.duration.filter(|duration| !duration.is_zero())
                {
                    if let Some(pending) = self.seek_pending.take() {
                        self.position_anchor = pending.previous_anchor;
                    }
                    if self.seek_draft.is_none() {
                        self.seek_draft_previous_anchor = Some(self.position_anchor);
                    }
                    let position = duration.mul_f64(f64::from(value) / f64::from(SEEK_STEPS));
                    let now = Instant::now();
                    self.seek_draft = Some(value);
                    self.state.position = position;
                    self.position_anchor = PositionAnchor { position, at: now };
                }
            }
            Message::SeekReleased => {
                if let Some(value) = self.seek_draft.take() {
                    let previous_anchor = self
                        .seek_draft_previous_anchor
                        .take()
                        .unwrap_or(self.position_anchor);
                    if let (Some(track), Some(track_id)) =
                        (self.state.current_track.as_ref(), self.track_id.as_ref())
                        && let Some(duration) =
                            track.duration.filter(|duration| !duration.is_zero())
                    {
                        let position = duration.mul_f64(f64::from(value) / f64::from(SEEK_STEPS));
                        let now = Instant::now();
                        self.state.position = position;
                        self.position_anchor = PositionAnchor { position, at: now };
                        self.seek_pending = Some(PendingSeek {
                            position,
                            track_id: track_id.clone(),
                            at: now,
                            previous_anchor,
                        });
                    }
                }
            }
            Message::VolumeChanged(value) => {
                self.volume_draft = Some(value.min(100));
                self.volume_pending = None;
            }
            Message::VolumeReleased => {
                if let Some(percent) = self.volume_draft.take() {
                    self.volume_pending = Some(PendingVolume {
                        percent,
                        at: Instant::now(),
                    });
                }
            }
            Message::ToggleMute => {
                self.state.muted = !self.state.muted;
            }
            Message::PlayPause => {
                let now = Instant::now();
                let position = self.position_at(now);
                self.state.position = position;
                self.position_anchor = PositionAnchor { position, at: now };
                if let Some(pending) = self.seek_pending.as_mut() {
                    pending.position = position;
                    pending.at = now;
                }
                self.state.playback_status = match self.state.playback_status {
                    PlaybackStatus::Playing => PlaybackStatus::Paused,
                    PlaybackStatus::Paused | PlaybackStatus::Stopped => PlaybackStatus::Playing,
                };
            }
            Message::ToggleSettings => self.settings_open = !self.settings_open,
            Message::SelectTransport(transport) => self.transport = transport,
            Message::BrightnessChanged(percent) => {
                self.brightness_percent = percent.clamp(MIN_BRIGHTNESS_PERCENT, 100);
            }
            Message::Previous | Message::Next | Message::SelectNextPlayer => {}
        }
    }

    pub fn view(&self) -> Element<'_, Message, Theme, Renderer> {
        let accent = self.accent;
        let accent_color = accent.color_at(0.78);
        let track = self.state.current_track.as_ref();
        let status = if track.is_none() {
            "WAITING FOR MEDIA"
        } else {
            match self.state.playback_status {
                PlaybackStatus::Playing => "PLAYING",
                PlaybackStatus::Paused => "PAUSED",
                PlaybackStatus::Stopped => "STOPPED",
            }
        };
        let title = shortened(
            track
                .map(|track| track.title.as_str())
                .unwrap_or("Nothing playing"),
            36,
        );
        let artist = shortened(
            track
                .map(|track| track.artist.as_str())
                .unwrap_or("Open a player on your PC"),
            50,
        );
        let album = track
            .and_then(|track| track.album.as_deref())
            .map(|album| shortened(album, 50));
        let duration = track.and_then(|track| track.duration);
        let position = self.position_at(Instant::now());
        let seek_enabled = self.connected
            && track.is_some_and(|track| track.can_seek)
            && self.track_id.is_some()
            && duration.is_some_and(|duration| !duration.is_zero());
        let progress_value = self
            .seek_draft
            .unwrap_or_else(|| progress_value(position, duration));
        let volume = self.volume_percent();
        let volume_enabled = self.connected;

        let player_name = self
            .player_id
            .as_deref()
            .map(|id| id.rsplit('.').next().unwrap_or("Player"))
            .unwrap_or("NO PLAYER");
        let player_selector: Element<'_, Message, Theme, Renderer> = if self.players.len() > 1 {
            control_button(
                format!("{player_name} ▾"),
                false,
                self.connected,
                Some(Message::SelectNextPlayer),
                accent,
            )
            .into()
        } else {
            secondary(player_name, 18).into()
        };
        let header = Row::new()
            .spacing(20)
            .align_y(Alignment::Center)
            .push(label("TF / MEDIA", 28, accent_color))
            .push(secondary("DESKTOP REMOTE", 18))
            .push(player_selector)
            .push(Container::new("").width(Length::Fill))
            .push(secondary(
                if self.connected { "ONLINE" } else { "OFFLINE" },
                18,
            ));

        let artwork_content: Element<'_, Message, Theme, Renderer> = match &self.artwork {
            Some(handle) => Image::new(handle.clone())
                .width(Length::Fill)
                .height(Length::Fill)
                .into(),
            None => Column::new()
                .spacing(16)
                .align_x(Alignment::Center)
                .push(secondary("NO ARTWORK", 20))
                .push(
                    Container::new(label("TF", 108, accent_color))
                        .center_x(Length::Fill)
                        .height(Length::Fixed(180.0)),
                )
                .push(secondary("MEDIA / REMOTE", 21))
                .into(),
        };
        let artwork = card(artwork_content)
            .center_x(Length::Fill)
            .center_y(Length::Fill)
            .padding(25)
            .width(Length::Fixed(ARTWORK_WIDTH))
            .height(Length::Fixed(ARTWORK_HEIGHT));

        let progress = Row::new()
            .spacing(14)
            .align_y(Alignment::Center)
            .push(secondary(format_time(position), 18))
            .push(
                Slider::new(0..=SEEK_STEPS, progress_value, Message::SeekChanged)
                    .on_release(Message::SeekReleased)
                    .style(move |_, _| slider_appearance(seek_enabled, accent))
                    .width(Length::Fill)
                    .height(32),
            )
            .push(secondary(
                duration
                    .map(format_time)
                    .unwrap_or_else(|| "--:--".to_owned()),
                18,
            ));

        let controls = Row::new()
            .spacing(22)
            .align_y(Alignment::Center)
            .push(control_button(
                "PREVIOUS",
                false,
                self.connected && track.is_some_and(|track| track.can_previous),
                Some(Message::Previous),
                accent,
            ))
            .push(control_button(
                match self.state.playback_status {
                    PlaybackStatus::Playing => "PAUSE",
                    PlaybackStatus::Paused | PlaybackStatus::Stopped => "PLAY",
                },
                true,
                self.connected && track.is_some(),
                Some(Message::PlayPause),
                accent,
            ))
            .push(control_button(
                "NEXT",
                false,
                self.connected && track.is_some_and(|track| track.can_next),
                Some(Message::Next),
                accent,
            ));

        let mut details = Column::new()
            .spacing(4)
            .width(Length::Fill)
            .height(Length::Fixed(ARTWORK_HEIGHT))
            .push(label(status, 18, accent_color))
            .push(
                Text::new(title)
                    .font(title_font())
                    .size(52)
                    .color(Color::WHITE),
            )
            .push(secondary(artist, 29));
        if let Some(album) = album {
            details = details.push(secondary(album, 22));
        }
        details = details
            .push(Container::new("").height(Length::Fill))
            .push(Container::new(controls).center_x(Length::Fill))
            .push(Container::new("").height(Length::Fixed(14.0)))
            .push(progress);

        let main = Row::new()
            .spacing(40)
            .align_y(Alignment::Start)
            .push(artwork)
            .push(details);

        let volume_panel = card(
            Row::new()
                .spacing(18)
                .align_y(Alignment::Center)
                .push(secondary("PC VOLUME", 18))
                .push(label(format!("{volume}%"), 28, accent_color))
                .push(
                    Slider::new(0..=100, volume, Message::VolumeChanged)
                        .on_release(Message::VolumeReleased)
                        .style(move |_, _| slider_appearance(volume_enabled, accent))
                        .width(Length::Fill)
                        .height(40),
                )
                .push(control_button(
                    if self.state.muted { "UNMUTE" } else { "MUTE" },
                    false,
                    self.connected,
                    Some(Message::ToggleMute),
                    accent,
                ))
                .push(control_button(
                    "SETTINGS",
                    false,
                    true,
                    Some(Message::ToggleSettings),
                    accent,
                )),
        )
        .padding([10, 24])
        .width(Length::Fill)
        .height(Length::Fixed(84.0));

        let base = Container::new(
            Column::new()
                .spacing(22)
                .push(header)
                .push(main)
                .push(volume_panel),
        )
        .padding(32)
        .width(Length::Fill)
        .height(Length::Fill)
        .style(|_| {
            iced_widget::container::Style::default().background(
                iced_runtime::core::gradient::Linear::new(0.0)
                    .add_stop(0.0, color(12, 20, 29))
                    .add_stop(1.0, color(15, 25, 37)),
            )
        });

        if self.settings_open {
            let brightness = Row::new()
                .align_y(Alignment::Center)
                .push(secondary("DISPLAY BRIGHTNESS", 18).width(Length::Fill))
                .push(label(
                    format!("{}%", self.brightness_percent),
                    24,
                    accent_color,
                ));
            let brightness_available = self.brightness_available;
            let brightness_slider = Slider::new(
                MIN_BRIGHTNESS_PERCENT..=100,
                self.brightness_percent,
                Message::BrightnessChanged,
            )
            .style(move |_, _| slider_appearance(brightness_available, accent))
            .width(Length::Fill)
            .height(32);
            let transport_row = Row::new()
                .spacing(8)
                .align_y(Alignment::Center)
                .push(secondary("CONNECTION", 15).width(Length::Fill))
                .push(settings_transport_button(
                    "USB",
                    SETTINGS_USB_WIDTH,
                    self.transport == TransportMode::Usb,
                    self.available_transports[TransportMode::Usb.index()],
                    Message::SelectTransport(TransportMode::Usb),
                    accent,
                ))
                .push(settings_transport_button(
                    "WI-FI",
                    SETTINGS_WIFI_WIDTH,
                    self.transport == TransportMode::Wifi,
                    self.available_transports[TransportMode::Wifi.index()],
                    Message::SelectTransport(TransportMode::Wifi),
                    accent,
                ));
            let settings = card(
                Column::new()
                    .spacing(10)
                    .push(brightness)
                    .push(brightness_slider)
                    .push(transport_row),
            )
            .padding(18)
            .width(Length::Fixed(SETTINGS_CARD_WIDTH))
            .height(Length::Fixed(SETTINGS_CARD_HEIGHT));
            let overlay = Container::new(settings)
                .width(Length::Fill)
                .height(Length::Fill)
                .align_x(iced_runtime::core::alignment::Horizontal::Right)
                .align_y(iced_runtime::core::alignment::Vertical::Bottom)
                .padding(iced_runtime::core::Padding {
                    top: 0.0,
                    bottom: SETTINGS_BOTTOM_OFFSET,
                    left: 0.0,
                    right: 32.0,
                });
            Stack::new()
                .push(base)
                .push(overlay)
                .width(Length::Fill)
                .height(Length::Fill)
                .into()
        } else {
            base.into()
        }
    }
}

fn label(text: impl Into<String>, size: u32, text_color: Color) -> Text<'static, Theme, Renderer> {
    Text::new(text.into())
        .font(Font::with_name("Fira Sans"))
        .size(size)
        .color(text_color)
}

fn secondary(text: impl Into<String>, size: u32) -> Text<'static, Theme, Renderer> {
    label(text, size, color(158, 173, 185))
}

fn card<'a>(
    content: impl Into<Element<'a, Message, Theme, Renderer>>,
) -> Container<'a, Message, Theme, Renderer> {
    Container::new(content).style(|_| {
        iced_widget::container::Style::default()
            .background(
                iced_runtime::core::gradient::Linear::new(0.0)
                    .add_stop(0.0, color(27, 42, 57))
                    .add_stop(1.0, color(22, 36, 52)),
            )
            .border(
                iced_runtime::core::border::rounded(22)
                    .color(color(53, 73, 96))
                    .width(1),
            )
    })
}

fn control_button(
    text: impl Into<String>,
    primary: bool,
    enabled: bool,
    message: Option<Message>,
    accent: Accent,
) -> Button<'static, Message, Theme, Renderer> {
    let size = if primary {
        PRIMARY_BUTTON_SIZE
    } else {
        SECONDARY_BUTTON_SIZE
    };
    let button = Button::new(
        Container::new(label(text, 16, Color::WHITE))
            .center_x(Length::Fill)
            .center_y(Length::Fill),
    )
    .width(Length::Fixed(size))
    .height(Length::Fixed(size))
    .padding(0)
    .style(move |_, status| {
        use iced_widget::button;
        let pressed = matches!(status, button::Status::Pressed);
        let fill = if !enabled {
            color(38, 48, 56)
        } else if primary {
            accent.color_at(if pressed { 0.64 } else { 0.82 })
        } else {
            color(if pressed { 48 } else { 29 }, 47, 71)
        };
        button::Style {
            background: Some(fill.into()),
            text_color: if !enabled {
                color(122, 134, 141)
            } else if primary {
                color(14, 31, 30)
            } else {
                Color::WHITE
            },
            border: iced_runtime::core::border::rounded(size / 2.0)
                .color(if primary {
                    accent.color_at(0.86)
                } else {
                    color(82, 107, 132)
                })
                .width(1),
            ..button::Style::default()
        }
    });

    match (enabled, message) {
        (true, Some(message)) => button.on_press(message),
        _ => button,
    }
}

fn settings_transport_button(
    text: &'static str,
    width: f32,
    selected: bool,
    enabled: bool,
    message: Message,
    accent: Accent,
) -> Button<'static, Message, Theme, Renderer> {
    let button = Button::new(
        Text::new(text)
            .font(Font::with_name("Fira Sans"))
            .size(14)
            .color(if enabled {
                Color::WHITE
            } else {
                color(122, 134, 141)
            }),
    )
    .width(Length::Fixed(width))
    .height(Length::Fixed(SETTINGS_TRANSPORT_HEIGHT))
    .padding(0)
    .style(move |_, status| {
        use iced_widget::button;
        let background = if !enabled {
            color(38, 48, 56)
        } else if selected {
            accent.color_at(0.36)
        } else if matches!(status, button::Status::Pressed) {
            color(48, 62, 73)
        } else {
            color(29, 47, 71)
        };
        button::Style {
            background: Some(background.into()),
            text_color: if selected && enabled {
                color(14, 31, 30)
            } else if enabled {
                Color::WHITE
            } else {
                color(122, 134, 141)
            },
            border: iced_runtime::core::border::rounded(SETTINGS_TRANSPORT_HEIGHT / 2.0)
                .color(if selected && enabled {
                    accent.color_at(0.52)
                } else {
                    color(82, 107, 132)
                })
                .width(1),
            ..button::Style::default()
        }
    });
    if enabled {
        button.on_press(message)
    } else {
        button
    }
}

fn slider_appearance(enabled: bool, dynamic_accent: Accent) -> iced_widget::slider::Style {
    let accent = if enabled {
        dynamic_accent.color_at(0.76)
    } else {
        color(84, 99, 107)
    };
    iced_widget::slider::Style {
        rail: iced_widget::slider::Rail {
            backgrounds: (accent.into(), color(57, 71, 79).into()),
            width: 7.0,
            border: iced_runtime::core::border::rounded(4),
        },
        handle: iced_widget::slider::Handle {
            shape: iced_widget::slider::HandleShape::Circle { radius: 13.0 },
            background: accent.into(),
            border_width: 0.0,
            border_color: Color::TRANSPARENT,
        },
    }
}

fn duration_difference(left: Duration, right: Duration) -> Duration {
    left.abs_diff(right)
}

fn progress_value(position: Duration, duration: Option<Duration>) -> u32 {
    let Some(duration) = duration.filter(|duration| !duration.is_zero()) else {
        return 0;
    };
    ((position.as_secs_f64() / duration.as_secs_f64()).clamp(0.0, 1.0) * f64::from(SEEK_STEPS))
        .round() as u32
}

fn duration_from_microseconds(value: Option<i64>) -> Option<Duration> {
    value
        .and_then(|microseconds| u64::try_from(microseconds).ok())
        .map(Duration::from_micros)
}

fn shortened(text: &str, max: usize) -> String {
    if text.chars().count() > max {
        format!("{}…", text.chars().take(max - 1).collect::<String>())
    } else {
        text.to_owned()
    }
}

fn format_time(time: Duration) -> String {
    let seconds = time.as_secs();
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

#[derive(Clone, Copy)]
struct Accent {
    hue: f32,
    saturation: f32,
}

impl Default for Accent {
    fn default() -> Self {
        Self {
            hue: 150.0,
            saturation: 0.48,
        }
    }
}

impl Accent {
    const NEUTRAL: Self = Self {
        hue: 0.0,
        saturation: 0.0,
    };

    fn from_rgba(pixels: &[u8], width: usize, height: usize) -> Self {
        // 24 buckets distribute dominant artwork colors across 15-degree hue intervals.
        const HUE_BIN_COUNT: usize = 24;
        // Sampling 48×48 pixels preserves the target's small, bounded color-analysis cost.
        const SAMPLE_SIZE: usize = 48;
        // Ignore transparent and nearly gray pixels when choosing an artwork accent.
        const MIN_ALPHA: f32 = 0.2;
        const MIN_SATURATION: f32 = 0.10;
        // Avoid artwork colors that are nearly black or white.
        const MIN_LIGHTNESS: f32 = 0.06;
        const MAX_LIGHTNESS: f32 = 0.97;
        // A winning hue below this aggregate weight is treated as having no reliable accent.
        const MIN_ACCENT_WEIGHT: f32 = 1.0;
        // Keep accents inside the target UI's legible saturation range.
        const MIN_ACCENT_SATURATION: f32 = 0.48;
        const MAX_ACCENT_SATURATION: f32 = 0.75;

        let mut weights = [0.0_f32; HUE_BIN_COUNT];
        let mut hue_sums = [0.0_f32; HUE_BIN_COUNT];
        let mut saturation_sums = [0.0_f32; HUE_BIN_COUNT];

        for sample_y in 0..SAMPLE_SIZE {
            for sample_x in 0..SAMPLE_SIZE {
                let x = sample_x * width / SAMPLE_SIZE;
                let y = sample_y * height / SAMPLE_SIZE;
                let offset = (y * width + x) * 4;
                let alpha = f32::from(pixels[offset + 3]) / 255.0;
                if alpha < MIN_ALPHA {
                    continue;
                }
                let r = f32::from(pixels[offset]) / 255.0;
                let g = f32::from(pixels[offset + 1]) / 255.0;
                let b = f32::from(pixels[offset + 2]) / 255.0;
                let max = r.max(g).max(b);
                let min = r.min(g).min(b);
                let delta = max - min;
                let lightness = (max + min) / 2.0;
                let saturation = if delta == 0.0 {
                    0.0
                } else {
                    delta / (1.0 - (2.0 * lightness - 1.0).abs())
                };
                if saturation < MIN_SATURATION
                    || lightness < MIN_LIGHTNESS
                    || lightness > MAX_LIGHTNESS
                {
                    continue;
                }

                let mut hue = if max == r {
                    60.0 * ((g - b) / delta).rem_euclid(6.0)
                } else if max == g {
                    60.0 * ((b - r) / delta + 2.0)
                } else {
                    60.0 * ((r - g) / delta + 4.0)
                };
                if hue < 0.0 {
                    hue += 360.0;
                }
                let bin_width = 360.0 / HUE_BIN_COUNT as f32;
                let index = ((hue / bin_width) as usize).min(HUE_BIN_COUNT - 1);
                let weight = saturation * alpha;
                weights[index] += weight;
                hue_sums[index] += hue * weight;
                saturation_sums[index] += saturation * weight;
            }
        }

        let Some(index) = (0..HUE_BIN_COUNT).max_by(|a, b| weights[*a].total_cmp(&weights[*b]))
        else {
            return Self::NEUTRAL;
        };
        let weight = weights[index];
        if weight < MIN_ACCENT_WEIGHT {
            return Self::NEUTRAL;
        }
        Self {
            hue: hue_sums[index] / weight,
            saturation: (saturation_sums[index] / weight)
                .clamp(MIN_ACCENT_SATURATION, MAX_ACCENT_SATURATION),
        }
    }

    fn color_at(self, lightness: f32) -> Color {
        let hue = self.hue.rem_euclid(360.0);
        let chroma = (1.0 - (2.0 * lightness - 1.0).abs()) * self.saturation;
        let x = chroma * (1.0 - ((hue / 60.0).rem_euclid(2.0) - 1.0).abs());
        let (r, g, b) = match hue {
            h if h < 60.0 => (chroma, x, 0.0),
            h if h < 120.0 => (x, chroma, 0.0),
            h if h < 180.0 => (0.0, chroma, x),
            h if h < 240.0 => (0.0, x, chroma),
            h if h < 300.0 => (x, 0.0, chroma),
            _ => (chroma, 0.0, x),
        };
        let offset = lightness - chroma / 2.0;
        color(
            ((r + offset) * 255.0).round() as u8,
            ((g + offset) * 255.0).round() as u8,
            ((b + offset) * 255.0).round() as u8,
        )
    }
}

fn rounded_artwork(bytes: &[u8]) -> Option<(Handle, Accent)> {
    // The maximum decoded RGBA image bounds memory if a peer sends an oversized PNG.
    const MAX_ARTWORK_DECODED_BYTES: usize = 16 * 1024 * 1024;
    // The target's 26-pixel corner radius is scaled from its 338-pixel cover image.
    const ARTWORK_CORNER_RADIUS_RATIO: f32 = 26.0 / 338.0;

    let mut decoder = Decoder::new(Cursor::new(bytes));
    decoder.set_transformations(Transformations::EXPAND | Transformations::STRIP_16);
    decoder.set_limits(Limits {
        bytes: MAX_ARTWORK_DECODED_BYTES,
    });
    let mut reader = decoder.read_info().ok()?;
    let output_size = reader.output_buffer_size()?;
    if output_size > MAX_ARTWORK_DECODED_BYTES {
        return None;
    }
    let mut decoded = vec![0; output_size];
    let info = reader.next_frame(&mut decoded).ok()?;
    let width = usize::try_from(info.width).ok()?;
    let height = usize::try_from(info.height).ok()?;
    if width == 0
        || height == 0
        || width.checked_mul(height)?.checked_mul(4)? > MAX_ARTWORK_DECODED_BYTES
    {
        return None;
    }
    let source = &decoded[..info.buffer_size()];
    let rgba = match info.color_type {
        ColorType::Rgba => source.to_vec(),
        ColorType::Rgb => source
            .as_chunks::<3>()
            .0
            .iter()
            .flat_map(|pixel| [pixel[0], pixel[1], pixel[2], 255])
            .collect(),
        ColorType::Grayscale => source
            .iter()
            .flat_map(|&gray| [gray, gray, gray, 255])
            .collect(),
        ColorType::GrayscaleAlpha => source
            .as_chunks::<2>()
            .0
            .iter()
            .flat_map(|pixel| [pixel[0], pixel[0], pixel[0], pixel[1]])
            .collect(),
        ColorType::Indexed => return None,
    };
    let mut pixels = center_crop_rgba(&rgba, width, height);
    let accent = Accent::from_rgba(&pixels, ARTWORK_SIZE as usize, ARTWORK_SIZE as usize);
    let radius = (ARTWORK_SIZE as f32 * ARTWORK_CORNER_RADIUS_RATIO).round();
    let max_x = ARTWORK_SIZE.saturating_sub(1);
    let max_y = ARTWORK_SIZE.saturating_sub(1);
    for (index, pixel) in pixels.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let x = (index % ARTWORK_SIZE as usize) as u32;
        let y = (index / ARTWORK_SIZE as usize) as u32;
        let dx = (radius - (x.min(max_x - x) as f32 + 0.5)).max(0.0);
        let dy = (radius - (y.min(max_y - y) as f32 + 0.5)).max(0.0);
        let coverage = (radius + 0.5 - dx.hypot(dy)).clamp(0.0, 1.0);
        pixel[3] = (f32::from(pixel[3]) * coverage).round() as u8;
    }
    Some((
        Handle::from_rgba(ARTWORK_SIZE, ARTWORK_SIZE, pixels),
        accent,
    ))
}

fn center_crop_rgba(source: &[u8], width: usize, height: usize) -> Vec<u8> {
    let target = ARTWORK_SIZE as usize;
    let crop_size = width.min(height);
    let left = (width - crop_size) / 2;
    let top = (height - crop_size) / 2;
    let mut output = Vec::with_capacity(target * target * 4);

    for y in 0..target {
        let source_y = top + y * crop_size / target;
        for x in 0..target {
            let source_x = left + x * crop_size / target;
            let source_offset = (source_y * width + source_x) * 4;
            output.extend_from_slice(&source[source_offset..source_offset + 4]);
        }
    }
    output
}

fn color(r: u8, g: u8, b: u8) -> Color {
    Color::from_rgb8(r, g, b)
}
