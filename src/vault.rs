//! Encryption of the local data file. The key is random and lives in the
//! system's credential store, never in a file.

use std::{fs, io, path::Path};

use chacha20poly1305::{
    Key, XChaCha20Poly1305, XNonce,
    aead::{Aead, AeadCore, KeyInit, OsRng},
};
use keyring::Entry;

/// First bytes of an encrypted file. Plain JSON starts with a brace.
const MAGIC: &[u8] = b"ITE-ENC1";
const NONCE: usize = 24;

pub struct Vault(XChaCha20Poly1305);

impl Vault {
    fn new(key: &[u8]) -> Option<Self> {
        (key.len() == 32).then(|| Vault(XChaCha20Poly1305::new(Key::from_slice(key))))
    }

    /// Take the key from the store, or make one if there is none yet. Any other
    /// failure is an error: a new key would lock us out of existing data.
    fn from_entry(entry: &Entry) -> Result<Self, String> {
        let read = || match entry.get_secret() {
            Ok(k) => Vault::new(&k).map(Some).ok_or("the stored key is damaged".to_string()),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(e.to_string()),
        };
        if let Some(v) = read()? {
            return Ok(v);
        }
        entry.set_secret(&XChaCha20Poly1305::generate_key(&mut OsRng)).map_err(|e| e.to_string())?;
        // Use what was really stored, or the data could not be read next time.
        read()?.ok_or("the key was not stored".into())
    }

    /// The key for this user. On Linux only a store that survives a reboot will do.
    pub fn unlock() -> Result<Self, String> {
        const NAME: &str = "data key";
        #[cfg(target_os = "linux")]
        let entry = keyring::secret_service::SsCredential::new_with_target(None, "ite-cli", NAME)
            .map(|c| Entry::new_with_credential(Box::new(c)));
        #[cfg(not(target_os = "linux"))]
        let entry = Entry::new("ite-cli", NAME);
        Self::from_entry(&entry.map_err(|e| e.to_string())?)
    }

    pub fn seal(&self, plain: &[u8]) -> io::Result<Vec<u8>> {
        let nonce = XChaCha20Poly1305::generate_nonce(&mut OsRng);
        let secret = self.0.encrypt(&nonce, plain).map_err(|_| io::Error::other("encryption failed"))?;
        Ok([MAGIC, &nonce, &secret].concat())
    }
}

pub fn is_sealed(bytes: &[u8]) -> bool {
    bytes.starts_with(MAGIC)
}

/// Decrypt; plain data from before 0.5 passes through.
pub fn open(vault: Option<&Vault>, bytes: Vec<u8>) -> io::Result<Vec<u8>> {
    let Some(rest) = bytes.strip_prefix(MAGIC) else { return Ok(bytes) };
    let vault = vault.ok_or(io::Error::other("encrypted, and there is no key"))?;
    let (nonce, secret) = rest.split_at_checked(NONCE).ok_or(io::Error::other("cut short"))?;
    let plain = vault.0.decrypt(XNonce::from_slice(nonce), secret);
    plain.map_err(|_| io::Error::other("wrong key or damaged file"))
}

/// Whether the folder holds data that needs the key.
pub fn any_sealed(dir: &Path) -> io::Result<bool> {
    for file in fs::read_dir(dir)? {
        let path = file?.path();
        let name = path.to_string_lossy();
        if name.ends_with(".json") && !name.ends_with(".broken.json") && is_sealed(&fs::read(&path)?) {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(test)]
pub fn test_vault(n: u8) -> Vault {
    Vault::new(&[n; 32]).unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_right_key_opens_it() {
        let v = test_vault(1);
        let sealed = v.seal(b"{\"secret\"}").unwrap();
        assert!(is_sealed(&sealed) && !sealed.windows(6).any(|w| w == b"secret"));
        assert_ne!(sealed, v.seal(b"{\"secret\"}").unwrap());
        assert_eq!(open(Some(&v), sealed.clone()).unwrap(), b"{\"secret\"}");
        assert!(open(Some(&test_vault(2)), sealed.clone()).is_err());
        assert!(open(None, sealed.clone()).is_err());
        assert!(open(Some(&v), sealed[..20].to_vec()).is_err());
        let mut bad = sealed;
        *bad.last_mut().unwrap() ^= 1;
        assert!(open(Some(&v), bad).is_err());
        assert_eq!(open(None, b"{}".to_vec()).unwrap(), b"{}");
    }

    /// The real Credential Manager, under names of its own.
    #[cfg(windows)]
    #[test]
    fn windows_keeps_the_key_and_password() {
        let entry = Entry::new("ite-cli test", "data key").unwrap();
        let _ = entry.delete_credential();
        let sealed = Vault::from_entry(&entry).unwrap().seal(b"text").unwrap();
        let again = Vault::from_entry(&Entry::new("ite-cli test", "data key").unwrap()).unwrap();
        assert_eq!(open(Some(&again), sealed).unwrap(), b"text");
        entry.delete_credential().unwrap();

        use crate::creds::{self, Creds};
        let creds = Creds { login: "тест".into(), password: "пароль \"1\"".into() };
        creds::save("ite-cli test", &creds).unwrap();
        let loaded = creds::load("ite-cli test").unwrap();
        assert_eq!((loaded.login, loaded.password), (creds.login, creds.password));
        assert!(creds::delete("ite-cli test"));
        assert!(creds::load("ite-cli test").is_none());
    }
}
