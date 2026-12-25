//! Durable host-side paired-phone registry and opaque host key material custody.
//!
//! `HostKeyMaterial` is available on all targets and is intentionally non-serializable to JSON
//! files in `boki-remote` — callers store its 64-byte secret (`sign_32 || kem_32`) in OS keychain
//! / `Secrets` storage.
//!
//! On desktop hosts, [`FilePhoneStore`] persists non-secret [`PairedPhoneRecord`] metadata to
//! `<root>/remote/phones.json` with mode `0600` via [`byok_platform::directory::Directory`],
//! enforcing revocation dominance (`ADR-0003` D5) on open and insert so snapshot rollback can
//! never resurrect a revoked phone.

use std::sync::Arc;

use byok_wire::direct_channel::HostKeys;
use byok_wire::hpke::P256PrivateKey;
use zeroize::Zeroizing;

use crate::rng::OsRng;

const HOST_KEY_MATERIAL_LEN: usize = 64;

/// Errors returned when generating or parsing [`HostKeyMaterial`].
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum HostKeyError {
    #[error("Invalid host key material length: expected {expected} bytes, got {actual}")]
    InvalidLength { expected: usize, actual: usize },
    #[error("Invalid host signing private key: {0}")]
    InvalidSigningKey(String),
    #[error("Invalid host KEM private key: {0}")]
    InvalidKemKey(String),
    #[error("Invalid host key pair: {0}")]
    InvalidHostKeys(String),
}

/// Zeroizing 64-byte host identity secret (`sign_32 || kem_32`).
///
/// Intended strictly for OS keychain / `Secrets` custody — never written to JSON files by
/// `boki-remote`, and its `Debug` implementation redacts all key bytes.
#[derive(Clone)]
pub struct HostKeyMaterial {
    raw: Zeroizing<[u8; HOST_KEY_MATERIAL_LEN]>,
}

impl std::fmt::Debug for HostKeyMaterial {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostKeyMaterial")
            .field("raw", &"[REDACTED]")
            .finish()
    }
}

impl HostKeyMaterial {
    /// Generates a fresh P-256 signing + KEM host keypair using the OS CSPRNG.
    pub fn generate() -> Result<(Self, P256PrivateKey, Arc<HostKeys>), HostKeyError> {
        let mut rng = OsRng;
        let sign = P256PrivateKey::generate(&mut rng);
        let kem = P256PrivateKey::generate(&mut rng);
        let sign_bytes = sign.to_bytes();
        let kem_bytes = kem.to_bytes();
        let mut raw = Zeroizing::new([0u8; HOST_KEY_MATERIAL_LEN]);
        raw[..32].copy_from_slice(&*sign_bytes);
        raw[32..].copy_from_slice(&*kem_bytes);
        Self::from_bytes(&raw[..])
    }

    /// Parses and validates an exact 64-byte `sign_32 || kem_32` host key buffer.
    ///
    /// Rejects wrong lengths, invalid P-256 scalars (including zero), and equal signing/KEM keys.
    pub fn from_bytes(raw: &[u8]) -> Result<(Self, P256PrivateKey, Arc<HostKeys>), HostKeyError> {
        if raw.len() != HOST_KEY_MATERIAL_LEN {
            return Err(HostKeyError::InvalidLength {
                expected: HOST_KEY_MATERIAL_LEN,
                actual: raw.len(),
            });
        }
        let mut buf = Zeroizing::new([0u8; HOST_KEY_MATERIAL_LEN]);
        buf.copy_from_slice(raw);
        let mut sign_bytes = Zeroizing::new([0u8; 32]);
        sign_bytes.copy_from_slice(&buf[..32]);
        let mut kem_bytes = Zeroizing::new([0u8; 32]);
        kem_bytes.copy_from_slice(&buf[32..]);

        let sign_key = P256PrivateKey::from_bytes(&sign_bytes)
            .map_err(|err| HostKeyError::InvalidSigningKey(err.to_string()))?;
        let sign_for_host = P256PrivateKey::from_bytes(&sign_bytes)
            .map_err(|err| HostKeyError::InvalidSigningKey(err.to_string()))?;
        let kem_key = P256PrivateKey::from_bytes(&kem_bytes)
            .map_err(|err| HostKeyError::InvalidKemKey(err.to_string()))?;
        let host_keys = Arc::new(
            HostKeys::new(sign_for_host, kem_key)
                .map_err(|err| HostKeyError::InvalidHostKeys(err.to_string()))?,
        );
        Ok((Self { raw: buf }, sign_key, host_keys))
    }

