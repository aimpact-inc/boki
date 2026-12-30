//! Puts `hc` on a computer that has none, from the copy inside Boki.app, and starts it. One that is
//! there is never changed. See `docs/adr/0008-hc-distribution.md`.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::time::Duration;

use nsh_core::prelude::*;
use tokio::process::Command;
use tokio::sync::mpsc;

use super::CodeStore;
use crate::tasks::Settle;

/// Where the package script puts the copy.
const COPY: &str = "Contents/Helpers/Herdr Core.app";
const PROGRAM: &str = "Contents/MacOS/herdr-core";
/// The requirement of Herdr's own installer.
const SIGNED_BY_HERDR: &str = "=identifier \"dev.herdr.core\" and anchor apple generic and certificate leaf[subject.OU] = \"2W9652Q7QR\"";
/// Left in Boki's data at the first start that could install `hc`, so that one which the user removes
/// stays away.
const MARK: &str = "hc-offered";

/// Where programs are installed on this computer, and in a home.
const SYSTEM: [&str; 5] = [
    "opt/homebrew/bin",
    "usr/local/bin",
    "opt/local/bin",
    "run/current-system/sw/bin",
    "nix/var/nix/profiles/default/bin",
];
const HOME: [&str; 5] = [
    ".local/bin",
    ".nix-profile/bin",
    ".local/share/mise/shims",
    ".cargo/bin",
    "bin",
];
/// What decides which core `hc` talks to.
const PLACE: [&str; 5] = [
    "HC_SESSION",
    "HC_SOCKET",
    "XDG_CONFIG_HOME",
    "XDG_RUNTIME_DIR",
    "XDG_STATE_HOME",
];

const ASK_SHELL: Duration = Duration::from_secs(5);
/// For each half of a look. The first one asks the shell.
const LOOK: Duration = Duration::from_secs(10);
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
    /// The login shell did not tell where the user keeps programs.
    Unknown,
    /// It is installed, but its link leads to nothing.
    Broken,
    /// Another core runs than the one that Boki settled on. The next start of Boki finds it.
    Elsewhere,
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
    /// A package manager installed it, and updates it.
    pub managed: bool,
    /// The link that leads to nothing.
    pub broken: Option<PathBuf>,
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

pub type Env = BTreeMap<OsString, OsString>;

/// Where to look for `hc`, and what to install.
#[derive(Clone, Debug)]
pub struct Setup {
    pub home: PathBuf,
    /// `/`, except in tests.
    pub root: PathBuf,
    /// `Herdr Core.app` inside Boki.app.
    pub copy: Option<PathBuf>,
    /// The environment of Boki.
    pub own: Env,
    /// That of the user's terminals, which an app does not get. None where the shell does not say.
    pub shell: fn() -> Option<Env>,
    /// How long each half of a look may take. One that does not end tells nothing.
    pub patience: Duration,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Found {
    Program(PathBuf),
    /// A core answers, wherever its program is.
    Running,
    /// A link to a program that is not there, as on a disk that is not connected.
    Broken(PathBuf),
    /// A core answers, but not where Boki settled.
    Elsewhere,
    /// None where Boki could look, but the login shell did not say where else to.
    Unknown,
    Nothing,
}

impl Found {
    const fn step(&self) -> Step {
        match self {
            Self::Program(_) | Self::Running => Step::Installed,
            Self::Broken(_) => Step::Broken,
            Self::Elsewhere => Step::Elsewhere,
            Self::Unknown => Step::Unknown,
            Self::Nothing => Step::Missing,
        }
    }
}

/// The one core that Boki deals with until it ends: settled before Code lists anything, and never
/// changed. A session is known by an address that every core gives out anew, so after a switch what the
/// user types could reach another one.
#[derive(Clone, Debug)]
pub struct Place {
    /// Where the core listens, or would.
    pub socket: PathBuf,
    /// What leads `hc` to it.
    env: Env,
}

/// The first half of a look: which cores run.
#[derive(Clone, Debug, Default)]
struct Reach {
    /// The core at the settled place runs.
    answers: bool,
    /// Another one does instead.
    elsewhere: bool,
    shell: Option<Env>,
}

/// What a whole look at this computer told.
#[derive(Clone, Debug)]
struct Seen {
    found: Found,
    answers: bool,
    shell: Option<Env>,
}

fn answers(socket: &Path) -> bool {
    std::os::unix::net::UnixStream::connect(socket).is_ok()
}

impl Setup {
    /// This computer.
    pub fn here() -> Option<Self> {
        let copy = crate::updates::installed().ok().map(|app| app.join(COPY));
        Some(Self {
            home: std::env::home_dir()?,
            root: "/".into(),
            copy: copy.filter(|copy| copy.is_dir()),
            own: std::env::vars_os().collect(),
            shell: || {
                byok_platform::login_shell::environment(ASK_SHELL)
                    .inspect_err(|error| log::warn!("hc: {error}"))
                    .ok()
            },
            patience: LOOK,
        })
    }

