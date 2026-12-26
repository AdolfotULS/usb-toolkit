use std::time::{SystemTime, UNIX_EPOCH};

use windows::Win32::{
    Foundation::{FILETIME, SYSTEMTIME},
    Storage::FileSystem::FileTimeToLocalFileTime,
    System::Time::FileTimeToSystemTime,
};

/// Date and time on this PC of a Windows file time, in a form that is also valid in file names.
pub fn local_date(file_time: u64) -> Option<String> {
    let utc =
        FILETIME { dwLowDateTime: file_time as u32, dwHighDateTime: (file_time >> 32) as u32 };
    let (mut local, mut date) = (FILETIME::default(), SYSTEMTIME::default());
    // SAFETY: every pointer refers to a live value of the expected type.
    unsafe {
        FileTimeToLocalFileTime(&utc, &mut local).ok()?;
        FileTimeToSystemTime(&local, &mut date).ok()?;
    }
    let SYSTEMTIME { wYear, wMonth, wDay, wHour, wMinute, .. } = date;
    Some(format!("{wYear:04}-{wMonth:02}-{wDay:02} {wHour:02}.{wMinute:02}"))
}

/// Only the hour and the minute, for something that happens soon.
pub fn local_time(time: SystemTime) -> String {
    const SECONDS_FROM_1601_TO_1970: u64 = 11_644_473_600;
    let seconds = time.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    let filetime = seconds.saturating_add(SECONDS_FROM_1601_TO_1970).saturating_mul(10_000_000);
    let date = local_date(filetime).unwrap_or_default();
    date.split_once(' ').map_or_else(|| "one hour".into(), |(_, time)| time.replace('.', ":"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::names::is_valid_version;

    #[test]
    fn dates_are_valid_versions() {
        const DAY_OF_2026: u64 = 134_000_000_000_000_000;
        let date = local_date(DAY_OF_2026).unwrap();
        assert!(is_valid_version(&date) && date.len() == "2025-08-19 00.00".len(), "{date}");
        assert_eq!(local_date(u64::MAX), None);
    }
}
