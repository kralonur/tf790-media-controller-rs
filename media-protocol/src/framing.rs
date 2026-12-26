//! Bounded, cancellation-safe newline-delimited JSON for both ends of the connection.

use std::io;

use futures_util::StreamExt;
use serde::{Serialize, de::DeserializeOwned};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio_util::codec::{FramedRead, LinesCodec};

// Metadata and commands must fit in 64 KiB; artwork travels on a separate binary stream.
pub const MAX_JSON_BYTES: usize = 64 * 1024;
// Artwork metadata contains only a key and length, bounded to four KiB.
pub const MAX_ARTWORK_HEADER_BYTES: usize = 4096;
// The existing protocol caps compressed artwork at two million bytes.
pub const MAX_ARTWORK_BYTES: usize = 2_000_000;
// The host supports square or rectangular covers between 32 and 2048 pixels per side.
pub const MIN_ARTWORK_DIMENSION: u32 = 32;
pub const MAX_ARTWORK_DIMENSION: u32 = 2048;
// Both peers negotiate this existing application protocol over TLS.
pub const ALPN_PROTOCOL: &[u8] = b"tf790-media/2";
// What the host closes every connection with when it ends, so that the panel can say so.
pub const HOST_STOPPED: &[u8] = b"host shutting down";

pub struct JsonReader<R> {
    frames: FramedRead<R, LinesCodec>,
}

impl<R: AsyncRead + Unpin> JsonReader<R> {
    pub fn new(reader: R) -> Self {
        Self {
            frames: FramedRead::new(reader, LinesCodec::new_with_max_length(MAX_JSON_BYTES)),
        }
    }

    /// Partial frames remain in the codec if this future is cancelled by `select!`.
    pub async fn receive<T: DeserializeOwned>(&mut self) -> io::Result<Option<T>> {
        match self.frames.next().await {
            Some(Ok(line)) => serde_json::from_str(&line)
                .map(Some)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error)),
            Some(Err(error)) => Err(io::Error::new(io::ErrorKind::InvalidData, error)),
            None => Ok(None),
        }
    }
}

pub async fn write_json<W: AsyncWrite + Unpin, T: Serialize>(
    writer: &mut W,
    value: &T,
) -> io::Result<()> {
    let mut frame = serde_json::to_vec(value)?;
    if frame.len() > MAX_JSON_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "JSON frame exceeds size limit",
        ));
    }
    frame.push(b'\n');
    writer.write_all(&frame).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncWriteExt;

    // Dropping a partially read frame is a real regression risk in both network select loops.
    #[tokio::test]
    async fn partial_frame_survives_cancellation() -> io::Result<()> {
        let (mut sender, receiver) = tokio::io::duplex(128);
        let mut reader = JsonReader::new(receiver);
        sender.write_all(b"{\"value\":").await?;
        {
            let receive = reader.receive::<serde_json::Value>();
            tokio::pin!(receive);
            assert!(futures_util::poll!(&mut receive).is_pending());
        }
        sender.write_all(b"42}\n").await?;
        assert_eq!(
            reader.receive::<serde_json::Value>().await?,
            Some(serde_json::json!({"value": 42}))
        );
        Ok(())
    }

    // A peer must not grow the panel's memory indefinitely by withholding a newline.
    #[tokio::test]
    async fn oversized_frame_is_rejected() {
        let bytes = vec![b' '; MAX_JSON_BYTES + 1];
        let mut reader = JsonReader::new(bytes.as_slice());
        assert!(reader.receive::<serde_json::Value>().await.is_err());
    }
}
