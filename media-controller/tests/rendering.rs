//! Black-box rendering checks: incremental updates must match a full panel repaint.

use std::{
    io,
    time::{Duration, Instant},
};

use iced_renderer::Renderer;
use iced_runtime::{
    core::{Font, Pixels, Point, mouse},
    user_interface,
};
use media_controller::app::{
    App, ClockSettings, DamageSet, FirmwareScreen, FrameBuffer, Message, PanelGeometry,
    TransportMode, draw,
};
use media_protocol::{HostClock, LyricLine, PlayerSnapshot, Repeat, StateSnapshot};

fn snapshot() -> StateSnapshot {
    StateSnapshot {
        player: Some(PlayerSnapshot {
            id: "test.player".into(),
            status: "Paused".into(),
            title: "Test track".into(),
            artist: "Test artist".into(),
            album: None,
            art_url: Some("cover".into()),
            track_id: Some("/test/track".into()),
            duration_us: Some(210_000_000),
            position_us: Some(42_000_000),
            can_seek: true,
            can_next: true,
            can_previous: true,
            shuffle: Some(true),
            repeat: Some(Repeat::Off),
        }),
        players: vec!["test.player".into()],
        volume: 50,
        muted: false,
        volume_available: true,
        position_sync: false,
        clock: None,
    }
}

// One line every ten seconds.
fn lyrics(lines: &[&str]) -> Vec<LyricLine> {
    lines
        .iter()
        .zip(0..)
        .map(|(text, index)| LyricLine {
            at_ms: index * 10_000,
            text: (*text).to_owned(),
        })
        .collect()
}

