use std::ffi::OsString;
use std::io::{Read as _, Write as _};
use std::os::unix::process::CommandExt as _;
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

const READ_WITHIN: Duration = Duration::from_secs(30);
/// Time to end after a signal.
const END_WITHIN: Duration = Duration::from_secs(10);
const OUTPUT_MAX: u64 = 64 << 20;

/// No answer: it didn't start, took too long, failed or said too much. The text of Git is left out,
/// because it names files.
#[derive(Debug)]
pub(super) struct Fault;

/// Runs `git` with the user's settings, and with nothing of a repository around Boki itself.
pub(super) struct Git {
    environment: Vec<(OsString, OsString)>,
}

pub(super) struct Answer {
    pub code: Option<i32>,
    pub out: Vec<u8>,
}

impl Git {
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
            // They could make another history look like a fast-forward.
            ("GIT_NO_REPLACE_OBJECTS", "1"),
        ] {
            environment.retain(|(known, _)| known != name);
            environment.push((name.into(), value.into()));
        }
        Self { environment }
    }

    /// Without hooks: one that is tracked, as in `.husky`, would be code of the candidate.
    pub fn command(&self, folder: &Path) -> Command {
        let mut command = self.with_hooks(folder);
        command.args(["-c", "core.hooksPath=/dev/null"]);
        command
    }

    /// Only for asking about hooks.
    fn with_hooks(&self, folder: &Path) -> Command {
        let mut command = self.plain("git", folder);
        command.args([
            // It may name a program, or start a daemon.
            "-c",
            "core.fsmonitor=false",
            "-c",
            "submodule.recurse=false",
        ]);
        command
    }

    pub fn plain(&self, program: &str, folder: &Path) -> Command {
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

    /// For a command that writes. Past its time it is asked to end, which lets it remove its lock,
    /// and is never killed.
    pub fn write(
        &self,
        folder: &Path,
        arguments: &[&str],
        within: Duration,
    ) -> Result<Answer, Fault> {
        let mut command = self.command(folder);
        command.args(arguments);
        run(command, &[], within, "TERM")
    }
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

pub(super) fn run(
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

pub(super) fn wait(child: &mut Child, within: Duration) -> Option<ExitStatus> {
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
