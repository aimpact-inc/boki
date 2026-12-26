//! An explicit recovery attempt asks macOS only about items that the SDK could not read.
//! The system owns the prompt and the access decision. No ACL or password is rewritten.
use crate::{bridge::SharedSecrets, store::BokiStore};
use byok_device::identity::Secrets;
use byok_platform::key_store::{KeyStore, KeyStoreError};
use nsh_core::prelude::*;
use security_framework::os::macos::keychain::SecKeychain;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

#[derive(Clone, Copy)]
pub(crate) struct Recovery {
    owner: Owner,
    pub available: Signal<bool>,
}
impl Recovery {
    pub fn install() -> Self {
        let recovery = Self {
            owner: Owner::current(),
            available: signal(false),
        };
        provide_context(recovery);
        recovery
    }
    pub fn retry(self, store: BokiStore) {
        if !self.available.get_untracked() || !self.owner.is_live() {
            return;
        }
        self.available.set(false);
        store.set_notice(Some("Waiting for Keychain access…".into()));
        self.owner
            .run(|| crate::desktop_runtime::attach_backend(store, self, true));
    }
}
pub(crate) struct StartupKeys {
    inner: KeyStore,
    pub denied: Arc<AtomicBool>,
    interactive: AtomicBool,
}
impl StartupKeys {
    pub fn new(inner: KeyStore, interactive: bool, denied: Arc<AtomicBool>) -> Arc<Self> {
        Arc::new(Self {
            inner,
            denied,
            interactive: AtomicBool::new(interactive),
        })
    }
    pub fn shared(self: &Arc<Self>) -> SharedSecrets {
        SharedSecrets::new(self.clone())
    }
    pub fn finish(&self) {
        self.interactive.store(false, Ordering::Release);
    }
}
impl Secrets for StartupKeys {
    fn read(&self, name: &str) -> Result<Option<Vec<u8>>, KeyStoreError> {
        match self.inner.read(name) {
            Err(KeyStoreError::NeedsUser) => {
                self.denied.store(true, Ordering::Release);
                if !self.interactive.load(Ordering::Acquire) {
                    return Err(KeyStoreError::NeedsUser);
                }
                request_access(name)?;
                // A one-time grant is insufficient for an unattended tray restart.
                self.inner
                    .read(name)?
                    .map(Some)
                    .ok_or(KeyStoreError::NeedsUser)
            }
            result => result,
        }
    }
    fn write(&self, name: &str, value: &[u8]) -> Result<(), KeyStoreError> {
        self.inner.write(name, value)
    }
    fn delete(&self, name: &str) -> Result<(), KeyStoreError> {
        self.inner.delete(name)
    }
}

pub(crate) fn request_access(service: &str) -> Result<(), KeyStoreError> {
    let keychain = SecKeychain::default().map_err(|_| KeyStoreError::NeedsUser)?;
    let item = keychain
        .find_generic_password(service, "byok")
        .map_err(|_| KeyStoreError::NeedsUser)?;
    drop(item);
    Ok(())
}