// Damage mistakes leave permanent stale pixels on fb0. Exercise actual rendering at fractional
// scales, footer-induced layout moves, reconnection and settings, rather than private bit masks.
#[test]
fn incremental_frames_match_full_repaints() -> Result<(), Box<dyn std::error::Error>> {
    media_controller::app::load_fonts(None)?;
    for geometry in [
        PanelGeometry::new(1600, 600),
        PanelGeometry::new(1000, 375),
        PanelGeometry::new(1920, 800),
    ] {
        let mut app = App::new(geometry, TransportMode::Wifi, [true, true], 70, true);
        let mut state = snapshot();
        app.apply_state(state.clone());
        let mut renderer = Renderer::new(Font::with_name("Fira Sans"), Pixels(28.0));
        let mut frame = FrameBuffer::new(geometry);
        let mut cache = user_interface::Cache::new();
        let mut step = 0;
        let mut verify = |app: &App, damage| {
            step += 1;
            cache = draw(
                app,
                std::mem::replace(&mut cache, user_interface::Cache::new()),
                &mut renderer,
                &mut frame,
                &mut |_, _, _, _, _| {},
                mouse::Cursor::Unavailable,
                damage,
            );
            let incremental = frame.pixels().to_vec();
            cache = draw(
                app,
                std::mem::replace(&mut cache, user_interface::Cache::new()),
                &mut renderer,
                &mut frame,
                &mut |_, _, _, _, _| {},
                mouse::Cursor::Unavailable,
                DamageSet::full(),
            );
            let different = incremental
                .iter()
                .zip(frame.pixels())
                .filter(|(a, b)| a != b)
                .count();
            let positions: Vec<_> = incremental
                .iter()
                .zip(frame.pixels())
                .enumerate()
                .filter(|(_, (a, b))| a != b)
                .take(4)
                .map(|(i, (a, b))| {
                    (
                        i % geometry.width as usize,
                        i / geometry.width as usize,
                        format!("{a:08x}"),
                        format!("{b:08x}"),
                    )
                })
                .collect();
            assert_eq!(
                different, 0,
                "incremental redraw differs at {geometry:?}, step {step}: {positions:?}"
            );
        };
        verify(&app, DamageSet::full());
        // A different destination needs a fresh label even if the count and current track stay put.
        state.players.push("org.mpris.MediaPlayer2.sonora".into());
        let damage = app.apply_state(state.clone());
        verify(&app, damage);
        state.players[1] = format!("org.mpris.MediaPlayer2.{}", "W".repeat(200));
        let damage = app.apply_state(state.clone());
        verify(&app, damage);
        state.players.push("org.mpris.MediaPlayer2.firefox".into());
        let damage = app.apply_state(state.clone());
        verify(&app, damage);
        let open = Message::PlayerPage(Some(0));
        let damage = media_controller::app::message_damage(std::slice::from_ref(&open));
        assert!(app.handle(open).is_none());
        verify(&app, damage);
        // Losing a player dismisses the menu and restores the cover.
        state.players.pop();
        let damage = app.apply_state(state.clone());
        verify(&app, damage);
        assert!(
            app.handle(Message::SelectPlayer(state.players[1].clone()))
                .is_none()
        );
        state.players.pop();
        let damage = app.apply_state(state.clone());
        verify(&app, damage);
        // A paused position cannot advance by itself, even within our allowance for clock drift.
        if let Some(player) = state.player.as_mut() {
            player.position_us = Some(43_000_000);
        }
        let damage = app.apply_state(state.clone());
        verify(&app, damage);
        // Lyrics come and go, their lines change with the position, and the options with the player.
        let damage = app.apply_lyrics(lyrics(&["One", &"Many words ".repeat(20), "Three", ""]));
        verify(&app, damage);
        let damage = media_controller::app::message_damage(&[Message::ToggleLyrics]);
        app.handle(Message::ToggleLyrics);
        verify(&app, damage);
        for second in [0, 11, 21, 31, 1] {
            if let Some(player) = state.player.as_mut() {
                player.position_us = Some(second * 1_000_000);
                player.shuffle = player.shuffle.map(|on| !on);
                player.repeat = (second != 21).then_some(Repeat::Track);
            }
            let damage = app.apply_state(state.clone());
            verify(&app, damage);
        }
        if let Some(player) = state.player.as_mut() {
            player.title = "Another track, without lyrics".into();
        }
        let damage = app.apply_state(state.clone());
        verify(&app, damage);
        // The clock replaces everything, changes every minute, and gives everything back.
        app = app.with_clock(ClockSettings {
            after: Some(Duration::from_secs(60)),
            twelve_hours: geometry.width == 1000,
        });
        state.clock = Some(HostClock {
            unix_ms: 1_798_230_360_000,
            utc_offset_s: 0,
        });
        let damage = app.apply_state(state.clone());
        verify(&app, damage);
        let now = Instant::now();
        for minutes in [1, 2, 3] {
            let damage = app.advance(now + Duration::from_secs(minutes * 60));
            assert!(app.is_clock() && !damage.is_empty());
            verify(&app, damage);
        }
        let damage = app.set_connected(false);
        verify(&app, damage);
        let damage = app.apply_state(state.clone());
        verify(&app, damage);
        assert!(app.is_clock(), "reconnecting to a paused player is no news");
        for screen in [
            FirmwareScreen::Confirm("0123456789abcdef".into()),
            FirmwareScreen::Writing,
            FirmwareScreen::Failed,
            FirmwareScreen::Stopped("Previous firmware restored".into()),
            FirmwareScreen::Verified,
        ] {
            let damage = app.set_firmware_screen(Some(screen));
            assert!(!app.is_clock());
            verify(&app, damage);
        }
        let damage = app.set_firmware_screen(None);
        assert!(app.is_clock());
        verify(&app, damage);
        let damage = app.wake(Instant::now());
        verify(&app, damage);
        state.volume = 75;
        let damage = app.apply_state(state.clone());
        verify(&app, damage);
        // The PC rounds 76 back to 75, so the acknowledgement changes no field of the snapshot.
        app.handle(Message::VolumeChanged(76));
        app.handle(Message::VolumeReleased);
        verify(&app, DamageSet::full());
        let damage = app.apply_state(state.clone());
        verify(&app, damage);
        let damage = app.set_error(Some(
            "A rejected control command should not disconnect playback".into(),
        ));
        verify(&app, damage);
        let damage = app.apply_state(state.clone());
        verify(&app, damage);
        let damage = app.set_connected(false);
        verify(&app, damage);
        let damage = app.apply_state(state.clone());
        verify(&app, damage);
        state.volume_available = false;
        let damage = app.apply_state(state);
        verify(&app, damage);
        for message in [
            Message::ToggleSettings,
            Message::SetClockMinutes(0),
            Message::SetClockMinutes(10),
            Message::ToggleSettings,
            Message::SelectTransport(TransportMode::Usb),
        ] {
            let damage = media_controller::app::message_damage(std::slice::from_ref(&message));
            app.handle(message);
            verify(&app, damage);
        }
    }
    Ok(())
}

