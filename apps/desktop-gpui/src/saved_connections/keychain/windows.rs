use std::{fmt::Write, io, ptr, slice};

use sha2::{Digest, Sha256};
use windows_sys::Win32::{
    Foundation::ERROR_NOT_FOUND,
    Security::Credentials::{
        CRED_MAX_CREDENTIAL_BLOB_SIZE, CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW,
        CredDeleteW, CredFree, CredReadW, CredWriteW,
    },
};

use super::{Passwords, SystemKeychain};
use crate::i18n::{tr, tr_args};

fn target_name(account: &str) -> Vec<u16> {
    // Windows compares target names case-insensitively. SSH usernames and fingerprints
    // are case-sensitive, so hash the exact identity used by ConnectionStore.
    let mut target = String::from("ITerm/SSH/v1/");
    for byte in Sha256::digest(account.as_bytes()) {
        write!(target, "{byte:02x}").expect("writing to a String");
    }
    target.encode_utf16().chain([0]).collect()
}

impl Passwords for SystemKeychain {
    fn read(&self, account: &str) -> Result<Option<String>, String> {
        let target = target_name(account);
        let mut raw = ptr::null_mut();
        // SAFETY: target is NUL-terminated and raw receives the allocation on success.
        if unsafe { CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut raw) } == 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(ERROR_NOT_FOUND as i32) {
                return Ok(None);
            }
            return Err(tr_args(
                "connection-read-keychain",
                &[("error", &error.to_string())],
            ));
        }
        // SAFETY: WinCred owns the credential and its blob until CredFree. A zero-length
        // blob may have a null pointer. Copy the bytes before releasing the allocation.
        let bytes = unsafe {
            let cred = &*raw;
            let bytes = if cred.CredentialBlobSize == 0 {
                Vec::new()
            } else {
                slice::from_raw_parts(cred.CredentialBlob, cred.CredentialBlobSize as usize)
                    .to_vec()
            };
            CredFree(raw.cast());
            bytes
        };
        String::from_utf8(bytes)
            .map(Some)
            .map_err(|_| tr("connection-invalid-keychain-password"))
    }

    fn write(&self, account: &str, password: Option<&str>) -> Result<(), String> {
        let mut target = target_name(account);
        let result = if let Some(value) = password {
            if value.len() > CRED_MAX_CREDENTIAL_BLOB_SIZE as usize {
                return Err(tr("connection-windows-password-too-long"));
            }
            let credential = CREDENTIALW {
                Type: CRED_TYPE_GENERIC,
                TargetName: target.as_mut_ptr(),
                CredentialBlob: value.as_ptr().cast_mut(),
                CredentialBlobSize: value.len() as u32,
                Persist: CRED_PERSIST_LOCAL_MACHINE,
                ..Default::default()
            };
            // SAFETY: CredWriteW reads the target and blob during the call. Both outlive it.
            unsafe { CredWriteW(&credential, 0) }
        } else {
            // SAFETY: target is a NUL-terminated UTF-16 string valid throughout the call.
            unsafe { CredDeleteW(target.as_ptr(), CRED_TYPE_GENERIC, 0) }
        };
        if result == 0 {
            let error = io::Error::last_os_error();
            if password.is_none() && error.raw_os_error() == Some(ERROR_NOT_FOUND as i32) {
                return Ok(());
            }
            return Err(tr_args(
                "connection-write-keychain",
                &[("error", &error.to_string())],
            ));
        }
        Ok(())
    }
}
