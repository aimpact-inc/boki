//! Revocation ledger and write-vs-revocation linearization fence.
//!
//! Provenance (TypeScript `byok-sdk`):
//! - `examples/desktop-bot-app/src/host/connect/commit-fence.ts:1-154`
//!   (`PhoneCommitCoordinator`, `PhoneRevokedError`).
//! - `examples/desktop-bot-app/src/host/connect/mobile-revocations.ts:1-249`
//!   (`<hostStorageRoot>/remote/revocations.json`, atomic `0600` write, fail-closed load).
//! - `examples/desktop-bot-app/src/host/connect/mobile-remote.ts:340-386`
//!   (linearize -> persist -> delete store row -> revoke live sessions).
//!
//! Invariant protected:
//! 1. Every mutating phone write acquires its `PhoneId` critical section and re-checks the
//!    in-memory revocation fence inside the critical section before executing the commit closure.
//! 2. Desktop revocation sets the memory fence first (no new writes may enter), drains any
//!    already-entered in-flight critical section, durably persists `<root>/remote/revocations.json`
//!    OUTSIDE snapshot backup directories with mode `0600` via `byok_platform::directory::Directory`
//!    (temp file + `sync_all` + atomic rename + directory `sync`), and invokes session-key wipe /
//!    disconnect hooks before returning.
//! 3. Restoring an older backup snapshot outside `remote/` cannot resurrect a revoked phone because
//!    `RevocationStore::phone_status` always lets the monotonic ledger override restored rows.

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use byok_platform::directory::{Directory, Kind};
use byok_wire::direct_channel::{PhoneId, PhoneStatus};
use byok_wire::hpke::P256PublicKey;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use uuid::Uuid;

const REMOTE_DIR: &str = "remote";
const REVOCATIONS_FILE: &str = "revocations.json";
const SCHEMA_VERSION: u32 = 1;

/// Returns `<root>/remote/revocations.json`, strictly outside `<root>/host/` and backup snapshots.
pub fn revocations_path(root: &Path) -> PathBuf {
    root.join(REMOTE_DIR).join(REVOCATIONS_FILE)
}

/// Errors produced by revocation ledger loading/persistence or fenced phone commits.
#[derive(Debug, thiserror::Error)]
pub enum FenceError {
    #[error("Phone pairing was revoked")]
    Revoked,
    #[error("Remote revocation ledger {path} is damaged: {detail}")]
    LedgerDamaged { path: PathBuf, detail: String },
    #[error("Invalid phoneId for revocation ledger: {0}")]
    InvalidPhoneId(String),
    #[error("Invalid revokedAtMs for revocation ledger: {0}")]
    InvalidTimestamp(u64),
    #[error("I/O error updating revocation ledger {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

/// Returned when a phone write or read is blocked because its pairing was revoked.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("Phone pairing was revoked")]
pub struct PhoneRevokedError;

impl From<PhoneRevokedError> for FenceError {
    fn from(_: PhoneRevokedError) -> Self {
        Self::Revoked
    }
}

/// One persisted revocation entry (`mobile-revocations.ts:17-22`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RevocationRecord {
    pub phone_id: String,
    pub revoked_at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phone_sign_public_key_hex: Option<String>,
}

