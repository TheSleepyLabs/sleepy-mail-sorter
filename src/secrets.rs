//! The Bridge password. First choice: the system keyring (Secret Service on Linux,
//! Keychain on macOS, Credential Manager on Windows). If no keyring works (for example
//! KDE Wallet is turned off), it goes in `<config>/secret`, readable only by you.
//!
//! The password is never printed or logged anywhere.

use crate::paths::{Paths, write_private};
use anyhow::{Context, Result};
use std::fs;

const SERVICE: &str = "sleepy-mail-sorter";
pub const NO_KEYRING_ENV: &str = "SLEEPY_MAIL_SORTER_NO_KEYRING";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Store {
    Keyring,
    File,
}

impl Store {
    pub fn describe(self, paths: &Paths) -> String {
        match self {
            Store::Keyring => "your system keyring".into(),
            Store::File => format!("{} (only you can read it)", paths.secret_file().display()),
        }
    }
}

/// Keyring entries are keyed by service; a test home gets its own service name so test
/// runs can never overwrite the real saved password.
fn service_name(paths: &Paths) -> String {
    match &paths.home_override {
        Some(dir) => format!("{SERVICE}:{}", dir.display()),
        None => SERVICE.to_string(),
    }
}

pub fn keyring_allowed() -> bool {
    std::env::var_os(NO_KEYRING_ENV).is_none_or(|v| v.is_empty() || v == "0")
}

fn entry(paths: &Paths, username: &str) -> Option<keyring::Entry> {
    if !keyring_allowed() {
        return None;
    }
    match keyring::Entry::new(&service_name(paths), username) {
        Ok(e) => Some(e),
        Err(e) => {
            crate::ui::debug(&format!("keyring not available: {e}"));
            None
        }
    }
}

/// Is a working keyring available? (Used by doctor/status and the wizard notice.)
pub fn keyring_status() -> std::result::Result<(), String> {
    if !keyring_allowed() {
        return Err(format!("turned off with {NO_KEYRING_ENV}"));
    }
    match keyring::Entry::store_status() {
        Ok(()) => Ok(()),
        Err(e) => Err(e.to_string()),
    }
}

/// Save the password. Tries the keyring and reads it back to be sure; otherwise the file.
pub fn save(paths: &Paths, username: &str, password: &str) -> Result<Store> {
    if let Some(e) = entry(paths, username)
        && e.set_password(password).is_ok()
        && e.get_password().ok().as_deref() == Some(password)
    {
        // A stale fallback file would be confusing (and less safe): remove it.
        let _ = fs::remove_file(paths.secret_file());
        return Ok(Store::Keyring);
    }
    let body = format!("{username}\n{password}\n");
    write_private(&paths.secret_file(), body.as_bytes())
        .context("could not save the Bridge password")?;
    Ok(Store::File)
}

/// Read the password back: keyring first, then the file.
pub fn load(paths: &Paths, username: &str) -> Result<Option<(String, Store)>> {
    if let Some(e) = entry(paths, username)
        && let Ok(p) = e.get_password()
    {
        return Ok(Some((p, Store::Keyring)));
    }
    let file = paths.secret_file();
    if !file.exists() {
        return Ok(None);
    }
    let text = fs::read_to_string(&file).context("could not read the saved password file")?;
    let mut lines = text.lines();
    let user = lines.next().unwrap_or_default();
    let pass = lines.next().unwrap_or_default();
    if user != username || pass.is_empty() {
        return Ok(None);
    }
    Ok(Some((pass.to_string(), Store::File)))
}

/// Delete the password from both places. Returns what was removed.
pub fn forget(paths: &Paths, username: &str) -> Vec<Store> {
    let mut removed = Vec::new();
    if let Some(e) = entry(paths, username)
        && e.delete_credential().is_ok()
    {
        removed.push(Store::Keyring);
    }
    if fs::remove_file(paths.secret_file()).is_ok() {
        removed.push(Store::File);
    }
    removed
}

/// Plain-English help for turning a keyring on (shown when the file fallback is used).
pub fn keyring_help() -> &'static str {
    if cfg!(target_os = "linux") {
        "To keep it in a keyring instead: on KDE open System Settings > KDE Wallet, tick \
\"Enable the KDE wallet subsystem\" and \"Use KWallet for the Secret Service interface\", \
click Apply, then run `sleepy-mail-sorter connect` again. On GNOME the keyring is on by default."
    } else {
        "Run `sleepy-mail-sorter connect` again once your system keychain is available."
    }
}

/// On Unix, warn if the fallback file can be read by other users.
#[cfg(unix)]
pub fn file_is_private(paths: &Paths) -> Option<bool> {
    use std::os::unix::fs::PermissionsExt;
    let meta = fs::metadata(paths.secret_file()).ok()?;
    Some(meta.permissions().mode() & 0o077 == 0)
}

#[cfg(not(unix))]
pub fn file_is_private(_paths: &Paths) -> Option<bool> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_fallback_round_trip() {
        // Force the file path so this test never touches a real keyring.
        // SAFETY: tests in this module are the only ones reading this variable.
        unsafe { std::env::set_var(NO_KEYRING_ENV, "1") };
        let dir = crate::testutil::temp_dir("secrets");
        let paths = Paths::for_test(&dir);
        assert!(load(&paths, "me@proton.me").unwrap().is_none());
        assert_eq!(
            save(&paths, "me@proton.me", "s3cret pass").unwrap(),
            Store::File
        );
        let (p, s) = load(&paths, "me@proton.me").unwrap().unwrap();
        assert_eq!((p.as_str(), s), ("s3cret pass", Store::File));
        // Another username must not get this password.
        assert!(load(&paths, "other@proton.me").unwrap().is_none());
        #[cfg(unix)]
        assert_eq!(file_is_private(&paths), Some(true));
        assert_eq!(forget(&paths, "me@proton.me"), vec![Store::File]);
        assert!(load(&paths, "me@proton.me").unwrap().is_none());
    }

    #[test]
    fn test_home_uses_its_own_keyring_service() {
        let dir = crate::testutil::temp_dir("svc");
        assert_ne!(service_name(&Paths::for_test(&dir)), SERVICE);
    }
}
