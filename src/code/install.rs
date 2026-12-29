//! Puts `hc` on a computer that has none, from the copy inside Boki.app, and starts it. One that is
//! there is never changed. See `docs/adr/0008-hc-distribution.md`.

use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use nsh_core::prelude::*;
use tokio::process::Command;
use tokio::sync::mpsc;

use super::{CodeStore, Link};

/// Where the package script puts the copy.
const COPY: &str = "Contents/Helpers/Herdr Core.app";
const PROGRAM: &str = "Contents/MacOS/herdr-core";
/// The requirement of Herdr's own installer.
const SIGNED_BY_HERDR: &str = "=identifier \"dev.herdr.core\" and anchor apple generic and certificate leaf[subject.OU] = \"2W9652Q7QR\"";
/// Left in Boki's data at the first start that could install `hc`, so that one which the user removes
/// stays away.
const MARK: &str = "hc-offered";

const ASK_SHELL: Duration = Duration::from_secs(5);
/// The system looks at a program before its first run, which can take seconds on a busy computer.
const ASK_VERSION: Duration = Duration::from_secs(20);
const VERIFY: Duration = Duration::from_secs(30);
const INSTALL: Duration = Duration::from_secs(60);
/// `hc` itself allows its core 15 seconds, after it has read the login shell and asked launchd.
const START: Duration = Duration::from_secs(45);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trouble {
    /// The copy in Boki.app is not as Herdr signed it.
    Damaged,
    NotInstalled,
    NotStarted,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Step {
    #[default]
    Looking,
    Missing,
    Installing,
    Starting,
    Installed,
    Failed(Trouble),
}

/// What is known of `hc` on this computer. Whether it runs is [`super::Link`]'s to say.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HcState {
    pub step: Step,
    pub version: Option<String>,
    /// Boki has a copy to install.
    pub copy: bool,
}

impl HcState {
    pub const fn missing(&self) -> bool {
        matches!(
            self.step,
            Step::Missing | Step::Failed(Trouble::Damaged | Trouble::NotInstalled)
        )
    }

    pub const fn busy(&self) -> bool {
        matches!(self.step, Step::Looking | Step::Installing | Step::Starting)
    }
}

/// Where to look for `hc`, and what to install.
#[derive(Clone, Debug)]
pub struct Setup {
    pub home: PathBuf,
    pub socket: PathBuf,
    /// `Herdr Core.app` inside Boki.app.
    pub copy: Option<PathBuf>,
    /// The folders that programs are installed into.
    pub folders: Vec<PathBuf>,
    /// The `PATH` of the user's terminals, which an app does not get.
    pub shell_path: fn() -> Option<OsString>,
}

enum Found {
    Program(PathBuf),
    /// A core answers, wherever its program is.
    Running,
    Nothing,
}

impl Setup {
    /// This computer, with the core that Code mode connects to.
    pub fn here(socket: PathBuf) -> Option<Self> {
        let home = std::env::home_dir()?;
        let own = std::env::var_os("PATH").unwrap_or_default();
        let mut folders: Vec<_> = std::env::split_paths(&own).collect();
        folders.extend(
            [
                "/opt/homebrew/bin",
                "/usr/local/bin",
                "/opt/local/bin",
                "/run/current-system/sw/bin",
                "/nix/var/nix/profiles/default/bin",
            ]
            .map(PathBuf::from),
        );
        folders.extend(
            [
                ".nix-profile/bin",
                ".local/share/mise/shims",
                ".cargo/bin",
                "bin",
            ]
            .map(|folder| home.join(folder)),
        );
        let copy = crate::updates::installed().ok().map(|app| app.join(COPY));
        Some(Self {
            home,
            socket,
            copy: copy.filter(|copy| copy.is_dir()),
            folders,
            shell_path,
        })
    }

    /// The place that Herdr's own installer uses.
    fn entry(&self) -> PathBuf {
        self.home.join(".local/bin/herdr-core")
    }

    /// Blocks: a login shell can take seconds.
    fn find(&self) -> Found {
        let bin = self.home.join(".local/bin");
        let own = self.home.join(".local/share/herdr-core");
        let bundles = ["current", "active/Herdr Core.app", "Herdr Core.app"]
            .map(|bundle| own.join(bundle).join(PROGRAM));
        let known = std::iter::once(&bin)
            .chain(&self.folders)
            .find_map(|folder| program_in(folder))
            .or_else(|| bundles.into_iter().find(|program| program.is_file()));
        if let Some(program) = known {
            return Found::Program(program);
        }
        if std::os::unix::net::UnixStream::connect(&self.socket).is_ok() {
            return Found::Running;
        }
        let path = (self.shell_path)().unwrap_or_default();
        std::env::split_paths(&path)
            .find_map(|folder| program_in(&folder))
            .map_or(Found::Nothing, Found::Program)
    }