    /// Exposes the raw `sign_32 || kem_32` bytes for storage in a `Secrets` / keychain backend.
    pub fn as_bytes(&self) -> &[u8; HOST_KEY_MATERIAL_LEN] {
        &self.raw
    }
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
mod desktop {
    use std::collections::BTreeMap;
    use std::io::{self, Read, Write};
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    use byok_platform::directory::{Directory, Kind};
    use byok_wire::direct_channel::PhoneId;
    use byok_wire::hpke::P256PublicKey;
    use parking_lot::Mutex;
    use serde::{Deserialize, Serialize};
    use uuid::Uuid;

    use crate::fence::{RevocationStore, is_valid_phone_id};
    use crate::listener::{PairedPhoneRecord, PairedPhoneStore};

    const REMOTE_DIR: &str = "remote";
    const PHONES_FILE: &str = "phones.json";
    const SCHEMA_VERSION: u32 = 1;
    const MAX_SAFE_JS_INTEGER: u64 = 9_007_199_254_740_991;

    /// Returns `<root>/remote/phones.json`, strictly outside `<root>/host/` backup snapshots.
    pub fn phones_path(root: &Path) -> PathBuf {
        root.join(REMOTE_DIR).join(PHONES_FILE)
    }

    /// Errors returned when loading or updating [`FilePhoneStore`].
    #[derive(Debug, thiserror::Error)]
    pub enum PhoneStoreError {
        #[error("Remote phone registry {path} is damaged: {detail}")]
        Damaged { path: PathBuf, detail: String },
        #[error("Invalid phoneId for phone registry: {0}")]
        InvalidPhoneId(String),
        #[error("Invalid signing key for phone {0}")]
        InvalidSigningKey(String),
        #[error("Invalid timestamp for phone {phone_id}: {timestamp}")]
        InvalidTimestamp { phone_id: String, timestamp: u64 },
        #[error("Phone pairing {0} is revoked")]
        Revoked(String),
        #[error("I/O error updating phone registry {path}: {source}")]
        Io {
            path: PathBuf,
            #[source]
            source: io::Error,
        },
    }

    #[derive(Clone, Debug, Serialize, Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct StoredPhoneRecordJson {
        phone_id: String,
        label: String,
        signing_key_hex: String,
        paired_at_ms: u64,
        last_seen_at_ms: Option<u64>,
    }

    impl From<&PairedPhoneRecord> for StoredPhoneRecordJson {
        fn from(record: &PairedPhoneRecord) -> Self {
            Self {
                phone_id: record.phone_id.clone(),
                label: record.label.clone(),
                signing_key_hex: record.signing_key_hex.clone(),
                paired_at_ms: record.paired_at_ms,
                last_seen_at_ms: record.last_seen_at_ms,
            }
        }
    }

    impl From<StoredPhoneRecordJson> for PairedPhoneRecord {
        fn from(record: StoredPhoneRecordJson) -> Self {
            Self {
                phone_id: record.phone_id,
                label: record.label,
                signing_key_hex: record.signing_key_hex,
                paired_at_ms: record.paired_at_ms,
                last_seen_at_ms: record.last_seen_at_ms,
            }
        }
    }

