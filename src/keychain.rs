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
        store.set_notice(Some("Waiting for the keychain…".into()));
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

#[cfg(test)]
mod tests {
    use super::*;
    use nsh_core::platform::Os;
    use nsh_engine::{EngineConfig, Environment, Points, Root, Size};
    use nsh_testing::Headless;

    #[component]
    fn RecoveryScreen() -> impl IntoElement {
        crate::ui::ensure_boki_theme();
        assert!(
            data_dir().is_none(),
            "Recovery fixture must use isolated storage"
        );
        let store = BokiStore::new_with_state(crate::store::BokiState::new_desktop_initializing());
        provide_context(store);
        let control = Recovery::install();
        spawn(async move {
            store.set_notice(Some("The key store requires user approval.".into()));
            next_frame().await;
            control.available.set(true);
        });
        nsh_core::element::desktop::window()
            .id("main")
            .content(crate::desktop::desktop_shell)
    }

    #[test]
    fn recovery_button_reopens_the_host_after_a_denial() -> Result<(), String> {
        let mut app = Headless::start(EngineConfig {
            viewport: Size::new(Points(1200.), Points(780.)),
            environment: Environment {
                os: Os::MacOs,
                ..Environment::default()
            },
            ..EngineConfig::new(Root::of::<RecoveryScreen>())
        })
        .map_err(|e| e.to_string())?;
        app.wait_for("id:keychain-recover")?;
        assert!(!app.screen().shows("Ready"));
        app.press("id:keychain-recover")?;
        app.wait_for_within("Ready", std::time::Duration::from_secs(5))?;
        app.wait_for("id:desktop-composer-input")?;
        Ok(())
    }
}