impl RevocationRecord {
    /// Decodes the stored uncompressed P-256 signing public key, if present.
    pub fn signing_key(&self) -> Option<P256PublicKey> {
        let hex = self.phone_sign_public_key_hex.as_deref()?;
        let bytes = decode_hex_65(hex)?;
        P256PublicKey::from_bytes(&bytes).ok()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RevocationLedgerJson {
    schema_version: u32,
    generation: u64,
    revocations: Vec<RevocationRecord>,
}

#[derive(Debug)]
struct LedgerState {
    generation: u64,
    entries: BTreeMap<String, RevocationRecord>,
}

/// Monotonic durable revocation ledger stored at `<root>/remote/revocations.json` (`0600`).
///
/// Uses [`byok_platform::directory::Directory`] for symlink-safe directory traversal, `0700`
/// parent directory creation, `0600` temp-file creation (`O_CREAT | O_EXCL | O_NOFOLLOW`),
/// `sync_all`, atomic rename, and parent directory `sync`.
#[derive(Clone, Debug)]
pub struct RevocationStore {
    root: PathBuf,
    file: PathBuf,
    state: Arc<Mutex<LedgerState>>,
}

impl RevocationStore {
    /// Opens `<root>/remote/revocations.json`, failing closed if the directory or file is a
    /// symlink, non-regular file, unreadable, or corrupt JSON.
    pub fn open(root: impl Into<PathBuf>) -> Result<Self, FenceError> {
        let root = root.into();
        let file = revocations_path(&root);

        if !root.exists() {
            return Ok(Self {
                root,
                file,
                state: Arc::new(Mutex::new(LedgerState {
                    generation: 0,
                    entries: BTreeMap::new(),
                })),
            });
        }

        let root_dir = Directory::follow(&root).map_err(|source| FenceError::LedgerDamaged {
            path: file.clone(),
            detail: source.to_string(),
        })?;

        let remote_kind = match root_dir.kind(Path::new(REMOTE_DIR)) {
            Ok(kind) => kind,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return Ok(Self {
                    root,
                    file,
                    state: Arc::new(Mutex::new(LedgerState {
                        generation: 0,
                        entries: BTreeMap::new(),
                    })),
                });
            }
            Err(err) => {
                return Err(FenceError::LedgerDamaged {
                    path: file,
                    detail: err.to_string(),
                });
            }
        };
        if remote_kind != Kind::Directory {
            return Err(FenceError::LedgerDamaged {
                path: file,
                detail: "remote directory path is not a real directory".to_owned(),
            });
        }

        let remote_dir =
            root_dir
                .open_dir(Path::new(REMOTE_DIR))
                .map_err(|err| FenceError::LedgerDamaged {
                    path: file.clone(),
                    detail: err.to_string(),
                })?;

        let file_kind = match remote_dir.kind(Path::new(REVOCATIONS_FILE)) {
            Ok(kind) => kind,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return Ok(Self {
                    root,
                    file,
                    state: Arc::new(Mutex::new(LedgerState {
                        generation: 0,
                        entries: BTreeMap::new(),
                    })),
                });
            }
            Err(err) => {
                return Err(FenceError::LedgerDamaged {
                    path: file,
                    detail: err.to_string(),
                });
            }
        };
        if file_kind != Kind::File {
            return Err(FenceError::LedgerDamaged {
                path: file,
                detail: "path is not a regular file".to_owned(),
            });
        }

        let mut reader = remote_dir
            .open_file(Path::new(REVOCATIONS_FILE))
            .map_err(|err| FenceError::LedgerDamaged {
                path: file.clone(),
                detail: err.to_string(),
            })?;
        let mut raw = String::new();
        reader
            .read_to_string(&mut raw)
            .map_err(|err| FenceError::LedgerDamaged {
                path: file.clone(),
                detail: err.to_string(),
            })?;

        let (generation, entries) = parse_ledger(&file, &raw)?;
        Ok(Self {
            root,
            file,
            state: Arc::new(Mutex::new(LedgerState {
                generation,
                entries,
            })),
        })
    }

    pub fn path(&self) -> &Path {
        &self.file
    }

    pub fn generation(&self) -> u64 {
        self.state.lock().generation
    }

    pub fn is_revoked(&self, phone_id: &str) -> bool {
        self.state.lock().entries.contains_key(phone_id)
    }

    pub fn get(&self, phone_id: &str) -> Option<RevocationRecord> {
        self.state.lock().entries.get(phone_id).cloned()
    }

    pub fn revoked_phone_ids(&self) -> Vec<String> {
        self.state.lock().entries.keys().cloned().collect()
    }

    /// Returns all persisted revocation records sorted by `(revoked_at_ms, phone_id)`.
    pub fn list(&self) -> Vec<RevocationRecord> {
        let mut records: Vec<RevocationRecord> =
            self.state.lock().entries.values().cloned().collect();
        records.sort_by(|a, b| {
            a.revoked_at_ms
                .cmp(&b.revoked_at_ms)
                .then_with(|| a.phone_id.cmp(&b.phone_id))
        });
        records
    }