    #[derive(Clone, Debug, Serialize, Deserialize)]
    #[serde(rename_all = "camelCase", deny_unknown_fields)]
    struct PhoneRegistryJson {
        schema_version: u32,
        phones: Vec<StoredPhoneRecordJson>,
    }

    /// Durable paired-phone registry stored at `<root>/remote/phones.json` (`0600`).
    ///
    /// Uses [`byok_platform::directory::Directory`] for symlink-safe traversal, `0700` parent
    /// directory creation, `0600` temp-file creation (`O_CREAT | O_EXCL | O_NOFOLLOW`),
    /// `sync_all`, atomic rename, and parent directory `sync`.
    #[derive(Clone, Debug)]
    pub struct FilePhoneStore {
        root: PathBuf,
        file: PathBuf,
        revocations: RevocationStore,
        entries: Arc<Mutex<BTreeMap<String, PairedPhoneRecord>>>,
    }

    impl FilePhoneStore {
        /// Opens `<root>/remote/phones.json`, failing closed on symlinks, non-regular files,
        /// duplicate/invalid records, or corrupt JSON.
        ///
        /// Any stored record already revoked in `revocations` is purged immediately (and the
        /// cleaned registry is persisted atomically) so rollback never resurrects a revoked phone.
        pub fn open(
            root: impl Into<PathBuf>,
            revocations: &RevocationStore,
        ) -> Result<Self, PhoneStoreError> {
            let root = root.into();
            let file = phones_path(&root);
            let revocations = revocations.clone();

            if !root.exists() {
                return Ok(Self {
                    root,
                    file,
                    revocations,
                    entries: Arc::new(Mutex::new(BTreeMap::new())),
                });
            }

            let root_dir = Directory::follow(&root).map_err(|source| PhoneStoreError::Damaged {
                path: file.clone(),
                detail: source.to_string(),
            })?;

            let remote_kind = match root_dir.kind(Path::new(REMOTE_DIR)) {
                Ok(kind) => kind,
                Err(err) if err.kind() == io::ErrorKind::NotFound => {
                    return Ok(Self {
                        root,
                        file,
                        revocations,
                        entries: Arc::new(Mutex::new(BTreeMap::new())),
                    });
                }
                Err(err) => {
                    return Err(PhoneStoreError::Damaged {
                        path: file,
                        detail: err.to_string(),
                    });
                }
            };
            if remote_kind != Kind::Directory {
                return Err(PhoneStoreError::Damaged {
                    path: file,
                    detail: "remote directory path is not a real directory".to_owned(),
                });
            }

            let remote_dir = root_dir.open_dir(Path::new(REMOTE_DIR)).map_err(|err| {
                PhoneStoreError::Damaged {
                    path: file.clone(),
                    detail: err.to_string(),
                }
            })?;

            let file_kind = match remote_dir.kind(Path::new(PHONES_FILE)) {
                Ok(kind) => kind,
                Err(err) if err.kind() == io::ErrorKind::NotFound => {
                    return Ok(Self {
                        root,
                        file,
                        revocations,
                        entries: Arc::new(Mutex::new(BTreeMap::new())),
                    });
                }
                Err(err) => {
                    return Err(PhoneStoreError::Damaged {
                        path: file,
                        detail: err.to_string(),
                    });
                }
            };
            if file_kind != Kind::File {
                return Err(PhoneStoreError::Damaged {
                    path: file,
                    detail: "path is not a regular file".to_owned(),
                });
            }

            let mut reader = remote_dir
                .open_file(Path::new(PHONES_FILE))
                .map_err(|err| PhoneStoreError::Damaged {
                    path: file.clone(),
                    detail: err.to_string(),
                })?;
            let mut raw = String::new();
            reader
                .read_to_string(&mut raw)
                .map_err(|err| PhoneStoreError::Damaged {
                    path: file.clone(),
                    detail: err.to_string(),
                })?;

            let mut entries = parse_registry(&file, &raw)?;
            let before = entries.len();
            entries.retain(|phone_id, _| !revocations.is_revoked(phone_id));
            if entries.len() != before {
                let payload = encode_registry(&file, &entries)?;
                write_private_atomic(&root, &file, &payload)?;
            }

            Ok(Self {
                root,
                file,
                revocations,
                entries: Arc::new(Mutex::new(entries)),
            })
        }

