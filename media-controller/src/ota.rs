//! The installed panel is the only writer. No device path, command, or install
//! decision comes from the host. Nothing here relies on executing a program from
//! the filesystem being replaced.
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    os::{
        fd::AsRawFd,
        unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt},
    },
    time::{Duration, Instant},
};

use iced_runtime::core::{Point, mouse};
use media_client::{ClientResult, FirmwareUpdate};
use media_controller::app::{App, FirmwareGesture, FirmwareScreen};
use media_protocol::firmware::{IMAGE_SIZE, check_update};
use tokio::sync::mpsc;

use crate::{
    InputUpdate, RenderTarget,
    verify::{Aligned, CHUNK},
};

const DEVICE: &str = "/dev/mtdblock2";

fn check_layout(mtd: &str, cmdline: &str) -> io::Result<()> {
    let root = mtd.lines().any(|line| {
        line.split_whitespace()
            .eq(["mtd2:", "00c20000", "00001000", "\"rootfs\""])
    });
    if !root
        || !cmdline
            .split_whitespace()
            .any(|arg| arg == "root=/dev/mtdblock2")
    {
        return Err(io::Error::other("not the TF790 rootfs layout"));
    }
    Ok(())
}

fn device(write: bool) -> io::Result<File> {
    check_layout(
        &fs::read_to_string("/proc/mtd")?,
        &fs::read_to_string("/proc/cmdline")?,
    )?;
    let mut file = OpenOptions::new()
        .read(true)
        .write(write)
        .custom_flags(libc::O_NOFOLLOW | if write { 0 } else { libc::O_DIRECT })
        .open(DEVICE)?;
    let metadata = file.metadata()?;
    if !metadata.file_type().is_block_device()
        || metadata.rdev() != libc::makedev(31, 2) as u64
        || file.seek(SeekFrom::End(0))? != IMAGE_SIZE as u64
    {
        return Err(io::Error::other("unexpected rootfs device or size"));
    }
    const BLKROGET: libc::c_ulong = 0x125e;
    let mut read_only: libc::c_int = 1;
    // SAFETY: BLKROGET writes a single int to the supplied address.
    if unsafe { libc::ioctl(file.as_raw_fd(), BLKROGET as _, &mut read_only) } < 0 {
        return Err(io::Error::last_os_error());
    }
    if read_only != 0 {
        return Err(io::Error::other("rootfs device is read-only"));
    }
    file.rewind()?;
    Ok(file)
}

/// Run on a blocking worker only after the pinned host offers an image.
pub fn snapshot() -> io::Result<Vec<u8>> {
    let mut source = device(false)?;
    source.sync_all()?;
    let mut block = Box::new(Aligned([0; CHUNK]));
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(IMAGE_SIZE)
        .map_err(io::Error::other)?;
    for _ in 0..IMAGE_SIZE / CHUNK {
        source.read_exact(&mut block.0)?;
        bytes.extend_from_slice(&block.0);
    }
    Ok(bytes)
}

// This loop owns all input while the prompt is visible. In particular a command
// on stdin is never interpreted as a confirmation. A lost touch device cancels.
async fn ask(
    input: &mut mpsc::Receiver<InputUpdate>,
    target: &mut RenderTarget,
) -> io::Result<bool> {
    let mut gesture = FirmwareGesture::default();
    // Don't arm on a press already queued when the prompt appeared.
    let ready = Instant::now() + Duration::from_millis(300);
    while let Some(event) = input.recv().await {
        match event {
            InputUpdate::TouchFrame { x, y, pressed } => {
                let now = Instant::now();
                if now >= ready
                    && let Some(install) =
                        gesture.touch(Point::new(x as f32, y as f32), pressed, now)
                {
                    return Ok(install);
                }
            }
            InputUpdate::ScreenPowerPressed => {
                target.toggle_screen_power()?;
                break;
            }
            InputUpdate::Error(_) => break,
        }
    }
    Ok(false)
}

