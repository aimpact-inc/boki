//! Runs `git` and `gh` for Boki. Neither may come from a repository, where an agent can have written
//! it, and nothing of the environment may aim them at another one.

use std::collections::BTreeSet;
use std::env;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io::{Read as _, Write as _};
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
use std::os::unix::fs::PermissionsExt as _;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

const READ_WITHIN: Duration = Duration::from_secs(30);
/// Time to end after a signal.
const END_WITHIN: Duration = Duration::from_secs(10);
/// A first push can bring a lot.
const PUSH_WITHIN: Duration = Duration::from_secs(300);
const OUTPUT_MAX: u64 = 64 << 20;
const LSOF: &str = "/usr/sbin/lsof";
const PROCESSES_WITHIN: Duration = Duration::from_secs(20);

/// No answer: it didn't start, took too long, failed or said too much. The text of Git is left out,
/// because it names files.
#[derive(Debug)]
pub(crate) struct Fault;

/// The user's environment, before it is known which repository is worked on.
pub(crate) struct Tools {
    environment: Vec<(OsString, OsString)>,
    /// The folders of `PATH` that are absolute and exist, without links. An empty one or `.` would
    /// be whatever folder a command runs in.
    folders: Vec<PathBuf>,
}

/// Runs `git` with the user's settings, and with nothing of a repository around Boki itself.
pub(crate) struct Git {
    program: PathBuf,
    environment: Vec<(OsString, OsString)>,
}

pub(crate) struct Answer {
    pub code: Option<i32>,
    pub out: Vec<u8>,
}

/// What putting two changes together comes to.
pub(crate) enum Merged {
    /// The id of a tree with both.
    Tree(String),
    /// The files that don't go together. Git can leave them out.
    Conflict(Vec<Vec<u8>>),
    /// The settings of this repository alone join both sides of a conflict without a word.
    Joins,
    /// Git is older than 2.41, and what is in a folder would have a say.
    TooOld,
}

/// One commit for one branch of a repository on GitHub.
pub(crate) struct Push {
    /// The absolute path of the program that has the account.
    pub gh: PathBuf,
    /// An address, not the name of a remote.
    pub to: String,
    pub branch: String,
    pub commit: String,
    /// Where the branch has to be. None: it must not be there.
    pub before: Option<String>,
}

/// What is for Boki and its parts alone. It can be a secret.
pub(crate) fn is_ours(name: &OsStr) -> bool {
    let name = name.to_string_lossy().to_ascii_uppercase();
    ["BOKI_", "BYOK_", "HC_"]
        .iter()
        .any(|start| name.starts_with(start))
}

impl Tools {
    pub fn new(environment: impl IntoIterator<Item = (OsString, OsString)>) -> Self {
        // `GIT_DIR`, `GIT_INDEX_FILE` and their like would aim a command at another repository.
        // These only say where the user's settings are.
        const KEPT: [&str; 3] = [
            "GIT_CONFIG_GLOBAL",
            "GIT_CONFIG_SYSTEM",
            "GIT_CONFIG_NOSYSTEM",
        ];
        let mut environment: Vec<_> = environment
            .into_iter()
            .filter(|(name, _)| !is_ours(name))
            .filter(|(name, _)| {
                let name = name.to_string_lossy();
                !name.starts_with("GIT_") || KEPT.contains(&&*name)
            })
            .collect();
        for (name, value) in [
            ("LC_ALL", "C"),
            ("GIT_TERMINAL_PROMPT", "0"),
            // A partial clone would fetch what is missing. The second also stops an older Git.
            ("GIT_NO_LAZY_FETCH", "1"),
            ("GIT_ALLOW_PROTOCOL", "none"),
            // Either could make another history look like a fast-forward.
            ("GIT_NO_REPLACE_OBJECTS", "1"),
            ("GIT_GRAFT_FILE", "/dev/null"),
        ] {
            environment.retain(|(known, _)| known != name);
            environment.push((name.into(), value.into()));
        }
        let is_path = |(name, _): &(OsString, OsString)| name == "PATH";
        let path = environment.iter().find(|it| is_path(it));
        let folders = path.map_or_else(Vec::new, |(_, path)| {
            env::split_paths(path)
                .filter(|folder| folder.is_absolute())
                .filter_map(|folder| fs::canonicalize(folder).ok())
                .collect()
        });
        environment.retain(|it| !is_path(it));
        Self {
            environment,
            folders,
        }
    }