    /// Resolves authoritative [`PhoneStatus`] for `HostSession::answer_hello`.
    ///
    /// A ledger entry ALWAYS overrides `active_key` so restoring an older backup snapshot outside
    /// `remote/` can never resurrect a revoked phone.
    pub fn phone_status(
        &self,
        phone_id: &PhoneId,
        active_key: Option<P256PublicKey>,
    ) -> PhoneStatus {
        let id_str = phone_id.to_string();
        if let Some(entry) = self.get(&id_str) {
            return PhoneStatus::Revoked {
                signing_key: entry.signing_key(),
                revoked_at_ms: entry.revoked_at_ms,
            };
        }
        match active_key {
            Some(signing_key) => PhoneStatus::Active { signing_key },
            None => PhoneStatus::Unknown,
        }
    }

    /// Monotonically persists a revocation entry with mode `0600` using temp file + `sync_all` +
    /// atomic rename + directory `sync`.
    ///
    /// Idempotent for already-revoked phones, filling `phone_sign_public_key_hex` if newly
    /// provided (`mobile-revocations.ts:206-221`). Memory state advances only after disk commit.
    pub fn record_revocation(
        &self,
        phone_id: &str,
        revoked_at_ms: u64,
        phone_sign_public_key: Option<&P256PublicKey>,
    ) -> Result<RevocationRecord, FenceError> {
        if !is_valid_phone_id(phone_id) {
            return Err(FenceError::InvalidPhoneId(phone_id.to_owned()));
        }
        if revoked_at_ms > MAX_SAFE_JS_INTEGER {
            return Err(FenceError::InvalidTimestamp(revoked_at_ms));
        }
        let pub_hex = phone_sign_public_key.map(encode_hex_65);

        let mut state = self.state.lock();
        let record = if let Some(existing) = state.entries.get(phone_id) {
            if existing.phone_sign_public_key_hex.is_some() || pub_hex.is_none() {
                return Ok(existing.clone());
            }
            RevocationRecord {
                phone_id: existing.phone_id.clone(),
                revoked_at_ms: existing.revoked_at_ms,
                phone_sign_public_key_hex: pub_hex,
            }
        } else {
            RevocationRecord {
                phone_id: phone_id.to_owned(),
                revoked_at_ms,
                phone_sign_public_key_hex: pub_hex,
            }
        };

        let next_gen = state.generation.saturating_add(1);
        let mut next_entries = state.entries.clone();
        next_entries.insert(record.phone_id.clone(), record.clone());
        let json = RevocationLedgerJson {
            schema_version: SCHEMA_VERSION,
            generation: next_gen,
            revocations: next_entries.values().cloned().collect(),
        };
        let encoded = serde_json::to_vec(&json).map_err(|err| FenceError::LedgerDamaged {
            path: self.file.clone(),
            detail: err.to_string(),
        })?;
        let mut payload = encoded;
        payload.push(b'\n');

        write_private_atomic(&self.root, &self.file, &payload)?;
        state.generation = next_gen;
        state.entries = next_entries;
        Ok(record)
    }
}

/// Callback invoked by [`PhoneCommitCoordinator::begin_revocation`] to wipe session keys and
/// close an active transport immediately after revocation wins/drains.
pub trait SessionRevokeHook: Send + Sync {
    fn on_revoked(&self, revoked_at_ms: u64);
}

type PendingRevokeHook = (watch::Sender<Option<u64>>, Arc<dyn SessionRevokeHook>);

struct SessionEntry {
    id: u64,
    abort_tx: watch::Sender<Option<u64>>,
    hook: Arc<dyn SessionRevokeHook>,
}

impl std::fmt::Debug for SessionEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionEntry")
            .field("id", &self.id)
            .finish()
    }
}