// A finger rarely stays inside a 32-pixel slider while dragging it. The slider keeps following the
// finger, so its repaint must not depend on what the finger happens to be over.
#[test]
fn sliders_repaint_when_the_finger_drifts_off() -> Result<(), Box<dyn std::error::Error>> {
    media_controller::app::load_fonts(None)?;
    let geometry = PanelGeometry::new(1600, 600);
    let mut app = App::new(geometry, TransportMode::Wifi, [true, true], 70, true);
    app.apply_state(snapshot());
    let mut renderer = Renderer::new(Font::with_name("Fira Sans"), Pixels(28.0));
    let mut frame = FrameBuffer::new(geometry);
    // Over the header, away from every slider.
    let cursor = mouse::Cursor::Available(Point::new(800.0, 40.0));
    let mut paint = |app: &App, damage| {
        let _ = draw(
            app,
            user_interface::Cache::new(),
            &mut renderer,
            &mut frame,
            &mut |_, _, _, _, _| {},
            cursor,
            damage,
        );
        frame.pixels().to_vec()
    };
    paint(&app, DamageSet::full());
    for message in [
        Message::SeekChanged(900),
        Message::VolumeChanged(10),
        Message::ToggleSettings,
        Message::BrightnessChanged(20),
    ] {
        let mut damage = media_controller::app::message_damage(std::slice::from_ref(&message));
        damage.merge(media_controller::app::input_damage());
        let name = format!("{message:?}");
        app.handle(message);
        let incremental = paint(&app, damage);
        assert!(
            incremental == paint(&app, DamageSet::full()),
            "{name} left stale pixels"
        );
    }
    Ok(())
}

fn panel_pixels(app: &App) -> Vec<u32> {
    let mut frame = FrameBuffer::new(app.geometry());
    draw(
        app,
        user_interface::Cache::new(),
        &mut Renderer::new(Font::with_name("Fira Sans"), Pixels(28.0)),
        &mut frame,
        &mut |_, _, _, _, _| {},
        mouse::Cursor::Unavailable,
        DamageSet::full(),
    );
    frame.pixels().to_vec()
}

#[test]
fn reconnect_forgets_lyrics_but_not_the_open_view() -> Result<(), Box<dyn std::error::Error>> {
    media_controller::app::load_fonts(None)?;
    let geometry = PanelGeometry::new(1000, 375);
    let mut app = App::new(geometry, TransportMode::Wifi, [true, true], 70, true);
    app.apply_state(snapshot());
    let plain = panel_pixels(&app);
    app.apply_lyrics(lyrics(&["Old line"]));
    app.handle(Message::ToggleLyrics);
    let open = panel_pixels(&app);
    assert!(open != plain);
    app.apply_state(snapshot());
    assert!(panel_pixels(&app) == open, "ordinary update lost lyrics");
    app.set_connected(false);
    let offline = panel_pixels(&app);
    app.apply_state(snapshot());
    assert!(panel_pixels(&app) == plain, "stale lyrics or button");
    app.set_connected(false);
    assert!(panel_pixels(&app) != offline, "offline view lost lyrics");
    app.apply_state(snapshot());
    app.apply_lyrics(lyrics(&["Old line"]));
    assert!(panel_pixels(&app) == open, "lyrics preference lost");
    Ok(())
}