        pub fn path(&self) -> &Path {
            &self.file
        }
    }

    impl PairedPhoneStore for FilePhoneStore {
        fn get(&self, phone_id: &str) -> Option<PairedPhoneRecord> {
            self.entries.lock().get(phone_id).cloned()
        }

        fn list(&self) -> Vec<PairedPhoneRecord> {
            self.entries.lock().values().cloned().collect()
        }

        fn insert(&self, record: PairedPhoneRecord) -> Result<(), String> {
            validate_record(&record).map_err(|err| err.to_string())?;
            let mut entries = self.entries.lock();
            // Lock order is strictly `FilePhoneStore::entries -> RevocationStore::state`.
            if self.revocations.is_revoked(&record.phone_id) {
                return Err(PhoneStoreError::Revoked(record.phone_id).to_string());
            }
            let mut next = entries.clone();
            next.insert(record.phone_id.clone(), record);
            let payload = encode_registry(&self.file, &next).map_err(|err| err.to_string())?;
            write_private_atomic(&self.root, &self.file, &payload)
                .map_err(|err| err.to_string())?;
            *entries = next;
            Ok(())
        }

        fn delete(&self, phone_id: &str) {
            let mut entries = self.entries.lock();
            if !entries.contains_key(phone_id) {
                return;
            }
            let mut next = entries.clone();
            next.remove(phone_id);
            let Ok(payload) = encode_registry(&self.file, &next) else {
                return;
            };
            if write_private_atomic(&self.root, &self.file, &payload).is_ok() {
                *entries = next;
            }
        }

        fn touch_seen(&self, phone_id: &str, seen_at_ms: u64) {
            if seen_at_ms > MAX_SAFE_JS_INTEGER {
                return;
            }
            let mut entries = self.entries.lock();
            let Some(entry) = entries.get_mut(phone_id) else {
                return;
            };
            if entry.last_seen_at_ms.is_some_and(|prev| seen_at_ms <= prev) {
                return;
            }
            entry.last_seen_at_ms = Some(seen_at_ms);
            if let Ok(payload) = encode_registry(&self.file, &entries) {
                let _ = write_private_atomic(&self.root, &self.file, &payload);
            }
        }
    }

    fn validate_record(record: &PairedPhoneRecord) -> Result<(), PhoneStoreError> {
        if !is_valid_phone_id(&record.phone_id) {
            return Err(PhoneStoreError::InvalidPhoneId(record.phone_id.clone()));
        }
        if record.paired_at_ms > MAX_SAFE_JS_INTEGER {
            return Err(PhoneStoreError::InvalidTimestamp {
                phone_id: record.phone_id.clone(),
                timestamp: record.paired_at_ms,
            });
        }
        if let Some(seen) = record.last_seen_at_ms
            && seen > MAX_SAFE_JS_INTEGER
        {
            return Err(PhoneStoreError::InvalidTimestamp {
                phone_id: record.phone_id.clone(),
                timestamp: seen,
            });
        }
        let Some(pub_key) =
            decode_hex_65(&record.signing_key_hex).and_then(|b| P256PublicKey::from_bytes(&b).ok())
        else {
            return Err(PhoneStoreError::InvalidSigningKey(record.phone_id.clone()));
        };
        if PhoneId::of(&pub_key).to_string() != record.phone_id {
            return Err(PhoneStoreError::InvalidSigningKey(record.phone_id.clone()));
        }
        Ok(())
    }

