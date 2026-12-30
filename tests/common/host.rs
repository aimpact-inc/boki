//! The programs that Boki brings along, and a Host with files of its own.

// Each test program uses another part.
#![allow(dead_code)]

use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use boki_app::bridge::{HostUiSnapshot, PersonalHostBridge, PersonalHostConfig};
use byok_wire::direct_channel::PhoneKeys;
use byok_wire::hpke::P256PrivateKey;
use p256::elliptic_curve::rand_core::{TryCryptoRng, TryRng};
use serde_json::Value;

pub fn find_boki_worker_binary() -> std::path::PathBuf {
    let exe_name = format!("boki-worker{}", std::env::consts::EXE_SUFFIX);
    if let Some(raw) = std::env::var_os("BOKI_WORKER_BIN")
        && !raw.is_empty()
    {
        let p = std::path::PathBuf::from(raw);
        if p.is_file() {
            return p.canonicalize().unwrap_or(p);
        }
    }
    let current = std::env::current_exe()
        .expect("current_exe")
        .canonicalize()
        .expect("canonicalize current_exe");
    let mut tried = Vec::new();
    if let Some(p) = current
        .parent()
        .and_then(|p| p.parent())
        .map(|p| p.join(&exe_name))
    {
        if p.is_file() {
            return p.canonicalize().unwrap_or(p);
        }
        tried.push(p);
    }
    // Cargo split `build-dir` places test executables outside `<workspace>/target/<profile>`.
    let profile = if cfg!(debug_assertions) {
        "debug"
    } else {
        "release"
    };
    let workspace_bin = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join(profile)
        .join(&exe_name);
    if workspace_bin.is_file() {
        return workspace_bin.canonicalize().unwrap_or(workspace_bin);
    }
    tried.push(workspace_bin);
    panic!(
        "boki-worker binary not found (tried {tried:?}; run `cargo build -p boki-worker` first)"
    );
}

pub fn pi_runtime_manifest_entry() -> (String, String, String) {
    let manifest_raw = include_str!("../../scripts/pi-runtime-manifest.json");
    let manifest: Value =
        serde_json::from_str(manifest_raw).expect("parse scripts/pi-runtime-manifest.json");
    let version = manifest["version"]
        .as_str()
        .expect("manifest version")
        .to_owned();
    let target = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => "aarch64-apple-darwin",
        ("macos", "x86_64") => "x86_64-apple-darwin",
        ("linux", "x86_64") => "x86_64-unknown-linux-gnu",
        ("windows", "x86_64") => "x86_64-pc-windows-msvc",
        (os, arch) => panic!("unsupported platform for pinned pi-runtime: {os}/{arch}"),
    };
    let exe_sha = manifest["archives"]
        .as_object()
        .expect("manifest archives")
        .values()
        .find(|entry| entry["target"].as_str() == Some(target))
        .and_then(|entry| entry["executableSha256"].as_str())
        .unwrap_or_else(|| panic!("no manifest entry for target {target}"))
        .to_owned();
    (version, target.to_owned(), exe_sha)
}

pub fn sha256_file_hex(path: &std::path::Path) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(std::fs::read(path).expect("read pinned pi-runtime"));
    use std::fmt::Write as _;
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        write!(&mut hex, "{byte:02x}").unwrap();
    }
    hex
}

pub fn find_pi_runtime_binary() -> std::path::PathBuf {
    let (version, target, expected_sha) = pi_runtime_manifest_entry();
    let resolved = if let Some(raw) = std::env::var_os("BOKI_PI_RUNTIME_BIN")
        && !raw.is_empty()
    {
        let p = std::path::PathBuf::from(raw);
        assert!(
            p.is_file(),
            "BOKI_PI_RUNTIME_BIN points to missing file: {}",
            p.display()
        );
        p.canonicalize().unwrap_or(p)
    } else {
        let home = std::env::var_os("HOME").expect("HOME env var required to locate pi-runtime");
        let candidate = std::path::PathBuf::from(home).join(format!(
            ".cache/boki/pi-runtime-{version}-{target}/pi-runtime"
        ));
        assert!(
            candidate.is_file(),
            "pinned pi-runtime v{version} not found at {} (set BOKI_PI_RUNTIME_BIN)",
            candidate.display()
        );
        candidate.canonicalize().unwrap_or(candidate)
    };
    let actual_sha = sha256_file_hex(&resolved);
    assert_eq!(
        actual_sha,
        expected_sha,
        "pi-runtime SHA-256 mismatch at {} against scripts/pi-runtime-manifest.json v{version}",
        resolved.display()
    );
    resolved
}

pub fn open_real_host(cfg: PersonalHostConfig) -> PersonalHostBridge {
    use boki_app::bridge::{FileSecrets, SharedSecrets, load_or_generate_host_keys};
    let secrets_dir = cfg.storage_root.join("secrets");
    let file_secrets = Arc::new(FileSecrets::open(&secrets_dir).expect("open FileSecrets"));
    let shared = SharedSecrets::new(file_secrets);
    let (sign_key, host_keys) = load_or_generate_host_keys(&shared).expect("load host keys");
    PersonalHostBridge::open(cfg, host_keys, sign_key, Box::new(shared)).expect("open bridge")
}

pub async fn until<T>(
    host: &PersonalHostBridge,
    secs: u64,
    find: impl Fn(&HostUiSnapshot) -> Option<T>,
) -> T {
    let looking = async {
        loop {
            if let Some(found) = find(&host.snapshot().await.expect("snapshot")) {
                return found;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    match tokio::time::timeout(Duration::from_secs(secs), looking).await {
        Ok(found) => found,
        Err(_) => {
            let snap = host.snapshot().await.expect("snapshot");
            panic!("not in {secs} s: {:#?} {:#?}", snap.threads, snap.messages)
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct TestOsRng;

impl TryRng for TestOsRng {
    type Error = Infallible;

    fn try_next_u32(&mut self) -> Result<u32, Self::Error> {
        let mut bytes = [0u8; 4];
        self.try_fill_bytes(&mut bytes)?;
        Ok(u32::from_le_bytes(bytes))
    }

    fn try_next_u64(&mut self) -> Result<u64, Self::Error> {
        let mut bytes = [0u8; 8];
        self.try_fill_bytes(&mut bytes)?;
        Ok(u64::from_le_bytes(bytes))
    }

    fn try_fill_bytes(&mut self, dest: &mut [u8]) -> Result<(), Self::Error> {
        getrandom::fill(dest).expect("OS CSPRNG");
        Ok(())
    }
}

impl TryCryptoRng for TestOsRng {}

pub fn generate_phone_keys() -> Arc<PhoneKeys> {
    let mut rng = TestOsRng;
    Arc::new(PhoneKeys::new(P256PrivateKey::generate(&mut rng)))
}