#[test]
fn reconnect_can_refresh_or_clear_the_same_cover() -> Result<(), Box<dyn std::error::Error>> {
    media_controller::app::load_fonts(None)?;
    let geometry = PanelGeometry::new(1000, 375);
    let mut app = App::new(geometry, TransportMode::Wifi, [true, true], 70, true);
    app.apply_state(snapshot());
    let plain = panel_pixels(&app);
    let key = "test.player:cover";
    let cover = |colour| -> image::ImageResult<Vec<u8>> {
        let mut bytes = io::Cursor::new(Vec::new());
        image::RgbImage::from_pixel(32, 32, image::Rgb(colour))
            .write_to(&mut bytes, image::ImageFormat::Png)?;
        Ok(bytes.into_inner())
    };
    let red = cover([220, 30, 40])?;
    let blue = cover([40, 30, 220])?;
    app.apply_artwork(key, Some(&red));
    let original = panel_pixels(&app);
    assert!(original != plain);
    assert!(app.apply_artwork(key, Some(&red)).is_empty());
    app.set_connected(false);
    app.apply_state(snapshot());
    assert!(panel_pixels(&app) == original, "placeholder flashed");
    app.apply_artwork(key, Some(&[]));
    assert!(panel_pixels(&app) == plain, "empty frame ignored");

    app.apply_artwork(key, Some(&red));
    app.set_connected(false);
    assert!(
        app.expected_artwork_key().is_none(),
        "still matching stale state"
    );
    app.apply_state(snapshot());
    app.apply_artwork(key, Some(&blue));
    let refreshed = panel_pixels(&app);
    assert!(
        refreshed != original && refreshed != plain,
        "cover not replaced"
    );
    Ok(())
}

// TinySkia RGBA and framebuffer BGRA must not swap artwork's red and blue channels.
#[test]
fn panel_artwork_preserves_rgb_channels() -> Result<(), Box<dyn std::error::Error>> {
    media_controller::app::load_fonts(None)?;
    let mut app = App::new(
        PanelGeometry::new(1600, 600),
        TransportMode::Wifi,
        [true, true],
        70,
        true,
    );
    app.apply_state(snapshot());
    let mut renderer = Renderer::new(Font::with_name("Fira Sans"), Pixels(28.0));
    // The host sends photos as JPEG, and everything else as PNG.
    for (format, colour) in [
        (image::ImageFormat::Png, [220, 30, 40]),
        (image::ImageFormat::Jpeg, [40, 30, 220]),
    ] {
        let image = image::RgbImage::from_pixel(32, 32, image::Rgb(colour));
        let mut bytes = std::io::Cursor::new(Vec::new());
        image.write_to(&mut bytes, format)?;
        // Artwork that is already on the panel is not decoded again.
        app.clear_artwork();
        app.apply_artwork("test.player:cover", Some(bytes.get_ref()));
        let mut frame = FrameBuffer::new(app.geometry());
        let _ = draw(
            &app,
            user_interface::Cache::new(),
            &mut renderer,
            &mut frame,
            &mut |_, _, _, _, _| {},
            mouse::Cursor::Unavailable,
            DamageSet::full(),
        );
        let [_, red, green, blue] = frame.pixels()[250 * 1600 + 200].to_be_bytes();
        for (shown, sent) in [red, green, blue].into_iter().zip(colour) {
            assert!(
                shown.abs_diff(sent) <= 3,
                "{format:?}: {red}, {green}, {blue} instead of {colour:?}"
            );
        }
    }
    Ok(())
}

