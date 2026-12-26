use std::{
    fs::{File, OpenOptions},
    io::{self, Read, Write},
    os::windows::fs::OpenOptionsExt,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::Duration,
};

use sha2::Digest;
use tempfile::TempPath;

use crate::{
    error::{Error, Result},
    hash::Sha256,
};

const FILE_FLAG_NO_BUFFERING: u32 = 0x2000_0000;
const ERROR_CRC: i32 = 23;
const ERROR_VIRUS_INFECTED: i32 = 225;
const ERROR_FILE_CORRUPT: i32 = 1392;
const DAMAGED_CONTENT: [i32; 3] = [ERROR_CRC, ERROR_VIRUS_INFECTED, ERROR_FILE_CORRUPT];
const BLOCK: usize = 1024 * 1024;

#[repr(C, align(4096))]
struct AlignedBlock([u8; BLOCK]);

pub type Progress<'a> = &'a mut dyn FnMut(u64);

/// Replaces a file of this PC. Another program, like an antivirus, can be reading it for a moment.
pub(crate) fn persist(mut temporary: TempPath, path: &Path) -> io::Result<()> {
    const ACCESS_DENIED: i32 = 5;
    const SHARING_VIOLATION: i32 = 32;
    const ATTEMPTS: u32 = 40;
    const PAUSE: Duration = Duration::from_millis(50);
    for _ in 1..ATTEMPTS {
        match temporary.persist(path) {
            Ok(()) => return Ok(()),
            Err(failure)
                if matches!(
                    failure.error.raw_os_error(),
                    Some(ACCESS_DENIED | SHARING_VIOLATION)
                ) =>
            {
                temporary = failure.path;
                thread::sleep(PAUSE);
            }
            Err(failure) => return Err(failure.error),
        }
    }
    temporary.persist(path).map_err(|failure| failure.error)
}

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

/// `None` means that there is no usable content. Temporary failures, like a locked file or a drive
/// that was removed, are errors: they say nothing about the content.
pub fn usable_hash(path: &Path, cancel: &AtomicBool) -> Result<Option<Sha256>> {
    match hash_from_disk(path, cancel, &mut |_| {}, Error::UsbIo) {
        Ok(hash) => Ok(Some(hash)),
        Err(Error::UsbIo(error))
            if error.kind() == io::ErrorKind::NotFound
                || error.raw_os_error().is_some_and(|code| DAMAGED_CONTENT.contains(&code)) =>
        {
            Ok(None)
        }
        // A folder with the name of the file, which Windows reports as an access error.
        Err(Error::UsbIo(_)) if path.is_dir() => Ok(None),
        Err(error) => Err(error),
    }
}

pub fn copy(
    source: &mut impl Read,
    target: &mut File,
    cancel: &AtomicBool,
    progress: Progress,
    read_error: impl Fn(io::Error) -> Error,
    write_error: fn(io::Error) -> Error,
) -> Result<()> {
    transfer(source, target, cancel, progress, read_error, write_error)?;
    target.sync_all().map_err(write_error)
}

/// Like `copy`, for a target that is not a file of its own.
pub fn transfer(
    source: &mut impl Read,
    target: &mut impl Write,
    cancel: &AtomicBool,
    progress: Progress,
    read_error: impl Fn(io::Error) -> Error,
    write_error: fn(io::Error) -> Error,
) -> Result<u64> {
    let mut block = aligned_block();
    let mut total = 0;
    loop {
        check_cancelled(cancel)?;
        let count = source.read(&mut block.0).map_err(&read_error)?;
        if count == 0 {
            return Ok(total);
        }
        target.write_all(&block.0[..count]).map_err(write_error)?;
        total += count as u64;
        progress(total);
    }
}

/// Hashes what passes through it.
pub struct Hashing<R> {
    source: R,
    hasher: sha2::Sha256,
}

impl<R> Hashing<R> {
    pub fn new(source: R) -> Self {
        Self { source, hasher: sha2::Sha256::new() }
    }

    pub fn finish(self) -> Sha256 {
        <[u8; 32]>::from(self.hasher.finalize()).into()
    }
}

impl<R: Read> Read for Hashing<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let count = self.source.read(buffer)?;
        self.hasher.update(&buffer[..count]);
        Ok(count)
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