    /// The first `git` that isn't in one of the folders of the repository, for which the common
    /// Git directory and `more` are looked at too. An agent can have written what is in there.
    pub fn outside(&self, root: &str, common_dir: &str, more: &[&str]) -> Result<Git, Fault> {
        let mut inside = folders_of(root, common_dir)?;
        inside.extend(more.iter().map(PathBuf::from));
        let (program, folders) = self.find(OsStr::new("git"), &inside).ok_or(Fault)?;
        let mut environment = self.environment.clone();
        let path = env::join_paths(folders).map_err(|_| Fault)?;
        environment.push(("PATH".into(), path));
        Ok(Git {
            program,
            environment,
        })
    }

    /// `gh` as it was set, or the first one that isn't in the repository at `root`, if that is about
    /// one. It works in no repository.
    pub fn gh(&self, gh: &Path, repository: Option<(&str, &str)>) -> Result<Command, Fault> {
        let inside = match repository {
            Some((root, common_dir)) => folders_of(root, common_dir)?,
            None => vec![],
        };
        let (program, folders) = self.find(gh.as_os_str(), &inside).ok_or(Fault)?;
        let path = env::join_paths(folders).map_err(|_| Fault)?;
        let mut command = Command::new(program);
        command
            .env_clear()
            .envs(self.environment.iter().map(|(name, value)| (name, value)))
            .env("PATH", path)
            .current_dir("/")
            .process_group(0);
        Ok(command)
    }

    /// The program, and the folders of `PATH` that it can be given.
    fn find(&self, program: &OsStr, inside: &[PathBuf]) -> Option<(PathBuf, Vec<&PathBuf>)> {
        let inside: Vec<_> = inside
            .iter()
            .filter_map(|folder| fs::canonicalize(folder).ok())
            .collect();
        let is_outside = |path: &Path| !inside.iter().any(|folder| path.starts_with(folder));
        let folders: Vec<_> = self.folders.iter().filter(|it| is_outside(it)).collect();
        // The link itself is run, because some tools go by the name.
        let runs = |file: &PathBuf| {
            fs::canonicalize(file).is_ok_and(|real| is_outside(&real))
                && fs::metadata(file)
                    .is_ok_and(|it| it.is_file() && it.permissions().mode() & 0o111 != 0)
        };
        let found = if Path::new(program).is_absolute() {
            Some(PathBuf::from(program)).filter(runs)
        } else {
            folders.iter().map(|it| it.join(program)).find(runs)
        };
        Some((found?, folders))
    }
}

/// All worktrees of a repository, and its Git directory.
fn folders_of(root: &str, common_dir: &str) -> Result<Vec<PathBuf>, Fault> {
    let mut folders: Vec<_> = [root, common_dir].map(PathBuf::from).into();
    let worktrees = Path::new(common_dir).join("worktrees");
    for worktree in fs::read_dir(worktrees).into_iter().flatten() {
        let git_dir = worktree.map_err(|_| Fault)?.path();
        let link = fs::read_to_string(git_dir.join("gitdir")).unwrap_or_default();
        folders.extend(git_dir.join(link.trim_end()).parent().map(Path::to_owned));
    }
    Ok(folders)
}

impl Git {
    /// One that runs no filter, whatever a file in `folder` asks for, none of the programs that merge
    /// a file, and none of the hooks in the settings, which `core.hooksPath` doesn't stop. And
    /// whether any filter is set up. An agent can write the settings of the repository and then touch
    /// a file, and Git would run the program to compare that file.
    pub fn without_filters(&self, folder: &Path) -> Result<(Self, bool), Fault> {
        let programs = concat!(
            r"^(filter\..*\.(clean|smudge|process)|hook\..*\.(command|event)",
            r"|merge\..*\.driver)$"
        );
        let question = ["config", "-z", "--name-only", "--get-regexp", programs];
        let answer = self.ask(folder, &question, &[])?;
        let names = match answer.code {
            Some(0) => String::from_utf8(answer.out).map_err(|_| Fault)?,
            Some(1) => String::new(),
            _ => return Err(Fault),
        };
        let names: BTreeSet<_> = names.split('\0').filter(|name| !name.is_empty()).collect();
        let mut environment = self.environment.clone();
        let (mut count, mut filters) = (0, false);
        for name in &names {
            let Some((program, _)) = name.rsplit_once('.') else {
                continue;
            };
            let off = if program.starts_with("hook.") {
                vec![(format!("{program}.enabled"), "false")]
            } else if program.starts_with("merge.") {
                // The shell has it built in. An empty one isn't an error to every Git, and what
                // the other side changed would be gone without a word.
                vec![((*name).into(), "false")]
            } else {
                filters = true;
                vec![
                    ((*name).into(), ""),
                    (format!("{program}.required"), "false"),
                ]
            };
            for (key, value) in off {
                environment.push((format!("GIT_CONFIG_KEY_{count}").into(), key.into()));
                environment.push((format!("GIT_CONFIG_VALUE_{count}").into(), value.into()));
                count += 1;
            }
        }
        environment.push(("GIT_CONFIG_COUNT".into(), count.to_string().into()));
        let git = Self {
            program: self.program.clone(),
            environment,
        };
        Ok((git, filters))
    }