#[derive(Debug)]
struct PhoneGate {
    revoked: AtomicBool,
    revoked_at_ms: Mutex<Option<u64>>,
    /// Exclusive lock serializing every mutating phone write critical section against revocation.
    critical: tokio::sync::Mutex<()>,
    sessions: Mutex<Vec<SessionEntry>>,
}

impl PhoneGate {
    fn new(revoked: bool) -> Self {
        Self {
            revoked: AtomicBool::new(revoked),
            revoked_at_ms: Mutex::new(None),
            critical: tokio::sync::Mutex::new(()),
            sessions: Mutex::new(Vec::new()),
        }
    }
}

/// RAII handle returned by [`PhoneCommitCoordinator::register_session`].
/// Dropping it unregisters the session hook cleanly.
pub struct SessionRegistration {
    gate: Arc<PhoneGate>,
    entry_id: u64,
    abort_rx: watch::Receiver<Option<u64>>,
}

impl std::fmt::Debug for SessionRegistration {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionRegistration")
            .field("entry_id", &self.entry_id)
            .field("revoked", &self.is_revoked())
            .finish()
    }
}

impl SessionRegistration {
    /// Receiver that transitions from `None` to `Some(revoked_at_ms)` immediately when revoked.
    pub fn abort_receiver(&self) -> watch::Receiver<Option<u64>> {
        self.abort_rx.clone()
    }

    pub fn is_revoked(&self) -> bool {
        self.gate.revoked.load(Ordering::Acquire) || self.abort_rx.borrow().is_some()
    }
}

impl Drop for SessionRegistration {
    fn drop(&mut self) {
        let mut sessions = self.gate.sessions.lock();
        sessions.retain(|s| s.id != self.entry_id);
    }
}

/// Linearizes mutating phone writes against desktop revocation (`commit-fence.ts:32-122`).
#[derive(Clone, Default)]
pub struct PhoneCommitCoordinator {
    gates: Arc<Mutex<HashMap<String, Arc<PhoneGate>>>>,
    next_session_id: Arc<std::sync::atomic::AtomicU64>,
}

impl std::fmt::Debug for PhoneCommitCoordinator {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let count = self.gates.lock().len();
        f.debug_struct("PhoneCommitCoordinator")
            .field("tracked_phones", &count)
            .finish()
    }
}

impl PhoneCommitCoordinator {
    pub fn new() -> Self {
        Self::default()
    }

    fn gate_for(&self, phone_id: &str) -> Arc<PhoneGate> {
        let mut gates = self.gates.lock();
        Arc::clone(
            gates
                .entry(phone_id.to_owned())
                .or_insert_with(|| Arc::new(PhoneGate::new(false))),
        )
    }

