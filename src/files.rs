use std::{
    fs::{File, OpenOptions},
    io::{self, Read, Write},
    os::windows::fs::OpenOptionsExt,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

use sha2::Digest;

use crate::{
    error::{Error, Result},
    hash::Sha256,
};

const FILE_FLAG_NO_BUFFERING: u32 = 0x2000_0000;
const BLOCK: usize = 1024 * 1024;

#[repr(C, align(4096))]
struct AlignedBlock([u8; BLOCK]);

pub type Progress<'a> = &'a mut dyn FnMut(u64);

/// Skips the system cache, so a copy is checked against what the drive really stored.
pub fn hash_from_disk(
    path: &Path,
    cancel: &AtomicBool,
    progress: Progress,
    io_error: fn(io::Error) -> Error,
) -> Result<Sha256> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_NO_BUFFERING)
        .open(path)
        .map_err(io_error)?;
    let mut block = aligned_block();
    let mut hasher = sha2::Sha256::new();
    let mut total = 0;
    loop {
        check_cancelled(cancel)?;
        let count = file.read(&mut block.0).map_err(io_error)?;
        hasher.update(&block.0[..count]);
        total += count as u64;
        progress(total);
        // Unbuffered reads must start on a block boundary, and only the last one is short.
        if count < BLOCK {
            return Ok(<[u8; 32]>::from(hasher.finalize()).into());
        }
    }
}

pub fn copy(
    source: &mut File,
    target: &Path,
    cancel: &AtomicBool,
    progress: Progress,
    read_error: fn(io::Error) -> Error,
    write_error: fn(io::Error) -> Error,
) -> Result<()> {
    let mut output = File::create(target).map_err(write_error)?;
    let mut block = aligned_block();
    let mut total = 0;
    loop {
        check_cancelled(cancel)?;
        let count = source.read(&mut block.0).map_err(read_error)?;
        if count == 0 {
            return output.sync_all().map_err(write_error);
        }
        output.write_all(&block.0[..count]).map_err(write_error)?;
        total += count as u64;
        progress(total);
    }
}

pub fn check_cancelled(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) { Err(Error::Cancelled) } else { Ok(()) }
}

fn aligned_block() -> Box<AlignedBlock> {
    // SAFETY: an array of bytes is valid when every byte is zero.
    unsafe { Box::new_zeroed().assume_init() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes_files_of_any_length() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("file");
        for length in [0, 1, 4096, 5000, BLOCK, BLOCK + 1, 2 * BLOCK, 2 * BLOCK + 4096] {
            let content: Vec<u8> = (0..length).map(|index| (index % 251) as u8).collect();
            std::fs::write(&path, &content).unwrap();
            let expected = <[u8; 32]>::from(sha2::Sha256::digest(&content)).into();
            let hash =
                hash_from_disk(&path, &AtomicBool::new(false), &mut |_| {}, Error::UsbIo).unwrap();
            assert_eq!(hash, expected, "{length}");
        }
    }
}
