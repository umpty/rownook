//! Passwords in the store of the system: the Keychain, the Credential Manager or the Secret Service.

#[cfg(target_os = "macos")]
use apple_native_keyring_store::keychain::Store;
#[cfg(target_os = "linux")]
use dbus_secret_service_keyring_store::Store;
use keyring_core::{Entry, Error};
use rownook_core::commands::Secrets;
#[cfg(windows)]
use windows_native_keyring_store::Store;

const SERVICE: &str = "io.github.umpty.rownook";

pub(crate) struct Keychain;

/// Opens the store when it is needed first. One that was not there may be there the next time.
fn entry(id: &str) -> Result<Entry, Error> {
    if keyring_core::get_default_store().is_none() {
        keyring_core::set_default_store(Store::new()?);
    }
    Entry::new(SERVICE, id)
}

impl Secrets for Keychain {
    fn get(&self, id: &str) -> Result<Option<String>, String> {
        match entry(id).and_then(|entry| entry.get_password()) {
            Ok(password) => Ok(Some(password)),
            Err(Error::NoEntry) => Ok(None),
            Err(error) => Err(error.to_string()),
        }
    }

    fn set(&self, id: &str, password: &str) -> Result<(), String> {
        entry(id)
            .and_then(|entry| entry.set_password(password))
            .map_err(|error| error.to_string())
    }

    fn delete(&self, id: &str) -> Result<(), String> {
        match entry(id).and_then(|entry| entry.delete_credential()) {
            Ok(()) | Err(Error::NoEntry) => Ok(()),
            Err(error) => Err(error.to_string()),
        }
    }
}
