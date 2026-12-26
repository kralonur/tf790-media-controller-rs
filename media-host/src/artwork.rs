//! Cover art: fetch a player's `mpris:artUrl` and hand the client a picture at the size it asked for.

use std::{
    env,
    io::{Cursor, Read},
    time::Duration,
};

use base64::{Engine, engine::general_purpose::STANDARD};
use image::{
    DynamicImage, ImageFormat, ImageReader, Limits, codecs::jpeg::JpegEncoder, imageops::FilterType,
};
use media_protocol::framing::MAX_ARTWORK_BYTES;
use percent_encoding::percent_decode_str;

use anyhow::{Context, Result, bail};

// Covers are decoration: bound what we read from a player's URL before doing anything with it. This
// is the original; what goes to the panel is far smaller and has its own limit.
const SIZE_LIMIT: usize = 32 * 1024 * 1024;
// Bound decompression separately: a tiny compressed image can otherwise exhaust host memory.
const MAX_IMAGE_DIMENSION: u32 = 8192;
const MAX_DECODE_BYTES: u64 = 128 * 1024 * 1024;
// No difference can be seen on the panel, and a photo is several times smaller than as PNG. That is
// the difference between a moment and seconds on weak Wi-Fi.
const JPEG_QUALITY: u8 = 92;
const FETCH_TIMEOUT: Duration = Duration::from_secs(3);

/// Whether asking again for a cover that failed can help: the network may recover, and a player may
/// announce a file before it has finished writing it.
pub fn may_recover(url: &str, error: &anyhow::Error) -> bool {
    if url.starts_with("file://") {
        return true;
    }
    match error.downcast_ref::<ureq::Error>() {
        Some(ureq::Error::StatusCode(code)) => *code == 429 || *code >= 500,
        Some(_) => true,
        None => error.is::<std::io::Error>(),
    }
}

/// Players hand out `file://`, `data:` and `http(s)://` artwork. Reading from disk and inline data
/// is always allowed; going out to the network is opt-in, because it is a request to a third party
/// triggered by whatever is playing.
/// `width` and `height` are the client's own numbers: it reports the pixel size it will draw the
/// cover at, and the host resizes to exactly that. `jpeg` tells whether the client can show those.
pub fn fetch(url: &str, (width, height): (u32, u32), jpeg: bool) -> Result<Vec<u8>> {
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
    let bytes = encode(&image, jpeg)?;
    if bytes.len() > MAX_ARTWORK_BYTES {
        bail!("resized artwork exceeds the protocol payload limit");
    }
    Ok(bytes)
}

// Drawings with few colours are smaller as PNG, and only PNG can be transparent.
fn encode(image: &DynamicImage, jpeg: bool) -> Result<Vec<u8>> {
    let mut png = Cursor::new(Vec::new());
    image.write_to(&mut png, ImageFormat::Png)?;
    let png = png.into_inner();
    let opaque = || !image.color().has_alpha() || image.to_rgba8().pixels().all(|p| p[3] == 255);
    if !jpeg || !opaque() {
        return Ok(png);
    }
    let mut jpeg = Vec::new();
    JpegEncoder::new_with_quality(&mut jpeg, JPEG_QUALITY).encode_image(&image.to_rgb8())?;
    Ok(if jpeg.len() < png.len() { jpeg } else { png })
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

#[cfg(test)]
mod tests {
    use super::*;

    // Scans and downloads in music folders are often larger than what may be sent to the panel.
    #[test]
    fn large_originals_become_small_covers() -> Result<()> {
        let mut seed = 1_u32;
        let noise = image::RgbImage::from_fn(1400, 1400, |_, _| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let [_, r, g, b] = seed.to_le_bytes();
            image::Rgb([r, g, b])
        });
        let path = env::temp_dir().join(format!("tf790-cover-{}.png", std::process::id()));
        noise.save(&path)?;
        let size = std::fs::metadata(&path)?.len();
        let url = format!("file://{}", path.display());
        let covers = [false, true].map(|jpeg| fetch(&url, (372, 372), jpeg));
        std::fs::remove_file(&path)?;
        assert!(size > 2 * MAX_ARTWORK_BYTES as u64, "only {size} bytes");
        let [png, jpeg] = covers;
        let (png, jpeg) = (png?, jpeg?);
        assert!(png.len() <= MAX_ARTWORK_BYTES);
        assert_eq!(image::guess_format(&png)?, ImageFormat::Png);
        assert_eq!(image::guess_format(&jpeg)?, ImageFormat::Jpeg);
        assert!(jpeg.len() < png.len());
        Ok(())
    }

    #[test]
    fn transparent_and_simple_covers_stay_png() -> Result<()> {
        let mut noise = 1_u8;
        let clear = image::RgbaImage::from_fn(64, 64, |x, _| {
            noise = noise.wrapping_mul(141).wrapping_add(3);
            image::Rgba([noise, noise, noise, if x == 0 { 0 } else { 255 }])
        });
        let plain = image::RgbImage::from_pixel(64, 64, image::Rgb([200, 30, 60]));
        for image in [DynamicImage::from(clear), DynamicImage::from(plain)] {
            assert_eq!(
                image::guess_format(&encode(&image, true)?)?,
                ImageFormat::Png
            );
        }
        Ok(())
    }
}
