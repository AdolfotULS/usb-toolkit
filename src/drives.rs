use std::{
    ffi::c_void,
    fs::{File, OpenOptions},
    io,
    os::windows::{ffi::OsStrExt, fs::OpenOptionsExt, io::AsRawHandle},
    path::{Path, PathBuf},
    ptr,
};

use windows::{
    Win32::{
        Foundation::HANDLE,
        Storage::FileSystem::{
            BusTypeUsb, GetDiskFreeSpaceExW, GetLogicalDrives, GetVolumeInformationW,
            STORAGE_BUS_TYPE,
        },
        System::{
            Diagnostics::Debug::{SEM_FAILCRITICALERRORS, SetThreadErrorMode},
            IO::DeviceIoControl,
            Ioctl::{
                IOCTL_STORAGE_GET_DEVICE_NUMBER, IOCTL_STORAGE_QUERY_PROPERTY,
                PropertyStandardQuery, STORAGE_DEVICE_DESCRIPTOR, STORAGE_DEVICE_NUMBER,
                STORAGE_PROPERTY_QUERY, StorageDeviceProperty,
            },
            SystemInformation::GetSystemWindowsDirectoryW,
        },
    },
    core::PCWSTR,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Drive {
    pub root: PathBuf,
    pub label: String,
    pub file_system: String,
    pub total: u64,
    pub free: u64,
    pub serial: u32,
}

impl Drive {
    pub fn is_same_volume(&self, other: &Self) -> bool {
        self.root == other.root && self.serial == other.serial
    }

    pub fn name(&self) -> String {
        let letter = self.root.display().to_string();
        let letter = letter.trim_end_matches('\\');
        let label = if self.label.is_empty() { "No label" } else { &self.label };
        format!("{letter} {label}")
    }
}

struct Volume {
    letter: char,
    bus: STORAGE_BUS_TYPE,
    disk: u32,
}

struct SystemVolume {
    letter: char,
    disk: u32,
}

pub fn usb_drives() -> io::Result<Vec<Drive>> {
    // Without this, Windows shows a dialog for every empty card reader.
    unsafe { SetThreadErrorMode(SEM_FAILCRITICALERRORS, None)? };
    let system = system_volume()?;
    let mask = unsafe { GetLogicalDrives() };
    let letters = ('A'..='Z').enumerate().filter(|(bit, _)| mask & (1 << bit) != 0);
    Ok(letters
        .filter_map(|(_, letter)| Volume::query(letter).ok())
        .filter(|volume| is_offered(volume, &system))
        .filter_map(|volume| describe(volume.letter).ok())
        .collect())
}

pub fn free_space(folder: &Path) -> io::Result<u64> {
    Ok(space(folder)?.0)
}

fn is_offered(volume: &Volume, system: &SystemVolume) -> bool {
    volume.bus == BusTypeUsb && volume.letter != system.letter && volume.disk != system.disk
}

fn system_volume() -> io::Result<SystemVolume> {
    let mut buffer = [0; 260];
    let length = unsafe { GetSystemWindowsDirectoryW(Some(&mut buffer)) };
    let letter = char::from_u32(buffer[0].into())
        .filter(|letter| length > 0 && letter.is_ascii_alphabetic())
        .ok_or_else(|| io::Error::other("Windows did not report which disk is the system disk"))?
        .to_ascii_uppercase();
    let disk = open_volume(letter).and_then(|device| disk_number(&device))?;
    Ok(SystemVolume { letter, disk })
}

impl Volume {
    fn query(letter: char) -> io::Result<Self> {
        let device = open_volume(letter)?;
        Ok(Self { letter, bus: bus_type(&device)?, disk: disk_number(&device)? })
    }
}

/// Requesting no access rights is enough to query the device and needs no administrator.
fn open_volume(letter: char) -> io::Result<File> {
    OpenOptions::new().access_mode(0).open(format!(r"\\.\{letter}:"))
}

fn bus_type(device: &File) -> io::Result<STORAGE_BUS_TYPE> {
    let query = STORAGE_PROPERTY_QUERY {
        PropertyId: StorageDeviceProperty,
        QueryType: PropertyStandardQuery,
        ..Default::default()
    };
    let descriptor: STORAGE_DEVICE_DESCRIPTOR =
        control(device, IOCTL_STORAGE_QUERY_PROPERTY, Some(&query))?;
    Ok(descriptor.BusType)
}

fn disk_number(device: &File) -> io::Result<u32> {
    let number: STORAGE_DEVICE_NUMBER =
        control::<(), _>(device, IOCTL_STORAGE_GET_DEVICE_NUMBER, None)?;
    Ok(number.DeviceNumber)
}

fn control<I, O: Default>(device: &File, code: u32, input: Option<&I>) -> io::Result<O> {
    let mut output = O::default();
    let mut returned = 0;
    let input_size = if input.is_some() { size_of::<I>() as u32 } else { 0 };
    // SAFETY: both pointers refer to live values and are passed with their exact sizes.
    unsafe {
        DeviceIoControl(
            HANDLE(device.as_raw_handle()),
            code,
            input.map(|input| ptr::from_ref(input).cast::<c_void>()),
            input_size,
            Some(ptr::from_mut(&mut output).cast()),
            size_of::<O>() as u32,
            Some(&mut returned),
            None,
        )?;
    }
    Ok(output)
}

fn describe(letter: char) -> io::Result<Drive> {
    let root = PathBuf::from(format!("{letter}:\\"));
    let (mut label, mut file_system, mut serial) = ([0; 261], [0; 261], 0);
    unsafe {
        GetVolumeInformationW(
            PCWSTR(wide(&root).as_ptr()),
            Some(&mut label),
            Some(&mut serial),
            None,
            None,
            Some(&mut file_system),
        )?;
    }
    let (free, total) = space(&root)?;
    let (label, file_system) = (text(&label), text(&file_system));
    Ok(Drive { root, label, file_system, total, free, serial })
}

fn space(folder: &Path) -> io::Result<(u64, u64)> {
    let (mut free, mut total) = (0, 0);
    unsafe {
        GetDiskFreeSpaceExW(
            PCWSTR(wide(folder).as_ptr()),
            Some(&mut free),
            Some(&mut total),
            None,
        )?;
    }
    Ok((free, total))
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}

fn text(buffer: &[u16]) -> String {
    let end = buffer.iter().position(|unit| *unit == 0).unwrap_or(buffer.len());
    String::from_utf16_lossy(&buffer[..end])
}

#[cfg(test)]
mod tests {
    use windows::Win32::Storage::FileSystem::BusTypeNvme;

    use super::*;

    const SYSTEM: SystemVolume = SystemVolume { letter: 'C', disk: 0 };

    #[test]
    fn offers_usb_volumes_only() {
        assert!(is_offered(&Volume { letter: 'E', bus: BusTypeUsb, disk: 1 }, &SYSTEM));
        assert!(!is_offered(&Volume { letter: 'D', bus: BusTypeNvme, disk: 1 }, &SYSTEM));
    }

    #[test]
    fn never_offers_the_system_disk_even_when_it_is_usb() {
        assert!(!is_offered(&Volume { letter: 'C', bus: BusTypeUsb, disk: 0 }, &SYSTEM));
        assert!(!is_offered(&Volume { letter: 'E', bus: BusTypeUsb, disk: 0 }, &SYSTEM));
    }

    #[test]
    fn reads_the_real_system_volume_without_administrator() {
        let system = system_volume().unwrap();
        assert!(Volume::query(system.letter).is_ok());
        assert!(usb_drives().unwrap().iter().all(|drive| !drive.name().starts_with(system.letter)));
        assert!(describe(system.letter).unwrap().total > 0);
    }
}
