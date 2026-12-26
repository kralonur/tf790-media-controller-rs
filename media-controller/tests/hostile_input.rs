//! Whatever a web page calls its music must not stop the panel, or leave remains on it.
//!
//! Titles come from any page that plays audio, and lyrics from files and the internet. A panic would
//! come back at every restart until the launcher gives up. `ROUNDS=800 cargo test --release` makes a
//! longer run. A failure names the round, and `FIRST` starts there: it always does the same.

use std::time::{Duration, Instant};

use iced_renderer::Renderer;
use iced_runtime::{
    core::{Font, Pixels, mouse},
    user_interface,
};
use media_controller::app::{
    App, ClockSettings, DamageSet, FrameBuffer, Message, PanelGeometry, TransportMode, draw,
    message_damage,
};
use media_protocol::{HostClock, LyricLine, PlayerSnapshot, Repeat, StateSnapshot};

struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 16
    }

    fn below(&mut self, limit: usize) -> usize {
        (self.next() % limit as u64) as usize
    }

    fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }

    fn pick<T: Clone>(&mut self, choices: &[T]) -> T {
        choices[self.below(choices.len())].clone()
    }

    fn number(&mut self) -> i64 {
        let usual = self.below(600_000_000) as i64;
        self.pick(&[usual, usual, usual, 0, 1, -1, i64::MIN, i64::MAX])
    }

    fn text(&mut self) -> String {
        const PIECES: [&str; 34] = [
            "",
            " ",
            "word",
            "A",
            "Ünïcödé",
            "東京",
            "بلد",
            "שלום",
            "ไทย",
            "हिन्दी",
            "한국어",
            "\u{202e}",
            "\u{202b}",
            "\u{2066}",
            "\u{200d}",
            "\u{200b}",
            "\u{feff}",
            "\u{ad}",
            "\u{fdfd}",
            "e\u{301}\u{301}\u{301}\u{301}",
            "👨\u{200d}👩\u{200d}👧",
            "🇩🇪🇩",
            "👍🏽",
            "\u{fe0f}",
            "\n",
            "\r\n",
            "\t",
            "\0",
            "\u{1b}[31m",
            "\u{2028}",
            "\u{ffff}",
            "\u{f049d}",
            "\u{e0041}\u{e007f}",
            "𒐫",
        ];
        let mut text = String::new();
        let length = self.pick(&[0, 1, 2, 5, 20, 200]);
        for _ in 0..length {
            if self.chance(30) {
                let any = self.below(0x11_0000) as u32;
                text.extend(char::from_u32(any));
            } else {
                let piece = self.pick(&PIECES);
                let times = self.pick(&[1, 1, 1, 1, 1, 12]);
                text.push_str(&piece.repeat(times));
            }
            if self.chance(30) {
                text.push(' ');
            }
        }
        text
    }

    fn state(&mut self) -> StateSnapshot {
        let player = self.chance(90).then(|| PlayerSnapshot {
            // D-Bus allows little in a name.
            id: format!(
                "org.mpris.MediaPlayer2.{}",
                "_long-Name9".repeat(self.pick(&[0, 1, 1, 20]))
            ),
            status: self
                .pick(&["Playing", "Paused", "Stopped", "", "\u{202e}?"])
                .into(),
            title: self.text(),
            artist: self.text(),
            album: self.chance(50).then(|| self.text()),
            art_url: self.chance(50).then(|| self.text()),
            track_id: self.chance(50).then(|| self.text()),
            duration_us: self.chance(80).then(|| self.number()),
            position_us: self.chance(80).then(|| self.number()),
            can_seek: self.chance(80),
            can_next: self.chance(50),
            can_previous: self.chance(50),
            shuffle: self.pick(&[None, Some(false), Some(true)]),
            repeat: self.pick(&[
                None,
                Some(Repeat::Off),
                Some(Repeat::Track),
                Some(Repeat::Playlist),
            ]),
        });
        let count = self.below(4);
        StateSnapshot {
            players: player
                .iter()
                .map(|player| player.id.clone())
                .chain((0..count).map(|index| format!("player.{index}")))
                .collect(),
            player,
            volume: self.pick(&[0, 1, 50, 100, 101, 153, u32::MAX]),
            muted: self.chance(30),
            volume_available: self.chance(80),
            position_sync: self.chance(50),
            clock: self.chance(80).then(|| HostClock {
                unix_ms: self.pick(&[
                    1_798_230_360_000,
                    0,
                    -1,
                    i64::MIN,
                    i64::MAX,
                    253_402_300_800_000,
                ]),
                utc_offset_s: self.pick(&[0, 3600, -43_200, 20_700, i32::MIN, i32::MAX]),
            }),
        }
    }

    fn lyrics(&mut self) -> Vec<LyricLine> {
        // The host sorts them, but the panel should not depend on it.
        (0..self.below(12))
            .map(|index| LyricLine {
                at_ms: if self.chance(80) {
                    index as u32 * 4_000
                } else {
                    self.pick(&[0, u32::MAX])
                },
                text: self.text(),
            })
            .collect()
    }
}

