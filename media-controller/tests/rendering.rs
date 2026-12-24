//! Black-box rendering checks: incremental updates must match a full panel repaint.

use std::io;

use iced_renderer::Renderer;
use iced_runtime::{
    core::{Font, Pixels, Point, mouse},
    user_interface,
};
use media_controller::app::{
    App, DamageSet, FrameBuffer, Message, PanelGeometry, TransportMode, draw,
};
use media_protocol::{PlayerSnapshot, StateSnapshot};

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
        }),
        players: vec!["test.player".into()],
        volume: 50,
        muted: false,
        volume_available: true,
        position_sync: false,
    }
}

// Damage mistakes leave permanent stale pixels on fb0. Exercise actual rendering at fractional
// scales, footer-induced layout moves, reconnection and settings, rather than private bit masks.
#[test]
fn incremental_frames_match_full_repaints() -> Result<(), Box<dyn std::error::Error>> {
    media_controller::app::load_fonts()?;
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
        state.volume = 75;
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
    media_controller::app::load_fonts()?;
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

// TinySkia RGBA and framebuffer BGRA must not swap artwork's red and blue channels.
#[test]
fn panel_artwork_preserves_rgb_channels() -> Result<(), Box<dyn std::error::Error>> {
    media_controller::app::load_fonts()?;
    let mut app = App::new(
        PanelGeometry::new(1600, 600),
        TransportMode::Wifi,
        [true, true],
        70,
        true,
    );
    app.apply_state(snapshot());
    let image = image::RgbaImage::from_pixel(32, 32, image::Rgba([220, 30, 40, 255]));
    let mut bytes = std::io::Cursor::new(Vec::new());
    image.write_to(&mut bytes, image::ImageFormat::Png)?;
    app.apply_artwork("test.player:cover", Some(bytes.get_ref()));
    let mut renderer = Renderer::new(Font::with_name("Fira Sans"), Pixels(28.0));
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
    assert_eq!(frame.pixels()[250 * 1600 + 200], 0xffdc_1e28);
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
