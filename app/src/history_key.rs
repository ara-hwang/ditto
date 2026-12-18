//! The key for an encrypted history: 32 random bytes, protected with
//! Windows DPAPI for the signed-in user, in `history.key` next to the
//! settings. Only this Windows account can unprotect it.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use ditto_core::encryption::{self, DatabaseKey};
use rand::TryRng as _;
use windows::Win32::Foundation::{HLOCAL, LocalFree};
use windows::Win32::Security::Cryptography::{
    CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
};
use windows::core::PCWSTR;

pub const KEY_FILE: &str = "history.key";
/// Extra DPAPI entropy, so the blob only unprotects for this purpose.
const ENTROPY: &[u8] = b"Ditto history key v1";

pub fn path(directory: &Path) -> PathBuf {
    directory.join(KEY_FILE)
}

/// The saved key, or `None` when there is none yet.
pub fn load(directory: &Path) -> io::Result<Option<DatabaseKey>> {
    let protected = match fs::read(path(directory)) {
        Ok(protected) => protected,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut bytes = unprotect(&protected)?;
    let key = <[u8; 32]>::try_from(bytes.as_slice())
        .map(DatabaseKey::from_bytes)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "history.key is damaged"));
    bytes.fill(0);
    key.map(Some)
}

/// The saved key, made and saved first when there is none.
pub fn load_or_create(directory: &Path) -> io::Result<DatabaseKey> {
    if let Some(key) = load(directory)? {
        return Ok(key);
    }
    let mut bytes = [0u8; 32];
    rand::rngs::SysRng
        .try_fill_bytes(&mut bytes)
        .map_err(io::Error::other)?;
    let key = DatabaseKey::from_bytes(bytes);
    bytes.fill(0);
    let protected = protect(key.as_bytes())?;
    let target = path(directory);
    let temporary = directory.join(format!("{KEY_FILE}.new"));
    fs::write(&temporary, protected)?;
    fs::OpenOptions::new()
        .write(true)
        .open(&temporary)?
        .sync_all()?;
    fs::rename(&temporary, &target)?;
    // Read it back, so a key that can't be unprotected is never used.
    match load(directory)? {
        Some(saved) if saved == key => Ok(key),
        _ => Err(io::Error::other(
            "The saved history key could not be read back",
        )),
    }
}

/// Brings the history file in line with the "encrypt history" setting
/// before anything opens it, and sets the key for every connection after.
/// A failed conversion leaves the file as it was, so Ditto still opens it.
pub fn prepare(directory: &Path, history: &Path, encrypt: bool) {
    let key = match load(directory) {
        Ok(key) => key,
        Err(error) => {
            crate::log_error!("Could not read the history key: {error}");
            None
        }
    };
    let state = match encryption::is_encrypted(history, key.as_ref()) {
        Ok(state) => state,
        Err(error) => {
            crate::log_error!("Could not check whether the history is encrypted: {error}");
            encryption::set_database_key(key);
            return;
        }
    };
    if encrypt {
        let key = match key.map_or_else(|| load_or_create(directory), Ok) {
            Ok(key) => key,
            Err(error) => {
                crate::log_error!("Could not make a history key: {error}");
                return;
            }
        };
        if state == Some(false) {
            match encryption::encrypt_database(history, &key) {
                Ok(kept) => crate::log::write(
                    "INFO",
                    format_args!(
                        "Encrypted the history. The previous, unencrypted file is kept at {}",
                        kept.display()
                    ),
                ),
                Err(error) => crate::log_error!("Could not encrypt the history: {error}"),
            }
        }
        encryption::set_database_key(Some(key));
    } else if state == Some(true) {
        let Some(key) = key else {
            return;
        };
        match encryption::decrypt_database(history, &key) {
            Ok(kept) => {
                crate::log::write(
                    "INFO",
                    format_args!(
                        "Decrypted the history. The previous, encrypted file is kept at {}",
                        kept.display()
                    ),
                );
                encryption::set_database_key(None);
            }
            Err(error) => {
                crate::log_error!("Could not decrypt the history: {error}");
                encryption::set_database_key(Some(key));
            }
        }
    } else {
        encryption::set_database_key(None);
    }
}

fn protect(data: &[u8]) -> io::Result<Vec<u8>> {
    let input = blob(data);
    let entropy = blob(ENTROPY);
    let mut output = CRYPT_INTEGER_BLOB::default();
    unsafe {
        CryptProtectData(
            &input,
            PCWSTR::null(),
            Some(&entropy),
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    }
    .map_err(io::Error::other)?;
    Ok(take(output))
}

fn unprotect(data: &[u8]) -> io::Result<Vec<u8>> {
    let input = blob(data);
    let entropy = blob(ENTROPY);
    let mut output = CRYPT_INTEGER_BLOB::default();
    unsafe {
        CryptUnprotectData(
            &input,
            None,
            Some(&entropy),
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut output,
        )
    }
    .map_err(io::Error::other)?;
    Ok(take(output))
}

fn blob(data: &[u8]) -> CRYPT_INTEGER_BLOB {
    CRYPT_INTEGER_BLOB {
        cbData: data.len() as u32,
        pbData: data.as_ptr().cast_mut(),
    }
}

/// Copies a DPAPI output blob, wipes it and frees it.
fn take(output: CRYPT_INTEGER_BLOB) -> Vec<u8> {
    if output.pbData.is_null() {
        return Vec::new();
    }
    let bytes = unsafe { std::slice::from_raw_parts_mut(output.pbData, output.cbData as usize) };
    let copy = bytes.to_vec();
    bytes.fill(0);
    unsafe {
        let _ = LocalFree(Some(HLOCAL(output.pbData.cast())));
    }
    copy
}

#[cfg(test)]
mod tests {
    use super::{load, load_or_create, protect, unprotect};

    #[test]
    fn dpapi_round_trips() {
        let protected = protect(b"secret").unwrap();
        assert_ne!(protected, b"secret");
        assert_eq!(unprotect(&protected).unwrap(), b"secret");
    }

    #[test]
    fn a_key_is_made_once_and_kept() {
        let dir = tempfile::tempdir().unwrap();
        assert!(load(dir.path()).unwrap().is_none());
        let first = load_or_create(dir.path()).unwrap();
        let second = load_or_create(dir.path()).unwrap();
        assert_eq!(first, second);
        assert_eq!(load(dir.path()).unwrap(), Some(first));
    }
}