pub async fn prompt(
    offer: ClientResult<FirmwareUpdate>,
    app: &mut App,
    target: &mut RenderTarget,
    input: &mut mpsc::Receiver<InputUpdate>,
) -> io::Result<()> {
    let attempt = async { confirm(offer?, app, target, input).await }.await;
    if let Err(error) = attempt {
        tracing::warn!(%error, "firmware update stopped");
        if !target.screen_is_off() {
            // Playback states arriving during the update would immediately clear
            // a normal error banner. Keep this result until a fresh tap.
            let damage = app.set_firmware_screen(Some(FirmwareScreen::Stopped(error.to_string())));
            target.render(app, mouse::Cursor::Unavailable, damage)?;
            let mut down = false;
            while let Some(event) = input.recv().await {
                match event {
                    InputUpdate::TouchFrame {
                        pressed: Some(true),
                        ..
                    } => down = true,
                    InputUpdate::TouchFrame {
                        pressed: Some(false),
                        ..
                    } if down => break,
                    InputUpdate::ScreenPowerPressed => {
                        target.toggle_screen_power()?;
                        break;
                    }
                    InputUpdate::Error(_) => break,
                    _ => {}
                }
            }
        }
    }
    Ok(())
}

async fn confirm(
    update: FirmwareUpdate,
    app: &mut App,
    target: &mut RenderTarget,
    input: &mut mpsc::Receiver<InputUpdate>,
) -> ClientResult<()> {
    if target.screen_is_off() {
        update.decide(false).await?;
        return Ok(());
    }
    let mut show = |target: &mut RenderTarget, screen| {
        let damage = app.set_firmware_screen(Some(screen));
        target.render(app, mouse::Cursor::Unavailable, damage)
    };
    show(target, FirmwareScreen::Confirm(update.prefix()))?;
    let approved = tokio::select! {
        biased;
        () = update.disconnected() => return Ok(()),
        () = tokio::time::sleep(Duration::from_secs(60)) => false,
        result = ask(input, target) => result?,
    };
    // Consume touches until the decision has been acknowledged. They belong to
    // the prompt, not the player underneath it.
    let decision = update.decide(approved);
    tokio::pin!(decision);
    let images = loop {
        tokio::select! {
            biased;
            event = input.recv() => match event {
                Some(InputUpdate::ScreenPowerPressed) => {
                    target.toggle_screen_power()?;
                    return Ok(());
                }
                None | Some(InputUpdate::Error(_)) => return Ok(()),
                Some(InputUpdate::TouchFrame { .. }) => {}
            },
            result = &mut decision => break result?,
        }
    };
    if let Some((current, next)) = images {
        show(target, FirmwareScreen::Writing)?;
        // Synchronous from here: no shutdown, transport change or timeout may
        // cancel a write halfway.
        let terminal = install(&current, &next)?;
        let verified = terminal == FirmwareScreen::Verified;
        let _ = show(target, terminal);
        // reboot(2) can return without resetting this board. Opening the watchdog
        // starts its hardware countdown. Never even open it before verification.
        let _watchdog = verified.then(|| OpenOptions::new().write(true).open("/dev/watchdog"));
        // Even a rendering failure must not return to the launcher on an
        // overwritten rootfs. The power key is still grabbed by the input thread.
        loop {
            std::thread::park();
        }
    }
    Ok(())
}

struct Flash {
    writer: File,
    direct: File,
    buffer: Box<Aligned>,
}

impl Flash {
    fn verify(&mut self, image: &[u8]) -> io::Result<()> {
        self.direct.rewind()?;
        for chunk in image.chunks(CHUNK) {
            self.direct.read_exact(&mut self.buffer.0)?;
            if chunk != self.buffer.0 {
                return Err(io::Error::other("rootfs readback differs"));
            }
        }
        Ok(())
    }

