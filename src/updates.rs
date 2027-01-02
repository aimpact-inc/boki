//! Whole-directory desktop updates, with signed incremental downloads. NSH owns version
//! selection, signature verification, archive verification, platform extraction and replacement.
use byok_device::http::Client;
use byok_wire::v10::http::SecretText;
use nsh_updater::{
    Available, Config, Delta, Download,
    install::{Installation, Staged},
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
    time::Duration,
};

const ID: &str = env!("BOKI_APP_ID");
pub const VERSION: &str = env!("BOKI_APP_VERSION");
/// Left when an update was given up, so that the next start can say so.
const KEPT: &str = "kept-version";
const MAX_ARCHIVE: usize = 512 * 1024 * 1024;
// NSH's zstd reference is in memory. Larger installations still take the ordinary archive.
const MAX_DELTA_BASE: usize = MAX_ARCHIVE;

// What people read; the cause goes to the log. `said.*` has the same words in each language.
const UNREACHABLE: &str = "Boki couldn’t get the update. Check your connection and try again.";
const UNTRUSTED: &str = "This update can’t be trusted, so Boki didn’t install it.";
const ELSEWHERE: &str = "Update Boki where you installed it from.";
const UNDER_WAY: &str = "Another update is still going on. Try again later.";
const UNPREPARED: &str =
    "Boki couldn’t get the update ready. Check that this computer has free space, then try again.";
pub const MIXED: &str = "An update stopped halfway and some of Boki’s files are missing. Install Boki again. Your bots and chats are still here.";
pub const NOT_UPDATED: &str =
    "The update didn’t go through. You still have the version you had, with everything in it.";

pub fn configured() -> bool {
    option_env!("BOKI_FEED").is_some()
}

fn bad(error: impl std::fmt::Display) -> io::Error {
    io::Error::other(error.to_string())
}

/// `text` for the person, the cause for the log.
fn plain<E: std::fmt::Display>(text: &'static str) -> impl Fn(E) -> io::Error {
    move |cause| {
        log::warn!("Update: {cause}");
        bad(text)
    }
}

fn config(version: &str, url: &str, key: &str) -> io::Result<Config> {
    let bytes = serde_json::to_vec(
        &json!({"id":ID,"version":version,"name":"Boki","url":url,"publicKey":key}),
    )?;
    Config::parse(&bytes).map_err(bad)
}

