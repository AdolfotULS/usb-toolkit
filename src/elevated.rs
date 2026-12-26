//! Runs a program as administrator. Only the extraction of Intel RST needs it.

use std::{
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

use windows::{
    Win32::{
        Foundation::{CloseHandle, ERROR_CANCELLED, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT},
        System::Com::{
            COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
        },
        System::Threading::{GetExitCodeProcess, WaitForSingleObject},
        UI::Shell::{
            SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW,
        },
    },
    core::{HSTRING, PCWSTR, w},
};

use crate::error::{Error, Result};

const LIMIT: Duration = Duration::from_secs(10 * 60);
const POLL_MILLISECONDS: u32 = 200;

struct Process(HANDLE);

impl Drop for Process {
    fn drop(&mut self) {
        // SAFETY: Windows gave this handle to us and nothing else closes it.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// Windows can use shell extensions to open a program, and they need COM.
struct Com;

impl Com {
    fn start() -> Option<Self> {
        // SAFETY: when it succeeds, `drop` balances it on the same thread.
        let result =
            unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
        result.is_ok().then_some(Self)
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        // SAFETY: only exists after a successful start.
        unsafe { CoUninitialize() };
    }
}

/// Returns the exit code. Windows asks the user first. A program with more rights than this app
/// cannot be stopped from here, so cancelling only stops waiting for it.
pub fn run(program: &Path, arguments: &str, cancel: &AtomicBool) -> Result<u32> {
    let failed = |error: windows::core::Error| Error::SetupFailed(error.message());
    let (file, arguments) = (HSTRING::from(program), HSTRING::from(arguments));
    let folder = program.parent().map(HSTRING::from).unwrap_or_default();
    const SW_SHOWNORMAL: i32 = 1;
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR(arguments.as_ptr()),
        lpDirectory: PCWSTR(folder.as_ptr()),
        nShow: SW_SHOWNORMAL,
        ..Default::default()
    };
    let started = {
        // Only for this call: a thread with COM should not wait without processing messages.
        let _com = Com::start();
        // SAFETY: every text outlives the call.
        unsafe { ShellExecuteExW(&mut info) }
    };
    if let Err(error) = started {
        let is_refused = error.code() == ERROR_CANCELLED.to_hresult();
        return Err(if is_refused { Error::PermissionRefused } else { failed(error) });
    }
    if info.hProcess.is_invalid() {
        return Err(Error::SetupFailed("Windows did not start it".into()));
    }
    let process = Process(info.hProcess);
    let start = Instant::now();
    loop {
        // SAFETY: the handle stays open while `process` lives.
        match unsafe { WaitForSingleObject(process.0, POLL_MILLISECONDS) } {
            WAIT_OBJECT_0 => break,
            WAIT_TIMEOUT if cancel.load(Ordering::Relaxed) => return Err(Error::Cancelled),
            WAIT_TIMEOUT if start.elapsed() < LIMIT => {}
            WAIT_TIMEOUT => {
                return Err(Error::SetupFailed(
                    "it did not finish in 10 minutes and may still be running".into(),
                ));
            }
            _ => return Err(failed(windows::core::Error::from_thread())),
        }
    }
    let mut code = 0;
    // SAFETY: the same handle, and a live value for the result.
    unsafe { GetExitCodeProcess(process.0, &mut code) }.map_err(failed)?;
    Ok(code)
}
