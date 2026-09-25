use std::time::{Duration, Instant};

use iced_renderer::Renderer;
use iced_runtime::core::{Alignment, Color, Element, Font, Length};
use iced_widget::{
    Button, Column, Container, Row, Slider, Stack, Text, Theme,
    image::{Handle, Image},
};
use media_client::ArtworkFrame;
use media_model::{MediaState, PlaybackStatus, Track};
use media_protocol::{ClientCommand, StateSnapshot};

// Use a square thumbnail that fits the artwork panel in the desktop preview.
pub const ARTWORK_SIZE: u32 = 320;
const ARTWORK_WIDTH: f32 = ARTWORK_SIZE as f32;
const ARTWORK_HEIGHT: f32 = ARTWORK_SIZE as f32;
const PRIMARY_BUTTON_SIZE: f32 = 88.0;
const SECONDARY_BUTTON_SIZE: f32 = 72.0;
// The seek slider uses one step per percentage point.
const PROGRESS_STEPS: u32 = 100;
// The target brightness control clamps the panel to a visible minimum of five percent.
pub const MIN_BRIGHTNESS_PERCENT: u32 = 5;
// Keep the settings sheet below the header so it cannot cover the volume controls.
const SETTINGS_TOP_OFFSET: f32 = 104.0;
// The 280-point card fits the 156-point transport row plus horizontal padding.
const SETTINGS_CARD_WIDTH: f32 = 280.0;
// Pending seek and volume commands follow the target client's three-second acknowledgement window.
const PENDING_COMMAND_TIMEOUT: Duration = Duration::from_secs(3);
// Position updates within 1.5 seconds count as acknowledged to tolerate network timing jitter.
const SEEK_ACK_TOLERANCE: Duration = Duration::from_millis(1500);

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
        self.artwork = Some(Handle::from_bytes(frame.bytes));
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
                    .checked_mul(u128::from(value.min(PROGRESS_STEPS)))?
                    / u128::from(PROGRESS_STEPS);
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
                let value = value.min(PROGRESS_STEPS);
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
                    let position = duration.mul_f64(f64::from(value) / f64::from(PROGRESS_STEPS));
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
                        let position =
                            duration.mul_f64(f64::from(value) / f64::from(PROGRESS_STEPS));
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
        let title = track
            .map(|track| track.title.clone())
            .unwrap_or_else(|| "Nothing playing".to_owned());
        let artist = track
            .map(|track| track.artist.clone())
            .unwrap_or_else(|| "Open a player on your PC".to_owned());
        let album = track.and_then(|track| track.album.as_deref());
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
            )
            .into()
        } else {
            secondary(player_name, 18).into()
        };
        let header = Row::new()
            .spacing(20)
            .align_y(Alignment::Center)
            .push(label("TF / MEDIA", 28, color(164, 230, 199)))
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
                    Container::new(label("TF", 108, color(164, 230, 199)))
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
                Slider::new(0..=PROGRESS_STEPS, progress_value, Message::SeekChanged)
                    .on_release(Message::SeekReleased)
                    .style(move |_, _| slider_appearance(seek_enabled))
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
            ))
            .push(control_button(
                match self.state.playback_status {
                    PlaybackStatus::Playing => "PAUSE",
                    PlaybackStatus::Paused | PlaybackStatus::Stopped => "PLAY",
                },
                true,
                self.connected && track.is_some(),
                Some(Message::PlayPause),
            ))
            .push(control_button(
                "NEXT",
                false,
                self.connected && track.is_some_and(|track| track.can_next),
                Some(Message::Next),
            ));

        let mut details = Column::new()
            .spacing(4)
            .width(Length::Fill)
            .height(Length::Fixed(ARTWORK_HEIGHT))
            .push(label(status, 18, color(164, 230, 199)))
            .push(
                Text::new(title)
                    .font(Font::with_name("Fira Sans"))
                    .size(48)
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
                .push(label(format!("{volume}%"), 28, color(164, 230, 199)))
                .push(
                    Slider::new(0..=100, volume, Message::VolumeChanged)
                        .on_release(Message::VolumeReleased)
                        .style(move |_, _| slider_appearance(volume_enabled))
                        .width(Length::Fill)
                        .height(40),
                )
                .push(control_button(
                    if self.state.muted { "UNMUTE" } else { "MUTE" },
                    false,
                    self.connected,
                    Some(Message::ToggleMute),
                ))
                .push(control_button(
                    "SETTINGS",
                    false,
                    true,
                    Some(Message::ToggleSettings),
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
        .style(|_| iced_widget::container::Style::default().background(color(12, 20, 29)));

        if self.settings_open {
            let brightness = Row::new()
                .align_y(Alignment::Center)
                .push(secondary("DISPLAY BRIGHTNESS", 16).width(Length::Fill))
                .push(label(
                    format!("{}%", self.brightness_percent),
                    18,
                    color(164, 230, 199),
                ));
            let brightness_available = self.brightness_available;
            let brightness_slider = Slider::new(
                MIN_BRIGHTNESS_PERCENT..=100,
                self.brightness_percent,
                Message::BrightnessChanged,
            )
            .style(move |_, _| slider_appearance(brightness_available))
            .width(Length::Fill)
            .height(32);
            let transport_row = Row::new()
                .spacing(12)
                .align_y(Alignment::Center)
                .push(control_button(
                    "USB",
                    self.transport == TransportMode::Usb,
                    self.available_transports[TransportMode::Usb.index()],
                    Some(Message::SelectTransport(TransportMode::Usb)),
                ))
                .push(control_button(
                    "WI-FI",
                    self.transport == TransportMode::Wifi,
                    self.available_transports[TransportMode::Wifi.index()],
                    Some(Message::SelectTransport(TransportMode::Wifi)),
                ));
            let settings = card(
                Column::new()
                    .spacing(12)
                    .push(label("SETTINGS", 22, color(164, 230, 199)))
                    .push(brightness)
                    .push(brightness_slider)
                    .push(secondary("CONNECTION", 16))
                    .push(transport_row),
            )
            .padding(18)
            .width(Length::Fixed(SETTINGS_CARD_WIDTH));
            let overlay = Container::new(settings)
                .width(Length::Fill)
                .height(Length::Fill)
                .align_x(iced_runtime::core::alignment::Horizontal::Right)
                .align_y(iced_runtime::core::alignment::Vertical::Top)
                .padding(iced_runtime::core::Padding {
                    top: SETTINGS_TOP_OFFSET,
                    bottom: 0.0,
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
            .background(color(27, 42, 57))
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
            color(if pressed { 136 } else { 164 }, 230, 199)
        } else {
            color(if pressed { 48 } else { 29 }, 47, 71)
        };
        button::Style {
            background: Some(fill.into()),
            text_color: if enabled {
                Color::WHITE
            } else {
                color(122, 134, 141)
            },
            border: iced_runtime::core::border::rounded(size / 2.0)
                .color(if primary {
                    color(164, 230, 199)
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

fn slider_appearance(enabled: bool) -> iced_widget::slider::Style {
    let accent = if enabled {
        color(164, 230, 199)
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
    ((position.as_secs_f64() / duration.as_secs_f64()).clamp(0.0, 1.0) * f64::from(PROGRESS_STEPS))
        .round() as u32
}

fn duration_from_microseconds(value: Option<i64>) -> Option<Duration> {
    value
        .and_then(|microseconds| u64::try_from(microseconds).ok())
        .map(Duration::from_micros)
}

fn format_time(time: Duration) -> String {
    let seconds = time.as_secs();
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

fn color(r: u8, g: u8, b: u8) -> Color {
    Color::from_rgb8(r, g, b)
}
