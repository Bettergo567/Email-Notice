use std::collections::HashMap;
use std::sync::Mutex;

#[cfg(feature = "desktop")]
use keyring::Entry;

use crate::error::{AppError, AppResult};

#[cfg(feature = "desktop")]
const SERVICE_NAME: &str = "com.emailnotice.desktop";

pub trait CredentialStore: Send + Sync {
    fn put(&self, reference: &str, secret: &str) -> AppResult<()>;
    fn get(&self, reference: &str) -> AppResult<String>;
    fn delete(&self, reference: &str) -> AppResult<()>;
}

#[cfg(feature = "desktop")]
#[derive(Default)]
pub struct KeyringCredentialStore;

#[cfg(feature = "desktop")]
impl KeyringCredentialStore {
    fn entry(reference: &str) -> AppResult<Entry> {
        Entry::new(SERVICE_NAME, reference).map_err(|error| AppError::Credential(error.to_string()))
    }
}

#[cfg(feature = "desktop")]
impl CredentialStore for KeyringCredentialStore {
    fn put(&self, reference: &str, secret: &str) -> AppResult<()> {
        Self::entry(reference)?
            .set_password(secret)
            .map_err(|error| AppError::Credential(error.to_string()))
    }

    fn get(&self, reference: &str) -> AppResult<String> {
        Self::entry(reference)?
            .get_password()
            .map_err(|error| AppError::Credential(error.to_string()))
    }

    fn delete(&self, reference: &str) -> AppResult<()> {
        match Self::entry(reference)?.delete_credential() {
            Ok(()) => Ok(()),
            Err(keyring::Error::NoEntry) => Ok(()),
            Err(error) => Err(AppError::Credential(error.to_string())),
        }
    }
}

#[derive(Default)]
pub struct MemoryCredentialStore {
    values: Mutex<HashMap<String, String>>,
}

impl CredentialStore for MemoryCredentialStore {
    fn put(&self, reference: &str, secret: &str) -> AppResult<()> {
        self.values
            .lock()
            .map_err(|_| AppError::Credential("内存凭证库不可用".into()))?
            .insert(reference.to_owned(), secret.to_owned());
        Ok(())
    }

    fn get(&self, reference: &str) -> AppResult<String> {
        self.values
            .lock()
            .map_err(|_| AppError::Credential("内存凭证库不可用".into()))?
            .get(reference)
            .cloned()
            .ok_or_else(|| AppError::Credential("找不到凭证".into()))
    }

    fn delete(&self, reference: &str) -> AppResult<()> {
        self.values
            .lock()
            .map_err(|_| AppError::Credential("内存凭证库不可用".into()))?
            .remove(reference);
        Ok(())
    }
}