    /// Where the core of a terminal with `env` listens, as `hc` finds it, and where it keeps its state.
    fn place(&self, env: &Env) -> (PathBuf, PathBuf) {
        let set = |name| {
            env.get(OsStr::new(name))
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
        };
        let session = set("HC_SESSION").unwrap_or_else(|| "default".into());
        let state = set("XDG_STATE_HOME")
            .unwrap_or_else(|| self.home.join(".local/state"))
            .join("herdr-core")
            .join(&session);
        let socket = set("HC_SOCKET").unwrap_or_else(|| {
            let mut name = session.into_os_string();
            name.push(".sock");
            set("XDG_RUNTIME_DIR")
                .map_or_else(|| state.clone(), |run| run.join("herdr-core"))
                .join(name)
        });
        (socket, state)
    }

    /// The same, and whether it answers. A `socket` in the settings of `hc` is known only while a core
    /// runs.
    fn core(&self, env: &Env) -> (PathBuf, bool) {
        let (socket, state) = self.place(env);
        if answers(&socket) {
            return (socket, true);
        }
        // A core writes down where it listens, for those whose environment says otherwise.
        match std::fs::read_to_string(state.join("core.lock")).map(PathBuf::from) {
            Ok(told) if answers(&told) => (told, true),
            _ => (socket, false),
        }
    }

    /// The first look, which settles the place: where a core runs, else where one would for the
    /// terminals of the user. Blocks, as a login shell can take seconds.
    pub fn settle(&self) -> (Place, Found) {
        let (place, reach) = self.first();
        (place, self.judge(&reach))
    }

    fn first(&self) -> (Place, Reach) {
        let (mut socket, mut answers) = self.core(&self.own);
        let shell = if answers { None } else { (self.shell)() };
        if let Some(env) = &shell {
            (socket, answers) = self.core(env);
        }
        let env = shell.as_ref().unwrap_or(&self.own).clone();
        let reach = Reach {
            answers,
            elsewhere: false,
            shell,
        };
        (Place { socket, env }, reach)
    }

    /// The place when the first look never ends: what Boki knows without one.
    fn unseen(&self) -> Place {
        Place {
            socket: self.place(&self.own).0,
            env: self.own.clone(),
        }
    }

    /// A later look. Blocks too.
    fn again(&self, place: &Place) -> Reach {
        if answers(&place.socket) {
            return Reach {
                answers: true,
                ..Reach::default()
            };
        }
        let shell = (self.shell)();
        let elsewhere = [Some(&place.env), Some(&self.own), shell.as_ref()]
            .into_iter()
            .flatten()
            .map(|env| self.core(env))
            .any(|(socket, runs)| runs && socket != place.socket);
        Reach {
            answers: false,
            elsewhere,
            shell,
        }
    }

    /// The second half of a look. It blocks as well, and never ends at a folder on a disk of the
    /// network that is away.
    fn judge(&self, reach: &Reach) -> Found {
        if reach.elsewhere {
            return Found::Elsewhere;
        }
        match self.files(reach.shell.as_ref()) {
            Some(program @ Found::Program(_)) => program,
            _ if reach.answers => Found::Running,
            Some(broken) => broken,
            None if reach.shell.is_none() => Found::Unknown,
            None => Found::Nothing,
        }
    }

