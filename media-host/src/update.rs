//! One explicit firmware offer. Only the panel can decide to install it.

use std::{
    fs::{self, File},
    io::{Read, Seek, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail, ensure};
use media_protocol::firmware::{IMAGE_SIZE, MAGIC, hex, sha256, validate};
use quinn::{Connection, RecvStream};
use tokio::time::timeout;
use tracing::{info, warn};

pub struct Offer {
    image: Vec<u8>,
    digest: [u8; 32],
}

impl Offer {
    pub fn load(path: &Path) -> Result<Self> {
        let mut image = Vec::with_capacity(IMAGE_SIZE + 1);
        File::open(path)
            .and_then(|file| file.take(IMAGE_SIZE as u64 + 1).read_to_end(&mut image))
            .with_context(|| format!("cannot read {}", path.display()))?;
        validate(&image).context("invalid firmware image")?;
        let digest = sha256(&image);
        info!(sha256 = %hex(&digest), "firmware ready; compare the first 16 digits on the panel");
        Ok(Self { image, digest })
    }

    pub async fn run(self, connection: Connection, directory: PathBuf) {
        if let Err(error) = self.exchange(connection, directory).await {
            warn!(error = %format_args!("{error:#}"), "firmware offer failed");
        }
    }

    async fn exchange(self, connection: Connection, directory: PathBuf) -> Result<()> {
        let mut receive = timeout(
            Duration::from_secs(180),
            self.transfer(connection, directory),
        )
        .await
        .context("firmware transfer timed out")??;
        let decision = timeout(Duration::from_secs(120), receive.read_to_end(1))
            .await
            .context("panel decision timed out")??;
        match decision.as_slice() {
            [0] => info!("panel declined the update"),
            [1] => info!("panel approved the update; installation not confirmed"),
            _ => bail!("invalid panel decision"),
        }
        Ok(())
    }

    async fn transfer(self, connection: Connection, directory: PathBuf) -> Result<RecvStream> {
        let (mut send, mut receive) = connection.open_bi().await?;
        send.set_priority(-1)?; // Control and artwork come first.
        send.write_all(MAGIC).await?;
        send.write_all(&self.digest).await?;
        send.write_all(&self.image).await?;

        let mut digest = [0; 32];
        receive.read_exact(&mut digest).await?;
        let mut backup = self.image;
        receive.read_exact(&mut backup).await?;
        // The host uses a single-thread runtime. Hashing and disk sync must not stall playback.
        let path = tokio::task::spawn_blocking(move || save_backup(&directory, backup, digest))
            .await?
            .context("cannot verify and save panel backup")?;
        info!(path = %path.display(), sha256 = %hex(&digest), "panel backup verified");
        send.write_all(&digest).await?;
        send.finish()?;
        Ok(receive)
    }
}

fn save_backup(directory: &Path, mut image: Vec<u8>, digest: [u8; 32]) -> Result<PathBuf> {
    // The running image may predate update support; it need not pass new-image validation.
    ensure!(
        image.len() == IMAGE_SIZE && image.starts_with(b"hsqs"),
        "invalid panel backup"
    );
    ensure!(sha256(&image) == digest, "panel backup digest mismatch");
    let backups = directory.join("backups");
    if !backups.try_exists()? {
        fs::DirBuilder::new().mode(0o700).create(&backups)?;
    }
    ensure!(
        backups.symlink_metadata()?.is_dir(),
        "invalid backup directory"
    );
    let timestamp = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let path = backups.join(format!("rootfs-{timestamp}.img"));
    write_backup(&path, &mut image, digest)?;
    File::open(backups)?.sync_all()?;
    File::open(directory)?.sync_all()?;
    Ok(path)
}

fn write_backup(path: &Path, image: &mut [u8], digest: [u8; 32]) -> Result<()> {
    let mut file = File::options()
        .create_new(true)
        .read(true)
        .write(true)
        .mode(0o600)
        .open(path)?;
    let result = (|| {
        file.write_all(image)?;
        file.sync_all()?;
        file.rewind()?;
        file.read_exact(image)?;
        ensure!(
            file.metadata()?.len() == IMAGE_SIZE as u64 && sha256(image) == digest,
            "saved backup failed verification"
        );
        Ok(())
    })();
    result.inspect_err(|_| {
        let _ = fs::remove_file(path);
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn backup_is_private_verified_and_never_overwritten() -> Result<()> {
        let directory = std::env::temp_dir().join(format!("tf790-backup-{}", std::process::id()));
        fs::create_dir(&directory)?;
        let mut image = vec![0; IMAGE_SIZE];
        image[..4].copy_from_slice(b"hsqs");
        let digest = sha256(&image);
        let path = save_backup(&directory, image.clone(), digest)?;
        assert_eq!(path.parent().unwrap(), directory.join("backups"));
        assert_eq!(path.metadata()?.permissions().mode() & 0o777, 0o600);
        image[4] = 1;
        let changed = sha256(&image);
        assert!(write_backup(&path, &mut image, changed).is_err());
        assert_eq!(sha256(&fs::read(&path)?), digest);
        let bad = directory.join("bad.img");
        assert!(write_backup(&bad, &mut image, digest).is_err());
        assert!(!bad.exists());
        fs::remove_dir_all(directory)?;
        Ok(())
    }

    #[test]
    fn rejects_corrupt_or_non_squashfs_backup_before_writing() {
        let directory = Path::new("unused");
        let mut image = vec![0; IMAGE_SIZE];
        let digest = sha256(&image);
        let error = save_backup(directory, image.clone(), digest).unwrap_err();
        assert_eq!(error.to_string(), "invalid panel backup");
        image[..4].copy_from_slice(b"hsqs");
        let error = save_backup(directory, image, digest).unwrap_err();
        assert_eq!(error.to_string(), "panel backup digest mismatch");
    }
}