    /// Pre-loads persisted revocations on startup so fenced phones can never start calls or
    /// register sessions.
    pub fn mark_revoked<I, S>(&self, phone_ids: I)
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        for id in phone_ids {
            let gate = self.gate_for(id.as_ref());
            gate.revoked.store(true, Ordering::Release);
        }
    }

    /// Returns `true` if `phone_id` has been fenced in memory.
    pub fn is_fenced(&self, phone_id: &str) -> bool {
        self.gates
            .lock()
            .get(phone_id)
            .is_some_and(|gate| gate.revoked.load(Ordering::Acquire))
    }

    /// Fails closed if `phone_id` is fenced.
    pub fn check_authorized(&self, phone_id: &str) -> Result<(), PhoneRevokedError> {
        if self.is_fenced(phone_id) {
            Err(PhoneRevokedError)
        } else {
            Ok(())
        }
    }

    /// Registers an active phone session atomically against the memory revocation fence.
    ///
    /// Returns `Err(PhoneRevokedError)` if the phone is already fenced (also invoking `hook`
    /// immediately so keys are wiped and the transport closes).
    pub fn register_session(
        &self,
        phone_id: &str,
        hook: Arc<dyn SessionRevokeHook>,
    ) -> Result<SessionRegistration, PhoneRevokedError> {
        let gate = self.gate_for(phone_id);
        let mut sessions = gate.sessions.lock();
        if gate.revoked.load(Ordering::Acquire) {
            let ts = (*gate.revoked_at_ms.lock()).unwrap_or(0);
            drop(sessions);
            hook.on_revoked(ts);
            return Err(PhoneRevokedError);
        }
        let id = self.next_session_id.fetch_add(1, Ordering::Relaxed);
        let (abort_tx, abort_rx) = watch::channel(None);
        sessions.push(SessionEntry { id, abort_tx, hook });
        drop(sessions);
        Ok(SessionRegistration {
            gate,
            entry_id: id,
            abort_rx,
        })
    }

    /// Runs a mutating phone commit closure inside the per-`PhoneId` linearization critical
    /// section. Re-checks the revocation fence INSIDE the critical section before executing `f`.
    ///
    /// Guarantee: against a concurrent [`Self::begin_revocation`], either `f` finishes completely
    /// before `begin_revocation` returns, OR `f` is never executed and `Err(PhoneRevokedError)` is
    /// returned.
    pub async fn run_write<T, F, Fut>(&self, phone_id: &str, f: F) -> Result<T, PhoneRevokedError>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = T>,
    {
        let gate = self.gate_for(phone_id);
        if gate.revoked.load(Ordering::Acquire) {
            return Err(PhoneRevokedError);
        }
        let _guard = gate.critical.lock().await;
        // Authoritative atomic re-check inside the critical section.
        if gate.revoked.load(Ordering::Acquire) {
            return Err(PhoneRevokedError);
        }
        Ok(f().await)
    }

    /// Synchronous variant of [`Self::run_write`] for local store/ledger commits.
    pub async fn run_write_sync<T, F>(&self, phone_id: &str, f: F) -> Result<T, PhoneRevokedError>
    where
        F: FnOnce() -> T,
    {
        self.run_write(phone_id, || async move { f() }).await
    }

    /// Linearizes desktop revocation of `phone_id`:
    /// 1. Sets the memory fence immediately (prevents any new write from entering).
    /// 2. Signals all active sessions' abort receivers immediately.
    /// 3. Acquires the per-`PhoneId` critical section to drain any in-flight write commit.
    /// 4. Durably persists `<root>/remote/revocations.json` (`0600`, temp + `sync_all` + rename).
    /// 5. Invokes `on_after_persist` (e.g. deleting the row from the app's `HostStore`).
    /// 6. Calls every registered [`SessionRevokeHook`] to wipe session keys and disconnect.
    pub async fn begin_revocation<F>(
        &self,
        store: &RevocationStore,
        phone_id: &str,
        revoked_at_ms: u64,
        phone_sign_public_key: Option<P256PublicKey>,
        on_after_persist: F,
    ) -> Result<RevocationRecord, FenceError>
    where
        F: FnOnce(),
    {
        let gate = self.gate_for(phone_id);

        // Step 1: set memory fence and wake active session abort channels immediately.
        gate.revoked.store(true, Ordering::Release);
        {
            let mut ts = gate.revoked_at_ms.lock();
            if ts.is_none() {
                *ts = Some(revoked_at_ms);
            }
        }
        let hooks: Vec<PendingRevokeHook> = {
            let mut sessions = gate.sessions.lock();
            let drained: Vec<SessionEntry> = sessions.drain(..).collect();
            drained
                .into_iter()
                .map(|entry| {
                    let _ = entry.abort_tx.send(Some(revoked_at_ms));
                    (entry.abort_tx, entry.hook)
                })
                .collect()
        };

        // Step 2: drain any already-entered critical section before persisting and returning.
        let _guard = gate.critical.lock().await;

        // Step 3: durable 0600 write outside snapshot backup directories.
        let store_clone = store.clone();
        let phone_id_owned = phone_id.to_owned();
        let record = tokio::task::spawn_blocking(move || {
            store_clone.record_revocation(
                &phone_id_owned,
                revoked_at_ms,
                phone_sign_public_key.as_ref(),
            )
        })
        .await
        .map_err(|err| FenceError::Io {
            path: store.path().to_path_buf(),
            source: io::Error::other(err.to_string()),
        })??;

        // Step 4: delete row from app store after durable ledger commit.
        on_after_persist();

        // Step 5: wipe live session keys and disconnect sockets.
        for (_tx, hook) in hooks {
            hook.on_revoked(record.revoked_at_ms);
        }

        Ok(record)
    }
}