    async fn look(&self) -> Found {
        let setup = self.clone();
        tokio::task::spawn_blocking(move || setup.find())
            .await
            // Not knowing is no reason to install.
            .unwrap_or(Found::Running)
    }

    /// `PATH` for `hc`. Of its caller it adds what its own look at the login shell does not find: the
    /// folders that only an interactive shell knows, where `claude` and `codex` often are.
    async fn path(&self) -> OsString {
        let ask = self.shell_path;
        tokio::task::spawn_blocking(ask)
            .await
            .ok()
            .flatten()
            .or_else(|| std::env::var_os("PATH"))
            .unwrap_or_default()
    }

    fn command(&self, program: impl AsRef<OsStr>, path: OsString) -> Command {
        let mut command = Command::new(program);
        // Boki looks for the core where these do not lead.
        command
            .env("HOME", &self.home)
            .env("PATH", path)
            .env_remove("HC_SESSION")
            .env_remove("XDG_RUNTIME_DIR");
        command
    }

    /// Only for a computer where [`Self::look`] found nothing.
    async fn install(&self) -> Result<(), Trouble> {
        let copy = self.copy.as_ref().ok_or(Trouble::NotInstalled)?;
        let mut verify = Command::new("/usr/bin/codesign");
        verify
            .args(["--verify", "--strict", "-R", SIGNED_BY_HERDR])
            .arg(copy);
        run(verify, VERIFY).await.map_err(told(Trouble::Damaged))?;
        let entry = self.entry();
        if let Some(bin) = entry.parent() {
            std::fs::create_dir_all(bin).map_err(told(Trouble::NotInstalled))?;
        }
        let program = copy.join(PROGRAM);
        let mut install = self.command(&program, self.path().await);
        install.arg("--hc-install-bundle").arg(&program).arg(entry);
        run(install, INSTALL)
            .await
            .map_err(told(Trouble::NotInstalled))?;
        Ok(())
    }

    /// Starts the core unless it runs. `server start` would give the terminals the environment of
    /// Boki, which has next to nothing in it. Any other command starts a core with that of the login
    /// shell, and leaves one that runs alone.
    async fn start(&self, program: &Path) -> Result<(), Trouble> {
        let mut start = self.command(program, self.path().await);
        start.args(["server", "status"]);
        run(start, START).await.map_err(told(Trouble::NotStarted))?;
        Ok(())
    }
}

/// `hc` in `folder`. Other programs have that short name too, so it counts only as the link that
/// Herdr's installer makes.
fn program_in(folder: &Path) -> Option<PathBuf> {
    let program = folder.join("herdr-core");
    if program.is_file() {
        return Some(program);
    }
    let short = folder.join("hc");
    let real = short.canonicalize().ok()?;
    (real.file_name()? == "herdr-core").then_some(short)
}

fn shell_path() -> Option<OsString> {
    byok_platform::login_shell::environment(ASK_SHELL)
        .inspect_err(|error| log::warn!("hc: {error}"))
        .ok()?
        .remove(OsStr::new("PATH"))
}

/// The cause for the log, the trouble for the person.
fn told(trouble: Trouble) -> impl Fn(io::Error) -> Trouble {
    move |cause| {
        log::warn!("hc: {trouble:?}: {cause}");
        trouble
    }
}

/// What the program printed.
async fn run(mut command: Command, within: Duration) -> io::Result<String> {
    command.stdin(Stdio::null()).kill_on_drop(true);
    let output = tokio::time::timeout(within, command.output()).await??;
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
    }
    let error = String::from_utf8_lossy(&output.stderr);
    Err(io::Error::other(format!(
        "{}: {}",
        output.status,
        error.trim()
    )))
}

async fn version(program: &Path) -> Option<String> {
    let mut ask = Command::new(program);
    ask.arg("--version");
    let said = run(ask, ASK_VERSION).await.ok()?;
    said.trim().strip_prefix("hc ").map(str::to_owned)
}

enum Ask {
    Look,
    Install,
    Start,
}

/// `hc` on this computer as the window shows it, and what the user can do about it.
#[derive(Clone, Copy)]
pub struct HcStore {
    state: Signal<HcState>,
    asks: Stored<Option<mpsc::UnboundedSender<Ask>>>,
}

