//! TF790 panel UI: layout, theming, damage tracking, and state handling.
//
// The layout and icon geometry is a direct port of the reference client, kept comparable
// with it rather than restyled for lints.
#![allow(clippy::manual_range_contains)]

use std::{
    borrow::Cow,
    io,
    path::Path,
    time::{Duration, Instant},
};

use iced_renderer::{Renderer, graphics::text::Paragraph};
use iced_runtime::{
    core::{
        Alignment, Color, Element, Font, Length, Pixels, Point, Rectangle, Size, alignment, mouse,
        renderer::{self},
        text::{self, Paragraph as _},
        widget::{self, Id},
    },
    user_interface::{self, UserInterface},
};
use iced_widget::{Button, Column, Container, Image, Row, Slider, Stack, Text, Theme, opaque};
use image::imageops::FilterType;
use media_protocol::{
    ClientCommand, LyricLine, PlayerSnapshot, Repeat, StateSnapshot as State,
    framing::{MAX_ARTWORK_DIMENSION, MIN_ARTWORK_DIMENSION},
};

use crate::{
    clock::{Clock, date_text, time_text},
    lyrics::Lyrics,
};

mod firmware;
mod players;
pub use firmware::{FirmwareGesture, FirmwareScreen};
use players::PlayerPicker;

// Artwork is requested at the panel layout's square cover size.
pub const ARTWORK_SIZE: u32 = 372;
// Text sizes on the design canvas, shared by drawing and measuring.
const TITLE_SIZE: u32 = 52;
const ARTIST_SIZE: u32 = 29;
const ALBUM_SIZE: u32 = 23;
const FOOTER_SIZE: u32 = 19;
const LYRIC_SIZE: u32 = 40;
const NEXT_LYRIC_SIZE: u32 = 26;
const CLOCK_SIZE: u32 = 230;
const DATE_SIZE: u32 = 40;
const CLOCK_NOTE_SIZE: u32 = 24;
// Shown for a passage without words. Every bundled font has it, unlike a note sign.
const NO_WORDS: &str = "·  ·  ·";
// What the status badge takes from the line it shares with the track in the lyrics view.
const BADGE_WIDTH: f32 = 170.0;
const BODY_FONT: Font = Font::with_name("Fira Sans");
// Horizontal margin of the canvas, and the gap between the cover and the metadata.
const PANEL_MARGIN: f32 = 32.0;
const COVER_GAP: f32 = 56.0;
// Some letters start left of their place in the line, such as J, by up to an eighth of their size.
// The area that is repainted with the title includes that much. Everything in it is clipped, because
// stacked accents and tall scripts reach further than any margin.
const INK_MARGIN: f32 = 8.0;
// Leave room in the header for both player names and the connection status.
const PLAYER_NAME_SIZE: u32 = 24;
// Bounds the work spent on absurdly long tags; far more than fits in the smallest size.
const MAX_LINE_CHARS: usize = 400;
// The seek slider uses one step per one-tenth of a percent.
pub const SEEK_STEPS: u32 = 1000;
// Allow 1.5 seconds of player rounding/network delay when acknowledging a seek.
const POSITION_SLACK_US: u64 = 1_500_000;
// Revert optimistic controls if the host hasn't acknowledged them within three seconds.
const CONTROL_ACK_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Clone, Copy, Debug, PartialEq)]
// The layout is authored against this canvas and scaled to whatever the panel reports.
pub struct Screen {
    pub width: usize,
    pub height: usize,
}

impl Screen {
    pub const CANVAS_WIDTH: usize = 1600;
    pub const CANVAS_HEIGHT: usize = 600;
}

// Physical panel size from the framebuffer, plus the uniform factor that maps the design canvas
// onto it. A panel with a different aspect ratio is letterboxed inside the logical area.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PanelGeometry {
    pub width: u32,
    pub height: u32,
    pub scale: f32,
}

impl PanelGeometry {
    pub fn new(width: u32, height: u32) -> Self {
        let width = width.max(1);
        let height = height.max(1);
        let scale = (width as f32 / Screen::CANVAS_WIDTH as f32)
            .min(height as f32 / Screen::CANVAS_HEIGHT as f32);
        Self {
            width,
            height,
            scale: if scale > 0.0 { scale } else { 1.0 },
        }
    }

    pub fn artwork_size(self) -> u32 {
        (ARTWORK_SIZE as f32 * self.scale)
            .round()
            .clamp(MIN_ARTWORK_DIMENSION as f32, MAX_ARTWORK_DIMENSION as f32) as u32
    }

    // Layout space the UI is built in; never smaller than the canvas.
    pub fn logical_size(self) -> Size<f32> {
        Size::new(
            (self.width as f32 / self.scale).ceil(),
            (self.height as f32 / self.scale).ceil(),
        )
    }
}

impl Default for Screen {
    fn default() -> Self {
        Self {
            width: Self::CANVAS_WIDTH,
            height: Self::CANVAS_HEIGHT,
        }
    }
}

impl Screen {
    pub fn size(self) -> Size {
        Size::new(self.width as f32, self.height as f32)
    }

    pub fn rect(self) -> Rectangle {
        Rectangle::new(Point::ORIGIN, self.size())
    }

    #[inline]
    pub fn scale_x(self, px: f32) -> f32 {
        (px * self.width as f32 / Screen::CANVAS_WIDTH as f32).round()
    }

    #[inline]
    pub fn scale_y(self, px: f32) -> f32 {
        (px * self.height as f32 / Screen::CANVAS_HEIGHT as f32).round()
    }

    pub fn artwork_width(self) -> f32 {
        self.scale_y(372.0)
    }

    pub fn artwork_height(self) -> f32 {
        self.scale_y(372.0)
    }

    // What is left beside the cover, inside the panel's margins.
    fn details_width(self) -> f32 {
        self.width as f32 - 2.0 * PANEL_MARGIN - self.artwork_width() - self.scale_x(COVER_GAP)
    }

    pub fn primary_button_diameter(self) -> f32 {
        self.scale_y(100.0)
    }

    pub fn secondary_button_diameter(self) -> f32 {
        self.scale_y(86.0)
    }

    pub fn settings_card_width(self) -> f32 {
        self.scale_x(390.0)
    }

    pub fn settings_card_height(self) -> f32 {
        self.scale_y(250.0)
    }

    // Shuffle, repeat and lyrics: smaller than the transport buttons, but still easy to hit.
    pub fn option_button_diameter(self) -> f32 {
        self.scale_y(74.0)
    }

    pub fn volume_panel_height(self) -> f32 {
        self.scale_y(84.0)
    }

    pub fn control_button_height(self) -> f32 {
        self.scale_y(52.0)
    }

    pub fn header_height(self) -> f32 {
        self.scale_y(50.0)
    }
}

const DAMAGE_INPUT: u16 = 1 << 0;
const DAMAGE_HEADER: u16 = 1 << 1;
const DAMAGE_DETAILS: u16 = 1 << 2;
const DAMAGE_SEEK: u16 = 1 << 3;
const DAMAGE_CONTROLS: u16 = 1 << 4;
const DAMAGE_VOLUME: u16 = 1 << 5;
const DAMAGE_FOOTER: u16 = 1 << 6;
const DAMAGE_ARTWORK: u16 = 1 << 7;
const DAMAGE_MUTE: u16 = 1 << 8;
const DAMAGE_SETTINGS: u16 = 1 << 9;
const DAMAGE_FULL: u16 = 1 << 10;
// Only the percentage and slider, so dragging does not repaint the whole volume panel.
const DAMAGE_VOLUME_VALUE: u16 = 1 << 11;
const DAMAGE_LYRICS_BUTTON: u16 = 1 << 12;
const BRIGHTNESS_MIN_PERCENT: u32 = 5;

// Semantic redraw reasons only; rectangles come from the current Iced layout.
#[derive(Clone, Copy, Default)]
pub struct DamageSet(pub(crate) u16);

impl DamageSet {
    pub fn full() -> Self {
        Self(DAMAGE_FULL)
    }

    pub fn add(&mut self, area: u16) {
        self.0 |= area;
    }

    pub fn merge(&mut self, other: Self) {
        self.0 |= other.0;
    }

    pub fn is_empty(self) -> bool {
        self.0 == 0
    }

    pub fn contains(self, area: u16) -> bool {
        self.0 & area != 0
    }

    pub fn contains_seek(self) -> bool {
        self.contains(DAMAGE_SEEK)
    }

    fn regions(
        self,
        previous: &LayoutBounds,
        current: &LayoutBounds,
        previous_cursor: mouse::Cursor,
        cursor: mouse::Cursor,
        logical: Size<f32>,
    ) -> Vec<Rectangle> {
        if self.contains(DAMAGE_FULL) {
            return vec![Rectangle::new(Point::ORIGIN, logical)];
        }

        let mut regions = Vec::new();
        push_bounds(
            &mut regions,
            self,
            DAMAGE_HEADER,
            previous.header,
            current.header,
        );
        push_bounds(
            &mut regions,
            self,
            DAMAGE_ARTWORK,
            previous.artwork,
            current.artwork,
        );
        push_bounds(
            &mut regions,
            self,
            DAMAGE_DETAILS,
            previous.details,
            current.details,
        );
        push_bounds(&mut regions, self, DAMAGE_SEEK, previous.seek, current.seek);
        push_bounds(
            &mut regions,
            self,
            DAMAGE_CONTROLS,
            previous.controls,
            current.controls,
        );
        push_bounds(
            &mut regions,
            self,
            DAMAGE_LYRICS_BUTTON,
            previous.lyrics_button,
            current.lyrics_button,
        );
        push_bounds(
            &mut regions,
            self,
            DAMAGE_VOLUME,
            previous.volume,
            current.volume,
        );
        push_bounds(
            &mut regions,
            self,
            DAMAGE_VOLUME_VALUE,
            previous.volume_value,
            current.volume_value,
        );
        push_bounds(&mut regions, self, DAMAGE_MUTE, previous.mute, current.mute);
        push_bounds(
            &mut regions,
            self,
            DAMAGE_SETTINGS,
            previous.settings,
            current.settings,
        );
        push_bounds(
            &mut regions,
            self,
            DAMAGE_FOOTER,
            previous.footer,
            current.footer,
        );

        if self.contains(DAMAGE_INPUT) {
            for (layout, cursor) in [(previous, previous_cursor), (current, cursor)] {
                if let mouse::Cursor::Available(point) = cursor
                    && let Some((_, rect)) = smallest_tagged(layout, point)
                {
                    regions.push(*rect);
                }
            }
        }

        merge_regions(regions, logical)
    }
}

#[derive(Clone, Default)]
struct LayoutBounds {
    header: Option<Rectangle>,
    player_picker: bool,
    artwork: Option<Rectangle>,
    details: Option<Rectangle>,
    seek: Option<Rectangle>,
    controls: Option<Rectangle>,
    lyrics_button: Option<Rectangle>,
    volume: Option<Rectangle>,
    volume_value: Option<Rectangle>,
    mute: Option<Rectangle>,
    settings: Option<Rectangle>,
    footer: Option<Rectangle>,
    // Every container the view tagged, so a pointer interaction repaints the widget it touched
    // rather than the section that happens to contain it.
    tagged: Vec<(Id, Rectangle)>,
}

impl widget::Operation for LayoutBounds {
    fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn widget::Operation)) {
        operate(self);
    }

    fn container(&mut self, id: Option<&Id>, bounds: Rectangle) {
        let Some(id) = id else { return };
        self.tagged.push((id.clone(), bounds));
        if id == &Id::new("tf790.header") {
            self.header = Some(bounds);
        } else if id == &Id::new("tf790.players") {
            self.player_picker = true;
        } else if id == &Id::new("tf790.artwork") {
            self.artwork = Some(bounds);
        } else if id == &Id::new("tf790.details") {
            self.details = Some(bounds);
        } else if id == &Id::new("tf790.seek") {
            self.seek = Some(bounds);
        } else if id == &Id::new("tf790.controls") {
            self.controls = Some(bounds);
        } else if id == &Id::new("tf790.lyrics") {
            self.lyrics_button = Some(bounds);
        } else if id == &Id::new("tf790.volume") {
            self.volume = Some(bounds);
        } else if id == &Id::new("tf790.volume.value") {
            self.volume_value = Some(bounds);
        } else if id == &Id::new("tf790.mute") {
            self.mute = Some(bounds);
        } else if id == &Id::new("tf790.settings") {
            self.settings = Some(bounds);
        } else if id == &Id::new("tf790.footer") {
            self.footer = Some(bounds);
        }
    }
}