#[test]
fn empty_player_list_and_unknown_duration_are_usable() -> io::Result<()> {
    let mut app = App::new(
        PanelGeometry::new(1600, 600),
        TransportMode::Wifi,
        [false, false],
        70,
        false,
    );
    let mut state = snapshot();
    state.players.clear();
    if let Some(player) = state.player.as_mut() {
        player.duration_us = None;
    }
    app.apply_state(state);
    assert!(app.handle(Message::SelectNextPlayer).is_none());
    assert_eq!(app.position_us_at(std::time::Instant::now()), 42_000_000);
    Ok(())
}

// A title that wraps pushes the play controls and the seek bar out of the panel. Capital Ws are the
// widest Latin letters, the spaces give them places to wrap, and a tag may contain a line break.
#[test]
fn long_metadata_leaves_the_controls_alone() -> Result<(), Box<dyn std::error::Error>> {
    media_controller::app::load_fonts(None)?;
    let geometry = PanelGeometry::new(1600, 600);
    let render = |text: &str| -> Result<Vec<u32>, Box<dyn std::error::Error>> {
        let mut state = snapshot();
        let player = state.player.as_mut().ok_or("the snapshot has a player")?;
        player.title = text.into();
        player.artist = text.into();
        player.album = Some(text.into());
        let mut app = App::new(geometry, TransportMode::Wifi, [true, true], 70, true);
        app.apply_state(state);
        let mut frame = FrameBuffer::new(geometry);
        draw(
            &app,
            user_interface::Cache::new(),
            &mut Renderer::new(Font::with_name("Fira Sans"), Pixels(28.0)),
            &mut frame,
            &mut |_, _, _, _, _| {},
            mouse::Cursor::Unavailable,
            DamageSet::full(),
        );
        // Everything from the top of the play controls down.
        Ok(frame.pixels()[285 * 1600..].to_vec())
    };
    let short = render("Short")?;
    assert!(
        render(&"WWWW ".repeat(60))? == short,
        "a wide title moved them"
    );
    assert!(render("Two\nlines")? == short, "a line break moved them");
    // Lyrics take the place of the metadata, so the same limit applies to them.
    let render = |text: &str| {
        let mut app = App::new(geometry, TransportMode::Wifi, [true, true], 70, true);
        app.apply_state(snapshot());
        app.apply_lyrics(lyrics(&[text; 9]));
        app.handle(Message::ToggleLyrics);
        let mut frame = FrameBuffer::new(geometry);
        draw(
            &app,
            user_interface::Cache::new(),
            &mut Renderer::new(Font::with_name("Fira Sans"), Pixels(28.0)),
            &mut frame,
            &mut |_, _, _, _, _| {},
            mouse::Cursor::Unavailable,
            DamageSet::full(),
        );
        frame.pixels()[285 * 1600..].to_vec()
    };
    assert!(
        render(&"WWWW ".repeat(60)) == render("Short"),
        "wide lyrics moved them"
    );
    Ok(())
}