    fn parse_registry(
        file: &Path,
        raw: &str,
    ) -> Result<BTreeMap<String, PairedPhoneRecord>, PhoneStoreError> {
        let parsed: PhoneRegistryJson =
            serde_json::from_str(raw).map_err(|err| PhoneStoreError::Damaged {
                path: file.to_path_buf(),
                detail: err.to_string(),
            })?;
        if parsed.schema_version != SCHEMA_VERSION {
            return Err(PhoneStoreError::Damaged {
                path: file.to_path_buf(),
                detail: format!("unsupported schemaVersion {}", parsed.schema_version),
            });
        }

        let mut entries = BTreeMap::new();
        for item in parsed.phones {
            let record: PairedPhoneRecord = item.into();
            validate_record(&record).map_err(|err| PhoneStoreError::Damaged {
                path: file.to_path_buf(),
                detail: err.to_string(),
            })?;
            if entries.insert(record.phone_id.clone(), record).is_some() {
                return Err(PhoneStoreError::Damaged {
                    path: file.to_path_buf(),
                    detail: "duplicate phoneId entry".to_owned(),
                });
            }
        }
        Ok(entries)
    }

    fn encode_registry(
        file: &Path,
        entries: &BTreeMap<String, PairedPhoneRecord>,
    ) -> Result<Vec<u8>, PhoneStoreError> {
        let json = PhoneRegistryJson {
            schema_version: SCHEMA_VERSION,
            phones: entries.values().map(StoredPhoneRecordJson::from).collect(),
        };
        let mut encoded = serde_json::to_vec(&json).map_err(|err| PhoneStoreError::Damaged {
            path: file.to_path_buf(),
            detail: err.to_string(),
        })?;
        encoded.push(b'\n');
        Ok(encoded)
    }

    fn write_private_atomic(
        root: &Path,
        file_path: &Path,
        bytes: &[u8],
    ) -> Result<(), PhoneStoreError> {
        let io_err = |source: io::Error| PhoneStoreError::Io {
            path: file_path.to_path_buf(),
            source,
        };
        if !root.exists() {
            std::fs::create_dir_all(root).map_err(io_err)?;
        }
        let root_dir = Directory::follow(root).map_err(io_err)?;
        // Creates `<root>/remote` with mode `0o700` on Unix without following symlinks inside `<root>`.
        let remote_dir = root_dir
            .create_dir_all(Path::new(REMOTE_DIR))
            .map_err(io_err)?;
        let temp_name = format!(
            ".{PHONES_FILE}.{}.{}.tmp",
            std::process::id(),
            Uuid::new_v4()
        );
        let temp_path = Path::new(&temp_name);
        // `Directory::create_new_file` opens with `O_CREAT | O_EXCL | O_NOFOLLOW` and mode `0o600` on Unix.
        let mut temp_file = remote_dir.create_new_file(temp_path).map_err(io_err)?;
        let commit = (|| -> io::Result<()> {
            temp_file.write_all(bytes)?;
            temp_file.sync_all()?;
            drop(temp_file);
            remote_dir.move_to(temp_path, &remote_dir, Path::new(PHONES_FILE))?;
            remote_dir.sync()?;
            Ok(())
        })();
        if let Err(source) = commit {
            let _ = remote_dir.remove_file(temp_path);
            return Err(io_err(source));
        }
        Ok(())
    }

    fn decode_hex_65(hex: &str) -> Option<[u8; 65]> {
        if hex.len() != 130 || !hex.starts_with("04") {
            return None;
        }
        if !hex
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return None;
        }
        let mut out = [0u8; 65];
        for (idx, slot) in out.iter_mut().enumerate() {
            let slice = &hex[idx * 2..idx * 2 + 2];
            *slot = u8::from_str_radix(slice, 16).ok()?;
        }
        Some(out)
    }
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub use desktop::{FilePhoneStore, PhoneStoreError, phones_path};
