//! Login and password storage. Never written to a file by us.
//!
//! Windows: Credential Manager. macOS: Keychain. Linux: Secret Service
//! (GNOME Keyring, KWallet, KeePassXC) and, when none is running, the kernel
//! keyring, which lives in memory only and is gone after a reboot.

use keyring::Entry;
use serde::{Deserialize, Serialize};

const SERVICE: &str = "ite-cli";

#[derive(Clone, Serialize, Deserialize)]
pub struct Creds {
    pub login: String,
    pub password: String,
}

/// Stores in order of preference, with a name to show the user.
#[cfg(target_os = "linux")]
fn stores(profile: &str) -> Vec<(&'static str, keyring::Result<Entry>)> {
    use keyring::{keyutils::KeyutilsCredential, secret_service::SsCredential};
    vec![
        (
            "system keyring",
            SsCredential::new_with_target(None, SERVICE, profile)
                .map(|c| Entry::new_with_credential(Box::new(c))),
        ),
        (
            "kernel keyring, until reboot",
            KeyutilsCredential::new_with_target(None, SERVICE, profile)
                .map(|c| Entry::new_with_credential(Box::new(c))),
        ),
    ]
}

#[cfg(not(target_os = "linux"))]
fn stores(profile: &str) -> Vec<(&'static str, keyring::Result<Entry>)> {
    vec![("system credential store", Entry::new(SERVICE, profile))]
}

pub fn load(profile: &str) -> Option<Creds> {
    stores(profile).into_iter().find_map(|(_, entry)| {
        let secret = entry.ok()?.get_password().ok()?;
        serde_json::from_str(&secret).ok()
    })
}

/// Returns the name of the store that accepted the credentials.
pub fn save(profile: &str, creds: &Creds) -> Result<&'static str, String> {
    let secret = serde_json::to_string(creds).map_err(|e| e.to_string())?;
    let mut last = String::from("no credential store");
    for (name, entry) in stores(profile) {
        match entry.and_then(|e| e.set_password(&secret)) {
            Ok(()) => return Ok(name),
            Err(e) => last = e.to_string(),
        }
    }
    Err(last)
}

pub fn delete(profile: &str) -> bool {
    let mut removed = false;
    for (_, entry) in stores(profile) {
        removed |= entry.is_ok_and(|e| e.delete_credential().is_ok());
    }
    removed
}