fn smallest_tagged(layout: &LayoutBounds, point: Point) -> Option<(&Id, &Rectangle)> {
    layout
        .tagged
        .iter()
        .filter(|(_, rect)| rect.contains(point))
        .min_by(|(_, left), (_, right)| left.area().total_cmp(&right.area()))
        .map(|(id, rect)| (id, rect))
}

fn push_bounds(
    regions: &mut Vec<Rectangle>,
    damage: DamageSet,
    area: u16,
    previous: Option<Rectangle>,
    current: Option<Rectangle>,
) {
    // One that has moved leaves its old place behind, whatever pushed it.
    let moved = previous.is_some() && previous != current;
    if damage.contains(area) || moved {
        regions.extend(previous);
        regions.extend(current);
    }
}

fn accent_damage() -> DamageSet {
    let mut damage = DamageSet::default();
    damage.add(
        DAMAGE_HEADER
            | DAMAGE_DETAILS
            | DAMAGE_SEEK
            | DAMAGE_CONTROLS
            | DAMAGE_LYRICS_BUTTON
            | DAMAGE_VOLUME
            | DAMAGE_MUTE
            | DAMAGE_SETTINGS,
    );
    damage
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportMode {
    Usb,
    Wifi,
}

impl TransportMode {
    pub fn index(self) -> usize {
        match self {
            Self::Usb => 0,
            Self::Wifi => 1,
        }
    }

    pub fn other(self) -> Self {
        match self {
            Self::Usb => Self::Wifi,
            Self::Wifi => Self::Usb,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Usb => "USB",
            Self::Wifi => "Wi-Fi",
        }
    }
}

#[derive(Debug, Clone)]
pub enum Message {
    Previous,
    PlayPause,
    Next,
    Shuffle,
    Repeat,
    ToggleLyrics,
    SeekChanged(u32),
    SeekReleased,
    VolumeChanged(u32),
    VolumeReleased,
    Mute,
    SelectNextPlayer,
    PlayerPage(Option<usize>),
    SelectPlayer(String),
    ToggleSettings,
    SelectTransport(TransportMode),
    BrightnessChanged(u32),
    SetClockMinutes(u32),
}

#[derive(Clone, Copy)]
struct PositionAnchor {
    position_us: i64,
    at: Instant,
}

struct PendingSeek {
    position_us: i64,
    at: Instant,
    previous_anchor: Option<PositionAnchor>,
}

struct PendingVolume {
    percent: u32,
    at: Instant,
}

// The lyrics as they are drawn, for the line that is being sung.
struct LyricRows {
    begun: usize,
    current: Vec<String>,
    next: Vec<String>,
}

// Touchscreen choices. The configured timeout can also be a fractional number of minutes.
pub const CLOCK_MINUTES: [u32; 5] = [0, 1, 5, 10, 30];

#[derive(Clone, Copy)]
pub struct ClockSettings {
    // Disabling the clock must not lose the preferred time format.
    pub after: Option<Duration>,
    pub twelve_hours: bool,
}

impl Default for ClockSettings {
    fn default() -> Self {
        Self {
            after: Some(Duration::from_mins(5)),
            twelve_hours: false,
        }
    }
}

impl ClockSettings {
    pub fn timeout(minutes: u32) -> Option<Duration> {
        (minutes != 0).then(|| Duration::from_mins(minutes.into()))
    }
}

pub struct App {
    firmware_screen: Option<FirmwareScreen>,
    state: Option<State>,
    labels: TrackLabels,
    lyrics: Option<Lyrics>,
    lyrics_open: bool,
    lyric_rows: Option<LyricRows>,
    clock: Option<Clock>,
    clock_settings: ClockSettings,
    // The minute on screen while the panel is a clock.
    clock_shown: Option<i64>,
    active_at: Instant,
    connected: bool,
    error: Option<String>,
    seek_draft: Option<u32>,
    seek_pending: Option<PendingSeek>,
    volume_draft: Option<u32>,
    volume_pending: Option<PendingVolume>,
    position_anchor: Option<PositionAnchor>,
    accent: Accent,
    backdrop: BackdropColors,
    background: Vec<u32>,
    artwork: Option<(String, iced_runtime::core::image::Handle)>,
    artwork_from_session: bool,
    player_picker: Option<PlayerPicker>,
    settings_open: bool,
    transport: TransportMode,
    available_transports: [bool; 2],
    pending_transport: Option<TransportMode>,
    brightness_percent: u32,
    brightness_available: bool,
    geometry: PanelGeometry,
    screen: Screen,
}

impl App {
    pub fn new(
        geometry: PanelGeometry,
        transport: TransportMode,
        available_transports: [bool; 2],
        brightness_percent: u32,
        brightness_available: bool,
    ) -> Self {
        Self {
            firmware_screen: None,
            state: None,
            labels: TrackLabels::default(),
            lyrics: None,
            lyrics_open: false,
            lyric_rows: None,
            clock: None,
            clock_settings: ClockSettings::default(),
            clock_shown: None,
            active_at: Instant::now(),
            connected: false,
            error: None,
            seek_draft: None,
            seek_pending: None,
            volume_draft: None,
            volume_pending: None,
            position_anchor: None,
            accent: Accent::default(),
            backdrop: BackdropColors::default(),
            background: background_pixels(geometry, BackdropColors::default()),
            artwork: None,
            artwork_from_session: false,
            player_picker: None,
            settings_open: false,
            transport,
            available_transports,
            pending_transport: None,
            brightness_percent,
            brightness_available,
            geometry,
            screen: Screen {
                width: Screen::CANVAS_WIDTH,
                height: Screen::CANVAS_HEIGHT,
            },
        }
    }

    /// Show the time of day once nothing has played and nobody has touched the panel for a while.
    pub fn with_clock(mut self, settings: ClockSettings) -> Self {
        self.clock_settings = settings;
        self
    }

    pub fn screen(&self) -> Screen {
        self.screen
    }

    pub fn geometry(&self) -> PanelGeometry {
        self.geometry
    }

    pub fn state(&self) -> Option<&State> {
        self.state.as_ref()
    }

    pub fn artwork_key(&self) -> Option<&str> {
        self.artwork.as_ref().map(|(key, _)| key.as_str())
    }

    pub fn selected_transport(&self) -> TransportMode {
        self.transport
    }

    /// Show that the other link is being tried. It leads to the same host, so the last known track
    /// stays on screen, unlike after a choice made in the settings.
    pub fn follow_transport(&mut self, transport: TransportMode) -> DamageSet {
        self.transport = transport;
        let mut damage = DamageSet::default();
        damage.add(DAMAGE_HEADER | DAMAGE_SETTINGS);
        damage
    }

    pub fn take_pending_transport(&mut self) -> Option<TransportMode> {
        self.pending_transport.take()
    }

    pub fn is_connected(&self) -> bool {
        self.connected
    }

    pub fn cancel_interaction(&mut self) {
        self.seek_draft = None;
        self.volume_draft = None;
    }

    pub fn brightness_available(&self) -> bool {
        self.brightness_available
    }

    pub fn brightness_percent(&self) -> u32 {
        self.brightness_percent
    }

    pub fn set_brightness(&mut self, percent: u32) {
        self.brightness_percent = percent.clamp(BRIGHTNESS_MIN_PERCENT, 100);
    }

    pub fn is_playing(&self) -> bool {
        self.state
            .as_ref()
            .and_then(|state| state.player.as_ref())
            .is_some_and(|player| player.status == "Playing")
    }

    // Mirror the disconnected transition: drop optimistic state and repaint the status areas.
    pub fn set_connected(&mut self, connected: bool) -> DamageSet {
        let mut damage = DamageSet::default();
        if connected {
            self.connected = true;
            return damage;
        }
        if self.connected {
            damage.add(
                DAMAGE_HEADER
                    | DAMAGE_DETAILS
                    | DAMAGE_SEEK
                    | DAMAGE_CONTROLS
                    | DAMAGE_LYRICS_BUTTON
                    | DAMAGE_VOLUME
                    | DAMAGE_MUTE
                    | DAMAGE_FOOTER,
            );
        }
        let now = Instant::now();
        if self.connected && self.is_playing() {
            self.active_at = now;
        }
        let position = self.position_us_at(now);
        if let Some(player) = self.state.as_mut().and_then(|state| state.player.as_mut()) {
            player.position_us = Some(position);
        }
        self.connected = false;
        if self.player_picker.take().is_some() {
            damage = DamageSet::full();
        }
        // Keep displaying the cover, but its URL says nothing about the next host's bytes.
        self.artwork_from_session = false;
        self.seek_draft = None;
        self.seek_pending = None;
        self.volume_draft = None;
        self.volume_pending = None;
        self.position_anchor = None;
        damage
    }

    pub fn set_error(&mut self, error: Option<String>) -> DamageSet {
        let mut damage = DamageSet::default();
        let error = error.map(sentence);
        if self.error != error {
            damage.add(DAMAGE_FOOTER | DAMAGE_VOLUME);
        }
        if let Some(pending) = self.seek_pending.take() {
            self.position_anchor = pending.previous_anchor;
            damage.add(DAMAGE_SEEK);
        }
        if self.volume_pending.take().is_some() {
            damage.add(DAMAGE_VOLUME);
        }
        self.error = error;
        damage
    }

    pub fn expected_artwork_key(&self) -> Option<String> {
        // An early QUIC frame must wait for this session's first state.
        if !self.connected {
            return None;
        }
        self.state
            .as_ref()
            .and_then(|state| state.player.as_ref())
            .map(|player| format!("{}:{}", player.id, player.art_url.as_deref().unwrap_or("")))
    }

    pub fn clear_artwork(&mut self) -> DamageSet {
        let mut damage = DamageSet::default();
        if self.artwork.take().is_some() {
            damage.add(DAMAGE_ARTWORK);
        }
        let accent_changed = self.accent != Accent::default();
        self.accent = Accent::default();
        if self.set_backdrop(BackdropColors::default()) {
            damage.add(DAMAGE_FULL);
        }
        if accent_changed {
            damage.merge(accent_damage());
        }
        damage
    }

    pub fn apply_artwork(&mut self, key: &str, bytes: Option<&[u8]>) -> DamageSet {
        let mut damage = DamageSet::default();
        if self.expected_artwork_key().as_deref() != Some(key) {
            return damage;
        }
        // Re-applying the artwork already on screen would re-decode the image for no change.
        if self.artwork_from_session && self.artwork_key() == Some(key) {
            return damage;
        }
        match bytes.and_then(|bytes| {
            rounded_artwork(
                bytes,
                self.geometry.artwork_size(),
                self.geometry.artwork_size(),
            )
        }) {
            Some((handle, accent, backdrop)) => {
                self.artwork = Some((key.to_owned(), handle));
                self.artwork_from_session = true;
                let accent_changed = self.accent != accent;
                self.accent = accent;
                if self.set_backdrop(backdrop) {
                    damage.add(DAMAGE_FULL);
                }
                if accent_changed {
                    damage.merge(accent_damage());
                }
            }
            None => {
                self.artwork = None;
                let accent_changed = self.accent != Accent::default();
                self.accent = Accent::default();
                if self.set_backdrop(BackdropColors::default()) {
                    damage.add(DAMAGE_FULL);
                }
                if accent_changed {
                    damage.merge(accent_damage());
                }
            }
        }
        damage.add(DAMAGE_ARTWORK);
        damage
    }
}

pub const MIN_BRIGHTNESS_PERCENT: u32 = BRIGHTNESS_MIN_PERCENT;

fn label(text: impl Into<String>, size: u32) -> Text<'static, Theme, Renderer> {
    Text::new(text.into())
        .font(BODY_FONT)
        .size(size)
        .color(Color::WHITE)
}

fn title_font() -> Font {
    Font {
        family: iced_runtime::core::font::Family::Name("Noto Sans"),
        weight: iced_runtime::core::font::Weight::Bold,
        ..Font::DEFAULT
    }
}

/// Load the bundled fonts, and every font in `extra`: the bundled ones cover Latin, Greek and
/// Cyrillic, and the unit has no system fonts to fall back on for a title in any other script.
pub fn load_fonts(extra: Option<&Path>) -> io::Result<()> {
    let mut font_system = iced_renderer::graphics::text::font_system()
        .write()
        .map_err(|_| io::Error::other("font system lock is poisoned"))?;
    font_system.load_font(Cow::Borrowed(include_bytes!("../assets/NotoSans-Bold.ttf")));
    // Transport and status glyphs, so the panel draws no icon bitmaps of its own.
    font_system.load_font(Cow::Borrowed(include_bytes!("../assets/Tf790Icons.ttf")));
    if let Some(extra) = extra {
        font_system.raw().db_mut().load_fonts_dir(extra);
    }
    Ok(())
}