    /// The program, else a link that should lead to one.
    fn files(&self, shell: Option<&Env>) -> Option<Found> {
        let named = [Some(&self.own), shell].into_iter().flatten();
        let named = named.flat_map(|env| {
            let get = |name| env.get(OsStr::new(name)).cloned().unwrap_or_default();
            let mut folders: Vec<_> = std::env::split_paths(&get("PATH")).collect();
            folders.push(get("HC_INSTALL_DIR").into());
            folders.retain(|folder| folder.is_absolute());
            folders
        });
        let own = self.home.join(".local/share/herdr-core");
        let bundles = ["current", "active/Herdr Core.app", "Herdr Core.app"].map(|at| own.join(at));
        let bundles = [own].into_iter().chain(bundles).map(|bundle| {
            let program = bundle.join(PROGRAM);
            if program.is_file() {
                return Some(Found::Program(program));
            }
            (bundle.is_symlink() && !bundle.exists()).then_some(Found::Broken(bundle))
        });
        let mut broken = None;
        for found in HOME
            .iter()
            .map(|folder| self.home.join(folder))
            .chain(named)
            .chain(SYSTEM.iter().map(|folder| self.root.join(folder)))
            .map(|folder| program_in(&folder))
            .chain(bundles)
            .flatten()
        {
            if matches!(found, Found::Program(_)) {
                return Some(found);
            }
            broken.get_or_insert(found);
        }
        broken
    }

    /// `hc` for the core at `place`. Of `PATH` it adds what its own look at the login shell does not
    /// find: the folders that only an interactive shell knows, where `claude` and `codex` often are.
    fn command(&self, program: &Path, place: &Place, shell: Option<&Env>) -> Command {
        let mut command = Command::new(program);
        command.env("HOME", &self.home);
        let path = shell.unwrap_or(&place.env);
        for (name, env) in PLACE
            .iter()
            .map(|name| (name, &place.env))
            .chain([(&"PATH", path)])
        {
            match env.get(OsStr::new(name)) {
                Some(value) => command.env(name, value),
                None => command.env_remove(name),
            };
        }
        command
    }

    /// Only for a computer where a look found none. The program that is there then.
    async fn install(&self, place: &Place, shell: Option<&Env>) -> Result<Found, Trouble> {
        let copy = self.copy.as_ref().ok_or(Trouble::NotInstalled)?;
        let mut verify = Command::new("/usr/bin/codesign");
        verify
            .args(["--verify", "--strict", "-R", SIGNED_BY_HERDR])
            .arg(copy);
        let verified = output(verify, VERIFY)
            .await
            .map_err(told(Trouble::NotInstalled))?;
        // 1 is a signature that does not fit, 3 one that is not Herdr's. Anything else says nothing
        // about the copy.
        let trouble = match verified.status.code() {
            Some(1 | 3) => Trouble::Damaged,
            _ => Trouble::NotInstalled,
        };
        printed(verified).map_err(told(trouble))?;
        // The look and the check took seconds, in which the user may have installed one.
        if let Some(found) = self.search(shell).await? {
            return Ok(found);
        }
        // The place that Herdr's own installer uses.
        let entry = self.home.join(".local/bin/herdr-core");
        if let Some(bin) = entry.parent() {
            std::fs::create_dir_all(bin).map_err(told(Trouble::NotInstalled))?;
        }
        let program = copy.join(PROGRAM);
        let mut install = self.command(&program, place, shell);
        install.arg("--hc-install-bundle").arg(&program).arg(entry);
        run(install, INSTALL)
            .await
            .map_err(told(Trouble::NotInstalled))?;
        self.search(shell).await?.ok_or(Trouble::NotInstalled)
    }

    /// [`Self::files`] with an end. Without an answer nothing may be installed.
    async fn search(&self, shell: Option<&Env>) -> Result<Option<Found>, Trouble> {
        let (work, shell) = (self.clone(), shell.cloned());
        within(self.patience, move || work.files(shell.as_ref()))
            .await
            .ok_or(Trouble::NotInstalled)
    }