const MAX_SAFE_JS_INTEGER: u64 = 9_007_199_254_740_991;

pub(crate) fn is_valid_phone_id(raw: &str) -> bool {
    raw.len() == 43
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn parse_ledger(
    file: &Path,
    raw: &str,
) -> Result<(u64, BTreeMap<String, RevocationRecord>), FenceError> {
    let parsed: RevocationLedgerJson =
        serde_json::from_str(raw).map_err(|err| FenceError::LedgerDamaged {
            path: file.to_path_buf(),
            detail: err.to_string(),
        })?;
    if parsed.schema_version != SCHEMA_VERSION {
        return Err(FenceError::LedgerDamaged {
            path: file.to_path_buf(),
            detail: format!("unsupported schemaVersion {}", parsed.schema_version),
        });
    }
    if parsed.generation > MAX_SAFE_JS_INTEGER {
        return Err(FenceError::LedgerDamaged {
            path: file.to_path_buf(),
            detail: "generation exceeds safe integer range".to_owned(),
        });
    }

    let mut entries = BTreeMap::new();
    for item in parsed.revocations {
        if !is_valid_phone_id(&item.phone_id) {
            return Err(FenceError::LedgerDamaged {
                path: file.to_path_buf(),
                detail: "invalid phoneId in revocation entry".to_owned(),
            });
        }
        if item.revoked_at_ms > MAX_SAFE_JS_INTEGER {
            return Err(FenceError::LedgerDamaged {
                path: file.to_path_buf(),
                detail: format!("invalid revokedAtMs for {}", item.phone_id),
            });
        }
        if let Some(hex) = &item.phone_sign_public_key_hex
            && decode_hex_65(hex)
                .and_then(|bytes| P256PublicKey::from_bytes(&bytes).ok())
                .is_none()
        {
            return Err(FenceError::LedgerDamaged {
                path: file.to_path_buf(),
                detail: format!("invalid phoneSignPublicKeyHex for {}", item.phone_id),
            });
        }
        if entries.insert(item.phone_id.clone(), item).is_some() {
            return Err(FenceError::LedgerDamaged {
                path: file.to_path_buf(),
                detail: "duplicate revocation entry".to_owned(),
            });
        }
    }

    Ok((parsed.generation, entries))
}

fn write_private_atomic(root: &Path, file_path: &Path, bytes: &[u8]) -> Result<(), FenceError> {
    let io_err = |source: io::Error| FenceError::Io {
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
        ".{REVOCATIONS_FILE}.{}.{}.tmp",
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
        remote_dir.move_to(temp_path, &remote_dir, Path::new(REVOCATIONS_FILE))?;
        remote_dir.sync()?;
        Ok(())
    })();
    if let Err(source) = commit {
        let _ = remote_dir.remove_file(temp_path);
        return Err(io_err(source));
    }
    Ok(())
}

fn encode_hex_65(key: &P256PublicKey) -> String {
    let bytes = key.to_bytes();
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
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

/// Helper to validate and parse a `PhoneId` string for callers that hold raw IDs.
pub fn parse_phone_id_str(raw: &str) -> Option<String> {
    if is_valid_phone_id(raw) {
        Some(raw.to_owned())
    } else {
        None
    }
}

/// Ensures `RevocationStore::record_revocation` works cleanly from `PhoneId` values too.
pub fn phone_id_string(id: &PhoneId) -> String {
    id.to_string()
}

/// Convenience parser validating `PhoneId` JSON representation via `serde_json`.
pub fn deserialize_phone_id(raw: &str) -> Option<PhoneId> {
    let quoted = serde_json::Value::from_str(&format!("\"{raw}\"")).ok()?;
    serde_json::from_value(quoted).ok()
}