fn color(r: u8, g: u8, b: u8) -> Color {
    Color::from_rgb8(r, g, b)
}

#[derive(Clone, Copy, Debug, PartialEq)]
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

    fn from_image(image: &image::DynamicImage) -> Self {
        const BINS: usize = 24;
        let sample = image.thumbnail(48, 48).to_rgba8();
        let mut weights = [0.0_f32; BINS];
        let mut hue_sums = [0.0_f32; BINS];
        let mut saturation_sums = [0.0_f32; BINS];

        for pixel in sample.pixels() {
            let alpha = f32::from(pixel[3]) / 255.0;
            if alpha < 0.2 {
                continue;
            }
            let r = f32::from(pixel[0]) / 255.0;
            let g = f32::from(pixel[1]) / 255.0;
            let b = f32::from(pixel[2]) / 255.0;
            let max = r.max(g).max(b);
            let min = r.min(g).min(b);
            let delta = max - min;
            let lightness = (max + min) / 2.0;
            let saturation = if delta == 0.0 {
                0.0
            } else {
                delta / (1.0 - (2.0 * lightness - 1.0).abs())
            };
            if saturation < 0.10 || lightness < 0.06 || lightness > 0.97 {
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
            let index = ((hue / 15.0) as usize).min(BINS - 1);
            let weight = saturation * alpha;
            weights[index] += weight;
            hue_sums[index] += hue * weight;
            saturation_sums[index] += saturation * weight;
        }

        let Some(index) = (0..BINS).max_by(|a, b| weights[*a].total_cmp(&weights[*b])) else {
            return Self::NEUTRAL;
        };
        let weight = weights[index];
        if weight < 1.0 {
            return Self::NEUTRAL;
        }
        Self {
            hue: hue_sums[index] / weight,
            saturation: (saturation_sums[index] / weight).clamp(0.48, 0.75),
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

#[derive(Clone, Copy, Debug, PartialEq)]
struct BackdropColors {
    left: [u8; 3],
    top: [u8; 3],
    lower: [u8; 3],
}

impl Default for BackdropColors {
    fn default() -> Self {
        Self {
            left: [185, 50, 56],
            top: [175, 100, 32],
            lower: [170, 115, 35],
        }
    }
}

impl BackdropColors {
    fn from_image(image: &image::DynamicImage) -> Self {
        let sample = image.resize_exact(24, 24, FilterType::Triangle).to_rgba8();
        let region = |x0, x1, y0, y1| {
            let mut sum = [0.0_f32; 3];
            let mut total = 0.0_f32;
            for y in y0..y1 {
                for x in x0..x1 {
                    let pixel = sample.get_pixel(x, y).0;
                    let max = pixel[0].max(pixel[1]).max(pixel[2]);
                    let min = pixel[0].min(pixel[1]).min(pixel[2]);
                    let weight = f32::from(pixel[3]) / 255.0 * f32::from(max) / 255.0
                        * (0.1 + (f32::from(max - min) / 255.0).powi(2) * 2.0);
                    total += weight;
                    for channel in 0..3 {
                        sum[channel] += f32::from(pixel[channel]) * weight;
                    }
                }
            }
            if total < 0.01 {
                [75, 88, 105]
            } else {
                sum.map(|channel| (channel / total).round() as u8)
            }
        };
        Self {
            left: region(0, 12, 0, 24),
            top: region(0, 24, 0, 12),
            lower: region(0, 24, 12, 24),
        }
    }
}

fn secondary(text: impl Into<String>, size: u32) -> Text<'static, Theme, Renderer> {
    label(text, size).color(color(158, 173, 185))
}

fn card<'a>(
    content: impl Into<Element<'a, Message, Theme, Renderer>>,
) -> Container<'a, Message, Theme, Renderer> {
    Container::new(content).style(|_| {
        iced_widget::container::Style::default()
            .background(
                iced_runtime::core::gradient::Linear::new(0.0)
                    .add_stop(0.0, color(23, 39, 57))
                    .add_stop(1.0, color(16, 31, 50)),
            )
            .border(
                iced_runtime::core::border::rounded(22)
                    .color(color(53, 73, 96))
                    .width(1),
            )
    })
}

#[allow(clippy::too_many_arguments)]
fn control(
    text: impl Into<String>,
    size: u32,
    width: f32,
    height: f32,
    primary: bool,
    selected: bool,
    icon: Option<TransportIcon>,
    accent: Accent,
    message: Option<Message>,
) -> Button<'static, Message, Theme, Renderer> {
    let enabled = message.is_some();
    let mut content = Row::new().spacing(10).align_y(Alignment::Center);
    if let Some(icon) = icon {
        content = content.push(icon_box(
            icon,
            28.0,
            if enabled {
                color(231, 239, 243)
            } else {
                color(139, 151, 158)
            },
        ));
    }
    let b = Button::new(
        Container::new(
            content.push(
                Text::new(text.into())
                    .font(Font::with_name("Fira Sans"))
                    .size(size),
            ),
        )
        .center_x(Length::Fill)
        .center_y(Length::Fill),
    )
    .width(Length::Fixed(width))
    .height(Length::Fixed(height))
    .padding(0)
    .style(move |_, status| {
        use iced_widget::button;
        let disabled = !enabled;
        let pressed = matches!(status, button::Status::Pressed);
        let background = if disabled {
            color(38, 48, 56)
        } else if primary {
            accent.color_at(if pressed { 0.56 } else { 0.72 })
        } else if selected {
            accent.color_at(if pressed { 0.28 } else { 0.36 })
        } else if pressed {
            color(48, 62, 73)
        } else {
            color(29, 47, 71)
        };
        let pill = icon.is_some() && !primary;
        button::Style {
            background: Some(if pill && !selected && !disabled {
                iced_runtime::core::gradient::Linear::new(0.0)
                    .add_stop(
                        0.0,
                        Color {
                            a: 0.72,
                            ..background
                        },
                    )
                    .add_stop(
                        1.0,
                        Color {
                            a: 0.52,
                            ..color(20, 39, 65)
                        },
                    )
                    .into()
            } else {
                background.into()
            }),
            text_color: if disabled {
                color(122, 134, 141)
            } else if primary {
                color(14, 31, 30)
            } else {
                Color::WHITE
            },
            border: iced_runtime::core::border::rounded(height / 2.0)
                .color(if pill {
                    color(72, 99, 130)
                } else {
                    Color::TRANSPARENT
                })
                .width(if pill { 1.0 } else { 0.0 }),
            ..button::Style::default()
        }
    });
    if let Some(message) = message {
        b.on_press(message)
    } else {
        b
    }
}

#[derive(Clone, Copy)]
#[repr(usize)]
enum TransportIcon {
    Previous,
    Play,
    Pause,
    Next,
    Speaker,
    Muted,
    Gear,
    SoundWave,
    Wifi,
    Usb,
    Disconnected,
    Shuffle,
    Repeat,
    RepeatTrack,
    Lyrics,
}

// The bundled icon face carries exactly the glyphs the panel uses.
fn icons_font() -> Font {
    Font::with_name("TF790 Icons")
}

fn icon_glyph(icon: TransportIcon) -> char {
    match icon {
        TransportIcon::Previous => '\u{f048}',
        TransportIcon::Play => '\u{f04b}',
        TransportIcon::Pause => '\u{f04c}',
        TransportIcon::Next => '\u{f051}',
        TransportIcon::Speaker => '\u{f057e}',
        TransportIcon::Muted => '\u{f0581}',
        TransportIcon::Gear => '\u{f013}',
        TransportIcon::SoundWave => '\u{f147d}',
        TransportIcon::Wifi => '\u{f1eb}',
        TransportIcon::Usb => '\u{f287}',
        TransportIcon::Disconnected => '\u{f0319}',
        TransportIcon::Shuffle => '\u{f049d}',
        TransportIcon::Repeat => '\u{f0456}',
        TransportIcon::RepeatTrack => '\u{f0458}',
        TransportIcon::Lyrics => '\u{f036c}',
    }
}

fn icon_text(icon: TransportIcon, size: f32, color: Color) -> Text<'static, Theme, Renderer> {
    Text::new(icon_glyph(icon).to_string())
        .font(icons_font())
        .size(size)
        .color(color)
}

// Nerd Font glyph ink is wider than its advance, so center it in a box of the intended size
// instead of letting it bleed into the label beside it.
fn icon_box(
    icon: TransportIcon,
    size: f32,
    color: Color,
) -> Container<'static, Message, Theme, Renderer> {
    Container::new(icon_text(icon, size * 0.78, color))
        .center_x(Length::Fixed(size))
        .center_y(Length::Fixed(size))
}

fn transport(
    icon: TransportIcon,
    primary: bool,
    accent: Accent,
    screen: Screen,
    message: Option<Message>,
) -> Button<'static, Message, Theme, Renderer> {
    let disabled = message.is_none();
    let diameter = if primary {
        screen.primary_button_diameter()
    } else {
        screen.secondary_button_diameter()
    };
    let ink = if disabled {
        color(139, 151, 158)
    } else if primary {
        color(14, 35, 32)
    } else {
        Color::WHITE
    };
    let button = Button::new(
        Container::new(icon_text(icon, diameter * 0.42, ink))
            .center_x(Length::Fill)
            .center_y(Length::Fill),
    )
    .padding(0)
    .width(Length::Fixed(diameter))
    .height(Length::Fixed(diameter))
    .style(move |_, status| {
        use iced_widget::button;
        let pressed = matches!(status, button::Status::Pressed);
        button::Style {
            background: Some(if disabled {
                color(37, 47, 56).into()
            } else if primary {
                iced_runtime::core::gradient::Linear::new(0.0)
                    .add_stop(0.0, accent.color_at(if pressed { 0.64 } else { 0.82 }))
                    .add_stop(1.0, accent.color_at(0.72))
                    .into()
            } else {
                iced_runtime::core::gradient::Linear::new(0.0)
                    .add_stop(
                        0.0,
                        Color {
                            a: 0.70,
                            ..color(if pressed { 57 } else { 39 }, 59, 76)
                        },
                    )
                    .add_stop(
                        1.0,
                        Color {
                            a: 0.55,
                            ..color(if pressed { 49 } else { 18 }, 37, 62)
                        },
                    )
                    .into()
            }),
            border: iced_runtime::core::border::rounded(diameter / 2.0)
                .color(if primary {
                    accent.color_at(0.86)
                } else {
                    color(82, 107, 132)
                })
                .width(1),
            ..button::Style::default()
        }
    });
    if let Some(message) = message {
        button.on_press(message)
    } else {
        button
    }
}

// A setting that is on or off. It has no fill while off, so that it does not compete with the
// transport buttons beside it.
fn option_button(
    icon: TransportIcon,
    on: bool,
    accent: Accent,
    screen: Screen,
    message: Message,
) -> Button<'static, Message, Theme, Renderer> {
    let diameter = screen.option_button_diameter();
    let ink = if on {
        accent.color_at(0.78)
    } else {
        color(158, 173, 185)
    };
    Button::new(
        Container::new(icon_text(icon, diameter * 0.42, ink))
            .center_x(Length::Fill)
            .center_y(Length::Fill),
    )
    .padding(0)
    .width(Length::Fixed(diameter))
    .height(Length::Fixed(diameter))
    .style(move |_, status| {
        use iced_widget::button;
        let pressed = matches!(status, button::Status::Pressed);
        button::Style {
            background: if pressed {
                Some(color(48, 62, 73).into())
            } else {
                on.then(|| accent.color_at(0.18).into())
            },
            border: iced_runtime::core::border::rounded(diameter / 2.0)
                .color(if on {
                    accent.color_at(0.38)
                } else {
                    Color::TRANSPARENT
                })
                .width(1),
            ..button::Style::default()
        }
    })
    .on_press(message)
}