    /// Starts the core unless it runs. `server start` would give the terminals the environment of
    /// Boki, which has next to nothing in it. Any other command starts a core with that of the login
    /// shell, and leaves one that runs alone.
    async fn start(
        &self,
        program: &Path,
        place: &Place,
        shell: Option<&Env>,
    ) -> Result<(), Trouble> {
        let mut start = self.command(program, place, shell);
        start.args(["server", "status"]);
        run(start, START).await.map_err(told(Trouble::NotStarted))?;
        Ok(())
    }
}

/// `hc` in `folder`. Other programs have that short name too, so it counts only as the link that
/// Herdr's installer makes, or as one that no longer tells what it led to.
fn program_in(folder: &Path) -> Option<Found> {
    let program = folder.join("herdr-core");
    if program.is_file() {
        return Some(Found::Program(program));
    }
    let short = folder.join("hc");
    match short.canonicalize() {
        Ok(real) if real.file_name() == Some(OsStr::new("herdr-core")) => {
            return Some(Found::Program(short));
        }
        _ => {}
    }
    // Nothing else has the long name, so whatever has it is the user's.
    if program.symlink_metadata().is_ok_and(|at| !at.is_dir()) {
        return Some(Found::Broken(program));
    }
    (short.is_symlink() && !short.exists()).then_some(Found::Broken(short))
}

/// As `hc` itself tells it.
fn managed(program: &Path) -> bool {
    let real = program.canonicalize().unwrap_or_default();
    let real = real.to_string_lossy();
    ["/Cellar/", "/nix/store/", "/mise/installs/"]
        .iter()
        .any(|mark| real.contains(mark))
}

/// The cause for the log, the trouble for the person.
fn told(trouble: Trouble) -> impl Fn(io::Error) -> Trouble {
    move |cause| {
        log::warn!("hc: {trouble:?}: {cause}");
        trouble
    }
}

async fn output(mut command: Command, within: Duration) -> io::Result<Output> {
    command.stdin(Stdio::null()).kill_on_drop(true);
    tokio::time::timeout(within, command.output()).await?
}

async fn run(command: Command, within: Duration) -> io::Result<String> {
    printed(output(command, within).await?)
}

/// What the program printed, if it ended well. Of an error only the status: the log must not get what
/// `hc` quotes, which can be values of the user's shell.
fn printed(output: Output) -> io::Result<String> {
    if output.status.success() {
        return Ok(String::from_utf8_lossy(&output.stdout).into_owned());
    }
    Err(io::Error::other(output.status.to_string()))
}

async fn version(program: &Path) -> Option<String> {
    let mut ask = Command::new(program);
    ask.arg("--version");
    let said = run(ask, ASK_VERSION).await.ok()?;
    said.trim().strip_prefix("hc ").map(str::to_owned)
}

#[derive(Clone, Copy)]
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
    /// to install, which `data` remembers, it installs `hc` where there is none. The first look settles
    /// the socket, for `code` and for the Host.
    pub fn follow(setup: Setup, data: PathBuf, code: CodeStore, settle: Settle) -> Self {
        let store = Self::new(HcState {
            copy: setup.copy.is_some(),
            ..HcState::default()
        });
        let (ask, mut asks) = mpsc::unbounded_channel();
        store.asks.replace(Some(ask));
        spawn(async move {
            // True the first time. Marked before it is tried: a failure is for the settings page to show.
            let mark = || {
                setup.copy.is_some()
                    && std::fs::create_dir_all(&data).is_ok()
                    && std::fs::File::create_new(data.join(MARK)).is_ok()
            };
            let work = setup.clone();
            let (place, reach) = blocking(setup.patience, move || work.first())
                .await
                .map_or_else(
                    || (setup.unseen(), None),
                    |(place, reach)| (place, Some(reach)),
                );
            settle.at(place.socket.clone());
            let seen = store.search(&setup, reach).await;
            store.step(seen.found.step());
            // Where Boki could not tell, a later start still has its try.
            let first = store.read_untracked(|s| s.step != Step::Unknown) && mark();
            if first && store.read_untracked(|s| s.step == Step::Missing) {
                store.step(Step::Installing);
                store.serve(&setup, &place, code, Ask::Install).await;
            }
            while let Some(ask) = asks.recv().await {
                if matches!(ask, Ask::Install) {
                    mark();
                }
                store.serve(&setup, &place, code, ask).await;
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

    async fn serve(self, setup: &Setup, place: &Place, code: CodeStore, ask: Ask) {
        let seen = self.find(setup, place).await;
        if matches!(ask, Ask::Look) {
            self.state.update(|s| {
                s.step = match (s.step, &seen.found) {
                    // What went wrong stays until it is tried again.
                    (
                        Step::Failed(Trouble::Damaged | Trouble::NotInstalled),
                        Found::Nothing | Found::Unknown,
                    ) => return,
                    (Step::Failed(Trouble::NotStarted), Found::Program(_)) if !seen.answers => {
                        return;
                    }
                    (_, found) => found.step(),
                };
            });
            return;
        }
        let step = self.work(setup, place, ask, seen).await;
        self.step(step.unwrap_or_else(Step::Failed));
        code.try_again();
    }

    async fn work(
        self,
        setup: &Setup,
        place: &Place,
        ask: Ask,
        seen: Seen,
    ) -> Result<Step, Trouble> {
        let mut found = seen.found;
        if matches!(ask, Ask::Install) && matches!(found, Found::Nothing | Found::Unknown) {
            self.step(Step::Installing);
            let (work, place, shell) = (setup.clone(), place.clone(), seen.shell.clone());
            found = background(async move { work.install(&place, shell.as_ref()).await })
                .await
                .unwrap_or(Err(Trouble::NotInstalled))?;
        }
        if let Found::Program(program) = &found
            && !seen.answers
        {
            self.step(Step::Starting);
            let (work, program) = (setup.clone(), program.clone());
            let (at, shell) = (place.clone(), seen.shell);
            background(async move { work.start(&program, &at, shell.as_ref()).await })
                .await
                .unwrap_or(Err(Trouble::NotStarted))?;
            // `hc` may listen where only its own settings say.
            found = self.find(setup, place).await.found;
        }
        Ok(found.step())
    }

    async fn find(self, setup: &Setup, place: &Place) -> Seen {
        let (work, place) = (setup.clone(), place.clone());
        let reach = blocking(setup.patience, move || work.again(&place)).await;
        self.search(setup, reach).await
    }

    /// Without a `reach` nobody knows whether a core runs, so what is installed is not offered to start.
    async fn search(self, setup: &Setup, reach: Option<Reach>) -> Seen {
        let (work, asked) = (setup.clone(), reach.clone());
        let found = blocking(setup.patience, move || {
            asked.map_or(Found::Unknown, |reach| work.judge(&reach))
        })
        .await;
        let Reach { answers, shell, .. } = reach.unwrap_or_default();
        let seen = Seen {
            // Not knowing is no reason to install.
            found: found.unwrap_or(if answers {
                Found::Running
            } else {
                Found::Unknown
            }),
            answers,
            shell,
        };
        self.keep(&seen).await;
        seen
    }

    /// Keeps what the settings tell of it.
    async fn keep(self, seen: &Seen) {
        let (mut known, mut packaged, mut broken) = (None, false, None);
        match &seen.found {
            Found::Program(program) => {
                let ask = program.clone();
                known = background(async move { version(&ask).await })
                    .await
                    .ok()
                    .flatten();
                packaged = managed(program);
            }
            Found::Broken(link) => broken = Some(link.clone()),
            _ => {}
        }
        self.state.update(|s| {
            s.version = known;
            s.managed = packaged;
            s.broken = broken;
        });
    }
}

/// None once `patience` has ended. The thread stays with what it waits for.
async fn within<T: Send + 'static>(
    patience: Duration,
    work: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    let work = tokio::task::spawn_blocking(work);
    tokio::time::timeout(patience, work).await.ok()?.ok()
}

async fn blocking<T: Send + 'static>(
    patience: Duration,
    work: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    background(within(patience, work)).await.ok().flatten()
}
