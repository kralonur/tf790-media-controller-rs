//! Cover art: fetch a player's `mpris:artUrl` and hand the client a PNG at the size it asked for.

use std::{
    env,
    io::{Cursor, Read},
    time::Duration,
};

use base64::{Engine, engine::general_purpose::STANDARD};
use image::{ImageFormat, imageops::FilterType};
use percent_encoding::percent_decode_str;

use anyhow::{Context, Result, bail};

// Covers are decoration: bound what we read from a player's URL before doing anything with it.
const SIZE_LIMIT: usize = 2_000_000;
const FETCH_TIMEOUT: Duration = Duration::from_secs(3);

/// Players hand out `file://`, `data:` and `http(s)://` artwork. Reading from disk and inline data
/// is always allowed; going out to the network is opt-in, because it is a request to a third party
/// triggered by whatever is playing.
/// `width` and `height` are the client's own numbers: it reports the pixel size it will draw the
/// cover at, and the host resizes to exactly that.
pub fn fetch(url: &str, width: u32, height: u32) -> Result<Vec<u8>> {
    let bytes = if let Some(path) = url.strip_prefix("file://") {
        let path = percent_decode_str(path).decode_utf8()?;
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

    let image =
        image::load_from_memory(&bytes)?.resize_to_fill(width, height, FilterType::Triangle);
    let mut png = Cursor::new(Vec::new());
    image.write_to(&mut png, ImageFormat::Png)?;
    Ok(png.into_inner())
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
