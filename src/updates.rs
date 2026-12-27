//! Whole-directory desktop updates. NSH owns version selection, signature verification,
//! archive verification, platform extraction and directory replacement.
use byok_device::http::Client;
use byok_wire::v9::http::SecretText;
use nsh_updater::{
    Available, Config, Download,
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
const JOURNAL: &str = "pending-swap.json";
const MAX_ARCHIVE: usize = 512 * 1024 * 1024;

pub fn configured() -> bool {
    option_env!("BOKI_FEED").is_some()
}

fn bad(error: impl std::fmt::Display) -> io::Error {
    io::Error::other(error.to_string())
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

async fn fetch(address: String, limit: usize) -> io::Result<Vec<u8>> {
    if !address.starts_with("https://") {
        return Err(bad("Update source requires HTTPS"));
    }
    let client = Client::new(&address).map_err(bad)?;
    let response = client
        .download(&SecretText::new(address), Duration::from_secs(120), limit)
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

pub async fn check(data: &Path) -> io::Result<Option<Prepared>> {
    let (Some(url), Some(key)) = (option_env!("BOKI_FEED"), option_env!("BOKI_FEED_KEY")) else {
        return Err(bad("This build has no signed update source."));
    };
    let config = config(VERSION, url, key)?;
    let manifest = fetch(config.manifest_url(), 1024 * 1024).await?;
    let signature = fetch(
        config
            .signature_url()
            .ok_or_else(|| bad("Missing signature URL"))?,
        1024,
    )
    .await?;
    let Some(update) = checked(&config, &manifest, &signature)? else {
        return Ok(None);
    };
    let bytes = fetch(update.url.clone(), update.size.unwrap() as usize).await?;
    let program = nsh_core::restart::program_path()?.canonicalize()?;
    let root = if cfg!(target_os = "macos") {
        program.ancestors().nth(3)
    } else {
        program.parent()
    }
    .ok_or_else(|| bad("Missing installation directory"))?
    .to_owned();
    let updates = data.join("updates");
    tokio::task::spawn_blocking(move || stage(&updates, &root, VERSION, update, &bytes).map(Some))
        .await
        .map_err(bad)?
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
    _lock: File,
}

fn lock(updates: &Path, root: &Path) -> io::Result<File> {
    fs::create_dir_all(updates)?;
    let key = nsh_updater::sha256(root.as_os_str().as_encoded_bytes());
    let file = byok_platform::directory::Directory::open(updates)?
        .open_or_create_file(Path::new(&format!("install-{key}.lock")))?;
    file.try_lock().map_err(bad)?;
    Ok(file)
}
pub fn recover(data: &Path) -> io::Result<()> {
    let updates = data.join("updates");
    let path = updates.join(JOURNAL);
    if !path.try_exists()? {
        return Ok(());
    }
    let journal: Journal = serde_json::from_reader(File::open(&path)?)?;
    let exe = nsh_core::restart::program_path()?.canonicalize()?;
    if exe != executable(&journal.root).canonicalize()? {
        return Err(bad("Unresolved update at another installation"));
    }
    let _lock = lock(&updates, &journal.root)?;
    let hash = identity(&journal.root, VERSION)?;
    if (VERSION == journal.current && hash == journal.original)
        || (VERSION == journal.target && hash == journal.replacement)
    {
        return fs::remove_file(path);
    }
    Err(bad(
        "An interrupted update left mixed application files. Reinstall a verified whole package.",
    ))
}

fn stage(
    updates: &Path,
    root: &Path,
    version: &str,
    update: Available,
    bytes: &[u8],
) -> io::Result<Prepared> {
    let root = root.canonicalize()?;
    if root
        .components()
        .any(|part| part.as_os_str() == "AppTranslocation")
        || (cfg!(target_os = "linux")
            && (root.starts_with("/usr") || std::env::var_os("APPIMAGE").is_some()))
    {
        return Err(bad("Use the system installer for this installation"));
    }
    let mut digest = Download::new(
        update
            .sha256
            .as_deref()
            .ok_or_else(|| bad("Missing digest"))?,
        update.size,
    );
    digest.update(bytes).map_err(bad)?;
    digest.finish().map_err(bad)?;
    let guard = lock(updates, &root)?;
    if updates.join(JOURNAL).try_exists()? || staged_root(&root)?.is_some() {
        return Err(bad("An earlier update must finish first"));
    }
    let original = identity(&root, version)?;
    let installation = Installation::directory(&root, &executable(&root))
        .filter(Installation::can_install)
        .ok_or_else(|| bad("Cannot update this installation in place"))?;
    let mut file = tempfile::NamedTempFile::new_in(updates)?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    let staged = installation.stage(file.path()).map_err(bad)?;
    let unpacked = staged_root(&root)?.ok_or_else(|| bad("The staged application is missing"))?;
    let replacement = identity(&unpacked, &update.version)?;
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
            file.sync_all()?;
        } else {
            return Err(bad("An unsupported file prevents a consistent backup"));
        }
    }
    Ok(())
}
impl Prepared {
    pub fn version(&self) -> &str {
        &self.journal.target
    }
    pub fn finish(self, state: &Path) -> io::Result<Outcome> {
        self.commit(state, Staged::finish)
    }
    fn commit(
        self,
        state: &Path,
        swap: impl FnOnce(Staged) -> Result<PathBuf, nsh_updater::Error>,
    ) -> io::Result<Outcome> {
        let Self {
            staged,
            journal,
            updates,
            _lock,
        } = self;
        let root = &journal.root;
        let scratch = staged_root(root)?.ok_or_else(|| bad("Update stage disappeared"))?;
        if identity(root, &journal.current)? != journal.original
            || identity(&scratch, &journal.target)? != journal.replacement
        {
            return Err(bad("Application changed while staged"));
        }
        let snapshot = tempfile::Builder::new()
            .prefix(&format!("snapshot-{}-", journal.current))
            .tempdir_in(&updates)?;
        copy_state(state, &snapshot.path().join("personal-host"))?;
        let _saved = snapshot.keep();
        let path = updates.join(JOURNAL);
        let mut receipt = tempfile::NamedTempFile::new_in(&updates)?;
        serde_json::to_writer(receipt.as_file_mut(), &journal)?;
        receipt.as_file().sync_all()?;
        receipt.persist_noclobber(&path).map_err(|e| e.error)?;
        byok_platform::directory::Directory::open(&updates)?.sync()?;
        let result = swap(staged);
        match result {
            Ok(exe)
                if exe == executable(root)
                    && identity(root, &journal.target)? == journal.replacement =>
            {
                fs::remove_file(path)?;
                Ok(Outcome::Installed)
            }
            Err(e)
                if identity(root, &journal.current)
                    .is_ok_and(|digest| digest == journal.original) =>
            {
                fs::remove_file(path)?;
                Ok(Outcome::Restored(e.to_string()))
            }
            _ => Err(bad(
                "Application integrity could not be verified. Keep the recovery journal and reinstall.",
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use ed25519_dalek::SigningKey;

    fn signed(bytes: &[u8]) -> (Config, Vec<u8>, String) {
        let mut seed = [0; 32];
        getrandom::fill(&mut seed).unwrap();
        let key = SigningKey::from_bytes(&seed);
        let public = STANDARD.encode(key.verifying_key().to_bytes());
        let cfg = config("0.0.9", "https://fixture.invalid/boki/latest.json", &public).unwrap();
        let m=serde_json::to_vec(&json!({"id":ID,"version":VERSION,"platforms":{(nsh_updater::platform()):{"url":"https://fixture.invalid/Boki","sha256":nsh_updater::sha256(bytes),"size":bytes.len()}}})).unwrap();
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
        let updates = parent.join("updates");
        let host = parent.join("personal-host");
        fs::create_dir(&host).unwrap();
        fs::write(host.join("fixture"), b"preserve").unwrap();
        copy_state(&base, &root).unwrap();
        let meta = metadata_path(&root);
        let mut old: serde_json::Value = serde_json::from_slice(&fs::read(&meta).unwrap()).unwrap();
        old["version"] = json!("0.0.9");
        fs::write(meta, serde_json::to_vec(&old).unwrap()).unwrap();
        #[cfg(unix)]
        for name in ["Boki", "pi-runtime", "boki-worker"] {
            let path = executable(&root).parent().unwrap().join(name);
            let source = executable(&base).parent().unwrap().join(name);
            fs::set_permissions(path, source.metadata().unwrap().permissions()).unwrap();
        }
        #[cfg(target_os = "macos")]
        assert!(
            std::process::Command::new("codesign")
                .args(["--force", "--sign", "-"])
                .arg(&root)
                .status()
                .unwrap()
                .success()
        );
        let before = identity(&root, "0.0.9").unwrap();
        let archive = fs::read(std::env::var_os("BOKI_ACCEPT_ARCHIVE").unwrap()).unwrap();
        let (cfg, m, sig) = signed(&archive);
        let prepare = || {
            stage(
                &updates,
                &root,
                "0.0.9",
                checked(&cfg, &m, sig.as_bytes()).unwrap().unwrap(),
                &archive,
            )
            .unwrap()
        };
        let failed = prepare();
        assert!(failed.finish(&parent.join("missing-input")).is_err());
        assert!(!updates.join(JOURNAL).exists());
        assert_eq!(identity(&root, "0.0.9").unwrap(), before);
        let ready = prepare();
        assert!(lock(&updates, &root).is_err());
        let scratch = staged_root(&root).unwrap().unwrap();
        let result = ready
            .commit(&host, |swap| {
                fs::rename(&scratch, parent.join("interrupted")).unwrap();
                swap.finish()
            })
            .unwrap();
        assert!(matches!(result, Outcome::Restored(_)));
        assert_eq!(identity(&root, "0.0.9").unwrap(), before);
        let ready = prepare();
        let expected = ready.journal.replacement.clone();
        assert!(matches!(ready.finish(&host).unwrap(), Outcome::Installed));
        assert_eq!(identity(&root, VERSION).unwrap(), expected);
        assert!(!updates.join(JOURNAL).exists());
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