// Smooth edges are rounded a little differently when only a part of them is drawn.
fn visibly_different(left: u32, right: u32) -> bool {
    left.to_ne_bytes()
        .iter()
        .zip(right.to_ne_bytes())
        .any(|(left, right)| left.abs_diff(right) > 3)
}

#[test]
fn nothing_a_player_says_breaks_the_panel() -> Result<(), Box<dyn std::error::Error>> {
    let rounds = std::env::var("ROUNDS")
        .ok()
        .map_or(Ok(25), |rounds| rounds.parse())?;
    let first = std::env::var("FIRST")
        .ok()
        .map_or(Ok(0), |first| first.parse::<u64>())?;
    media_controller::app::load_fonts(None)?;
    let geometry = PanelGeometry::new(1600, 600);
    let mut renderer = Renderer::new(Font::with_name("Fira Sans"), Pixels(28.0));
    for round in first..first + rounds {
        // Shown only if the test fails; the last line names the round.
        println!("round {round}");
        let mut random = Random((round + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let mut app = App::new(geometry, TransportMode::Wifi, [true, true], 70, true).with_clock(
            ClockSettings {
                after: Some(Duration::from_secs(60)),
                twelve_hours: random.chance(50),
            },
        );
        let mut now = Instant::now();
        let mut frame = FrameBuffer::new(geometry);
        let mut cache = Some(user_interface::Cache::new());
        let mut paint = |app: &App, frame: &mut FrameBuffer, damage| {
            let old = cache.take().unwrap_or_default();
            cache = Some(draw(
                app,
                old,
                &mut renderer,
                frame,
                &mut |_, _, _, _, _| {},
                mouse::Cursor::Unavailable,
                damage,
            ));
        };
        app.apply_state(random.state());
        paint(&app, &mut frame, DamageSet::full());
        for step in 0..6 {
            let action = random.below(8);
            let mut name = ["state", "state", "lyrics", "error", "connected", "wake"]
                .get(action)
                .map_or(String::new(), |name| (*name).to_owned());
            let mut damage = match action {
                0 | 1 => app.apply_state(random.state()),
                2 => app.apply_lyrics(random.lyrics()),
                3 => app.set_error(random.chance(70).then(|| random.text())),
                4 => app.set_connected(false),
                5 => app.wake(now),
                _ => {
                    let message = random.pick(&[
                        Message::ToggleLyrics,
                        Message::ToggleSettings,
                        Message::SelectNextPlayer,
                        Message::Shuffle,
                        Message::Repeat,
                        Message::PlayPause,
                        Message::Mute,
                        Message::Next,
                        Message::BrightnessChanged(0),
                        Message::SelectTransport(TransportMode::Usb),
                        Message::SeekChanged(1000),
                        Message::SeekReleased,
                        Message::VolumeChanged(100),
                        Message::VolumeReleased,
                    ]);
                    let damage = message_damage(std::slice::from_ref(&message));
                    name = format!("{message:?}");
                    app.handle(message);
                    damage
                }
            };
            now += Duration::from_millis(random.pick(&[0, 40, 4_000, 90_000, 86_400_000]));
            damage.merge(app.advance(now));
            let _ = app.next_lyric_at(now);
            paint(&app, &mut frame, damage);
            let incremental = frame.pixels().to_vec();
            paint(&app, &mut frame, DamageSet::full());
            // While music plays, the position moves on between the two.
            if app.is_playing() {
                continue;
            }
            let remains: Vec<_> = (0..incremental.len())
                .filter(|&at| visibly_different(incremental[at], frame.pixels()[at]))
                .map(|at| (at % 1600, at / 1600))
                .collect();
            let columns = remains.iter().map(|(x, _)| *x);
            let rows = remains.iter().map(|(_, y)| *y);
            let area = (
                columns.clone().min(),
                rows.clone().min(),
                columns.max(),
                rows.max(),
            );
            assert!(
                remains.is_empty(),
                "round {round}, step {step}: {name} left remains on the panel at {area:?}"
            );
        }
    }
    Ok(())
}
