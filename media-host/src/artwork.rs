//! Cover art: fetch a player's `mpris:artUrl` and hand the client a PNG at the size it asked for.

use std::{
    env,
    io::{Cursor, Read},
    time::Duration,
};

use base64::{Engine, engine::general_purpose::STANDARD};
use image::{ImageFormat, ImageReader, Limits, imageops::FilterType};
use media_protocol::framing::MAX_ARTWORK_BYTES;
use percent_encoding::percent_decode_str;

use anyhow::{Context, Result, bail};

// Covers are decoration: bound what we read from a player's URL before doing anything with it.
const SIZE_LIMIT: usize = MAX_ARTWORK_BYTES;
// Bound decompression separately: a tiny compressed image can otherwise exhaust host memory.
const MAX_IMAGE_DIMENSION: u32 = 8192;
const MAX_DECODE_BYTES: u64 = 128 * 1024 * 1024;
const FETCH_TIMEOUT: Duration = Duration::from_secs(3);

/// Players hand out `file://`, `data:` and `http(s)://` artwork. Reading from disk and inline data
/// is always allowed; going out to the network is opt-in, because it is a request to a third party
/// triggered by whatever is playing.
/// `width` and `height` are the client's own numbers: it reports the pixel size it will draw the
/// cover at, and the host resizes to exactly that.
pub fn fetch(url: &str, width: u32, height: u32) -> Result<Vec<u8>> {
    let bytes = if let Some(path) = url.strip_prefix("file://") {
        let path = percent_decode_str(path).decode_utf8()?;
        // Opening a FIFO or device can block a cover worker forever; covers must be regular files.
        if !std::fs::metadata(path.as_ref())?.is_file() {
            bail!("artwork path is not a regular file");
        }
        read_limited(std::fs::File::open(path.as_ref())?)?
    } else if let Some(data) = url.strip_prefix("data:image/") {
        let encoded = data
            .split_once(";base64,")
            .context("unsupported inline image")?
            .1;
        if encoded.len() > SIZE_LIMIT * 2 {
            bail!("artwork is larger than {} bytes", SIZE_LIMIT);
        }
        STANDARD.decode(encoded)?
    } else if url.starts_with("http://") || url.starts_with("https://") {
        if env::var("TF790_FETCH_EXTERNAL_ARTWORK").ok().as_deref() != Some("1") {
            bail!("external artwork is disabled; set TF790_FETCH_EXTERNAL_ARTWORK=1 to allow it");
        }
        let mut response = ureq::get(url)
            .config()
            .timeout_global(Some(FETCH_TIMEOUT))
            .build()
            .call()?;
        read_limited(response.body_mut().as_reader())?
    } else {
        bail!("unsupported artwork URL");
    };

    if bytes.len() > SIZE_LIMIT {
        bail!("artwork exceeds the compressed size limit");
    }
    let mut reader = ImageReader::new(Cursor::new(bytes)).with_guessed_format()?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_IMAGE_DIMENSION);
    limits.max_image_height = Some(MAX_IMAGE_DIMENSION);
    limits.max_alloc = Some(MAX_DECODE_BYTES);
    reader.limits(limits);
    let image = reader
        .decode()?
        .resize_to_fill(width, height, FilterType::Triangle);
    let mut png = Cursor::new(Vec::new());
    image.write_to(&mut png, ImageFormat::Png)?;
    let bytes = png.into_inner();
    if bytes.len() > MAX_ARTWORK_BYTES {
        bail!("resized artwork exceeds the protocol payload limit");
    }
    Ok(bytes)
}

fn read_limited(reader: impl Read) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader
        .take((SIZE_LIMIT + 1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() > SIZE_LIMIT {
        bail!("artwork is larger than {} bytes", SIZE_LIMIT);
    }
    Ok(bytes)
}