fn status_badge(
    player: &PlayerSnapshot,
    accent: Accent,
) -> Element<'static, Message, Theme, Renderer> {
    let status_text = match player.status.as_str() {
        "Playing" => "PLAYING",
        "Paused" => "PAUSED",
        _ => "STOPPED",
    };
    Container::new(label(status_text, 16).color(accent.color_at(0.85)))
        .padding([4, 16])
        .style(move |_| {
            iced_widget::container::Style::default()
                .background(accent.color_at(0.18))
                .border(
                    iced_runtime::core::border::rounded(12)
                        .color(accent.color_at(0.38))
                        .width(1),
                )
        })
        .into()
}

fn background_pixels(geometry: PanelGeometry, colors: BackdropColors) -> Vec<u32> {
    let tint = |rgb: [u8; 3], strength: f32| rgb.map(|channel| f32::from(channel) * strength);
    let left_ink = tint(colors.left, 0.54);
    let top_ink = tint(colors.top, 0.40);
    let art_ink = tint(colors.lower, 0.22);
    let halo_ink = tint(colors.top, 0.16);
    let bottom_ink = tint(colors.left, 0.43);
    let sw = geometry.width as usize;
    let sh = geometry.height as usize;
    let swf = sw as f32;
    let shf = sh as f32;
    let mut pixels = Vec::with_capacity(sw * sh);
    // Compute once when artwork changes; ordinary frame updates reuse this buffer.
    let glow_x = |center: f32, spread: f32| -> Vec<f32> {
        (0..sw)
            .map(|x| (-((x as f32 / swf - center) / spread).powi(2)).exp())
            .collect()
    };
    let left = glow_x(-0.05, 0.22);
    let top = glow_x(0.72, 0.20);
    let art = glow_x(0.25, 0.29);
    let right = glow_x(1.03, 0.30);
    let play = glow_x(0.63, 0.10);
    let bottom = glow_x(0.26, 0.20);
    for y in 0..sh {
        let yf = y as f32 / shf;
        let gaussian_y = |center: f32, spread: f32| (-((yf - center) / spread).powi(2)).exp();
        let left_y = gaussian_y(0.28, 0.37);
        let top_y = gaussian_y(-0.08, 0.23);
        let art_y = gaussian_y(0.53, 0.35);
        let right_y = gaussian_y(0.36, 0.43);
        let play_y = gaussian_y(0.57, 0.17);
        let bottom_y = gaussian_y(1.08, 0.23);
        for x in 0..sw {
            let red = left[x] * left_y;
            let gold = top[x] * top_y;
            let warmth = art[x] * art_y;
            let blue = right[x] * right_y;
            let halo = play[x] * play_y;
            let rose = bottom[x] * bottom_y;
            let channel = |index: usize, base: f32, cool: f32| {
                (base
                    + red * left_ink[index]
                    + gold * top_ink[index]
                    + warmth * art_ink[index]
                    + blue * cool
                    + halo * halo_ink[index]
                    + rose * bottom_ink[index])
                    .min(255.0) as u32
            };
            let r = channel(0, 8.0, 6.0);
            let g = channel(1, 17.0, 13.0);
            let b = channel(2, 30.0, 32.0);
            pixels.push(0xff00_0000 | r << 16 | g << 8 | b);
        }
    }
    pixels
}

// Iced's TinySkia adapter pre-swizzles colours and artwork to premultiplied BGRA.
// Blend its native 0xAARRGGBB pixels over the cached gradient
// without asking the renderer to repaint a million-pixel image every frame.
fn composite_pixel(rgba: u32, bg: u32) -> u32 {
    let alpha = rgba >> 24;
    if alpha == 0 {
        bg
    } else if alpha == 255 {
        rgba | 0xff00_0000
    } else {
        let inv_alpha = 255 - alpha;
        let blend = |source: u32, base: u32| (source + (base * inv_alpha + 127) / 255).min(255);
        0xff00_0000
            | blend((rgba >> 16) & 255, (bg >> 16) & 255) << 16
            | blend((rgba >> 8) & 255, (bg >> 8) & 255) << 8
            | blend(rgba & 255, bg & 255)
    }
}

type PixelBounds = (usize, usize, usize, usize);

fn composite_region(
    pixels: &mut [u32],
    (x0, y0, x1, y1): PixelBounds,
    geometry: PanelGeometry,
    background: &[u32],
) {
    for y in y0..y1 {
        for x in x0..x1 {
            let index = y * geometry.width as usize + x;
            pixels[index] = composite_pixel(pixels[index], background[index]);
        }
    }
}

// Map a layout rectangle (canvas units) onto the physical panel.
fn pixel_bounds(rect: Rectangle, geometry: PanelGeometry) -> PixelBounds {
    let scale = geometry.scale;
    let x0 = (rect.x * scale).floor().max(0.0) as usize;
    let y0 = (rect.y * scale).floor().max(0.0) as usize;
    let x1 = ((rect.x + rect.width) * scale)
        .ceil()
        .clamp(0.0, geometry.width as f32) as usize;
    let y1 = ((rect.y + rect.height) * scale)
        .ceil()
        .clamp(0.0, geometry.height as f32) as usize;
    (x0, y0, x1, y1)
}

// Bounds inside the layout space, used only to merge overlapping damage.
fn layout_bounds(rect: Rectangle, logical: Size<f32>) -> PixelBounds {
    let x0 = rect.x.floor().max(0.0) as usize;
    let y0 = rect.y.floor().max(0.0) as usize;
    let x1 = (rect.x + rect.width).ceil().clamp(0.0, logical.width) as usize;
    let y1 = (rect.y + rect.height).ceil().clamp(0.0, logical.height) as usize;
    (x0, y0, x1, y1)
}

fn merge_regions(regions: Vec<Rectangle>, logical: Size<f32>) -> Vec<Rectangle> {
    let mut merged: Vec<PixelBounds> = Vec::new();
    for region in regions {
        let mut bounds = layout_bounds(region, logical);
        if bounds.0 >= bounds.2 || bounds.1 >= bounds.3 {
            continue;
        }
        loop {
            let overlap = merged.iter().position(|other| {
                bounds.0 < other.2 && other.0 < bounds.2 && bounds.1 < other.3 && other.1 < bounds.3
            });
            let Some(index) = overlap else { break };
            let other = merged.swap_remove(index);
            bounds = (
                bounds.0.min(other.0),
                bounds.1.min(other.1),
                bounds.2.max(other.2),
                bounds.3.max(other.3),
            );
        }
        merged.push(bounds);
    }

    merged
        .into_iter()
        .map(|(x0, y0, x1, y1)| {
            Rectangle::new(
                Point::new(x0 as f32, y0 as f32),
                Size::new((x1 - x0) as f32, (y1 - y0) as f32),
            )
        })
        .collect()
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

fn text_fits(text: &str, size: u32, font: Font, width: f32) -> bool {
    Paragraph::with_text(text::Text {
        content: text,
        bounds: Size::INFINITE,
        size: Pixels(size as f32),
        line_height: text::LineHeight::default(),
        font,
        align_x: text::Alignment::Default,
        align_y: alignment::Vertical::Top,
        shaping: text::Shaping::default(),
        wrapping: text::Wrapping::None,
    })
    .min_width()
        <= width
}

// A title is a single line, whatever its tags contain, and nothing longer than this can fit.
fn single_line(text: &str) -> String {
    text.chars()
        // The last two are Unicode's own line and paragraph separators.
        .map(|c| {
            if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') {
                ' '
            } else {
                c
            }
        })
        .take(MAX_LINE_CHARS)
        .collect()
}

// Error messages begin in lower case, for use inside others. On the panel they stand alone.
fn sentence(text: String) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => text,
    }
}

// The longest start of the text, as a byte length, that fits together with `ending`.
fn fitting_start(text: &str, ending: &str, size: u32, font: Font, width: f32) -> usize {
    let ends: Vec<usize> = text.char_indices().map(|(index, _)| index).collect();
    let count = ends.partition_point(|&end| {
        text_fits(
            &format!("{}{ending}", text[..end].trim_end()),
            size,
            font,
            width,
        )
    });
    ends.get(count.saturating_sub(1)).copied().unwrap_or(0)
}

// Cut a text to what fits on one line. Counting characters is not enough: a second line pushes the
// controls out of the panel, and characters differ in width by a factor of four.
fn fitted(text: &str, size: u32, font: Font, width: f32) -> String {
    let text = single_line(text);
    if text_fits(&text, size, font, width) {
        return text;
    }
    let end = fitting_start(&text, "…", size, font, width);
    format!("{}…", text[..end].trim_end())
}

// Spread a text over two lines if it needs them, and cut the second one.
fn fitted_in_two(text: &str, size: u32, font: Font, width: f32) -> Vec<String> {
    let text = single_line(text);
    if text_fits(&text, size, font, width) {
        return vec![text];
    }
    let end = fitting_start(&text, "", size, font, width);
    // Break between words, unless the script has no spaces or the first word fills the line.
    let end = text[..end]
        .rfind(char::is_whitespace)
        .filter(|space| *space > 0)
        .unwrap_or(end);
    vec![
        text[..end].trim_end().to_owned(),
        fitted(text[end..].trim_start(), size, font, width),
    ]
}

// Measure the header and metadata only when the track or list of players changes, not on
// every touch.
#[derive(Default)]
struct TrackLabels {
    player: String,
    player_action: Option<(String, Message)>,
    title: String,
    artist: String,
    album: Option<String>,
    // Title and artist on the one line that the lyrics leave for them.
    heading: String,
}

impl TrackLabels {
    fn new(player: &PlayerSnapshot, state: &State, screen: Screen) -> Self {
        let width = screen.details_width();
        Self {
            player: player_label(&player.id, &state.players, 400.0),
            player_action: players::header_action(state),
            title: fitted(&player.title, TITLE_SIZE, title_font(), width),
            artist: fitted(&player.artist, ARTIST_SIZE, BODY_FONT, width),
            album: player
                .album
                .as_deref()
                .filter(|album| !album.is_empty())
                .map(|album| fitted(album, ALBUM_SIZE, BODY_FONT, width)),
            heading: fitted(
                &title_and_artist(&player.title, &player.artist),
                ALBUM_SIZE,
                BODY_FONT,
                width - BADGE_WIDTH,
            ),
        }
    }
}

fn title_and_artist(title: &str, artist: &str) -> String {
    match (title.is_empty(), artist.is_empty()) {
        (false, false) => format!("{title} · {artist}"),
        (true, _) => artist.to_owned(),
        (_, true) => title.to_owned(),
    }
}

fn time(us: i64) -> String {
    let seconds = (us / 1_000_000).max(0);
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

fn seek_target_us(duration_us: i64, step: u32) -> i64 {
    (duration_us as f64 * f64::from(step) / f64::from(SEEK_STEPS)) as i64
}

// An MPRIS bus name ends in the player's name, which may follow a reverse domain and may itself be
// followed by an instance: `…MediaPlayer2.io.bassi.Amberol`, `…MediaPlayer2.firefox.instance_1_25`.
fn player_name(id: &str) -> &str {
    let name = match id.rsplit_once('.') {
        Some((name, suffix)) if suffix.starts_with("instance") => name,
        _ => id,
    };
    name.rsplit('.').next().unwrap_or(name)
}

fn player_label(id: &str, players: &[String], width: f32) -> String {
    let name = player_name(id);
    let display = match name {
        "mpv" => "mpv".to_owned(),
        "vlc" => "VLC".to_owned(),
        _ => sentence(name.to_owned()),
    };
    let mut label = fitted(&display, PLAYER_NAME_SIZE, title_font(), width);
    // Two browser instances otherwise both say "Firefox". Number just the matching names.
    let mut matches = players
        .iter()
        .filter(|other| player_name(other).eq_ignore_ascii_case(name));
    if matches.clone().nth(1).is_some()
        && let Some(index) = matches.position(|other| other == id)
    {
        label.push_str(&format!(" #{}", index + 1));
    }
    label
}

// The switch label and the command must always refer to the same player.
fn next_player(state: &State) -> Option<&str> {
    let current = &state.player.as_ref()?.id;
    let [first, second] = state.players.as_slice() else {
        return None;
    };
    if first == current {
        Some(second)
    } else if second == current {
        Some(first)
    } else {
        None
    }
}

fn rounded_artwork(
    bytes: &[u8],
    width: u32,
    height: u32,
) -> Option<(iced_runtime::core::image::Handle, Accent, BackdropColors)> {
    // Covers are PNG or JPEG, capped by the host at 2048 pixels per side. Bound decoded
    // allocations too: the panel has only 256 MB and compressed-size limits are insufficient.
    const MAX_DECODE_BYTES: u64 = 32 * 1024 * 1024;
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_ARTWORK_DIMENSION);
    limits.max_image_height = Some(MAX_ARTWORK_DIMENSION);
    limits.max_alloc = Some(MAX_DECODE_BYTES);
    reader.limits(limits);
    let image = reader.decode().ok()?;
    let accent = Accent::from_image(&image);
    let backdrop = BackdropColors::from_image(&image);
    let mut pixels = if image.width() == width && image.height() == height {
        image.into_rgba8()
    } else {
        image
            .resize_to_fill(width, height, FilterType::Triangle)
            .into_rgba8()
    };
    let radius = (height as f32 * (26.0 / 338.0)).round();
    let max_x = width.saturating_sub(1);
    let max_y = height.saturating_sub(1);
    for (x, y, pixel) in pixels.enumerate_pixels_mut() {
        let dx = (radius - (x.min(max_x - x) as f32 + 0.5)).max(0.0);
        let dy = (radius - (y.min(max_y - y) as f32 + 0.5)).max(0.0);
        let coverage = (radius + 0.5 - dx.hypot(dy)).clamp(0.0, 1.0);
        pixel[3] = (pixel[3] as f32 * coverage).round() as u8;
    }
    Some((
        iced_runtime::core::image::Handle::from_rgba(width, height, pixels.into_raw()),
        accent,
        backdrop,
    ))
}

