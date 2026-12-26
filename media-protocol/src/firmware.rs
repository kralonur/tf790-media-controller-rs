//! A single, fixed-size mtd2 image. The builder puts a target ID and checksum in
//! unused padding after SquashFS. They guard against mistakes, not forgery: the
//! authority to offer an image comes from the pinned QUIC connection.
use std::{fmt::Write, io};

use aws_lc_rs::digest::{SHA256, digest};

pub const IMAGE_SIZE: usize = 12_713_984;
pub const MAGIC: &[u8; 8] = b"TF790v1:";
const TARGET: usize = IMAGE_SIZE - 128;
const CHECKSUM: usize = IMAGE_SIZE - 64;
const FOOTER: usize = TARGET - MAGIC.len();

pub fn sha256(bytes: &[u8]) -> [u8; 32] {
    digest(&SHA256, bytes).as_ref().try_into().unwrap()
}

pub fn hex(bytes: &[u8]) -> String {
    let mut result = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(result, "{byte:02x}").unwrap();
    }
    result
}

pub fn validate(image: &[u8]) -> io::Result<()> {
    if image.len() != IMAGE_SIZE || &image[FOOTER..TARGET] != MAGIC {
        return Err(io::Error::other(
            "expected a full TF790 OTA image from mkrootfs-image.sh",
        ));
    }
    // SquashFS 4.0, 256 KiB blocks, XZ. bytes_used cannot include the footer.
    let used = u64::from_le_bytes(image[40..48].try_into().unwrap());
    if &image[..4] != b"hsqs"
        || image[12..16] != 262144u32.to_le_bytes()
        || image[20..24] != [4, 0, 18, 0]
        || image[28..32] != [4, 0, 0, 0]
        || !(96..=FOOTER as u64).contains(&used)
        || !image[TARGET..CHECKSUM].iter().all(u8::is_ascii_hexdigit)
    {
        return Err(io::Error::other("invalid TF790 rootfs layout"));
    }
    if image[CHECKSUM..] != *hex(&sha256(&image[..CHECKSUM])).as_bytes() {
        return Err(io::Error::other("TF790 image checksum mismatch"));
    }
    Ok(())
}

/// Both images must have been made from the same stock dump and baked-in settings.
/// A different pairing or base firmware needs a card, not an in-place LAN update.
pub fn check_update(current: &[u8], next: &[u8]) -> io::Result<()> {
    validate(current)?;
    validate(next)?;
    if current[TARGET..CHECKSUM] != next[TARGET..CHECKSUM] {
        return Err(io::Error::other(
            "different stock firmware or client.env; use a card",
        ));
    }
    if current == next {
        return Err(io::Error::other("this firmware is already installed"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seal(image: &mut [u8]) {
        let sum = hex(&sha256(&image[..CHECKSUM]));
        image[CHECKSUM..].copy_from_slice(sum.as_bytes());
    }

    #[test]
    fn both_images_must_be_intact_and_for_the_same_panel() {
        let mut old = vec![0xff; IMAGE_SIZE];
        old[..4].copy_from_slice(b"hsqs");
        old[12..16].copy_from_slice(&262144u32.to_le_bytes());
        old[20..24].copy_from_slice(&[4, 0, 18, 0]);
        old[28..32].copy_from_slice(&[4, 0, 0, 0]);
        old[40..48].copy_from_slice(&4096u64.to_le_bytes());
        old[FOOTER..TARGET].copy_from_slice(MAGIC);
        old[TARGET..CHECKSUM].fill(b'0');
        seal(&mut old);
        assert!(validate(&old[..IMAGE_SIZE - 1]).is_err());
        assert!(check_update(&old, &old).is_err());
        let mut new = old.clone();
        new[1024] ^= 1;
        assert!(validate(&new).is_err());
        seal(&mut new);
        check_update(&old, &new).unwrap();
        new[TARGET] = b'1';
        seal(&mut new);
        assert!(check_update(&old, &new).is_err());
        new[0] = 0;
        seal(&mut new);
        assert!(validate(&new).is_err());
    }
}