impl HcStore {
    /// One that stays as it is.
    pub fn new(state: HcState) -> Self {
        Self {
            state: signal(state),
            asks: stored(None),
        }
    }

    /// One that looks at this computer, for as long as the owner lives. At the first start with a copy
    /// to install, which `data` remembers, it installs `hc` where there is none.
    pub fn follow(setup: Setup, data: PathBuf, code: CodeStore) -> Self {
        let store = Self::new(HcState {
            copy: setup.copy.is_some(),
            ..HcState::default()
        });
        let (ask, mut asks) = mpsc::unbounded_channel();
        store.asks.replace(Some(ask));
        spawn(async move {
            // Marked before it is tried: a failure is for the settings page to show.
            let first = setup.copy.is_some()
                && std::fs::create_dir_all(&data).is_ok()
                && std::fs::File::create_new(data.join(MARK)).is_ok();
            store.serve(&setup, code, Ask::Look).await;
            if first && store.read_untracked(|s| s.step == Step::Missing) {
                store.step(Step::Installing);
                store.serve(&setup, code, Ask::Install).await;
            }
            while let Some(ask) = asks.recv().await {
                store.serve(&setup, code, ask).await;
            }
        });
        store
    }

    pub fn read<R>(self, f: impl FnOnce(&HcState) -> R) -> R {
        self.state.with(f)
    }

    fn read_untracked<R>(self, f: impl FnOnce(&HcState) -> R) -> R {
        self.state.with_untracked(f)
    }

    /// Looks again: `hc` comes and goes without Boki.
    pub fn look(self) {
        self.ask(Ask::Look);
    }

    /// Installs `hc` where there is none, and starts it.
    pub fn install(self) {
        self.ask(Ask::Install);
    }

    pub fn start(self) {
        self.ask(Ask::Start);
    }

    fn ask(self, ask: Ask) {
        if self.read_untracked(HcState::busy) {
            return;
        }
        let step = match ask {
            Ask::Look => None,
            Ask::Install => Some(Step::Installing),
            Ask::Start => Some(Step::Starting),
        };
        self.asks.with(|asks| {
            if let Some(asks) = asks
                && asks.send(ask).is_ok()
                && let Some(step) = step
            {
                self.step(step);
            }
        });
    }

    fn step(self, step: Step) {
        self.state.update(|s| s.step = step);
    }

    async fn serve(self, setup: &Setup, code: CodeStore, ask: Ask) {
        let mut found = self.find(setup).await;
        let result = match (&ask, &found) {
            (Ask::Look, found) => {
                let missing = matches!(found, Found::Nothing);
                self.state.update(|s| {
                    s.step = match s.step {
                        // What went wrong stays until it is tried again.
                        Step::Failed(trouble) if missing == (trouble != Trouble::NotStarted) => {
                            return;
                        }
                        _ if missing => Step::Missing,
                        _ => Step::Installed,
                    };
                });
                return;
            }
            // It was removed since the user saw it.
            (Ask::Start, Found::Nothing) => {
                self.step(Step::Missing);
                return;
            }
            (Ask::Install, Found::Nothing) => {
                self.step(Step::Installing);
                let work = setup.clone();
                let installed = background(async move { work.install().await }).await;
                found = self.find(setup).await;
                installed.unwrap_or(Err(Trouble::NotInstalled))
            }
            _ => Ok(()),
        };
        let result = match (result, found) {
            (Ok(()), Found::Program(program)) => {
                self.step(Step::Starting);
                let work = setup.clone();
                background(async move { work.start(&program).await })
                    .await
                    .unwrap_or(Err(Trouble::NotStarted))
            }
            (Ok(()), Found::Nothing) => Err(Trouble::NotInstalled),
            (result, _) => result,
        };
        self.step(result.map_or_else(Step::Failed, |()| Step::Installed));
        // It may have connected by itself meanwhile, and would not say so a second time.
        if untracked(|| code.read(|s| s.link != Link::Ready)) {
            code.try_again();
        }
    }

    /// Looks, and keeps the version.
    async fn find(self, setup: &Setup) -> Found {
        let setup = setup.clone();
        let (found, version) = background(async move {
            let found = setup.look().await;
            let version = match &found {
                Found::Program(program) => version(program).await,
                _ => None,
            };
            (found, version)
        })
        .await
        .unwrap_or((Found::Running, None));
        self.state.update(|s| s.version = version);
        found
    }
}