    /// Without hooks: one that is tracked, as in `.husky`, would be code of the candidate.
    pub fn command(&self, folder: &Path) -> Command {
        let mut command = self.with_hooks(folder);
        command.args(["-c", "core.hooksPath=/dev/null"]);
        command
    }

    /// Only for asking about hooks.
    fn with_hooks(&self, folder: &Path) -> Command {
        let mut command = self.plain(&self.program, folder);
        command.args([
            // It may name a program, or start a daemon.
            "-c",
            "core.fsmonitor=false",
            "-c",
            "submodule.recurse=false",
        ]);
        command
    }

    /// `program` is an absolute path.
    pub fn plain(&self, program: &Path, folder: &Path) -> Command {
        let mut command = Command::new(program);
        command
            .env_clear()
            .envs(self.environment.iter().map(|(name, value)| (name, value)))
            .current_dir(folder)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            // Its helpers get the same signals, and a Ctrl-C for Boki isn't one for it.
            .process_group(0);
        command
    }

    /// For a command that changes nothing. It gets no lock, not even to refresh an index.
    pub fn ask(&self, folder: &Path, arguments: &[&str], input: &[u8]) -> Result<Answer, Fault> {
        let mut command = self.command(folder);
        command.arg("--no-optional-locks").args(arguments);
        run(command, input, READ_WITHIN, "KILL")
    }

    /// Puts what changed from `base` to `theirs` on `ours`. It only writes objects. The settings that
    /// would lead to another result are as Git has them by itself, and the attributes are those of
    /// `ours`. It has to be [`Self::without_filters`].
    pub fn merge(
        &self,
        folder: &Path,
        base: &str,
        ours: &str,
        theirs: &str,
    ) -> Result<Merged, Fault> {
        const SETTINGS: [&str; 7] = [
            "merge.default=text",
            "merge.renormalize=false",
            "merge.renames=true",
            "merge.renameLimit=7000",
            "merge.directoryRenames=conflict",
            "diff.algorithm=histogram",
            "core.attributesFile=/dev/null",
        ];
        // Git reads this one always. Whatever else is in it leads to a conflict at most.
        let own = ["rev-parse", "--path-format=absolute", "--git-path"];
        let own = self.read(folder, &[&own[..], &["info/attributes"]].concat())?;
        let own = PathBuf::from(OsStr::from_bytes(own.strip_suffix(b"\n").unwrap_or(&own)));
        let common = own.ancestors().nth(2).ok_or(Fault)?;
        match fs::read(&own) {
            Ok(own) if own.windows(11).any(|it| it == b"merge=union") => return Ok(Merged::Joins),
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err(Fault),
        }
        // Where Git calls a program that merges, which can be there although none may run, it leaves
        // files beside it for a moment, or for good when it is ended. None of them is for the folder
        // of the user. There is nothing in this one that the options don't say.
        let given = |option: &str| {
            let mut option = OsString::from(option);
            option.push(common);
            option
        };
        let mut command = self.command(common);
        command.arg(given("--git-dir="));
        command.arg(given("--work-tree="));
        command.env("GIT_ATTR_NOSYSTEM", "1");
        for setting in SETTINGS {
            command.args(["-c", setting]);
        }
        // Without it Git would take another base when the change was merged and taken back.
        let base = format!("--merge-base={base}");
        command
            .arg(format!("--attr-source={ours}"))
            .args(["merge-tree", "--write-tree", "-z", "--name-only"])
            .args(["--no-messages", &base, ours, theirs]);
        let answer = run(command, &[], READ_WITHIN, "TERM")?;
        let mut parts = answer.out.split(|b| *b == 0).filter(|it| !it.is_empty());
        match answer.code {
            Some(0) => {
                let tree = parts.next().ok_or(Fault)?;
                let tree = String::from_utf8(tree.to_vec()).map_err(|_| Fault)?;
                Ok(Merged::Tree(tree))
            }
            // The first one is a tree with the marks of the conflict.
            Some(1) => Ok(Merged::Conflict(parts.skip(1).map(Vec::from).collect())),
            // It doesn't know the options.
            Some(129) => Ok(Merged::TooOld),
            _ => Err(Fault),
        }
    }

