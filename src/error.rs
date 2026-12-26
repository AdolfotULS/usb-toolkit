use std::{fmt::Display, io, path::Path, time::SystemTime};

use crate::clock::local_time;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("Could not connect to {host}: {detail}. Check your internet connection and try again.")]
    Network { host: String, detail: String },
    #[error(
        "{host} responded with code {status}. The file may have been removed, or the vendor may block automatic downloads. Try again later or download it from the official website."
    )]
    HttpStatus { host: String, status: u16 },
    #[error(
        "An address without HTTPS was rejected ({0}). Nothing was downloaded; choose another program or download it from the official website."
    )]
    InsecureUrl(String),
    #[error("{host} sent more data than expected for this file. Try again later.")]
    ResponseTooLarge { host: String },
    #[error(
        "The download from {host} stopped before it finished. Check your connection and try again."
    )]
    IncompleteDownload { host: String },
    #[error("The program index is not valid ({0}). Click “Refresh index” to download it again.")]
    InvalidIndex(String),
    #[error(
        "There is no saved program index yet. Connect to the internet and click “Refresh index”."
    )]
    MissingIndex,
    #[error("The manifest for {id} is not valid ({detail}). Try again later.")]
    InvalidManifest { id: String, detail: String },
    #[error(
        "{0} has no installer compatible with 64-bit Windows. Download it from the official website."
    )]
    NoCompatibleInstaller(String),
    #[error(
        "Could not use the data folder on this PC: {0}. Check its permissions and the free space."
    )]
    LocalIo(#[source] io::Error),
    #[error(
        "Could not read or write the USB drive: {0}. Check that it is still connected and not write-protected."
    )]
    UsbIo(#[source] io::Error),
    #[error(
        "The registry on the USB drive (Tools\\.toolkit\\state.json) is damaged: {0}. Click “Rebuild registry” to save a copy and start a new one; the programs on the USB drive are not deleted."
    )]
    DamagedState(String),
    #[error(
        "The folder {0} on the USB drive is a link to another location. For safety, nothing will be written to it; replace it with a normal folder."
    )]
    LinkedFolder(String),
    #[error(
        "The file for {0} does not match the published SHA256, so it was not installed. The manifest may be behind the vendor; try again in a few hours."
    )]
    HashMismatch(String),
    #[error(
        "{host} sent a web page instead of the file. The vendor may block automatic downloads. Try again later or download it from the official website."
    )]
    WebPage { host: String },
    #[error("{vendor} The alternative source failed too: {mirror}")]
    MirrorFailed { vendor: Box<Error>, mirror: Box<Error> },
    #[error("The package with {id} is not valid ({detail}). Try again later.")]
    InvalidPackage { id: String, detail: String },
    #[error(
        "The copy on the USB drive does not match the original. Try again; if it keeps happening, the drive may be failing."
    )]
    DamagedCopy,
    #[error(
        "Not enough space on the USB drive: {} needed, {} free. Free up some space and try again.",
        size_text(*needed),
        size_text(*free)
    )]
    NoSpace { needed: u64, free: u64 },
    #[error(
        "Not enough space on this PC for the download: {} needed, {} free. Free up some space and try again.",
        size_text(*needed),
        size_text(*free)
    )]
    NoLocalSpace { needed: u64, free: u64 },
    #[error(
        "The file is {} and {file_system} allows at most 4 GB per file. Use a USB drive with exFAT or NTFS.",
        size_text(*size)
    )]
    FileTooLarge { size: u64, file_system: String },
    #[error(
        "Tools/{0} already exists on the USB drive and was not created by this app, so it was left unchanged. Move or rename it and try again."
    )]
    ForeignFile(String),
    #[error(
        "Tools/{0} is in the way of a file or folder that this version needs, so nothing was changed. Move or rename it and try again."
    )]
    Obstructed(String),
    #[error(
        "Could not replace Tools/{0} because it is in use. Close the program if it is running from the USB drive and try again."
    )]
    FileInUse(String),
    #[error(
        "The previous version of {0} is not saved on this PC. Use the PC that updated this USB drive or download it from the official website."
    )]
    PreviousNotCached(String),
    #[error(
        "{0} was changed on the USB drive, so it was left as it is. Press “Replace…” in its row to overwrite those changes, or copy them somewhere else first."
    )]
    ModifiedOnUsb(String),
    #[error(
        "The programs on the USB drive have too many files to register. Nothing was changed; use fewer files, for example by compressing a folder into one file."
    )]
    RegistryFull,
    #[error(
        "Could not read {path}: {detail}. The copy on the USB drive, if any, is kept. Check that it still exists and is not open in another program, then press “Check again”."
    )]
    SourceUnavailable { path: String, detail: String },
    #[error(
        "{0} changed while it was being read, so nothing was changed on the USB drive. Wait until nothing is writing to it and try again."
    )]
    SourceChanged(String),
    #[error(
        "{0} is a link to another location and links are not followed. Replace it with the real file or folder, or choose another one."
    )]
    SourceIsLink(String),
    #[error(
        "{0} is on the same USB drive it would be copied to, or contains it. Choose a file or folder on this PC."
    )]
    SourceOnUsb(String),
    #[error("{path} cannot be added: {detail}. Rename it or choose another one.")]
    InvalidSource { path: String, detail: String },
    #[error("The USB drive was removed before the operation finished. Reconnect it and try again.")]
    UsbRemoved,
    #[error(
        "{host} only accepts some queries per hour and that limit was reached. Try again after {}.",
        local_time(*retry_at)
    )]
    RateLimited { host: String, retry_at: SystemTime },
    #[error(
        "“{0}” is not a GitHub repository. Write it as owner/repo or paste its address, like https://github.com/owner/repo."
    )]
    InvalidRepository(String),
    #[error(
        "{0} does not exist, is private or has no stable release with files. Check its name; only public repositories that publish releases can be used."
    )]
    NoRelease(String),
    #[error(
        "The latest release of {0} is not known yet. Connect to the internet and click “Refresh index”."
    )]
    UnknownRelease(String),
    #[error("The file to use from {0} is not clear in its latest release. Choose one in its row.")]
    FileNotChosen(String),
    #[error(
        "GitHub does not publish the SHA256 of {0}, so it cannot be checked and will not be installed. Choose another file or wait for a newer release."
    )]
    NoDigest(String),
    #[error(
        "{path} does not have a valid signature: {detail}. It was not opened. Download it again from the Intel page."
    )]
    InvalidSignature { path: String, detail: String },
    #[error(
        "{path} is signed by {signer}, not by Intel, so it was not opened. Download SetupRST.exe from the Intel page."
    )]
    OtherSigner { path: String, signer: String },
    #[error("{path} cannot be used: {detail}. Download SetupRST.exe again from the Intel page.")]
    InvalidSetup { path: String, detail: String },
    #[error(
        "Windows did not get the administrator permission that the Intel setup needs to extract its drivers, so nothing was changed. Import the file again and accept it."
    )]
    PermissionRefused,
    #[error("The Intel setup could not extract its drivers: {0}. Nothing was changed; try again.")]
    SetupFailed(String),
    #[error(
        "The Intel setup did not extract complete drivers: {0}. Nothing was changed. Try again or download another version."
    )]
    InvalidDrivers(String),
    #[error(
        "Version {version} was not imported because this PC already has {imported}, which is newer, for the same branch."
    )]
    OlderSetup { version: String, imported: String },
    #[error(
        "The USB drive has Intel RST {installed}, which is newer than the {imported} imported on this PC, so it was not replaced. Import the SetupRST.exe of {installed} or a newer one."
    )]
    NewerOnUsb { installed: String, imported: String },
    #[error(
        "The Intel RST drivers for {0} are no longer saved on this PC. Import its SetupRST.exe again."
    )]
    ImportNotCached(String),
    #[error("{0} is not in the program index. Refresh the index or unselect the program.")]
    NotInIndex(String),
    #[error(
        "An internal error occurred in the app. Try again; if it keeps happening, restart the app."
    )]
    Internal,
    #[error(
        "The saved selection was damaged, so the default one is used. Check the selected programs."
    )]
    DamagedSelection,
    #[error(
        "Could not read the saved selection: {0}. The default one is used and changes made in this session will not be saved. Close the app and open it again."
    )]
    UnreadableSelection(#[source] io::Error),
    #[error("Operation cancelled.")]
    Cancelled,
}

