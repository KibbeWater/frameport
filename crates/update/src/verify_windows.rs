//! Authenticode verification of the installer.
#![expect(unsafe_code, reason = "WinVerifyTrust has no safe wrapper")]

use crate::feed::rejected;
use frameport_core::{Error, Result};
use std::{os::windows::ffi::OsStrExt, path::Path, ptr};
use windows_sys::Win32::Security::{
    Cryptography::{CERT_NAME_ATTR_TYPE, CertGetNameStringW, szOID_COMMON_NAME},
    WinTrust::{
        WINTRUST_ACTION_GENERIC_VERIFY_V2, WINTRUST_DATA, WINTRUST_DATA_0, WINTRUST_FILE_INFO,
        WTD_CHOICE_FILE, WTD_REVOCATION_CHECK_CHAIN_EXCLUDE_ROOT, WTD_REVOKE_WHOLECHAIN,
        WTD_STATEACTION_CLOSE, WTD_STATEACTION_VERIFY, WTD_UI_NONE, WTHelperGetProvCertFromChain,
        WTHelperGetProvSignerFromChain, WTHelperProvDataFromStateData, WinVerifyTrust,
    },
};

pub async fn verify(installer: &Path, publisher: &str) -> Result<()> {
    let installer = installer.to_owned();
    let signer = tokio::task::spawn_blocking(move || trusted_signer(&installer))
        .await
        .map_err(|_| Error::internal("The signature check stopped unexpectedly."))??;
    if signer != publisher {
        tracing::warn!("installer has a different publisher");
        return Err(super::untrusted());
    }
    Ok(())
}

/// The digest in the signed update metadata already covers the installer.
pub async fn verify_intact(_: &Path) -> Result<()> {
    Ok(())
}

/// Common name of the certificate that signed `file`, once Windows trusts it.
fn trusted_signer(file: &Path) -> Result<String> {
    let path: Vec<u16> = file.as_os_str().encode_wide().chain([0]).collect();
    let mut file_info = WINTRUST_FILE_INFO {
        cbStruct: size_of::<WINTRUST_FILE_INFO>() as u32,
        pcwszFilePath: path.as_ptr(),
        ..Default::default()
    };
    let mut data = WINTRUST_DATA {
        cbStruct: size_of::<WINTRUST_DATA>() as u32,
        dwUIChoice: WTD_UI_NONE,
        fdwRevocationChecks: WTD_REVOKE_WHOLECHAIN,
        dwUnionChoice: WTD_CHOICE_FILE,
        Anonymous: WINTRUST_DATA_0 { pFile: &mut file_info },
        dwStateAction: WTD_STATEACTION_VERIFY,
        dwProvFlags: WTD_REVOCATION_CHECK_CHAIN_EXCLUDE_ROOT,
        ..Default::default()
    };
    let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;

    // SAFETY: `data`, `file_info` and `path` outlive both calls, and the state
    // created by VERIFY is released by CLOSE below on every path.
    let status = unsafe { WinVerifyTrust(ptr::null_mut(), &mut action, (&raw mut data).cast()) };
    let signer = if status == 0 {
        // SAFETY: the state is valid until CLOSE.
        unsafe { signer_name(&data) }
    } else {
        tracing::warn!(status = format!("{status:#010x}"), "installer signature check failed");
        None
    };
    data.dwStateAction = WTD_STATEACTION_CLOSE;
    // SAFETY: same structures as above, with the state that VERIFY returned.
    unsafe { WinVerifyTrust(ptr::null_mut(), &mut action, (&raw mut data).cast()) };

    signer
        .ok_or_else(|| rejected("Windows does not trust the signature of the update. Nothing was installed."))
}

/// # Safety
/// `data` must hold the open state of a successful `WinVerifyTrust` call.
unsafe fn signer_name(data: &WINTRUST_DATA) -> Option<String> {
    // SAFETY: each pointer comes from the open state and is checked before use.
    unsafe {
        let provider = WTHelperProvDataFromStateData(data.hWVTStateData);
        if provider.is_null() {
            return None;
        }
        let signer = WTHelperGetProvSignerFromChain(provider, 0, 0, 0);
        if signer.is_null() {
            return None;
        }
        // Index 0 is the signing certificate itself.
        let certificate = WTHelperGetProvCertFromChain(signer, 0);
        if certificate.is_null() || (*certificate).pCert.is_null() {
            return None;
        }
        let mut name = [0u16; 512];
        let length = CertGetNameStringW(
            (*certificate).pCert,
            CERT_NAME_ATTR_TYPE,
            0,
            szOID_COMMON_NAME.cast(),
            name.as_mut_ptr(),
            name.len() as u32,
        ) as usize;
        // The length counts the terminator. 1 means the attribute is absent.
        (length > 1).then(|| String::from_utf16_lossy(&name[..length - 1]))
    }
}