// The panel is a clock only while nobody needs the player, and never without the host's time.
#[test]
fn clock_appears_when_idle_and_leaves_for_music() {
    let app = || {
        App::new(
            PanelGeometry::new(1600, 600),
            TransportMode::Wifi,
            [true, true],
            70,
            true,
        )
    };
    let start = Instant::now();
    let at = |seconds| start + Duration::from_secs(seconds);
    let mut state = snapshot();

    let mut timeless = app();
    timeless.apply_state(state.clone());
    timeless.advance(at(3600));
    assert!(!timeless.is_clock(), "the time is unknown");

    let mut app = app();
    state.clock = Some(HostClock {
        unix_ms: 0,
        utc_offset_s: 0,
    });
    let play = |state: &mut StateSnapshot, status: &str| {
        if let Some(player) = state.player.as_mut() {
            player.status = status.into();
        }
    };
    play(&mut state, "Playing");
    app.apply_state(state.clone());
    app.advance(at(3600));
    assert!(!app.is_clock(), "music is playing");
    play(&mut state, "Paused");
    app.apply_state(state.clone());
    app.wake(at(3600));
    app.advance(at(3890));
    assert!(!app.is_clock(), "paused for less than five minutes");
    app.advance(at(3910));
    assert!(app.is_clock());
    state.volume = 20;
    app.apply_state(state.clone());
    assert!(app.is_clock(), "the volume is no reason to leave");
    play(&mut state, "Playing");
    app.apply_state(state.clone());
    assert!(!app.is_clock(), "music started");

    // The link was gone for ten minutes of a long track, which is still the same afterwards.
    app.set_connected(false);
    app.advance(at(8000));
    assert!(app.is_clock(), "nothing to show without the PC");
    app.apply_state(state);
    assert!(!app.is_clock(), "the same music is still playing");

    // Even offline, the saved host time is available and the screensaver is a local choice.
    app.set_connected(false);
    assert!(app.handle(Message::SetClockMinutes(0)).is_none());
    app.wake(at(8000));
    app.advance(at(18000));
    assert!(!app.is_clock(), "Off must suppress the clock indefinitely");
    let mut idle_since = 18000;
    for minutes in [1, 5, 10, 30] {
        app.wake(at(idle_since));
        assert!(app.handle(Message::SetClockMinutes(minutes)).is_none());
        let deadline = idle_since + u64::from(minutes) * 60;
        app.advance(at(deadline - 1));
        assert!(!app.is_clock(), "too early for {minutes} minutes");
        app.advance(at(deadline));
        assert!(app.is_clock(), "no clock after {minutes} minutes");
        idle_since = deadline + 1;
    }
}

// Waiting for the next line must end at that line: too early leaves the old one on screen, and
// lines past the end of the track would be waited for in a loop.
#[test]
fn next_lyric_is_due_when_its_line_begins() -> io::Result<()> {
    let mut app = App::new(
        PanelGeometry::new(1600, 600),
        TransportMode::Wifi,
        [true, true],
        70,
        true,
    );
    let mut state = snapshot();
    let player = state
        .player
        .as_mut()
        .ok_or_else(|| io::Error::other("the snapshot has a player"))?;
    player.status = "Playing".into();
    player.position_us = Some(4_000_000);
    player.duration_us = Some(15_000_000);
    // The position counts from some moment between these two, however slow the computer is.
    let before = Instant::now();
    app.apply_state(state.clone());
    let after = Instant::now();
    app.apply_lyrics(lyrics(&["One", "Two", "After the end"]));
    let now = Instant::now();
    assert!(app.next_lyric_at(now).is_none(), "the lyrics are not shown");
    app.handle(Message::ToggleLyrics);
    let due = app
        .next_lyric_at(now)
        .ok_or_else(|| io::Error::other("the second line is due"))?;
    let six_seconds = Duration::from_secs(6);
    assert!(
        due >= before + six_seconds && due <= after + six_seconds + Duration::from_micros(1),
        "{:?}",
        due - before
    );
    assert!(app.advance(due - Duration::from_millis(20)).is_empty());
    // The panel was busy drawing when the line began. Waiting for the one after it would skip it.
    let late = due + Duration::from_millis(30);
    assert_eq!(app.next_lyric_at(late), Some(late));
    assert!(!app.advance(late).is_empty());
    assert!(
        app.next_lyric_at(due).is_none(),
        "nothing follows in this track"
    );
    Ok(())
}

