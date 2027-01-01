//! The key store while Boki starts. An existing key that the system keeps back stops the start; no
//! new one ever takes its place. The person can then let the system ask: it owns the prompt and the
//! decision, and no access rule or password is rewritten.
use byok_device::identity::Secrets;
use byok_platform::key_store::KeyStoreError;
use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

/// Makes the system ask the person about one secret.
pub(crate) type Ask = Arc<dyn Fn(&str) -> Result<(), KeyStoreError> + Send + Sync>;

pub(crate) struct StartupKeys {
    inner: Box<dyn Secrets>,
    ask: Ask,
    asking: AtomicBool,
    denied: AtomicBool,
}
impl StartupKeys {
    /// Asks the person only when `asking`: they pressed the button for it.
    pub fn new(inner: Box<dyn Secrets>, ask: Ask, asking: bool) -> Self {
        Self {
            inner,
            ask,
            asking: AtomicBool::new(asking),
            denied: AtomicBool::new(false),
        }
    }
    /// Whether the system kept a secret back since the start.
    pub fn denied(&self) -> bool {
        self.denied.load(Ordering::Acquire)
    }
    /// Boki runs: nothing asks from here on.
    pub fn finish(&self) {
        self.asking.store(false, Ordering::Release);
    }
}
fn service(name: &str) -> String {
    format!("boki.v10.{name}")
}
impl Secrets for StartupKeys {
    fn read(&self, name: &str) -> Result<Option<Vec<u8>>, KeyStoreError> {
        let slot = service(name);
        let refused = match self.inner.read(&slot) {
            Err(KeyStoreError::NeedsUser) => KeyStoreError::NeedsUser,
            result => return result,
        };
        if self.asking.load(Ordering::Acquire) && (self.ask)(name).is_ok() {
            // Allowing it once is not enough: Boki starts again without anyone there to ask.
            if let Ok(Some(secret)) = self.inner.read(&slot) {
                return Ok(Some(secret));
            }
        }
        self.denied.store(true, Ordering::Release);
        Err(refused)
    }
    fn write(&self, name: &str, value: &[u8]) -> Result<(), KeyStoreError> {
        self.inner.write(&service(name), value)
    }
    fn delete(&self, name: &str) -> Result<(), KeyStoreError> {
        self.inner.delete(&service(name))
    }
    fn file(&self) -> Option<&Path> {
        self.inner.file()
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn request_access(name: &str) -> Result<(), KeyStoreError> {
    use security_framework::os::macos::keychain::SecKeychain;
    let keychain = SecKeychain::default().map_err(|_| KeyStoreError::NeedsUser)?;
    let item = keychain
        .find_generic_password(&service(name), "byok")
        .map_err(|_| KeyStoreError::NeedsUser)?;
    drop(item);
    Ok(())
}
/// Other systems have nothing to ask with: the person unlocks the key store first.
#[cfg(not(target_os = "macos"))]
pub(crate) fn request_access(_service: &str) -> Result<(), KeyStoreError> {
    Ok(())
}