fn checked(config: &Config, manifest: &[u8], signature: &[u8]) -> io::Result<Option<Available>> {
    let offered = config
        .check(manifest, Some(signature), &nsh_updater::platform())
        .map_err(bad)?;
    let data: serde_json::Value = serde_json::from_slice(manifest)?;
    if config.id != ID
        || data["id"] != ID
        || data.get("package").is_some()
        || data.get("extensions").is_some()
    {
        return Err(bad("Expected a signed whole-application Boki release"));
    }
    if let Some(update) = &offered {
        let url = url::Url::parse(&update.url).map_err(bad)?;
        if url.scheme() != "https"
            || !url.username().is_empty()
            || url.password().is_some()
            || url.fragment().is_some()
            || !update
                .size
                .is_some_and(|size| size > 0 && size <= MAX_ARCHIVE as u64)
            || !update
                .sha256
                .as_ref()
                .is_some_and(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        {
            return Err(bad("Invalid signed release asset"));
        }
    }
    Ok(offered)
}

async fn fetch(address: String, limit: usize, deadline: Duration) -> io::Result<Vec<u8>> {
    if !address.starts_with("https://") {
        return Err(bad("Update source requires HTTPS"));
    }
    let client = Client::new(&address).map_err(bad)?;
    let response = client
        .download(&SecretText::new(address), deadline, limit)
        .await
        .map_err(bad)?;
    if response.status != 200 {
        return Err(bad(format!(
            "Update server returned HTTP {}",
            response.status
        )));
    }
    Ok(response.body)
}

/// Looks for a newer release, downloads it and unpacks it beside the installed application, which
/// stays as it is and keeps running. `downloading` hears the version before the long part.
pub async fn check(data: PathBuf, downloading: impl Fn(&str)) -> io::Result<Option<Prepared>> {
    let (Some(url), Some(key)) = (option_env!("BOKI_FEED"), option_env!("BOKI_FEED_KEY")) else {
        return Err(plain(UNREACHABLE)("This build has no signed update source"));
    };
    let config = config(VERSION, url, key)?;
    let short = Duration::from_secs(60);
    let manifest = fetch(config.manifest_url(), 1024 * 1024, short)
        .await
        .map_err(plain(UNREACHABLE))?;
    let signature = config
        .signature_url()
        .ok_or_else(|| plain(UNTRUSTED)("Missing signature URL"))?;
    let signature = fetch(signature, 1024, short)
        .await
        .map_err(plain(UNREACHABLE))?;
    let Some(update) = checked(&config, &manifest, &signature).map_err(plain(UNTRUSTED))? else {
        return Ok(None);
    };
    downloading(&update.version);
    let root = installed().map_err(plain(ELSEWHERE))?;
    let updates = data.join("updates");
    if let Some(delta) = update
        .delta
        .as_ref()
        .filter(|delta| usable_delta(&update, delta, VERSION))
    {
        match prepare_delta(&updates, &root, &update, delta).await {
            Ok(prepared) => return Ok(Some(prepared)),
            Err(DeltaFailure::Blocked(error)) => return Err(error),
            Err(DeltaFailure::UseFull(error)) => {
                // Only an unsuccessful delta operation before NSH staging can
                // reach here. Reacquire the lock and prove the current install
                // is still whole and there is no pending stage or journal
                // before even requesting the full archive.
                let (retry_updates, retry_root) = (updates.clone(), root.clone());
                tokio::task::spawn_blocking(move || {
                    prepare_for_stage(&retry_updates, &retry_root, VERSION).map(drop)
                })
                .await
                .map_err(plain(UNPREPARED))??;
                log::warn!("Update: incremental download not usable: {error}");
            }
        }
    }
    let size = update.size.unwrap_or_default() as usize;
    let bytes = fetch(update.url.clone(), size, Duration::from_secs(30 * 60))
        .await
        .map_err(plain(UNREACHABLE))?;
    tokio::task::spawn_blocking(move || stage(&updates, &root, VERSION, update, &bytes).map(Some))
        .await
        .map_err(plain(UNPREPARED))?
}

fn valid_digest(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn usable_delta(update: &Available, delta: &Delta, version: &str) -> bool {
    delta.from == version
        && delta.size > 0
        && update
            .size
            .is_some_and(|full| delta.size < full && full <= MAX_ARCHIVE as u64)
        && [&delta.base, &delta.sha256, &delta.result]
            .into_iter()
            .all(|digest| valid_digest(digest))
        && url::Url::parse(&delta.url).is_ok_and(|url| {
            url.scheme() == "https"
                && url.username().is_empty()
                && url.password().is_none()
                && url.fragment().is_none()
        })
}

// Bound the reference that NSH will read into memory. No private updater
// format: the canonical reference and reconstructed tar both come from NSH.
struct Bounded<W> {
    inner: W,
    left: usize,
}

impl<W: Write> Write for Bounded<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > self.left {
            return Err(bad("Installed application exceeds the delta reference limit"));
        }
        let written = self.inner.write(bytes)?;
        self.left -= written;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

fn delta_base(
    installation: &Installation,
    expected: &str,
    output: impl Write,
) -> io::Result<()> {
    let actual = installation
        .delta_base(Bounded {
            inner: output,
            left: MAX_DELTA_BASE,
        })
        .map_err(bad)?;
    if !actual.eq_ignore_ascii_case(expected) {
        return Err(bad(
            "Installed application differs from the released delta base",
        ));
    }
    Ok(())
}

/// Only a known pre-stage delta failure can go back to the full archive.
#[derive(Debug)]
enum DeltaFailure {
    UseFull(io::Error),
    Blocked(io::Error),
}

impl From<io::Error> for DeltaFailure {
    fn from(error: io::Error) -> Self {
        Self::Blocked(error)
    }
}

async fn prepare_delta(
    updates: &Path,
    root: &Path,
    update: &Available,
    delta: &Delta,
) -> Result<Prepared, DeltaFailure> {
    // Do not request a patch while another operation is underway, or for a
    // modified or oversized installation. Do this read under the update lock.
    let (base_updates, base_root) = (updates.to_owned(), root.to_owned());
    let base_hash = delta.base.clone();
    tokio::task::spawn_blocking(move || {
        let context = prepare_for_stage(&base_updates, &base_root, VERSION)?;
        delta_base(&context.installation, &base_hash, io::sink())
            .map_err(DeltaFailure::UseFull)
    })
    .await
    .map_err(plain(UNPREPARED))??;
    let bytes = fetch(
        delta.url.clone(),
        delta.size as usize,
        Duration::from_secs(30 * 60),
    )
    .await
    .map_err(DeltaFailure::UseFull)?;
    let (updates, root, update) = (updates.to_owned(), root.to_owned(), update.clone());
    tokio::task::spawn_blocking(move || stage_delta(&updates, &root, VERSION, update, &bytes))
        .await
        .map_err(|error| DeltaFailure::Blocked(plain(UNPREPARED)(error)))?
}

/// The directory of the application that is running.
pub(crate) fn installed() -> io::Result<PathBuf> {
    let program = nsh_core::restart::program_path()?.canonicalize()?;
    let root = if cfg!(target_os = "macos") {
        program.ancestors().nth(3)
    } else {
        program.parent()
    };
    root.map(Path::to_owned)
        .ok_or_else(|| bad("Missing installation directory"))
}

fn executable(root: &Path) -> PathBuf {
    if cfg!(target_os = "macos") {
        root.join("Contents/MacOS/Boki")
    } else {
        root.join(format!("Boki{}", std::env::consts::EXE_SUFFIX))
    }
}
fn metadata_path(root: &Path) -> PathBuf {
    if cfg!(target_os = "macos") {
        root.join("Contents/Resources/nsh/app.json")
    } else {
        root.join("nsh/app.json")
    }
}

fn identity(root: &Path, version: &str) -> io::Result<String> {
    let metadata: serde_json::Value = serde_json::from_reader(File::open(metadata_path(root))?)?;
    if metadata["id"] != ID || metadata["version"] != version {
        return Err(bad("Application ID or version mismatch"));
    }
    let program = executable(root);
    let bin = program
        .parent()
        .ok_or_else(|| bad("No executable directory"))?;
    for name in ["Boki", "boki-worker", "pi-runtime"] {
        let path = bin.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
        if !path.canonicalize()?.starts_with(root) || !fs::symlink_metadata(&path)?.is_file() {
            return Err(bad("Invalid executable in application bundle"));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if path.metadata()?.permissions().mode() & 0o111 == 0 {
                return Err(bad("Application contains a non-executable program"));
            }
        }
    }
    #[cfg(target_os = "macos")]
    if !std::process::Command::new("/usr/bin/codesign")
        .args(["--verify", "--deep", "--strict"])
        .arg(root)
        .status()?
        .success()
    {
        return Err(bad("Invalid macOS bundle seal"));
    }
    nsh_updater::delta::tree(root, io::sink()).map_err(bad)
}

// Match NSH's staging convention, including its sequence number. Never remove an existing stage.
fn staged_root(root: &Path) -> io::Result<Option<PathBuf>> {
    let name = root
        .file_name()
        .ok_or_else(|| bad("Installation has no name"))?;
    let prefix = format!(".nsh-updater-staged-{}.", std::process::id());
    let mut found = None;
    for item in fs::read_dir(root.parent().ok_or_else(|| bad("Missing parent"))?)? {
        let item = item?;
        let file = item.file_name();
        let Some((seq, suffix)) = file
            .to_str()
            .and_then(|s| s.strip_prefix(&prefix))
            .and_then(|s| s.split_once('-'))
        else {
            continue;
        };
        if seq.parse::<u64>().is_ok() && suffix == name {
            if found.is_some() || !item.file_type()?.is_dir() {
                return Err(bad("Ambiguous staging directory"));
            }
            found = Some(item.path().join(name));
        }
    }
    Ok(found)
}

#[derive(Serialize, Deserialize)]
struct Journal {
    root: PathBuf,
    current: String,
    target: String,
    original: String,
    replacement: String,
}
#[derive(Debug)]
pub enum Outcome {
    Installed,
    Restored(String),
}
pub struct Prepared {
    staged: Staged,
    journal: Journal,
    updates: PathBuf,
    _lock: Lock,
}

/// The file `name` of the installation at `root`. Other installations share the directory.
fn of(updates: &Path, name: &str, root: &Path, extension: &str) -> PathBuf {
    let key = nsh_updater::sha256(root.as_os_str().as_encoded_bytes());
    updates.join(format!("{name}-{key}.{extension}"))
}
fn journal_path(updates: &Path, root: &Path) -> PathBuf {
    of(updates, "pending-swap", root, "json")
}

/// The one update of an installation at a time. It ends with this value, not once every copy of the
/// file is closed: a program that Boki starts meanwhile holds one until it runs.
#[derive(Debug)]
struct Lock(File);

impl Drop for Lock {
    fn drop(&mut self) {
        if let Err(e) = self.0.unlock() {
            log::warn!("Cannot let go of the update lock: {e}");
        }
    }
}

fn lock(updates: &Path, root: &Path) -> io::Result<Lock> {
    fs::create_dir_all(updates)?;
    let path = of(updates, "install", root, "lock");
    let file = byok_platform::directory::Directory::open(updates)?
        .open_or_create_file(Path::new(path.file_name().unwrap_or_default()))?;
    file.try_lock().map_err(bad)?;
    Ok(Lock(file))
}

/// At start, before anything opens the data: settles an update that was cut short. `Ok(true)` when
/// the last update was given up and the version stayed, which the person has not been told yet.
pub fn recover(data: &Path) -> io::Result<bool> {
    let updates = data.join("updates");
    if !updates.try_exists()? {
        return Ok(false);
    }
    let Ok(root) = installed() else {
        return Ok(false);
    };
    settle(&updates, &root, VERSION)
}

fn settle(updates: &Path, root: &Path, version: &str) -> io::Result<bool> {
    let _lock = lock(updates, root).map_err(plain(UNDER_WAY))?;
    let path = journal_path(updates, root);
    let mut kept = false;
    if path.try_exists()? {
        let journal: Journal = serde_json::from_reader(File::open(&path)?).map_err(plain(MIXED))?;
        let hash = identity(root, version).map_err(plain(MIXED))?;
        kept = version == journal.current && hash == journal.original;
        let updated = version == journal.target && hash == journal.replacement;
        // Boki was installed again since. A mixture has the program of either version, and macOS
        // vouches for the bundle as a whole.
        let reinstalled =
            (version != journal.current && version != journal.target) || cfg!(target_os = "macos");
        if !kept && !updated && !reinstalled {
            return Err(plain(MIXED)("Neither version is whole"));
        }
        fs::remove_file(path)?;
    }
    if let Some(installation) = Installation::directory(root, &executable(root)) {
        installation.remove_leftovers();
    }
    let told = updates.join(KEPT);
    if told.try_exists()? {
        fs::remove_file(told)?;
        kept = true;
    }
    Ok(kept)
}

fn stage(
    updates: &Path,
    root: &Path,
    version: &str,
    update: Available,
    bytes: &[u8],
) -> io::Result<Prepared> {
    let mut digest = Download::new(
        update
            .sha256
            .as_deref()
            .ok_or_else(|| plain(UNTRUSTED)("Missing digest"))?,
        update.size,
    );
    digest.update(bytes).map_err(plain(UNTRUSTED))?;
    digest.finish().map_err(plain(UNTRUSTED))?;
    let context = prepare_for_stage(updates, root, version)?;
    let mut file = tempfile::NamedTempFile::new_in(updates).map_err(plain(UNPREPARED))?;
    file.write_all(bytes).map_err(plain(UNPREPARED))?;
    file.as_file().sync_all().map_err(plain(UNPREPARED))?;
    stage_verified_archive(updates, version, update, context, file.path())
}

fn stage_delta(
    updates: &Path,
    root: &Path,
    version: &str,
    update: Available,
    bytes: &[u8],
) -> Result<Prepared, DeltaFailure> {
    let delta = update
        .delta
        .as_ref()
        .filter(|delta| usable_delta(&update, delta, version))
        .cloned()
        .ok_or_else(|| DeltaFailure::UseFull(bad("Unusable signed delta")))?;
    let mut digest = Download::new(&delta.sha256, Some(delta.size));
    digest
        .update(bytes)
        .map_err(|error| DeltaFailure::UseFull(plain(UNTRUSTED)(error)))?;
    digest
        .finish()
        .map_err(|error| DeltaFailure::UseFull(plain(UNTRUSTED)(error)))?;
    let context = prepare_for_stage(updates, root, version)?;
    // Repeat the exact base verification under the same installation lock
    // used by the full path. The application may have changed meanwhile.
    let mut base = Vec::new();
    delta_base(&context.installation, &delta.base, &mut base)
        .map_err(DeltaFailure::UseFull)?;
    let mut archive = tempfile::NamedTempFile::new_in(updates).map_err(plain(UNPREPARED))?;
    // The signed result is the canonical tar, not the compressed archive
    // digest. NSH bounds the decompression and checks that result exactly.
    nsh_updater::delta::apply(&base, bytes, archive.as_file_mut(), &delta.result)
        .map_err(|error| DeltaFailure::UseFull(plain(UNTRUSTED)(error)))?;
    archive.as_file().sync_all().map_err(plain(UNPREPARED))?;
    drop(base);
    // From this point onward, any refusal or unknown staging result stops
    // the update instead of attempting a second download.
    stage_verified_archive(updates, version, update, context, archive.path())
        .map_err(DeltaFailure::Blocked)
}

struct StageContext {
    root: PathBuf,
    guard: Lock,
    original: String,
    installation: Installation,
}

fn prepare_for_stage(updates: &Path, root: &Path, version: &str) -> io::Result<StageContext> {
    let root = root.canonicalize().map_err(plain(ELSEWHERE))?;
    if root
        .components()
        .any(|part| part.as_os_str() == "AppTranslocation")
        || (cfg!(target_os = "linux")
            && (root.starts_with("/usr") || std::env::var_os("APPIMAGE").is_some()))
    {
        return Err(bad(ELSEWHERE));
    }
    let guard = lock(updates, &root).map_err(plain(UNDER_WAY))?;
    if journal_path(updates, &root).try_exists()? || staged_root(&root)?.is_some() {
        return Err(bad(UNDER_WAY));
    }
    let original = identity(&root, version).map_err(plain(ELSEWHERE))?;
    let installation = Installation::directory(&root, &executable(&root))
        .filter(Installation::can_install)
        .ok_or_else(|| bad(ELSEWHERE))?;
    Ok(StageContext {
        root,
        guard,
        original,
        installation,
    })
}

fn stage_verified_archive(
    updates: &Path,
    version: &str,
    update: Available,
    context: StageContext,
    archive: &Path,
) -> io::Result<Prepared> {
    let StageContext {
        root,
        guard,
        original,
        installation,
    } = context;
    let staged = installation.stage(archive).map_err(plain(UNPREPARED))?;
    let unpacked = staged_root(&root)?
        .ok_or_else(|| plain(UNPREPARED)("The staged application is missing"))?;
    let replacement = identity(&unpacked, &update.version).map_err(plain(UNTRUSTED))?;
    let journal = Journal {
        root,
        current: version.to_string(),
        target: update.version,
        original,
        replacement,
    };
    Ok(Prepared {
        staged,
        journal,
        updates: updates.to_owned(),
        _lock: guard,
    })
}

/// A bot's folder can hold anything. Links are copied as links; pipes and sockets hold no data.
fn copy_state(source: &Path, to: &Path) -> io::Result<()> {
    fs::create_dir(to)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let target = to.join(entry.file_name());
        if kind.is_dir() {
            copy_state(&entry.path(), &target)?
        } else if kind.is_file() {
            let mut file = File::create_new(&target)?;
            io::copy(&mut File::open(entry.path())?, &mut file)?;
            file.set_permissions(entry.metadata()?.permissions())?;
            file.sync_all()?;
        } else if kind.is_symlink() {
            copy_link(&entry.path(), &target)?;
        }
    }
    fs::set_permissions(to, source.metadata()?.permissions())
}
#[cfg(unix)]
fn copy_link(link: &Path, target: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(fs::read_link(link)?, target)
}
#[cfg(windows)]
fn copy_link(link: &Path, target: &Path) -> io::Result<()> {
    use std::os::windows::fs::{symlink_dir, symlink_file};
    let to = fs::read_link(link)?;
    let made = if link.is_dir() {
        symlink_dir(&to, target)
    } else {
        symlink_file(&to, target)
    };
    // Windows lets only some accounts make links. What it points to is not Boki's to save.
    if let Err(e) = made {
        log::warn!("Snapshot leaves out a link: {e}");
    }
    Ok(())
}

impl Prepared {
    pub fn version(&self) -> &str {
        &self.journal.target
    }

    /// Saves `state`, then swaps the application. An `Err` means that neither version is whole:
    /// Boki must not start again before it was installed anew.
    pub fn finish(self, state: &Path) -> io::Result<Outcome> {
        self.commit(state, Staged::finish)
    }

    /// Leaves the installed version, with nothing touched.
    pub fn give_up(self, reason: &str) -> Outcome {
        keep(&self.updates);
        Outcome::Restored(reason.to_owned())
    }

    fn commit(
        self,
        state: &Path,
        swap: impl FnOnce(&Staged) -> Result<PathBuf, nsh_updater::Error>,
    ) -> io::Result<Outcome> {
        let Self {
            staged,
            journal,
            updates,
            _lock,
        } = self;
        let root = &journal.root;
        let holds = |version: &str, digest: &str| {
            identity(root, version).is_ok_and(|found| found == digest)
        };
        let swapped = save(&journal, &updates, state).and_then(|()| swap(&staged).map_err(bad));
        let outcome = match swapped {
            Ok(program)
                if program == executable(root) && holds(&journal.target, &journal.replacement) =>
            {
                Outcome::Installed
            }
            other if holds(&journal.current, &journal.original) => {
                keep(&updates);
                Outcome::Restored(match other {
                    Ok(program) => format!("Unexpected program {}", program.display()),
                    Err(e) => e.to_string(),
                })
            }
            other => return Err(plain(MIXED)(format!("Swap ended with {other:?}"))),
        };
        // The next start settles a journal that stays.
        if let Err(e) = fs::remove_file(journal_path(&updates, root))
            && e.kind() != io::ErrorKind::NotFound
        {
            log::warn!("Cannot remove the update journal: {e}");
        }
        Ok(outcome)
    }
}

fn keep(updates: &Path) {
    if let Err(e) = fs::write(updates.join(KEPT), b"") {
        log::warn!("Cannot note that the version stayed: {e}");
    }
}

/// The last steps before anything moves: both versions still as checked, the data copied, and the
/// journal that lets the next start tell what a crash left.
fn save(journal: &Journal, updates: &Path, state: &Path) -> io::Result<()> {
    let root = &journal.root;
    let staged = staged_root(root)?.ok_or_else(|| bad("Update stage disappeared"))?;
    if identity(root, &journal.current)? != journal.original
        || identity(&staged, &journal.target)? != journal.replacement
    {
        return Err(bad("Application changed while staged"));
    }
    let snapshot = tempfile::Builder::new()
        .prefix(&format!("snapshot-{}-", journal.current))
        .tempdir_in(updates)?;
    copy_state(state, &snapshot.path().join("personal-host"))?;
    let _saved = snapshot.keep();
    let mut receipt = tempfile::NamedTempFile::new_in(updates)?;
    serde_json::to_writer(receipt.as_file_mut(), journal)?;
    receipt.as_file().sync_all()?;
    receipt
        .persist_noclobber(journal_path(updates, root))
        .map_err(|e| e.error)?;
    byok_platform::directory::Directory::open(updates)?.sync()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use ed25519_dalek::SigningKey;

    fn signed(bytes: &[u8]) -> (Config, Vec<u8>, String) {
        signed_with_delta(bytes, None)
    }

    fn signed_with_delta(bytes: &[u8], delta: Option<&Delta>) -> (Config, Vec<u8>, String) {
        let mut seed = [0; 32];
        getrandom::fill(&mut seed).unwrap();
        let key = SigningKey::from_bytes(&seed);
        let public = STANDARD.encode(key.verifying_key().to_bytes());
        let cfg = config("0.0.9", "https://fixture.invalid/boki/latest.json", &public).unwrap();
        let m=serde_json::to_vec(&json!({"id":ID,"version":VERSION,"platforms":{(nsh_updater::platform()):{"url":"https://fixture.invalid/Boki","sha256":nsh_updater::sha256(bytes),"size":bytes.len(),"deltas":delta.into_iter().collect::<Vec<_>>()}}})).unwrap();
        let sig = nsh_updater::sign(&STANDARD.encode(seed), &m).unwrap();
        (cfg, m, sig)
    }

    #[test]
    fn refuses_changed_manifest_and_archive() {
        let (cfg, mut m, sig) = signed(b"download");
        let update = checked(&cfg, &m, sig.as_bytes()).unwrap().unwrap();
        m.push(b' ');
        assert!(checked(&cfg, &m, sig.as_bytes()).is_err());
        let tmp = tempfile::tempdir().unwrap();
        assert!(stage(tmp.path(), tmp.path(), "0.0.9", update, b"tampered").is_err());
        assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 0);
    }

    #[test]
    fn people_read_every_refusal_in_their_language() {
        for text in [
            UNREACHABLE,
            UNTRUSTED,
            ELSEWHERE,
            UNDER_WAY,
            UNPREPARED,
            MIXED,
            NOT_UPDATED,
        ] {
            let english: std::collections::BTreeMap<String, String> =
                serde_json::from_str(include_str!("../locales/en.json")).unwrap();
            assert!(
                english
                    .iter()
                    .any(|(key, said)| key.starts_with("said.") && said == text),
                "{text}"
            );
        }
    }

    /// A program being started holds the open files of this one until it runs.
    #[test]
    fn an_update_that_ended_makes_way_though_its_lock_file_is_still_open() {
        let tmp = tempfile::tempdir().unwrap();
        // The temporary folder of macOS is behind a link, which `lock` refuses.
        let updates = tmp.path().canonicalize().unwrap();
        let held = lock(&updates, &updates).unwrap();
        let _inherited = held.0.try_clone().unwrap();
        assert!(lock(&updates, &updates).is_err());
        drop(held);
        lock(&updates, &updates).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_snapshot_keeps_links_and_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let (state, copy) = (tmp.path().join("state"), tmp.path().join("copy"));
        fs::create_dir_all(state.join("bot")).unwrap();
        fs::write(state.join("bot/key"), b"private").unwrap();
        fs::set_permissions(state.join("bot/key"), fs::Permissions::from_mode(0o600)).unwrap();
        std::os::unix::fs::symlink("gone", state.join("bot/link")).unwrap();
        let _socket = std::os::unix::net::UnixListener::bind(state.join("bot/socket")).unwrap();
        copy_state(&state, &copy).unwrap();
        assert_eq!(fs::read(copy.join("bot/key")).unwrap(), b"private");
        let mode = fs::metadata(copy.join("bot/key")).unwrap().permissions();
        assert_eq!(mode.mode() & 0o777, 0o600);
        assert_eq!(
            fs::read_link(copy.join("bot/link")).unwrap(),
            Path::new("gone")
        );
        assert!(!copy.join("bot/socket").exists());
    }

    /// An installation of version 0.0.9 in `parent`, and the archive of this version.
    #[cfg(not(target_os = "macos"))]
    fn small_application(parent: &Path) -> (PathBuf, Vec<u8>) {
        let make = |root: &Path, version: &str| {
            fs::create_dir_all(root.join("nsh")).unwrap();
            for name in ["Boki", "boki-worker", "pi-runtime"] {
                let path = root.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
                fs::write(&path, format!("{name} {version}")).unwrap();
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
                }
            }
            let app = json!({"id": ID, "version": version});
            fs::write(metadata_path(root), serde_json::to_vec(&app).unwrap()).unwrap();
        };
        let root = parent.join("Boki");
        make(&root, "0.0.9");
        let release = parent.join("release");
        make(&release.join("Boki"), VERSION);
        let made = std::process::Command::new("tar")
            .args(["-czf", "Boki.tar.gz", "Boki"])
            .current_dir(&release)
            .status()
            .unwrap();
        assert!(made.success());
        (root, fs::read(release.join("Boki.tar.gz")).unwrap())
    }

    fn ready(updates: &Path, root: &Path, archive: &[u8]) -> Prepared {
        let (cfg, manifest, sig) = signed(archive);
        let update = checked(&cfg, &manifest, sig.as_bytes()).unwrap().unwrap();
        stage(updates, root, "0.0.9", update, archive).unwrap()
    }

    /// An update of an installation that is not there, for the tests of the Host.
    #[cfg(not(target_os = "macos"))]
    pub(crate) fn small_update(parent: &Path) -> Prepared {
        let (root, archive) = small_application(parent);
        ready(&parent.join("updates"), &root, &archive)
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn an_update_installs_the_whole_application_or_leaves_the_old_one() {
        let tmp = tempfile::tempdir().unwrap();
        let parent = tmp.path().canonicalize().unwrap();
        let (root, archive) = small_application(&parent);
        update_whole_application(&parent, &root, &archive);
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn signed_delta_reconstructs_the_application_or_leaves_it_untouched() {
        let tmp = tempfile::tempdir().unwrap();
        let parent = tmp.path().canonicalize().unwrap();
        let (root, _) = small_application(&parent);
        let updates = parent.join("updates");
        let host = parent.join("personal-host");
        fs::create_dir(&host).unwrap();
        fs::write(host.join("fixture"), b"preserve").unwrap();
        // A shared, incompressible asset makes the real full archive larger
        // than the patch, even in such a small fixture.
        let release = parent.join("release");
        let mut asset = vec![0; 8192];
        getrandom::fill(&mut asset).unwrap();
        fs::write(root.join("asset"), &asset).unwrap();
        fs::write(release.join("Boki/asset"), &asset).unwrap();
        assert!(
            std::process::Command::new("tar")
                .args(["-czf", "Boki.tar.gz", "Boki"])
                .current_dir(&release)
                .status()
                .unwrap()
                .success()
        );
        let archive = fs::read(release.join("Boki.tar.gz")).unwrap();
        let before = identity(&root, "0.0.9").unwrap();

        let mut base = Vec::new();
        let base_digest = nsh_updater::delta::base(&root, &mut base).unwrap();
        let mut result = Vec::new();
        let target = nsh_updater::delta::tree(&parent.join("release/Boki"), &mut result).unwrap();
        let mut patch = Vec::new();
        nsh_updater::delta::make(&base, &result, &mut patch).unwrap();

        assert!(patch.len() < archive.len());
        let mut delta = Delta::default();
        delta.from = "0.0.9".to_owned();
        delta.url = "https://fixture.invalid/Boki.patch".to_owned();
        delta.base = base_digest;
        delta.result = target.clone();
        delta.sha256 = nsh_updater::sha256(&patch);
        delta.size = patch.len() as u64;

        let offer = |delta: &Delta| {
            let (cfg, manifest, sig) = signed_with_delta(&archive, Some(delta));
            checked(&cfg, &manifest, sig.as_bytes()).unwrap().unwrap()
        };
        let assert_unchanged = || {
            assert_eq!(identity(&root, "0.0.9").unwrap(), before);
            assert!(!journal_path(&updates, &root).exists());
            assert!(staged_root(&root).unwrap().is_none());
        };
        let mut wrong = delta.clone();
        wrong.base = "0".repeat(64);
        assert!(matches!(
            stage_delta(&updates, &root, "0.0.9", offer(&wrong), &patch),
            Err(DeltaFailure::UseFull(_))
        ));
        assert_unchanged();
        prepare_for_stage(&updates, &root, "0.0.9").unwrap();
        let mut wrong = delta.clone();
        wrong.result = "0".repeat(64);
        assert!(matches!(
            stage_delta(&updates, &root, "0.0.9", offer(&wrong), &patch),
            Err(DeltaFailure::UseFull(_))
        ));
        assert_unchanged();
        prepare_for_stage(&updates, &root, "0.0.9").unwrap();
        let mut corrupted = patch.clone();
        corrupted[0] ^= 1;
        assert!(matches!(
            stage_delta(&updates, &root, "0.0.9", offer(&delta), &corrupted),
            Err(DeltaFailure::UseFull(_))
        ));
        assert_unchanged();
        prepare_for_stage(&updates, &root, "0.0.9").unwrap();

        // A running stage, or its unsettled journal, is not a reason to
        // download another version. The full fallback guard must also stop.
        let held = ready(&updates, &root, &archive);
        assert!(matches!(
            stage_delta(&updates, &root, "0.0.9", offer(&delta), &patch),
            Err(DeltaFailure::Blocked(_))
        ));
        assert!(prepare_for_stage(&updates, &root, "0.0.9").is_err());
        save(&held.journal, &updates, &host).unwrap();
        drop(held);
        assert!(matches!(
            stage_delta(&updates, &root, "0.0.9", offer(&delta), &patch),
            Err(DeltaFailure::Blocked(_))
        ));
        assert!(prepare_for_stage(&updates, &root, "0.0.9").is_err());
        assert!(settle(&updates, &root, "0.0.9").unwrap());
        assert_unchanged();

        // A signed patch reconstructing a tar with the wrong app version
        // can pass its digest. The existing staged identity check refuses
        // it, and the caller must not request the full archive again.
        let wrong_tree = parent.join("release/Boki");
        let metadata = metadata_path(&wrong_tree);
        let correct_metadata = fs::read(&metadata).unwrap();
        fs::write(
            &metadata,
            serde_json::to_vec(&json!({"id": ID, "version": "999.0.0"})).unwrap(),
        )
        .unwrap();
        let mut wrong_result = Vec::new();
        let mut wrong = delta.clone();
        wrong.result = nsh_updater::delta::tree(&wrong_tree, &mut wrong_result).unwrap();
        fs::write(metadata, correct_metadata).unwrap();
        let mut wrong_patch = Vec::new();
        nsh_updater::delta::make(&base, &wrong_result, &mut wrong_patch).unwrap();
        assert!(wrong_patch.len() < archive.len());
        wrong.sha256 = nsh_updater::sha256(&wrong_patch);
        wrong.size = wrong_patch.len() as u64;
        assert!(matches!(
            stage_delta(&updates, &root, "0.0.9", offer(&wrong), &wrong_patch),
            Err(DeltaFailure::Blocked(_))
        ));
        assert_unchanged();

        // The full path remains ready after a bad delta. Give up without a swap,
        // then install the exact signed output of a good delta.
        assert!(matches!(
            ready(&updates, &root, &archive).give_up("fixture"),
            Outcome::Restored(_)
        ));
        assert_unchanged();
        assert!(settle(&updates, &root, "0.0.9").unwrap());
        let offered = offer(&delta);
        assert!(usable_delta(&offered, offered.delta.as_ref().unwrap(), "0.0.9"));
        let prepared = stage_delta(&updates, &root, "0.0.9", offered, &patch).unwrap();
        assert_eq!(identity(&root, "0.0.9").unwrap(), before);
        assert_eq!(prepared.journal.replacement, target);
        assert!(matches!(prepared.finish(&host).unwrap(), Outcome::Installed));
        assert_eq!(identity(&root, VERSION).unwrap(), target);
        assert_eq!(fs::read(host.join("fixture")).unwrap(), b"preserve");
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn the_next_start_settles_an_update_that_was_cut_short() {
        let tmp = tempfile::tempdir().unwrap();
        let parent = tmp.path().canonicalize().unwrap();
        let (root, archive) = small_application(&parent);
        let updates = parent.join("updates");
        let host = parent.join("personal-host");
        fs::create_dir(&host).unwrap();
        let journal = journal_path(&updates, &root);

        // Stopped before anything moved.
        let update = ready(&updates, &root, &archive);
        save(&update.journal, &updates, &host).unwrap();
        assert!(settle(&updates, &root, "0.0.9").is_err(), "still held");
        drop(update);
        assert!(settle(&updates, &root, "0.0.9").unwrap());
        assert!(!journal.exists());
        assert!(!settle(&updates, &root, "0.0.9").unwrap(), "told once");

        // Stopped once the new version was in place.
        let update = ready(&updates, &root, &archive);
        save(&update.journal, &updates, &host).unwrap();
        let Prepared { staged, _lock, .. } = update;
        staged.finish().unwrap();
        drop(_lock);
        fs::copy(&journal, parent.join("journal")).unwrap();
        assert!(!settle(&updates, &root, VERSION).unwrap());
        assert!(!journal.exists());

        // Files of both versions: no start, whoever tries, until Boki was installed again.
        fs::copy(parent.join("journal"), &journal).unwrap();
        let worker = executable(&root)
            .with_file_name(format!("boki-worker{}", std::env::consts::EXE_SUFFIX));
        fs::write(worker, "boki-worker 0.0.9").unwrap();
        for _ in 0..2 {
            let refused = settle(&updates, &root, VERSION).unwrap_err();
            assert_eq!(refused.to_string(), MIXED);
            assert!(journal.exists());
        }
        fs::write(
            metadata_path(&root),
            serde_json::to_vec(&json!({"id": ID, "version": "9.0.0"})).unwrap(),
        )
        .unwrap();
        assert!(!settle(&updates, &root, "9.0.0").unwrap());
        assert!(!journal.exists());
    }

    #[test]
    #[ignore = "Requires the assembled platform archive and an existing application directory"]
    fn signed_whole_application() {
        let tmp = tempfile::tempdir().unwrap();
        let parent = tmp.path().canonicalize().unwrap();
        let base = PathBuf::from(std::env::var_os("BOKI_ACCEPT_BASE").unwrap());
        let root = parent.join(if cfg!(target_os = "macos") {
            "Boki.app"
        } else {
            "Boki"
        });
        copy_state(&base, &root).unwrap();
        let meta = metadata_path(&root);
        let mut old: serde_json::Value = serde_json::from_slice(&fs::read(&meta).unwrap()).unwrap();
        old["version"] = json!("0.0.9");
        fs::write(meta, serde_json::to_vec(&old).unwrap()).unwrap();
        #[cfg(target_os = "macos")]
        assert!(
            std::process::Command::new("codesign")
                .args(["--force", "--sign", "-"])
                .arg(&root)
                .status()
                .unwrap()
                .success()
        );
        let archive = fs::read(std::env::var_os("BOKI_ACCEPT_ARCHIVE").unwrap()).unwrap();
        update_whole_application(&parent, &root, &archive);
    }

    fn update_whole_application(parent: &Path, root: &Path, archive: &[u8]) {
        let updates = parent.join("updates");
        let host = parent.join("personal-host");
        fs::create_dir(&host).unwrap();
        fs::write(host.join("fixture"), b"preserve").unwrap();
        let journal = journal_path(&updates, root);
        let before = identity(root, "0.0.9").unwrap();
        let unchanged = |outcome: Outcome| {
            assert!(matches!(outcome, Outcome::Restored(_)));
            assert_eq!(identity(root, "0.0.9").unwrap(), before);
            assert!(!journal.exists());
            assert!(settle(&updates, root, "0.0.9").unwrap(), "told at start");
            assert!(!settle(&updates, root, "0.0.9").unwrap(), "told once");
            assert!(staged_root(root).unwrap().is_none());
        };
        // No copy of the data, no update.
        let update = ready(&updates, root, archive);
        unchanged(update.finish(&parent.join("missing-input")).unwrap());
        unchanged(ready(&updates, root, archive).give_up("The Host did not stop"));
        // One update at a time.
        let update = ready(&updates, root, archive);
        assert!(lock(&updates, root).is_err());
        let scratch = staged_root(root).unwrap().unwrap();
        let outcome = update.commit(&host, |swap| {
            fs::rename(&scratch, parent.join("interrupted")).unwrap();
            swap.finish()
        });
        unchanged(outcome.unwrap());
        let update = ready(&updates, root, archive);
        let expected = update.journal.replacement.clone();
        assert!(matches!(update.finish(&host).unwrap(), Outcome::Installed));
        assert_eq!(identity(root, VERSION).unwrap(), expected);
        assert!(!journal.exists());
        assert!(!settle(&updates, root, VERSION).unwrap());
        let snapshots = fs::read_dir(&updates)
            .unwrap()
            .flatten()
            .filter(|entry| entry.file_name().to_string_lossy().starts_with("snapshot-"))
            .collect::<Vec<_>>();
        assert_eq!(snapshots.len(), 2);
        for entry in snapshots {
            assert_eq!(
                fs::read(entry.path().join("personal-host/fixture")).unwrap(),
                b"preserve"
            )
        }
    }
}