// A slider can go away in the middle of a drag. Its old value must neither stick on screen nor
// become a command when the finger lifts.
#[test]
fn disabled_sliders_forget_the_drag() -> Result<(), Box<dyn std::error::Error>> {
    media_controller::app::load_fonts(None)?;
    let new_app = || {
        App::new(
            PanelGeometry::new(1000, 375),
            TransportMode::Wifi,
            [true, true],
            70,
            true,
        )
    };
    let mut app = new_app();
    app.apply_state(snapshot());
    app.handle(Message::SeekChanged(900));
    app.handle(Message::VolumeChanged(90));
    let mut state = snapshot();
    state.volume_available = false;
    state.player.as_mut().ok_or("missing player")?.can_seek = false;
    app.apply_state(state.clone());
    let mut expected = new_app();
    expected.apply_state(state);
    assert!(
        panel_pixels(&app) == panel_pixels(&expected),
        "stale preview"
    );
    assert!(app.handle(Message::SeekReleased).is_none());
    assert!(app.handle(Message::VolumeReleased).is_none());

    app.apply_state(snapshot());
    app.handle(Message::SeekChanged(900));
    app.handle(Message::VolumeChanged(90));
    assert!(app.handle(Message::SeekReleased).is_some());
    assert!(app.handle(Message::VolumeReleased).is_some());
    Ok(())
}

// Some players give every track the same object path. A seek sent just before a skip belongs to
// the previous title, even when the new player reports that exact path.
#[test]
fn a_reused_track_id_does_not_inherit_a_pending_seek() -> Result<(), Box<dyn std::error::Error>> {
    let mut app = App::new(
        PanelGeometry::new(1000, 375),
        TransportMode::Wifi,
        [true, true],
        70,
        true,
    );
    app.apply_state(snapshot());
    app.handle(Message::SeekChanged(900));
    assert!(app.handle(Message::SeekReleased).is_some());
    app.apply_state(snapshot());
    assert_eq!(
        app.position_us_at(Instant::now()),
        189_000_000,
        "old state undid the seek"
    );

    let mut next = snapshot();
    let player = next.player.as_mut().ok_or("missing player")?;
    player.title = "Another track".into();
    player.position_us = Some(0);
    next.position_sync = true;
    app.apply_state(next);
    assert_eq!(app.position_us_at(Instant::now()), 0);
    Ok(())
}

// Neither a position chosen in a track that has ended nor its name belongs to what comes after it.
#[test]
fn a_new_track_inherits_nothing() -> Result<(), Box<dyn std::error::Error>> {
    media_controller::app::load_fonts(None)?;
    let geometry = PanelGeometry::new(1600, 600);
    let app = || {
        App::new(geometry, TransportMode::Wifi, [true, true], 70, true).with_clock(ClockSettings {
            after: Some(Duration::from_secs(60)),
            twelve_hours: false,
        })
    };
    let mut used = app();
    used.apply_state(snapshot());
    used.handle(Message::SeekChanged(900));
    let mut next = snapshot();
    if let Some(player) = next.player.as_mut() {
        player.track_id = Some("/test/next".into());
    }
    used.apply_state(next);
    assert!(
        used.handle(Message::SeekReleased).is_none(),
        "seeked in the wrong track"
    );

    // The player quit while the panel was moving to the other link.
    used.handle(Message::SelectTransport(TransportMode::Usb));
    let mut nothing = snapshot();
    nothing.player = None;
    nothing.players.clear();
    nothing.clock = Some(HostClock {
        unix_ms: 1_798_230_360_000,
        utc_offset_s: 0,
    });
    let now = Instant::now();
    let clock = |mut app: App| {
        app.apply_state(nothing.clone());
        app.advance(now + Duration::from_secs(90));
        assert!(app.is_clock());
        let mut frame = FrameBuffer::new(geometry);
        draw(
            &app,
            user_interface::Cache::new(),
            &mut Renderer::new(Font::with_name("Fira Sans"), Pixels(28.0)),
            &mut frame,
            &mut |_, _, _, _, _| {},
            mouse::Cursor::Unavailable,
            DamageSet::full(),
        );
        frame.pixels().to_vec()
    };
    assert!(
        clock(used) == clock(app()),
        "the clock names a track that is gone"
    );
    Ok(())
}
