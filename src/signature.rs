//! Who signed an executable file and which version it says it is. Nothing here runs the file.

use std::{
    ffi::c_void, fs::File, os::windows::io::AsRawHandle, path::Path, ptr, slice::from_raw_parts,
};

use windows::{
    Win32::{
        Foundation::{
            CERT_E_REVOCATION_FAILURE, CRYPT_E_NO_REVOCATION_CHECK, CRYPT_E_REVOCATION_OFFLINE,
            HANDLE, HWND, TRUST_E_NOSIGNATURE,
        },
        Security::{
            Cryptography::{CERT_CONTEXT, CERT_NAME_ATTR_TYPE, CertGetNameStringW},
            WinTrust::{
                WINTRUST_ACTION_GENERIC_VERIFY_V2, WINTRUST_DATA, WINTRUST_DATA_0,
                WINTRUST_FILE_INFO, WTD_CHOICE_FILE, WTD_REVOCATION_CHECK_CHAIN_EXCLUDE_ROOT,
                WTD_REVOCATION_CHECK_NONE, WTD_REVOKE_NONE, WTD_REVOKE_WHOLECHAIN,
                WTD_STATEACTION_CLOSE, WTD_STATEACTION_VERIFY, WTD_UI_NONE,
                WTHelperGetProvCertFromChain, WTHelperGetProvSignerFromChain,
                WTHelperProvDataFromStateData, WinVerifyTrust,
            },
        },
        Storage::FileSystem::{
            GetFileVersionInfoSizeW, GetFileVersionInfoW, VS_FIXEDFILEINFO, VerQueryValueW,
        },
    },
    core::{HRESULT, HSTRING, PCWSTR, s, w},
};

use crate::error::{Error, Result};

/// The organization in the certificate of a valid embedded signature. `file` is the one that is
/// checked, so it has to be open without letting others write to it until the file is used.
pub fn signer(file: &File, path: &Path) -> Result<String> {
    let invalid = |code: HRESULT| Error::InvalidSignature {
        path: path.display().to_string(),
        detail: if code == TRUST_E_NOSIGNATURE {
            "it has no signature".to_owned()
        } else {
            code.message().trim().trim_end_matches('.').to_owned()
        },
    };
    match verify(file, path, true) {
        // Without internet Windows accepts it too; one that is known to be revoked never gets here.
        Err(code)
            if [
                CERT_E_REVOCATION_FAILURE,
                CRYPT_E_NO_REVOCATION_CHECK,
                CRYPT_E_REVOCATION_OFFLINE,
            ]
            .contains(&code) =>
        {
            verify(file, path, false)
        }
        result => result,
    }
    .map_err(invalid)?
    .ok_or_else(|| Error::InvalidSignature {
        path: path.display().to_string(),
        detail: "its certificate does not name an organization".into(),
    })
}

fn verify(
    file: &File,
    path: &Path,
    checks_revocation: bool,
) -> std::result::Result<Option<String>, HRESULT> {
    let name = HSTRING::from(path);
    let mut subject = WINTRUST_FILE_INFO {
        cbStruct: size_of::<WINTRUST_FILE_INFO>() as u32,
        pcwszFilePath: PCWSTR(name.as_ptr()),
        hFile: HANDLE(file.as_raw_handle()),
        pgKnownSubject: ptr::null_mut(),
    };
    let (checks, flags) = if checks_revocation {
        (WTD_REVOKE_WHOLECHAIN, WTD_REVOCATION_CHECK_CHAIN_EXCLUDE_ROOT)
    } else {
        (WTD_REVOKE_NONE, WTD_REVOCATION_CHECK_NONE)
    };
    let mut data = WINTRUST_DATA {
        cbStruct: size_of::<WINTRUST_DATA>() as u32,
        dwUIChoice: WTD_UI_NONE,
        fdwRevocationChecks: checks,
        dwUnionChoice: WTD_CHOICE_FILE,
        Anonymous: WINTRUST_DATA_0 { pFile: &mut subject },
        dwStateAction: WTD_STATEACTION_VERIFY,
        dwProvFlags: flags,
        ..Default::default()
    };
    let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;
    // SAFETY: `data` and everything it points to outlive both calls, and the state that the first
    // one creates is only read before the second one releases it.
    unsafe {
        let mut run = |data: &mut WINTRUST_DATA| {
            WinVerifyTrust(HWND::default(), &mut action, ptr::from_mut(data).cast())
        };
        let code = HRESULT(run(&mut data));
        let organization = if code.is_ok() { organization(data.hWVTStateData) } else { None };
        data.dwStateAction = WTD_STATEACTION_CLOSE;
        run(&mut data);
        code.ok().map(|()| organization).map_err(|_| code)
    }
}