    /// The output of an [`Self::ask`] that has to succeed.
    pub fn read(&self, folder: &Path, arguments: &[&str]) -> Result<Vec<u8>, Fault> {
        self.ask(folder, arguments, &[])?.success()
    }

    /// The answer of a command that says yes with 0 and no with 1.
    pub fn yes(&self, folder: &Path, arguments: &[&str]) -> Result<bool, Fault> {
        match self.ask(folder, arguments, &[])?.code {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => Err(Fault),
        }
    }

    pub fn about_hooks(&self, folder: &Path, arguments: &[&str]) -> Result<Answer, Fault> {
        let mut command = self.with_hooks(folder);
        command.args(arguments);
        run(command, &[], READ_WITHIN, "KILL")
    }

    /// It runs in an empty repository that only borrows the objects. So no hook, address, proxy or
    /// credential that somebody set up in the project gets to see it, nor one of the user's own
    /// settings: the account is that of `gh`. Whether it arrived is for GitHub to say.
    pub fn push(&self, common_dir: &Path, push: &Push) -> Result<(), Fault> {
        let place = tempfile::tempdir().map_err(|_| Fault)?;
        let home = self.environment.iter().find(|(name, _)| name == "HOME");
        let home = home.map(|(_, value)| value).ok_or(Fault)?;
        let own = |arguments: &[&str]| {
            let mut command = self.command(place.path());
            // A `.netrc` in the home of the user would come before the account of `gh`.
            command
                .env("HOME", place.path())
                .env("BOKI_GH", &push.gh)
                .env("BOKI_GH_HOME", home)
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_ALLOW_PROTOCOL", "https")
                .env("GIT_ASKPASS", "/usr/bin/false")
                .args(arguments);
            command
        };
        let init = own(&["init", "-q", "--bare", "--template=", "."]);
        run(init, &[], READ_WITHIN, "KILL")?.success()?;
        let mut objects = common_dir.join("objects").into_os_string();
        objects.push("\n");
        let borrowed = place.path().join("objects/info/alternates");
        fs::write(borrowed, objects.as_bytes()).map_err(|_| Fault)?;
        let helper = r#"credential.helper=!HOME="$BOKI_GH_HOME" "$BOKI_GH" auth git-credential"#;
        let before = push.before.as_deref().unwrap_or_default();
        let lease = format!("--force-with-lease={}:{before}", push.branch);
        let what = format!("{}:{}", push.commit, push.branch);
        let sent = own(&[
            "-c",
            "credential.helper=",
            "-c",
            helper,
            "push",
            "--quiet",
            "--no-verify",
            "--no-follow-tags",
            &lease,
            &push.to,
            &what,
        ]);
        run(sent, &[], PUSH_WITHIN, "TERM")?.success()?;
        Ok(())
    }

    /// For a command that writes. Past its time it is asked to end, which lets it remove its lock,
    /// and is never killed. It holds `turn` for as long as it lives, also without Boki.
    pub fn write(
        &self,
        folder: &Path,
        arguments: &[&str],
        input: &[u8],
        within: Duration,
        turn: &File,
    ) -> Result<Answer, Fault> {
        let mut command = self.command(folder);
        command.args(arguments);
        hold(&mut command, turn)?;
        run(command, input, within, "TERM")
    }
}

/// The command keeps `turn` for as long as it lives. Its messages there are lost.
pub(crate) fn hold(command: &mut Command, turn: &File) -> Result<(), Fault> {
    command.stderr(turn.try_clone().map_err(|_| Fault)?);
    Ok(())
}

impl Answer {
    pub fn success(self) -> Result<Vec<u8>, Fault> {
        if self.code == Some(0) {
            Ok(self.out)
        } else {
            Err(Fault)
        }
    }
}

