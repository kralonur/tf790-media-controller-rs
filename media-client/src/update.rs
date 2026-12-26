//! One update over an authenticated connection. The network task can only stage
//! an image and back up the existing one. It has no write access to the panel.
use std::{io, time::Duration};

use media_protocol::firmware::{self, IMAGE_SIZE, MAGIC, hex, sha256};
use quinn::{Connection, SendStream};
use tokio::time::timeout;

use crate::ClientResult;

pub type ReadRootfs = fn() -> io::Result<Vec<u8>>;

pub struct FirmwareUpdate {
    connection: Connection,
    reply: SendStream,
    digest: [u8; 32],
    current: Vec<u8>,
    next: Vec<u8>,
}

impl FirmwareUpdate {
    pub(crate) async fn receive(connection: &Connection, read: ReadRootfs) -> ClientResult<Self> {
        let (mut reply, mut stream) = connection.accept_bi().await?;
        timeout(Duration::from_secs(180), async {
            let mut magic = [0; MAGIC.len()];
            stream.read_exact(&mut magic).await?;
            if &magic != MAGIC {
                return Err(io::Error::other("unknown firmware stream").into());
            }
            let mut digest = [0; 32];
            stream.read_exact(&mut digest).await?;
            let mut next = Vec::new();
            next.try_reserve_exact(IMAGE_SIZE)?;
            next.resize(IMAGE_SIZE, 0);
            stream.read_exact(&mut next).await?;

            // Flash reads and hashing must not stop the touchscreen or QUIC timers.
            let (current, next, saved) = tokio::task::spawn_blocking(move || {
                if sha256(&next) != digest {
                    return Err(io::Error::other("firmware transfer damaged"));
                }
                let current = read()?;
                firmware::check_update(&current, &next)?;
                let saved = sha256(&current);
                Ok((current, next, saved))
            })
            .await??;

            reply.write_all(&saved).await?;
            reply.write_all(&current).await?;
            // The only valid trailer is the digest of the backup the PC saved and
            // read back, followed by FIN. No partial transfer can become a prompt.
            if stream.read_to_end(32).await? != saved {
                return Err(io::Error::other("PC could not verify backup").into());
            }
            Ok(Self {
                connection: connection.clone(),
                reply,
                digest,
                current,
                next,
            })
        })
        .await?
    }

    pub fn prefix(&self) -> String {
        hex(&self.digest[..8])
    }

    pub async fn disconnected(&self) {
        self.connection.closed().await;
    }

    /// Release the staged bytes only after a local decision on the same live connection.
    pub async fn decide(mut self, install: bool) -> ClientResult<Option<(Vec<u8>, Vec<u8>)>> {
        timeout(Duration::from_secs(5), async {
            self.reply.write_all(&[u8::from(install)]).await?;
            self.reply.finish()?;
            if self.reply.stopped().await?.is_some() || self.connection.close_reason().is_some() {
                return Err(io::Error::other("PC withdrew firmware offer").into());
            }
            Ok(install.then_some((self.current, self.next)))
        })
        .await?
    }
}