/// # Safety
/// `state` has to come from a successful verification that was not closed yet.
unsafe fn organization(state: HANDLE) -> Option<String> {
    unsafe {
        let data = WTHelperProvDataFromStateData(state).as_mut()?;
        let signer = WTHelperGetProvSignerFromChain(data, 0, false, 0).as_mut()?;
        let certificate = WTHelperGetProvCertFromChain(signer, 0).as_ref()?;
        attribute(certificate.pCert.as_ref()?)
    }
}

fn attribute(certificate: &CERT_CONTEXT) -> Option<String> {
    let organization = s!("2.5.4.10");
    let read = |buffer| unsafe {
        CertGetNameStringW(
            certificate,
            CERT_NAME_ATTR_TYPE,
            0,
            Some(organization.as_ptr().cast::<c_void>()),
            buffer,
        )
    };
    let mut buffer = vec![0; read(None) as usize];
    let length = read(Some(&mut buffer)) as usize;
    // The length includes the final zero, so an attribute that is missing has 1.
    let name = String::from_utf16(buffer.get(..length.checked_sub(1)?)?).ok()?;
    Some(name).filter(|name| !name.is_empty())
}

/// The numeric version in the resources of the file.
pub fn file_version(path: &Path) -> Option<String> {
    let name = HSTRING::from(path);
    // SAFETY: the buffer has the size that Windows asked for, and the value is copied from inside
    // it after checking its length.
    let info = unsafe {
        let size = GetFileVersionInfoSizeW(&name, None);
        if size == 0 {
            return None;
        }
        let mut buffer = vec![0_u8; size as usize];
        GetFileVersionInfoW(&name, None, size, buffer.as_mut_ptr().cast()).ok()?;
        let (mut value, mut length) = (ptr::null_mut(), 0);
        let is_found =
            VerQueryValueW(buffer.as_ptr().cast(), w!("\\"), &mut value, &mut length).as_bool();
        if !is_found || value.is_null() || (length as usize) < size_of::<VS_FIXEDFILEINFO>() {
            return None;
        }
        let bytes = from_raw_parts(value.cast::<u8>(), size_of::<VS_FIXEDFILEINFO>());
        ptr::read_unaligned(bytes.as_ptr().cast::<VS_FIXEDFILEINFO>())
    };
    let (high, low) = (info.dwFileVersionMS, info.dwFileVersionLS);
    let part = |value: u32| [value >> 16, value & 0xffff];
    let [major, minor] = part(high);
    let [build, revision] = part(low);
    (major > 0).then(|| format!("{major}.{minor}.{build}.{revision}"))
}

#[cfg(test)]
mod tests {
    use std::{env, fs, path::PathBuf};

    use super::*;

    /// Part of Windows, and signed inside the file, unlike most of its programs.
    fn signed_by_microsoft() -> PathBuf {
        ["ProgramFiles(x86)", "ProgramFiles"]
            .into_iter()
            .filter_map(env::var_os)
            .map(|folder| Path::new(&folder).join(r"Microsoft\Edge\Application\msedge.exe"))
            .find(|path| path.exists())
            .expect("these tests need Microsoft Edge")
    }

    fn signer_of(path: &Path) -> Result<String> {
        signer(&File::open(path).unwrap(), path)
    }

    #[test]
    fn reads_who_signed_a_file() {
        assert_eq!(signer_of(&signed_by_microsoft()).unwrap(), "Microsoft Corporation");
    }

    #[test]
    fn rejects_a_file_without_a_signature() {
        let error = signer_of(&env::current_exe().unwrap()).unwrap_err();
        assert!(error.to_string().contains("it has no signature"), "{error}");
    }

    #[test]
    fn rejects_a_file_that_was_altered_after_it_was_signed() {
        let folder = tempfile::tempdir().unwrap();
        let copy = folder.path().join("SetupRST.exe");
        let mut content = fs::read(signed_by_microsoft()).unwrap();
        fs::write(&copy, &content).unwrap();
        assert!(signer_of(&copy).is_ok());
        let middle = content.len() / 2;
        content[middle] ^= 1;
        fs::write(&copy, content).unwrap();
        assert!(matches!(signer_of(&copy), Err(Error::InvalidSignature { .. })));
    }

    #[test]
    fn reads_the_version_inside_the_file() {
        let version = file_version(&signed_by_microsoft()).unwrap();
        assert_eq!(version.split('.').count(), 4, "{version}");
        assert_eq!(file_version(&env::current_exe().unwrap()), None);
    }
}
