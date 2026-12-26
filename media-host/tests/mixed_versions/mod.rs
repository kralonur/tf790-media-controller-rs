//! Run a real host and panel, either of which can be an earlier build.

use std::{io::Write, os::unix::fs::FileExt};

use super::*;

// Read the middle of the cover, not a whole 1600×600 frame on every attempt. The panel may be
// part way through rewriting the PPM, and JPEG can shift the colour by a few levels.
fn cover(path: &Path) -> Option<[u8; 3]> {
    const HEADER: &[u8] = b"P6\n1600 600\n255\n";
    let file = fs::File::open(path).ok()?;
    let mut pixel = [0; 3];
    file.read_exact_at(&mut pixel, HEADER.len() as u64 + (250 * 1600 + 200) * 3)
        .ok()?;
    Some(pixel)
}

async fn expect_cover(path: &Path, colour: [u8; 3], stage: &str) -> Result<()> {
    timeout(LINK_LOSS_DEADLINE, async {
        while !cover(path)
            .is_some_and(|pixel| pixel.iter().zip(colour).all(|(a, b)| a.abs_diff(b) < 6))
        {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .with_context(|| format!("{stage}: expected {colour:?}, saw {:?}", cover(path)))
}

#[tokio::test]
#[ignore = "build media-controller first; see docs/development.md for testing earlier versions"]
async fn playback_survives_skips_and_restart() -> Result<()> {
    let current = Path::new(env!("CARGO_BIN_EXE_media-host"));
    let host = std::env::var_os("TF790_TEST_HOST")
        .map(PathBuf::from)
        .unwrap_or_else(|| current.to_owned());
    let panel = std::env::var_os("TF790_TEST_PANEL")
        .map(PathBuf::from)
        .unwrap_or_else(|| current.with_file_name("tf790-media-controller"));
    let directory = std::env::temp_dir().join(format!("tf790-e2e-mixed-{}", std::process::id()));
    fs::create_dir(&directory)?;
    let mut processes = Processes {
        children: Vec::new(),
        directory: directory.clone(),
    };
    let (dbus, bus) = start_bus()?;
    processes.children.push(dbus);

    // Only the first two songs repeat. Neither a late cover nor the last frame on disk can pass
    // for the one we expect after skipping, on the following track, or after restarting the host.
    let songs = [
        ("Red", [200, 40, 40]),
        ("Green", [40, 180, 60]),
        ("Blue", [50, 60, 210]),
        ("Yellow", [200, 180, 40]),
        ("Purple", [170, 40, 170]),
    ];
    let mut seed = 1_u32;
    for (name, colour) in songs {
        // Noise around the centre makes JPEG smaller, so a host that supports both will choose
        // it unless the panel is too old. A lyrics message would also disconnect an old panel.
        let picture = image::RgbImage::from_fn(372, 372, |x, y| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            if x.abs_diff(186) < 80 && y.abs_diff(186) < 80 {
                image::Rgb(colour)
            } else {
                image::Rgb([(seed >> 24) as u8, (seed >> 16) as u8, 90])
            }
        });
        picture.save(directory.join(format!("{name}.png")))?;
        fs::write(
            directory.join(format!("{name}.lrc")),
            "[00:01.00]One\n[00:50.00]Two\n",
        )?;
    }
    let playing = Arc::new(AtomicBool::new(true));
    let mock = zbus::connection::Builder::address(bus.as_str())
        .name(PLAYER_ID)
        .serve_at(
            "/org/mpris/MediaPlayer2",
            TestPlayer {
                playing: Arc::clone(&playing),
                repeat: "None".into(),
                ..TestPlayer::default()
            },
        )
        .build()
        .await?;
    let interface = mock
        .object_server()
        .interface::<_, TestPlayer>("/org/mpris/MediaPlayer2")
        .await?;
    let play = async |index: usize| -> Result<()> {
        let name = songs[index].0;
        let mut player = interface.get_mut().await;
        player.artist = name;
        let base = format!("file://{}/{name}", directory.display());
        *player.art_url.lock().expect("no test thread panicked") = format!("{base}.png");
        *player.url.lock().expect("no test thread panicked") = format!("{base}.flac");
        player.metadata_changed(interface.signal_emitter()).await?;
        Ok(())
    };
    play(0).await?;

    let address = UdpSocket::bind("127.0.0.1:0")?.local_addr()?;
    let start = || start_host_binary(&host, &directory, &bus, address, &[]);
    let host_index = processes.children.len();
    processes.children.push(start()?);
    let config = client_config(&directory, address)?;
    let fingerprint: String = config
        .certificate_sha256
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let output = directory.join("panel.ppm");
    let mut panel = Command::new(&panel)
        .arg("--watch")
        .arg(&output)
        .env_clear()
        .env("LANG", "C.UTF-8")
        .env("TF790_HOST", format!("quic://{address}"))
        .env("TF790_FIND_HOST", "0")
        .env("TF790_TOKEN", config.token)
        .env("TF790_QUIC_CERT_SHA256", fingerprint)
        .stdin(Stdio::piped())
        .spawn()
        .with_context(|| format!("cannot start panel {}", panel.display()))?;
    let mut controls = panel.stdin.take().context("panel stdin unavailable")?;
    processes.children.push(panel);

    expect_cover(&output, songs[0].1, "first track").await?;
    play(1).await?;
    expect_cover(&output, songs[1].1, "second track").await?;
    for n in 0..60 {
        play(n % 2).await?;
        tokio::time::sleep(Duration::from_millis(15)).await;
    }
    play(2).await?;
    expect_cover(&output, songs[2].1, "after skipping").await?;
    play(3).await?;
    expect_cover(&output, songs[3].1, "following track").await?;

    let host = &mut processes.children[host_index];
    assert!(
        Command::new("kill")
            .arg(host.id().to_string())
            .status()?
            .success()
    );
    timeout(DEADLINE, async {
        while host.try_wait()?.is_none() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        anyhow::Ok(())
    })
    .await
    .context("host did not stop")??;
    play(4).await?;
    *host = start()?;
    expect_cover(&output, songs[4].1, "after restart").await?;
    writeln!(controls, "toggle")?;
    timeout(DEADLINE, async {
        while playing.load(Ordering::Relaxed) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .context("the reconnected panel could not pause the player")
}
