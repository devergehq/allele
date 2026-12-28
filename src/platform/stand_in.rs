//! Stand-ins for the services of the Mac a test runs on.
#![cfg(test)]

use std::collections::HashMap;
use std::sync::Mutex;

/// An in-memory stand-in for the Keychain.
#[derive(Default)]
pub(crate) struct MemoryStore(pub(crate) Mutex<HashMap<(String, String), Vec<u8>>>);

impl super::SecretStore for MemoryStore {
    fn load(&self, service: &str, account: &str) -> crate::errors::Result<Option<Vec<u8>>> {
        let map = self.0.lock().unwrap();
        Ok(map.get(&(service.into(), account.into())).cloned())
    }

    fn store(&self, service: &str, account: &str, secret: &[u8]) -> crate::errors::Result<()> {
        let mut map = self.0.lock().unwrap();
        map.insert((service.into(), account.into()), secret.to_vec());
        Ok(())
    }
}