pub(crate) fn run(
    mut command: Command,
    input: &[u8],
    within: Duration,
    signal: &str,
) -> Result<Answer, Fault> {
    let until = Instant::now() + within;
    if !input.is_empty() {
        command.stdin(Stdio::piped());
    }
    let mut child = command.spawn().map_err(|_| Fault)?;
    let (tell, heard) = mpsc::channel();
    if let Some(output) = child.stdout.take() {
        thread::spawn(move || {
            let mut out = vec![];
            let read = output.take(OUTPUT_MAX + 1).read_to_end(&mut out);
            let _ = tell.send(read.map(|_| out));
        });
    }
    let stdin = child.stdin.take();
    let out = thread::scope(|scope| {
        if let Some(mut stdin) = stdin {
            // It stops reading when it fails, and then the answer says so.
            scope.spawn(move || stdin.write_all(input));
        }
        let out = heard.recv_timeout(within);
        let whole = matches!(&out, Ok(Ok(out)) if out.len() as u64 <= OUTPUT_MAX);
        if !whole {
            // This also frees the thread that writes.
            stop(&child, signal);
        }
        out.ok().and_then(Result::ok).filter(|_| whole)
    });
    let left = until.saturating_duration_since(Instant::now());
    let ended = match wait(&mut child, left.max(Duration::from_millis(50))) {
        None => {
            stop(&child, signal);
            wait(&mut child, END_WITHIN)
        }
        ended => ended,
    };
    let (Some(out), Some(status)) = (out, ended) else {
        return Err(Fault);
    };
    Ok(Answer {
        code: status.code(),
        out,
    })
}

/// It and its helpers.
fn stop(child: &Child, signal: &str) {
    let group = format!("-{}", child.id());
    let _ = Command::new("/bin/kill")
        .args([&format!("-{signal}"), "--", &group])
        .stderr(Stdio::null())
        .status();
}

pub(crate) fn wait(child: &mut Child, within: Duration) -> Option<ExitStatus> {
    let until = Instant::now() + within;
    let mut pause = Duration::from_millis(1);
    loop {
        if let Ok(Some(status)) = child.try_wait() {
            return Some(status);
        }
        if Instant::now() >= until {
            return None;
        }
        thread::sleep(pause);
        pause = (pause * 2).min(Duration::from_millis(20));
    }
}

/// The processes of this user whose working folder is in there. One that only has a file open, or
/// left for another folder, isn't seen.
pub(crate) fn working_in(folder: &Path) -> Result<Vec<u32>, Fault> {
    let mut command = Command::new(LSOF);
    command
        .env_clear()
        .env("LC_ALL", "C")
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0);
    // `-b`: otherwise it asks a child process about the file of every process, which takes seconds
    // with a thousand of them, and a minute when some of these look at once. The names are the same.
    command.args(["-b", "-w", "-n", "-P", "-a", "-d", "cwd", "-Fpn"]);
    // Its exit code is 1 also when it only couldn't read some process.
    let answer = run(command, &[], PROCESSES_WITHIN, "KILL")?.out;
    let (mut found, mut process, mut seen) = (vec![], 0, false);
    for line in answer.split(|b| *b == b'\n') {
        match line.split_first() {
            Some((b'p', id)) => {
                process = std::str::from_utf8(id)
                    .ok()
                    .and_then(|id| id.parse().ok())
                    .ok_or(Fault)?;
                // It always sees Boki itself, unless it didn't work.
                seen |= process == std::process::id();
            }
            Some((b'n', name)) if plain(name).starts_with(folder) => found.push(process),
            _ => {}
        }
    }
    if seen { Ok(found) } else { Err(Fault) }
}

/// `lsof` writes a byte that isn't printable ASCII as `\xe6`, and a backslash as two.
fn plain(name: &[u8]) -> PathBuf {
    let mut out = vec![];
    let mut rest = name;
    while let [first, after @ ..] = rest {
        rest = after;
        let hex = |bytes: &[u8]| u8::from_str_radix(std::str::from_utf8(bytes).ok()?, 16).ok();
        match (first, after) {
            (b'\\', [b'x', high, low, after @ ..]) if hex(&[*high, *low]).is_some() => {
                out.extend(hex(&[*high, *low]));
                rest = after;
            }
            (b'\\', [b'\\', after @ ..]) => {
                out.push(b'\\');
                rest = after;
            }
            _ => out.push(*first),
        }
    }
    OsString::from_vec(out).into()
}