impl App {
    fn set_backdrop(&mut self, backdrop: BackdropColors) -> bool {
        if self.backdrop == backdrop {
            return false;
        }
        self.backdrop = backdrop;
        self.background = background_pixels(self.geometry, backdrop);
        true
    }

    pub fn position_us_at(&self, now: Instant) -> i64 {
        let Some(player) = self.state.as_ref().and_then(|state| state.player.as_ref()) else {
            return 0;
        };
        let playing = self.connected && player.status == "Playing";
        let position = if let Some(pending) = &self.seek_pending {
            pending.position_us.saturating_add(if playing {
                now.duration_since(pending.at)
                    .as_micros()
                    .min(i64::MAX as u128) as i64
            } else {
                0
            })
        } else if playing {
            self.position_anchor
                .map(|anchor| {
                    anchor.position_us.saturating_add(
                        now.duration_since(anchor.at)
                            .as_micros()
                            .min(i64::MAX as u128) as i64,
                    )
                })
                .or(player.position_us)
                .unwrap_or(0)
        } else {
            player.position_us.unwrap_or(0)
        };
        match player.duration_us.filter(|duration| *duration > 0) {
            Some(duration) => position.clamp(0, duration),
            None => position.max(0),
        }
    }

    fn volume_percent(&self) -> u32 {
        self.volume_draft
            .or_else(|| self.volume_pending.as_ref().map(|pending| pending.percent))
            .unwrap_or_else(|| self.state.as_ref().map(|state| state.volume).unwrap_or(0))
            .min(100)
    }

    pub fn apply_state(&mut self, state: State) -> DamageSet {
        let now = Instant::now();
        let mut damage = state_damage(self.state.as_ref(), &state);
        if !self.connected {
            damage.add(
                DAMAGE_HEADER
                    | DAMAGE_DETAILS
                    | DAMAGE_SEEK
                    | DAMAGE_CONTROLS
                    | DAMAGE_LYRICS_BUTTON
                    | DAMAGE_VOLUME
                    | DAMAGE_MUTE
                    | DAMAGE_FOOTER,
            );
        }
        if self.error.is_some() {
            damage.add(DAMAGE_FOOTER | DAMAGE_VOLUME);
        }
        let old_player = self.state.as_ref().and_then(|state| state.player.as_ref());
        let new_player = state.player.as_ref();
        let same_track = match (old_player, new_player) {
            (Some(old), Some(new)) => old.same_track(new),
            (old, new) => old.is_none() && new.is_none(),
        };
        // Something happened on the PC, so a panel that shows the time goes back to work. After a long
        // break in the connection, the same track may still be playing.
        let news = !same_track
            || old_player.map(|old| &old.status) != new_player.map(|new| &new.status)
            || new_player.is_some_and(|new| new.status == "Playing");
        let position = new_player.and_then(|player| player.position_us);
        let position_drift = position.is_some_and(|position| {
            position.abs_diff(self.position_us_at(now)) > POSITION_SLACK_US
        });
        let mut sync_position = state.position_sync
            || self.position_anchor.is_none()
            || self
                .state
                .as_ref()
                .is_none_or(|old| old.position_context_changed(&state))
            || position_drift;

        // A player can reuse a track ID. Neither a drag nor a seek already sent belongs to
        // the next track, and a disabled slider may never send a release.
        if !same_track || !new_player.is_some_and(|player| player.can_seek) {
            self.seek_draft = None;
            if self.seek_pending.take().is_some() {
                sync_position = true;
            }
        } else if let Some(pending) = &self.seek_pending {
            sync_position = position.is_some_and(|position| {
                let elapsed = if new_player.is_some_and(|player| player.status == "Playing") {
                    now.duration_since(pending.at)
                        .as_micros()
                        .min(i64::MAX as u128) as i64
                } else {
                    0
                };
                position.abs_diff(pending.position_us.saturating_add(elapsed)) <= POSITION_SLACK_US
            });
            if sync_position {
                self.seek_pending = None;
            }
        }

        if !state.volume_available {
            self.volume_draft = None;
            self.volume_pending = None;
        } else if self
            .volume_pending
            .as_ref()
            .is_some_and(|pending| state.volume.abs_diff(pending.percent) <= 1)
        {
            // Rounding can bring the host back to its previous value.
            self.volume_pending = None;
            damage.add(DAMAGE_VOLUME_VALUE);
        }
        if sync_position {
            self.position_anchor = position.map(|position_us| PositionAnchor {
                position_us,
                at: now,
            });
        }

        let players_changed = self
            .state
            .as_ref()
            .is_some_and(|old| old.players != state.players);
        if players_changed && self.player_picker.take().is_some() {
            damage = DamageSet::full();
        }
        if !same_track || players_changed {
            self.labels = state
                .player
                .as_ref()
                .map(|player| TrackLabels::new(player, &state, self.screen))
                .unwrap_or_default();
        }
        // A new host may send no lyrics at all, even for the same track.
        if (!self.connected || !same_track) && self.lyrics.take().is_some() {
            self.lyric_rows = None;
            damage.add(DAMAGE_DETAILS | DAMAGE_LYRICS_BUTTON);
        }
        if let Some(clock) = state.clock {
            self.clock = Some(Clock::new(clock, now));
        }

        self.connected = true;
        self.error = None;
        self.state = Some(state);
        if sync_position {
            damage.add(DAMAGE_SEEK);
        }
        if news {
            damage.merge(self.wake(now));
        }
        damage.merge(self.advance_lyrics(now));
        damage
    }

    /// Lyrics for the track on screen. The host sends them after the state that names the track.
    pub fn apply_lyrics(&mut self, lines: Vec<LyricLine>) -> DamageSet {
        self.lyrics = Lyrics::new(lines);
        self.lyric_rows = None;
        let mut damage = self.advance_lyrics(Instant::now());
        damage.add(DAMAGE_DETAILS | DAMAGE_LYRICS_BUTTON);
        damage
    }

    // Find the line that is being sung, and measure it only when it is a different one.
    fn advance_lyrics(&mut self, now: Instant) -> DamageSet {
        let mut damage = DamageSet::default();
        let position = self.position_us_at(now);
        let Some(lyrics) = self.lyrics.as_ref().filter(|_| self.lyrics_open) else {
            return damage;
        };
        let begun = lyrics.begun(position);
        if self
            .lyric_rows
            .as_ref()
            .is_some_and(|rows| rows.begun == begun)
        {
            return damage;
        }
        let width = self.screen.details_width();
        let (current, next) = lyrics.around(begun);
        let current = fitted_in_two(
            current.filter(|text| !text.is_empty()).unwrap_or(NO_WORDS),
            LYRIC_SIZE,
            title_font(),
            width,
        );
        // Three rows in all, whatever the length of the current line.
        let next = next
            .take(3 - current.len())
            .map(|text| fitted(text, NEXT_LYRIC_SIZE, BODY_FONT, width))
            .collect();
        self.lyric_rows = Some(LyricRows {
            begun,
            current,
            next,
        });
        damage.add(DAMAGE_DETAILS);
        damage
    }

    /// When the next line of the lyrics on screen begins; `advance` then shows it.
    pub fn next_lyric_at(&self, now: Instant) -> Option<Instant> {
        if !self.lyrics_open || !self.connected || !self.is_playing() || self.clock_shown.is_some()
        {
            return None;
        }
        let duration = self.state.as_ref()?.player.as_ref()?.duration_us;
        let lyrics = self.lyrics.as_ref()?;
        let position = self.position_us_at(now);
        // A line that began while the panel was busy is due already.
        if self
            .lyric_rows
            .as_ref()
            .is_some_and(|rows| rows.begun != lyrics.begun(position))
        {
            return Some(now);
        }
        now.checked_add(lyrics.next_after(position, duration)?)
    }

    /// Whether the panel shows only the time of day.
    pub fn is_clock(&self) -> bool {
        self.firmware_screen.is_none() && self.clock_shown.is_some()
    }

    /// Somebody is using the panel, or there is news from the PC.
    pub fn wake(&mut self, now: Instant) -> DamageSet {
        self.active_at = now;
        if self.clock_shown.take().is_some() {
            DamageSet::full()
        } else {
            DamageSet::default()
        }
    }

    fn advance_clock(&mut self, now: Instant) -> DamageSet {
        if self.connected && self.is_playing() {
            self.active_at = now;
        }
        let (Some(after), Some(clock)) = (self.clock_settings.after, self.clock.as_ref()) else {
            return DamageSet::default();
        };
        let minute = clock.minute(now);
        let mut damage = DamageSet::default();
        match self.clock_shown {
            Some(shown) if shown == minute => return damage,
            Some(_) => damage.add(DAMAGE_DETAILS),
            None if now.saturating_duration_since(self.active_at) >= after => {
                self.settings_open = false;
                self.player_picker = None;
                damage = DamageSet::full();
            }
            None => return damage,
        }
        self.clock_shown = Some(minute);
        damage
    }

    /// Everything that changes with time alone, apart from the seek bar.
    pub fn advance(&mut self, now: Instant) -> DamageSet {
        let mut damage = self.expire_pending(now);
        damage.merge(self.advance_lyrics(now));
        damage.merge(self.advance_clock(now));
        damage
    }

    fn expire_pending(&mut self, now: Instant) -> DamageSet {
        let mut damage = DamageSet::default();
        if self
            .seek_pending
            .as_ref()
            .is_some_and(|pending| now.duration_since(pending.at) >= CONTROL_ACK_TIMEOUT)
        {
            if let Some(pending) = self.seek_pending.take() {
                self.position_anchor = pending.previous_anchor;
            }
            damage.add(DAMAGE_SEEK);
        }
        if self
            .volume_pending
            .as_ref()
            .is_some_and(|pending| now.duration_since(pending.at) >= CONTROL_ACK_TIMEOUT)
        {
            self.volume_pending = None;
            damage.add(DAMAGE_VOLUME);
        }
        damage
    }

