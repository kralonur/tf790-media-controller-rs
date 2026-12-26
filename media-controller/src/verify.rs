//! Comparing a copy with its source by what the disk returns, not by what the kernel remembers.
//!
//! The kernel answers a read of something just written from memory. That proves nothing about the
//! flash chip, and reopening the device does not help while the partition is mounted, as the unit's
//! own root filesystem always is. Its kernel does not let `BLKFLSBUF` clear that memory for a flash
//! partition either, and its shell has no tool that reads past it.
//!
//! The flash driver has a memory of its own: the last block written stays there until the device is
//! flushed or closed for the last time, which a mounted one never is. `sync` does not flush it.

use std::{
    fs::{File, OpenOptions},
    io::{self, Read},
    os::unix::fs::OpenOptionsExt,
    path::Path,
};

pub(crate) const CHUNK: usize = 64 * 1024;
// A direct read has to start at a sector and end in aligned memory.
const SECTOR: usize = 512;

#[repr(C, align(4096))]
pub(crate) struct Aligned(pub [u8; CHUNK]);

/// The first byte at which `copy`, read directly from its disk, is not the same as `source`.
pub fn first_difference(source: &Path, copy: &Path) -> io::Result<Option<u64>> {
    let mut source = File::open(source)?;
    let mut copy = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECT)
        .open(copy)?;
    // Make the driver write what it holds back, so that it has nothing left to answer from.
    copy.sync_all()?;
    let mut expected = Box::new(Aligned([0; CHUNK]));
    let mut actual = Box::new(Aligned([0; CHUNK]));
    let mut position = 0;
    loop {
        let expected = fill(&mut source, &mut expected.0)?;
        let actual = fill(&mut copy, &mut actual.0)?;
        let same = expected
            .iter()
            .zip(actual)
            .take_while(|(expected, actual)| expected == actual)
            .count();
        if same < expected.len().max(actual.len()) {
            return Ok(Some(position + same as u64));
        }
        if same < CHUNK {
            return Ok(None);
        }
        position += CHUNK as u64;
    }
}

fn fill<'a>(file: &mut File, buffer: &'a mut [u8; CHUNK]) -> io::Result<&'a [u8]> {
    let mut length = 0;
    while length < CHUNK {
        match file.read(&mut buffer[length..]) {
            Ok(0) => break,
            Ok(read) => length += read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
        // Only the end of a file is not at a sector, and a direct read cannot start there.
        if length % SECTOR != 0 {
            break;
        }
    }
    Ok(&buffer[..length])
}

#[cfg(test)]
mod tests {
    use super::*;

    // A firmware image is reported as written on the strength of this answer.
    #[test]
    fn differences_are_found_wherever_they_are() -> io::Result<()> {
        let directory = std::env::temp_dir().join(format!("tf790-verify-{}", std::process::id()));
        std::fs::create_dir(&directory)?;
        let (source, copy) = (directory.join("source"), directory.join("copy"));
        let data: Vec<u8> = (0..CHUNK * 2 + 1000).map(|n| (n % 251) as u8).collect();
        std::fs::write(&source, &data)?;
        let check = |copied: &[u8]| {
            std::fs::write(&copy, copied)?;
            first_difference(&source, &copy)
        };
        assert_eq!(check(&data)?, None);
        for at in [0, CHUNK - 1, CHUNK, data.len() - 1] {
            let mut damaged = data.clone();
            damaged[at] ^= 1;
            assert_eq!(check(&damaged)?, Some(at as u64));
        }
        for length in [0, 700, CHUNK, data.len() - 1] {
            assert_eq!(check(&data[..length])?, Some(length as u64));
        }
        let mut longer = data.clone();
        longer.push(0);
        assert_eq!(check(&longer)?, Some(data.len() as u64));
        std::fs::remove_dir_all(&directory)
    }
}