impl Error {
    /// Names the file that the user knows instead of a copy of it.
    pub(crate) fn about(self, original: &Path) -> Self {
        let path = original.display().to_string();
        match self {
            Self::InvalidSignature { detail, .. } => Self::InvalidSignature { path, detail },
            Self::OtherSigner { signer, .. } => Self::OtherSigner { path, signer },
            Self::InvalidSetup { detail, .. } => Self::InvalidSetup { path, detail },
            error => error,
        }
    }

    pub(crate) fn replacing(error: io::Error, folder: &Path, file: impl Display) -> Self {
        let name = folder.file_name().unwrap_or_default().to_string_lossy();
        Self::replacing_file(error, format!("{name}/{file}"))
    }

    pub(crate) fn replacing_file(error: io::Error, path: String) -> Self {
        const ERROR_ACCESS_DENIED: i32 = 5;
        const ERROR_SHARING_VIOLATION: i32 = 32;
        match error.raw_os_error() {
            Some(ERROR_ACCESS_DENIED | ERROR_SHARING_VIOLATION) => Self::FileInUse(path),
            _ => Self::UsbIo(error),
        }
    }
}

pub fn size_text(bytes: u64) -> String {
    const MB: f64 = 1024.0 * 1024.0;
    let megabytes = bytes as f64 / MB;
    if megabytes >= 1024.0 {
        format!("{:.1} GB", megabytes / 1024.0)
    } else {
        format!("{megabytes:.1} MB")
    }
}