    fn replace(&mut self, image: &[u8]) -> io::Result<()> {
        self.writer.rewind()?;
        for chunk in image.chunks(CHUNK) {
            self.writer.write_all(chunk)?;
        }
        // fsync also flushes the last erase block cached by mtdblock.
        self.writer.sync_all()?;
        self.verify(image)
    }

    fn apply(&mut self, current: &[u8], next: &[u8]) -> io::Result<FirmwareScreen> {
        if self.replace(next).is_ok() {
            return Ok(FirmwareScreen::Verified);
        }
        // The old bytes are still in RAM. Attempt to restore them, but never
        // reboot after an error. This cannot protect against a power loss.
        if self.replace(current).is_err() {
            return Ok(FirmwareScreen::Failed);
        }
        Err(io::Error::other("write failed; previous firmware restored"))
    }
}

fn install(current: &[u8], next: &[u8]) -> io::Result<FirmwareScreen> {
    check_update(current, next)?;
    let mut flash = Flash {
        writer: device(true)?,
        direct: device(false)?,
        buffer: Box::new(Aligned([0; CHUNK])),
    };
    // Refuse if the flash changed during confirmation or direct reads no longer work.
    flash.writer.sync_all()?;
    flash.verify(current)?;

    // The loader, code, data, both images and readback buffer must stay resident:
    // a page fault after erasing the live SquashFS could otherwise kill the writer.
    // SAFETY: these Linux calls take only flags; the process runs as root on the unit.
    unsafe {
        libc::sync();
        if libc::mlockall(libc::MCL_CURRENT) != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    flash.apply(current, next).inspect_err(|_| {
        // SAFETY: the original filesystem is intact again; normal paging is safe.
        unsafe { libc::munlockall() };
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_known_mounted_partition_is_accepted() {
        let mtd = "mtd2: 00c20000 00001000 \"rootfs\"\n";
        let cmd = "console= root=/dev/mtdblock2 init=/pseudo_init\n";
        check_layout(mtd, cmd).unwrap();
        for wrong in [
            mtd.replace("mtd2", "mtd3"),
            mtd.replace("rootfs", "overlay"),
            mtd.replace("00c2", "00c1"),
            mtd.replace("1000", "2000"),
        ] {
            assert!(check_layout(&wrong, cmd).is_err());
        }
        assert!(check_layout(mtd, "root=/dev/mtdblock20").is_err());
    }

    #[test]
    fn only_a_full_direct_readback_allows_restart() -> io::Result<()> {
        let dir = std::env::temp_dir().join(format!("tf790-ota-{}", std::process::id()));
        fs::create_dir(&dir)?;
        let path = dir.join("partition");
        let stale = dir.join("readback");
        let old = vec![0x42; IMAGE_SIZE];
        let mut new = old.clone();
        new[IMAGE_SIZE - 1] ^= 1;
        fs::write(&path, &old)?;
        let direct = |p: &std::path::Path| {
            OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_DIRECT)
                .open(p)
        };
        let mut flash = Flash {
            writer: OpenOptions::new().write(true).open(&path)?,
            direct: direct(&path)?,
            buffer: Box::new(Aligned([0; CHUNK])),
        };
        flash.verify(&old)?;
        assert_eq!(flash.apply(&old, &new)?, FirmwareScreen::Verified);
        assert!(fs::read(&path)? == new);
        // Simulate flash that failed to commit the final byte despite a successful write.
        fs::write(&stale, &old)?;
        flash.direct = direct(&stale)?;
        assert!(
            flash
                .apply(&old, &new)
                .unwrap_err()
                .to_string()
                .contains("restored")
        );
        assert!(fs::read(&path)? == old);
        // A short readback, or an unwritable partition, cannot verify even a restore.
        fs::write(&stale, &old[..CHUNK])?;
        assert_eq!(flash.apply(&old, &new)?, FirmwareScreen::Failed);
        flash.writer = File::open(&path)?;
        flash.direct = direct(&path)?;
        assert_eq!(flash.apply(&old, &new)?, FirmwareScreen::Failed);
        fs::remove_dir_all(dir)
    }
}