    fn clock_view(&self, minute: i64) -> Element<'_, Message, Theme, Renderer> {
        let twelve_hours = self.clock_settings.twelve_hours;
        let note = if !self.connected {
            "PC not connected".to_owned()
        } else {
            // Already cut to a width that fits here at this smaller size.
            title_and_artist(&self.labels.title, &self.labels.artist)
        };
        let time = label(time_text(minute, twelve_hours), CLOCK_SIZE)
            .font(title_font())
            .line_height(1.0)
            .color(self.accent.color_at(0.86))
            .wrapping(text::Wrapping::None);
        Container::new(
            Container::new(
                Column::new()
                    .spacing(self.screen.scale_y(18.0))
                    .align_x(Alignment::Center)
                    .push(time)
                    .push(label(date_text(minute), DATE_SIZE).color(color(200, 211, 219)))
                    .push(secondary(note, CLOCK_NOTE_SIZE).wrapping(text::Wrapping::None)),
            )
            .id("tf790.details")
            .padding(INK_MARGIN)
            .clip(true)
            .center_x(Length::Fill),
        )
        .center_y(Length::Fill)
        .width(Length::Fill)
        .into()
    }

    // The part above the controls: the line being sung and what follows it.
    fn lyrics_view(
        &self,
        player: &PlayerSnapshot,
        rows: &LyricRows,
    ) -> Column<'static, Message, Theme, Renderer> {
        let mut column = Column::new()
            .spacing(4)
            .width(Length::Fill)
            .push(
                Row::new()
                    .spacing(16)
                    .align_y(Alignment::Center)
                    .push(status_badge(player, self.accent))
                    .push(
                        secondary(self.labels.heading.clone(), ALBUM_SIZE)
                            .wrapping(text::Wrapping::None),
                    ),
            )
            .push(Container::new("").height(Length::Fixed(self.screen.scale_y(8.0))));
        for row in &rows.current {
            column = column.push(
                label(row.clone(), LYRIC_SIZE)
                    .font(title_font())
                    .line_height(1.15)
                    .color(self.accent.color_at(0.86))
                    .wrapping(text::Wrapping::None),
            );
        }
        column = column.push(Container::new("").height(Length::Fixed(self.screen.scale_y(4.0))));
        for row in &rows.next {
            column =
                column.push(secondary(row.clone(), NEXT_LYRIC_SIZE).wrapping(text::Wrapping::None));
        }
        column
    }

    pub fn view(&self) -> Element<'_, Message, Theme, Renderer> {
        if let Some(screen) = &self.firmware_screen {
            return screen.view();
        }
        let canvas = match self.clock_shown {
            Some(minute) => self.clock_view(minute),
            None => self.player_view(),
        };
        // The panel may not share the canvas aspect ratio; center the canvas and letterbox.
        Container::new(
            Container::new(canvas)
                .width(Length::Fixed(Screen::CANVAS_WIDTH as f32))
                .height(Length::Fixed(Screen::CANVAS_HEIGHT as f32)),
        )
        .center_x(Length::Fill)
        .center_y(Length::Fill)
        .into()
    }

    fn player_view(&self) -> Element<'_, Message, Theme, Renderer> {
        let accent = self.accent;
        let accent_color = accent.color_at(0.78);
        let player = self.state.as_ref().and_then(|s| s.player.as_ref());
        // Without a connection nothing is known about the players, so do not blame them.
        let (no_title, no_artist) = if self.connected {
            ("Nothing playing", "Open a player on your PC")
        } else {
            ("Not connected", "Waiting for the media host on your PC")
        };
        let labels = player.map(|_| &self.labels);
        let title = labels
            .map(|labels| labels.title.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(no_title);
        let artist = labels
            .map(|labels| labels.artist.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(no_artist);
        let album = labels.and_then(|labels| labels.album.as_deref());
        let duration = player.and_then(|p| p.duration_us).unwrap_or(0).max(0);
        // While dragging, show where releasing would land rather than where playback still is.
        let position = self.seek_draft.map_or_else(
            || self.position_us_at(Instant::now()),
            |step| seek_target_us(duration, step),
        );
        let seek_value = self.seek_draft.unwrap_or(if duration > 0 {
            (position as f64 * 1000.0 / duration as f64) as u32
        } else {
            0
        });
        let seekable = self.connected
            && player.is_some_and(|p| p.can_seek && duration > 0 && p.track_id.is_some());
        let connected_color = if self.connected {
            accent_color
        } else {
            color(240, 151, 126)
        };

        let state_label = if !self.connected {
            "DISCONNECTED"
        } else {
            match self.transport {
                TransportMode::Usb => "USB CONNECTED",
                TransportMode::Wifi => "WIFI CONNECTED",
            }
        };

        let player_icon = icon_box(
            TransportIcon::SoundWave,
            self.screen.scale_y(36.0),
            accent_color,
        );
        let player_row = Row::new()
            .spacing(10)
            .align_y(Alignment::Center)
            .push(player_icon);
        let active = labels.filter(|_| self.connected);
        let player_row = if let Some(active) = active {
            player_row.push(label(&active.player, PLAYER_NAME_SIZE).font(title_font()))
        } else {
            player_row.push(secondary(
                if self.connected {
                    "No player"
                } else {
                    "OFFLINE"
                },
                30,
            ))
        };

        let action = active.and_then(|labels| labels.player_action.as_ref());
        let player_widget: Element<'_, Message, Theme, Renderer> =
            if let Some((text, message)) = action {
                let switch = Container::new(label(text, 21).color(accent_color))
                    .padding([0, 20])
                    .center_y(46)
                    .style(move |_| {
                        iced_widget::container::Style::default()
                            .background(color(21, 36, 56))
                            .border(
                                iced_runtime::core::border::rounded(23)
                                    .width(1)
                                    .color(accent_color),
                            )
                    });
                // Keep the old tap target on the current name as well as the explicit action.
                Button::new(
                    Row::new()
                        .spacing(22)
                        .height(self.screen.header_height())
                        .align_y(Alignment::Center)
                        .push(player_row)
                        .push(switch),
                )
                .padding(0)
                .style(|_, status| {
                    use iced_widget::button;
                    let pressed = matches!(status, button::Status::Pressed);
                    button::Style {
                        background: pressed.then_some(color(37, 50, 62).into()),
                        border: iced_runtime::core::border::rounded(23),
                        ..Default::default()
                    }
                })
                .on_press(message.clone())
                .into()
            } else {
                player_row.into()
            };

        let (status_glyph, status_color) = if self.connected {
            (
                match self.transport {
                    TransportMode::Usb => TransportIcon::Usb,
                    TransportMode::Wifi => TransportIcon::Wifi,
                },
                accent_color,
            )
        } else {
            (TransportIcon::Disconnected, color(139, 151, 158))
        };
        let connection_icon: Element<'_, Message, Theme, Renderer> =
            icon_box(status_glyph, self.screen.scale_y(32.0), status_color).into();
        let status_indicator = Row::new()
            .spacing(10)
            .align_y(Alignment::Center)
            .push(connection_icon)
            .push(label(state_label, 18).color(connected_color));

        let top_row = Row::new()
            .spacing(20)
            .align_y(Alignment::Center)
            .push(player_widget)
            .push(Container::new("").width(Length::Fill))
            .push(status_indicator);

        let top_bar = Container::new(top_row)
            .id("tf790.header")
            .center_y(Length::Fixed(self.screen.header_height()))
            .width(Length::Fill);

        let cover_w = self.screen.artwork_width();
        let cover_h = self.screen.artwork_height();
        let cover: Element<'_, Message, Theme, Renderer> = if let Some((_, handle)) = &self.artwork
        {
            Image::new(handle.clone())
                .width(Length::Fixed(cover_w))
                .height(Length::Fixed(cover_h))
                .into()
        } else {
            card(
                Column::new()
                    .spacing(16)
                    .align_x(Alignment::Center)
                    .push(secondary("NO ARTWORK", 20))
                    .push(
                        Container::new(label("TF", 108).color(accent_color))
                            .center_x(Length::Fill)
                            .height(Length::Fixed((cover_h / 2.0).round())),
                    )
                    .push(secondary("MEDIA  /  REMOTE", 21)),
            )
            .center_x(Length::Fill)
            .padding(25)
            .width(Length::Fixed(cover_w))
            .height(Length::Fixed(cover_h))
            .into()
        };
        let cover = Container::new(cover)
            .id("tf790.artwork")
            .width(Length::Fixed(cover_w))
            .height(Length::Fixed(cover_h));

        let progress_row = Row::new()
            .spacing(14)
            .align_y(Alignment::Center)
            .push(secondary(time(position), 18))
            .push(if seekable {
                Slider::new(0..=1000, seek_value, Message::SeekChanged)
                    .on_release(Message::SeekReleased)
                    .style(move |_, _| slider_appearance(true, accent))
                    .width(Length::Fill)
                    .height(32)
            } else {
                Slider::new(0..=1000, seek_value, |_| Message::SeekChanged(0))
                    .style(move |_, _| slider_appearance(false, accent))
                    .width(Length::Fill)
                    .height(32)
            })
            .push(secondary(
                if duration > 0 {
                    time(duration)
                } else {
                    "--:--".into()
                },
                18,
            ));
        let progress = Container::new(progress_row)
            .id("tf790.seek")
            .width(Length::Fill);
        // Not every player has these. One of them alone still leaves room for the other, so that the
        // transport buttons stay in the middle.
        let active = self.connected.then_some(player).flatten();
        let shuffle = active.and_then(|player| player.shuffle);
        let repeat = active.and_then(|player| player.repeat);
        let option = |button: Option<Button<'static, Message, Theme, Renderer>>| {
            (shuffle.is_some() || repeat.is_some()).then(|| -> Element<'_, _, _, _> {
                match button {
                    Some(button) => button.into(),
                    None => Container::new("")
                        .width(Length::Fixed(self.screen.option_button_diameter()))
                        .into(),
                }
            })
        };
        let controls = Row::new()
            .spacing(self.screen.scale_y(22.0))
            .align_y(Alignment::Center)
            .push(option(shuffle.map(|on| {
                option_button(
                    TransportIcon::Shuffle,
                    on,
                    accent,
                    self.screen,
                    Message::Shuffle,
                )
            })))
            .push(transport(
                TransportIcon::Previous,
                false,
                accent,
                self.screen,
                self.connected
                    .then_some(player)
                    .flatten()
                    .filter(|p| p.can_previous)
                    .map(|_| Message::Previous),
            ))
            .push(transport(
                if player.is_some_and(|p| p.status == "Playing") {
                    TransportIcon::Pause
                } else {
                    TransportIcon::Play
                },
                true,
                accent,
                self.screen,
                self.connected
                    .then_some(player)
                    .flatten()
                    .map(|_| Message::PlayPause),
            ))
            .push(transport(
                TransportIcon::Next,
                false,
                accent,
                self.screen,
                self.connected
                    .then_some(player)
                    .flatten()
                    .filter(|p| p.can_next)
                    .map(|_| Message::Next),
            ))
            .push(option(repeat.map(|mode| {
                option_button(
                    match mode {
                        Repeat::Track => TransportIcon::RepeatTrack,
                        Repeat::Off | Repeat::Playlist => TransportIcon::Repeat,
                    },
                    mode != Repeat::Off,
                    accent,
                    self.screen,
                    Message::Repeat,
                )
            })));
        let lyrics_button = active.filter(|_| self.lyrics.is_some()).map(|_| {
            Container::new(option_button(
                TransportIcon::Lyrics,
                self.lyrics_open,
                accent,
                self.screen,
                Message::ToggleLyrics,
            ))
            .id("tf790.lyrics")
        });
        let rows = self
            .lyric_rows
            .as_ref()
            .filter(|_| self.lyrics_open && self.lyrics.is_some());
        let details_column = if let (Some(player), Some(rows)) = (player, rows) {
            self.lyrics_view(player, rows)
        } else {
            let mut column = Column::new().spacing(4).width(Length::Fill);
            if let Some(player) = player {
                column = column
                    .push(status_badge(player, accent))
                    .push(Container::new("").height(Length::Fixed(self.screen.scale_y(12.0))));
            }
            column
                .push(
                    label(title, TITLE_SIZE)
                        .font(title_font())
                        .wrapping(text::Wrapping::None),
                )
                .push(secondary(artist, ARTIST_SIZE).wrapping(text::Wrapping::None))
                .push(
                    album.map(|album| secondary(album, ALBUM_SIZE).wrapping(text::Wrapping::None)),
                )
        };

        // The margin of the metadata comes out of the gap to the cover, for everything below it too.
        let beside_ink = iced_runtime::core::Padding {
            left: INK_MARGIN,
            ..iced_runtime::core::Padding::ZERO
        };
        // Tag only the metadata, not the controls and progress below it. Their damage
        // is tracked separately, so metadata updates need not repaint the whole column.
        let details_column = Column::new()
            .spacing(4)
            .width(Length::Fill)
            .height(Length::Fill)
            .push(
                Container::new(details_column)
                    .id("tf790.details")
                    .padding(beside_ink)
                    .clip(true),
            )
            .push(Container::new("").height(Length::Fill))
            .push(
                // Equal parts on both sides keep the controls in the middle.
                Row::new()
                    .padding(beside_ink)
                    .align_y(Alignment::Center)
                    .push(Container::new("").width(Length::FillPortion(1)))
                    .push(Container::new(controls).id("tf790.controls"))
                    .push(
                        Container::new(
                            Row::new()
                                .push(Container::new("").width(Length::Fill))
                                .push(lyrics_button),
                        )
                        .width(Length::FillPortion(1)),
                    ),
            )
            .push(Container::new("").height(Length::Fixed(self.screen.scale_y(14.0))))
            .push(Container::new(progress).padding(beside_ink))
            .push(Container::new("").height(Length::Fixed(self.screen.scale_y(10.0))));
        let details = Container::new(details_column)
            .width(Length::Fill)
            .height(Length::Fixed(cover_h));
        let main = Row::new()
            .spacing(self.screen.scale_x(COVER_GAP) - INK_MARGIN)
            .align_y(Alignment::Start)
            .push(cover)
            .push(details);

        let volume = self.volume_percent();
        let muted = self.state.as_ref().is_some_and(|state| state.muted);
        let volume_enabled = self.connected
            && self
                .state
                .as_ref()
                .is_some_and(|state| state.volume_available);
        let volume_bar = Slider::new(0..=100, volume, Message::VolumeChanged)
            .on_release(Message::VolumeReleased)
            .style(move |_, _| slider_appearance(volume_enabled, accent))
            .width(Length::Fill)
            .height(40);
        let control_h = self.screen.control_button_height();
        let volume_panel = card(
            Container::new(
                Row::new()
                    .spacing(18)
                    .align_y(Alignment::Center)
                    .push(icon_text(
                        TransportIcon::Speaker,
                        26.0,
                        color(231, 239, 243),
                    ))
                    .push(secondary("HOST VOLUME", 18))
                    .push(
                        Container::new(
                            Row::new()
                                .spacing(18)
                                .align_y(Alignment::Center)
                                .push(label(format!("{volume}%"), 28).color(accent_color))
                                .push(volume_bar),
                        )
                        .id("tf790.volume.value")
                        .width(Length::Fill),
                    )
                    .push(
                        Container::new("")
                            .width(Length::Fixed(1.0))
                            .height(Length::Fixed(self.screen.scale_y(36.0)))
                            .style(|_| {
                                iced_widget::container::Style::default()
                                    .background(color(55, 68, 79))
                            }),
                    )
                    .push(
                        Container::new(control(
                            if muted { "UNMUTE" } else { "MUTE" },
                            18,
                            self.screen.scale_x(140.0),
                            control_h,
                            false,
                            muted,
                            Some(if muted {
                                TransportIcon::Muted
                            } else {
                                TransportIcon::Speaker
                            }),
                            accent,
                            volume_enabled.then_some(Message::Mute),
                        ))
                        .id("tf790.mute")
                        .padding([0, 4]),
                    )
                    .push(control(
                        "SETTINGS",
                        16,
                        self.screen.scale_x(140.0),
                        control_h,
                        false,
                        self.settings_open,
                        Some(TransportIcon::Gear),
                        accent,
                        Some(Message::ToggleSettings),
                    )),
            )
            .center_y(Length::Fill)
            .width(Length::Fill),
        )
        .style(|_| {
            iced_widget::container::Style::default()
                .background(
                    iced_runtime::core::gradient::Linear::new(0.0)
                        .add_stop(
                            0.0,
                            Color {
                                a: 0.78,
                                ..color(27, 46, 69)
                            },
                        )
                        .add_stop(
                            1.0,
                            Color {
                                a: 0.70,
                                ..color(18, 36, 61)
                            },
                        ),
                )
                .border(
                    iced_runtime::core::border::rounded(22)
                        .color(color(66, 91, 121))
                        .width(1),
                )
        })
        .padding([10, 24])
        .width(Length::Fill)
        .height(Length::Fixed(self.screen.volume_panel_height()))
        .id("tf790.volume");
        let footer = self.error.as_deref().unwrap_or(if !self.connected {
            "Connect to your PC"
        } else if self
            .state
            .as_ref()
            .is_some_and(|state| !state.volume_available)
        {
            "Host volume unavailable. Check PipeWire and wpctl on your PC."
        } else {
            ""
        });
        let top_padding = 18.0;
        let header_gap = self.screen.scale_y(22.0);
        let mut content = Column::new()
            .padding([top_padding, PANEL_MARGIN])
            .spacing(0)
            .width(Length::Fill)
            .height(Length::Fill)
            .push(top_bar)
            .push(Container::new("").height(Length::Fixed(header_gap)))
            .push(main)
            .push(Container::new("").height(Length::Fill))
            .push(volume_panel);
        if !footer.is_empty() {
            content = content
                .push(Container::new("").height(Length::Fixed(self.screen.scale_y(8.0))))
                .push(
                    Container::new(
                        secondary(
                            fitted(
                                footer,
                                FOOTER_SIZE,
                                BODY_FONT,
                                self.screen.width as f32 - 2.0 * PANEL_MARGIN,
                            ),
                            FOOTER_SIZE,
                        )
                        .wrapping(text::Wrapping::None),
                    )
                    .id("tf790.footer")
                    .clip(true)
                    .width(Length::Fill),
                );
        }
        let base = Container::new(content)
            .width(Length::Fill)
            .height(Length::Fill);
        if let (Some(picker), Some(state)) = (&self.player_picker, &self.state) {
            // The picker sits over the cover. A tap anywhere else only dismisses it.
            let dismiss = Button::new("")
                .width(Length::Fill)
                .height(Length::Fill)
                .style(|_, _| iced_widget::button::Style::default())
                .on_press(Message::PlayerPage(None));
            let menu = opaque(
                Container::new(picker.view(state, accent))
                    .width(cover_w)
                    .height(cover_h),
            );
            let overlay = Container::new(menu).padding(iced_runtime::core::Padding {
                top: top_padding + self.screen.header_height() + header_gap,
                left: PANEL_MARGIN,
                ..Default::default()
            });
            Stack::new().push(base).push(dismiss).push(overlay).into()
        } else if self.settings_open {
            let brightness_available = self.brightness_available;
            let mut settings_content = Column::new()
                .spacing(10)
                .push(
                    Row::new()
                        .align_y(Alignment::Center)
                        .push(secondary("DISPLAY BRIGHTNESS", 18).width(Length::Fill))
                        .push(
                            label(
                                if brightness_available {
                                    format!("{}%", self.brightness_percent)
                                } else {
                                    "N/A".to_owned()
                                },
                                24,
                            )
                            .color(accent_color),
                        ),
                )
                .push(
                    Slider::new(
                        BRIGHTNESS_MIN_PERCENT..=100,
                        self.brightness_percent,
                        Message::BrightnessChanged,
                    )
                    .style(move |_, _| slider_appearance(brightness_available, accent))
                    .width(Length::Fill)
                    .height(32),
                );
            let mut timeouts = Row::new().spacing(8);
            let mut custom = self.clock_settings.after;
            for minutes in CLOCK_MINUTES {
                let selected = self.clock_settings.after == ClockSettings::timeout(minutes);
                if selected {
                    custom = None;
                }
                timeouts = timeouts.push(control(
                    if minutes == 0 {
                        "OFF".to_owned()
                    } else {
                        format!("{minutes} min")
                    },
                    16,
                    self.screen.scale_x(64.0),
                    self.screen.scale_y(44.0),
                    false,
                    selected,
                    None,
                    accent,
                    Some(Message::SetClockMinutes(minutes)),
                ));
            }
            let mut heading = Row::new()
                .align_y(Alignment::Center)
                .push(secondary("SCREENSAVER", 18).width(Length::Fill));
            if let Some(after) = custom {
                let minutes = format!("{} min", after.as_secs_f64() / 60.0);
                let value = if text_fits(&minutes, 18, BODY_FONT, 200.0) {
                    &minutes
                } else {
                    "Custom"
                };
                heading = heading.push(label(value, 18).color(accent_color));
            }
            settings_content = settings_content.push(heading).push(timeouts);
            let transport_btn_h = self.screen.scale_y(40.0);
            let transport_row = Row::new()
                .spacing(8)
                .align_y(Alignment::Center)
                .push(secondary("CONNECTION", 18).width(Length::Fill))
                .push(control(
                    "USB",
                    14,
                    self.screen.scale_x(78.0),
                    transport_btn_h,
                    false,
                    self.transport == TransportMode::Usb,
                    None,
                    accent,
                    self.available_transports[TransportMode::Usb.index()]
                        .then_some(Message::SelectTransport(TransportMode::Usb)),
                ))
                .push(control(
                    "WI-FI",
                    14,
                    self.screen.scale_x(86.0),
                    transport_btn_h,
                    false,
                    self.transport == TransportMode::Wifi,
                    None,
                    accent,
                    self.available_transports[TransportMode::Wifi.index()]
                        .then_some(Message::SelectTransport(TransportMode::Wifi)),
                ));
            settings_content = settings_content.push(transport_row);
            let settings_card_w = self.screen.settings_card_width();
            let settings_card_h = self.screen.settings_card_height();
            // Keep presses inside the card: the layer above the panel is otherwise transparent to
            // events, so a slider in the popover would also drive the seek bar underneath it.
            let settings = opaque(
                card(settings_content)
                    .padding(18)
                    .width(Length::Fixed(settings_card_w))
                    .height(Length::Fixed(settings_card_h))
                    .id("tf790.settings"),
            );
            let overlay = Container::new(settings)
                .width(Length::Fill)
                .height(Length::Fill)
                .align_x(iced_runtime::core::alignment::Horizontal::Right)
                .align_y(iced_runtime::core::alignment::Vertical::Bottom)
                .padding(iced_runtime::core::Padding {
                    top: 0.0,
                    bottom: self.screen.scale_y(144.0),
                    left: 0.0,
                    right: self.screen.scale_x(32.0),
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

    pub fn handle(&mut self, message: Message) -> Option<ClientCommand> {
        if self.firmware_screen.is_some() {
            return None;
        }
        let message = match message {
            Message::ToggleSettings => {
                self.player_picker = None;
                self.settings_open = !self.settings_open;
                return None;
            }
            Message::SelectTransport(transport) => {
                if self.available_transports[transport.index()] && self.transport != transport {
                    self.transport = transport;
                    self.pending_transport = Some(transport);
                    self.player_picker = None;
                    self.connected = false;
                    self.state = None;
                    self.lyrics = None;
                    self.lyric_rows = None;
                    self.labels = TrackLabels::default();
                    self.error = Some(format!("Connecting over {}…", transport.name()));
                    self.seek_draft = None;
                    self.seek_pending = None;
                    self.volume_draft = None;
                    self.volume_pending = None;
                    self.position_anchor = None;
                    self.artwork = None;
                    self.accent = Accent::default();
                    self.set_backdrop(BackdropColors::default());
                }
                return None;
            }
            Message::SetClockMinutes(minutes) => {
                self.clock_settings.after = ClockSettings::timeout(minutes);
                return None;
            }
            Message::BrightnessChanged(value) => {
                if self.brightness_available {
                    self.brightness_percent = value.clamp(BRIGHTNESS_MIN_PERCENT, 100);
                }
                return None;
            }
            message => message,
        };
        if !self.connected {
            return None;
        }
        if matches!(message, Message::ToggleLyrics) {
            self.lyrics_open = !self.lyrics_open;
            self.lyric_rows = None;
            self.advance_lyrics(Instant::now());
            return None;
        }
        let player = self.state.as_ref().and_then(|state| state.player.as_ref());
        match message {
            Message::Previous => {
                player
                    .filter(|player| player.can_previous)
                    .map(|player| ClientCommand::Previous {
                        player_id: player.id.clone(),
                    })
            }
            Message::PlayPause => player.map(|player| ClientCommand::PlayPause {
                player_id: player.id.clone(),
            }),
            Message::Next => {
                player
                    .filter(|player| player.can_next)
                    .map(|player| ClientCommand::Next {
                        player_id: player.id.clone(),
                    })
            }
            Message::Shuffle => player.and_then(|player| {
                Some(ClientCommand::Shuffle {
                    player_id: player.id.clone(),
                    enabled: !player.shuffle?,
                })
            }),
            Message::Repeat => player.and_then(|player| {
                Some(ClientCommand::Repeat {
                    player_id: player.id.clone(),
                    mode: match player.repeat? {
                        Repeat::Off => Repeat::Playlist,
                        Repeat::Playlist => Repeat::Track,
                        Repeat::Track => Repeat::Off,
                    },
                })
            }),
            Message::SeekChanged(value) => {
                if player.is_some_and(|player| {
                    player.can_seek
                        && player.duration_us.unwrap_or(0) > 0
                        && player.track_id.is_some()
                }) {
                    self.seek_draft = Some(value.min(SEEK_STEPS));
                    if let Some(pending) = self.seek_pending.take() {
                        self.position_anchor = pending.previous_anchor;
                    }
                }
                None
            }
            Message::SeekReleased => {
                let value = self.seek_draft.take()?;
                let player = player.filter(|player| player.can_seek)?;
                let track_id = player.track_id.clone()?;
                let position_us = seek_target_us(player.duration_us?.max(0), value);
                let at = Instant::now();
                self.seek_pending = Some(PendingSeek {
                    position_us,
                    at,
                    previous_anchor: self.position_anchor,
                });
                self.position_anchor = Some(PositionAnchor { position_us, at });
                Some(ClientCommand::Seek {
                    player_id: player.id.clone(),
                    track_id,
                    position_us,
                })
            }
            Message::VolumeChanged(value)
                if self
                    .state
                    .as_ref()
                    .is_some_and(|state| state.volume_available) =>
            {
                self.volume_draft = Some(value.min(100));
                self.volume_pending = None;
                None
            }
            Message::VolumeReleased => self.volume_draft.take().map(|percent| {
                self.volume_pending = Some(PendingVolume {
                    percent,
                    at: Instant::now(),
                });
                ClientCommand::Volume { percent }
            }),
            Message::Mute => self
                .state
                .as_ref()
                .filter(|state| state.volume_available)
                .map(|state| ClientCommand::Mute {
                    muted: !state.muted,
                }),
            Message::PlayerPage(page) => {
                self.settings_open = false;
                self.player_picker =
                    page.and_then(|page| PlayerPicker::new(self.state.as_ref()?, page));
                None
            }
            Message::SelectPlayer(id) => {
                let picker = self.player_picker.take()?;
                (picker.contains(&id) && player.is_some_and(|p| p.id != id))
                    .then_some(ClientCommand::Select { id })
            }
            Message::SelectNextPlayer => self
                .state
                .as_ref()
                .and_then(next_player)
                .map(|id| ClientCommand::Select { id: id.to_owned() }),
            Message::VolumeChanged(_)
            | Message::ToggleSettings
            | Message::ToggleLyrics
            | Message::SelectTransport(_)
            | Message::BrightnessChanged(_)
            | Message::SetClockMinutes(_) => None,
        }
    }
}

pub fn seek_damage() -> DamageSet {
    DamageSet(DAMAGE_SEEK)
}

// Touch and hover changes need a repaint of the widget under the cursor.
pub fn input_damage() -> DamageSet {
    DamageSet(DAMAGE_INPUT)
}

pub fn message_damage(messages: &[Message]) -> DamageSet {
    let mut damage = DamageSet::default();
    for message in messages {
        match message {
            Message::Previous
            | Message::PlayPause
            | Message::Next
            | Message::Shuffle
            | Message::Repeat => damage.add(DAMAGE_CONTROLS),
            Message::ToggleLyrics => damage.add(DAMAGE_DETAILS | DAMAGE_LYRICS_BUTTON),
            Message::SeekChanged(_) | Message::SeekReleased => damage.add(DAMAGE_SEEK),
            Message::VolumeChanged(_) | Message::VolumeReleased => {
                damage.add(DAMAGE_VOLUME_VALUE);
            }
            Message::Mute => damage.add(DAMAGE_MUTE),
            Message::SelectNextPlayer => damage.add(DAMAGE_HEADER),
            Message::PlayerPage(_) | Message::SelectPlayer(_) => damage = DamageSet::full(),
            Message::ToggleSettings => {
                damage.add(DAMAGE_SETTINGS | DAMAGE_VOLUME | DAMAGE_CONTROLS | DAMAGE_ARTWORK);
            }
            Message::SelectTransport(_) => damage = DamageSet::full(),
            Message::BrightnessChanged(_) | Message::SetClockMinutes(_) => {
                damage.add(DAMAGE_SETTINGS)
            }
        }
    }
    damage
}

fn state_damage(old: Option<&State>, new: &State) -> DamageSet {
    let mut damage = DamageSet::default();
    let Some(old) = old else {
        damage.add(
            DAMAGE_HEADER
                | DAMAGE_DETAILS
                | DAMAGE_ARTWORK
                | DAMAGE_SEEK
                | DAMAGE_CONTROLS
                | DAMAGE_VOLUME
                | DAMAGE_MUTE
                | DAMAGE_FOOTER,
        );
        return damage;
    };

    if old.players != new.players {
        damage.add(DAMAGE_HEADER);
    }
    if old.volume_available != new.volume_available {
        damage.add(DAMAGE_VOLUME | DAMAGE_MUTE | DAMAGE_FOOTER);
    }
    if old.volume != new.volume {
        damage.add(DAMAGE_VOLUME);
    }
    if old.muted != new.muted {
        damage.add(DAMAGE_MUTE);
    }
    if new.position_sync {
        damage.add(DAMAGE_SEEK);
    }
    match (&old.player, &new.player) {
        (None, None) => {}
        (Some(_), None) | (None, Some(_)) => {
            damage.add(
                DAMAGE_HEADER | DAMAGE_DETAILS | DAMAGE_ARTWORK | DAMAGE_SEEK | DAMAGE_CONTROLS,
            );
        }
        (Some(a), Some(b)) => {
            if a.id != b.id {
                damage.add(
                    DAMAGE_HEADER | DAMAGE_DETAILS | DAMAGE_ARTWORK | DAMAGE_SEEK | DAMAGE_CONTROLS,
                );
            }
            if a.status != b.status {
                damage.add(DAMAGE_DETAILS | DAMAGE_CONTROLS);
            }
            if a.title != b.title || a.artist != b.artist || a.album != b.album {
                damage.add(DAMAGE_DETAILS);
            }
            if a.art_url != b.art_url {
                damage.add(DAMAGE_ARTWORK);
            }
            if a.track_id != b.track_id
                || a.duration_us != b.duration_us
                || a.can_seek != b.can_seek
            {
                damage.add(DAMAGE_SEEK);
            }
            if a.can_next != b.can_next
                || a.can_previous != b.can_previous
                || a.shuffle != b.shuffle
                || a.repeat != b.repeat
            {
                damage.add(DAMAGE_CONTROLS);
            }
            if a.position_us.is_some() != b.position_us.is_some() {
                damage.add(DAMAGE_SEEK);
            }
        }
    }
    damage
}

// Remember where a touch began. A slider keeps tracking motion even outside its bounds, and
// Iced keeps that interaction alive across a change of track unless we explicitly end it.
#[derive(Clone, Copy)]
pub enum TouchTarget {
    Seek,
    PlayerSwitch,
    Player,
    Volume,
    Local,
}

impl TouchTarget {
    pub fn still_valid(self, app: &App, next: &State) -> bool {
        let old = app.state().filter(|_| app.is_connected());
        let players = old
            .and_then(|state| state.player.as_ref())
            .zip(next.player.as_ref());
        match self {
            Self::Local => true,
            Self::Volume => {
                old.is_some_and(|state| state.volume_available) && next.volume_available
            }
            // A replacement player must not inherit a press on the one named in the header.
            Self::PlayerSwitch => {
                players.is_some_and(|(a, b)| a.id == b.id)
                    && old.is_some_and(|state| state.players == next.players)
            }
            Self::Player => players.is_some_and(|(a, b)| a.id == b.id),
            Self::Seek => players.is_some_and(|(a, b)| a.can_seek && b.can_seek && a.same_track(b)),
        }
    }
}

// Offscreen UI surface plus the widget layout snapshot used to compute damage.
pub struct FrameBuffer {
    pixels: Vec<u32>,
    layout: LayoutBounds,
    cursor: mouse::Cursor,
    clip_mask: tiny_skia::Mask,
    viewport: iced_renderer::graphics::Viewport,
}

impl FrameBuffer {
    pub fn touch_target(&self, point: Point) -> TouchTarget {
        let over = |bounds: Option<Rectangle>| bounds.is_some_and(|area| area.contains(point));
        if self.layout.player_picker || over(self.layout.header) {
            TouchTarget::PlayerSwitch
        } else if over(self.layout.settings) {
            TouchTarget::Local
        } else if over(self.layout.seek) {
            TouchTarget::Seek
        } else if over(self.layout.volume_value) || over(self.layout.mute) {
            TouchTarget::Volume
        } else if over(self.layout.controls) {
            TouchTarget::Player
        } else {
            TouchTarget::Local
        }
    }

    pub fn pixels(&self) -> &[u32] {
        &self.pixels
    }

    pub fn new(geometry: PanelGeometry) -> Self {
        Self {
            pixels: vec![0; geometry.width as usize * geometry.height as usize],
            layout: LayoutBounds::default(),
            cursor: mouse::Cursor::Unavailable,
            clip_mask: tiny_skia::Mask::new(geometry.width, geometry.height)
                .expect("clip mask matches the panel geometry"),
            viewport: iced_renderer::graphics::Viewport::with_physical_size(
                Size::new(geometry.width, geometry.height),
                geometry.scale,
            ),
        }
    }
}

// Rasterize and blit only the regions the damage set reports.
#[allow(clippy::type_complexity)]
pub fn draw(
    app: &App,
    cache: user_interface::Cache,
    renderer: &mut Renderer,
    frame: &mut FrameBuffer,
    blit: &mut dyn FnMut(&[u32], usize, usize, usize, usize),
    cursor: mouse::Cursor,
    damage: DamageSet,
) -> user_interface::Cache {
    if damage.is_empty() {
        return cache;
    }
    let geometry = app.geometry();
    let logical = geometry.logical_size();
    let mut ui = UserInterface::build(app.view(), logical, cache, renderer);
    let redraw = [iced_runtime::core::event::Event::Window(
        iced_runtime::core::window::Event::RedrawRequested(Instant::now()),
    )];
    let mut clipboard = iced_runtime::core::clipboard::Null;
    let mut messages = Vec::new();
    let _ = ui.update(&redraw, cursor, renderer, &mut clipboard, &mut messages);
    ui.draw(renderer, &Theme::Dark, &renderer::Style::default(), cursor);
    let mut current_layout = LayoutBounds::default();
    ui.operate(renderer, &mut current_layout);
    let regions = damage.regions(
        &frame.layout,
        &current_layout,
        frame.cursor,
        cursor,
        logical,
    );
    frame.layout = current_layout;
    frame.cursor = cursor;
    // Snap dirty bounds to physical pixels before rendering and compositing. Otherwise a
    // fractional scale can leave old, already-composited edge pixels inside the blit bounds.
    let physical = Size::new(geometry.width as f32, geometry.height as f32);
    let physical_regions = merge_regions(
        regions
            .into_iter()
            .map(|region| {
                let (x0, y0, x1, y1) = pixel_bounds(region, geometry);
                Rectangle::new(
                    Point::new(x0 as f32, y0 as f32),
                    Size::new((x1 - x0) as f32, (y1 - y0) as f32),
                )
                .expand(1.0) // Include antialiased border ink just outside widget bounds.
            })
            .collect(),
        physical,
    );
    let pixel_regions: Vec<_> = physical_regions
        .iter()
        .map(|region| layout_bounds(*region, physical))
        .collect();
    let regions: Vec<_> = physical_regions
        .into_iter()
        .map(|region| region * (1.0 / geometry.scale))
        .collect();
    let cache = ui.into_cache();
    if regions.is_empty() {
        return cache;
    }

    let mut pixmap = tiny_skia::PixmapMut::from_bytes(
        bytemuck::cast_slice_mut(&mut frame.pixels),
        geometry.width,
        geometry.height,
    )
    .expect("offscreen pixel map matches the panel geometry");
    renderer.draw(
        &mut pixmap,
        &mut frame.clip_mask,
        &frame.viewport,
        &regions,
        Color::TRANSPARENT,
    );

    for &(x0, y0, x1, y1) in &pixel_regions {
        composite_region(
            &mut frame.pixels,
            (x0, y0, x1, y1),
            geometry,
            &app.background,
        );
        blit(&frame.pixels, x0, y0, x1, y1);
    }
    cache
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn player_names_distinguish_instances_only_when_needed() {
        let players = [
            "org.mpris.MediaPlayer2.firefox.instance_1_25".to_owned(),
            "org.mpris.MediaPlayer2.firefox.instance_2_10".to_owned(),
            "org.mpris.MediaPlayer2.sonora".to_owned(),
        ];
        assert_eq!(player_label(&players[0], &players, 230.0), "Firefox #1");
        assert_eq!(player_label(&players[1], &players, 230.0), "Firefox #2");
        assert_eq!(player_label(&players[2], &players, 230.0), "Sonora");
        assert_eq!(player_label(&players[1], &players[1..], 230.0), "Firefox");
    }
}
