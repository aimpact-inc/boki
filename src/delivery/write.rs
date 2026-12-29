//! The only code that changes a repository.
//!
//! `git update-ref` prepares the move of the branch. That compares it with the expected commit and
//! holds the locks of the branch and of the `HEAD` in the same folder, so that neither can change
//! until the move is made or dropped. Meanwhile `git read-tree` updates the files. So a write that
//! breaks off leaves the branch where it was. The other way round, the next commit in that folder
//! would take the candidate back.

use std::fs::File;
use std::io::{BufRead as _, BufReader, Write as _};
use std::path::Path;
use std::process::{Child, ChildStdin, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::Duration;

use super::command::{Fault, Git, hold, wait};
use super::inspect::{inspect, only_touched, read_back};
use super::*;

const MOVE_WITHIN: Duration = Duration::from_secs(30);
const FILES_WITHIN: Duration = Duration::from_secs(120);

/// `turn` is the lock from [`super::turn`].
pub(super) fn deliver(git: &Git, order: &Order, turn: &File) -> Outcome {
    let aim = &order.aim;
    let refused = |why| Outcome::Refused { why };
    match check(git, order) {
        Ok(()) => {}
        Err(Verdict::Blocked(why)) => return refused(why),
        // It says what the folder looks like, too.
        Err(_) => return read_back(git, aim, true),
    }
    // In the folder of the target, because the lock of `HEAD` is the one of that folder.
    let place = order.place.as_ref().map(|place| Path::new(&place.folder));
    let folder = place.unwrap_or(Path::new(&aim.root));
    let Ok((git, _)) = &git.without_filters(folder) else {
        return refused(Blocked::Unreadable);
    };
    let Ok(ready) = Move::prepare(git, folder, order, turn) else {
        return match check(git, order) {
            Err(Verdict::Blocked(why)) => refused(why),
            _ => refused(Blocked::Locked),
        };
    };
    if place.is_some() {
        let Ok(files) = only_touched(git, folder) else {
            return refused(Blocked::Unreadable);
        };
        if !files.is_empty() {
            // Without it `read-tree` takes them for changed. If one is, the check tells.
            let refresh = [
                "--literal-pathspecs",
                "add",
                "--refresh",
                "--pathspec-from-file=-",
                "--pathspec-file-nul",
            ];
            let _ = git.write(folder, &refresh, &files, FILES_WITHIN, turn);
        }
    }
    match check(git, order) {
        Ok(()) => {}
        Err(Verdict::Blocked(why)) => return refused(why),
        // The branch is locked at the expected commit.
        Err(_) => return refused(Blocked::Unreadable),
    }
    if place.is_some() {
        let update = ["read-tree", "-m", "-u", &aim.expected, &aim.candidate];
        let updated = git.write(folder, &update, &[], FILES_WITHIN, turn);
        if updated.and_then(|answer| answer.success()).is_err() {
            drop(ready);
            // It can have failed halfway, as with a full disk.
            return match read_back(git, aim, true) {
                Outcome::NotDelivered {
                    branch: BranchNow::Expected,
                    folder: FolderNow::Expected,
                } => refused(Blocked::GitRefused),
                seen => seen,
            };
        }
    }
    let moved = ready.commit();
    read_back(git, aim, !moved)
}

/// Whether everything is as the user saw it.
fn check(git: &Git, order: &Order) -> Result<(), Verdict> {
    let seen = inspect(git, &order.aim).map_err(|_| Verdict::Blocked(Blocked::Unreadable))?;
    match seen.verdict {
        Verdict::Ready if seen.place != order.place => Err(Verdict::Blocked(Blocked::PlaceChanged)),
        Verdict::Ready => Ok(()),
        verdict => Err(verdict),
    }
}

/// The branch, locked at the expected commit. Dropping it leaves the branch there: at the end of
/// its input `git update-ref` gives up what it only prepared, also when Boki was killed.
struct Move {
    child: Child,
    input: Option<ChildStdin>,
    answers: Receiver<String>,
}

impl Move {
    fn prepare(git: &Git, folder: &Path, order: &Order, turn: &File) -> Result<Self, Fault> {
        let mut command = git.command(folder);
        // The reflog names the request, and is how the user finds the commit from before.
        let reason = format!("boki: fast-forward ({})", order.request);
        command
            .args(["update-ref", "-m", &reason, "--stdin"])
            .stdin(Stdio::piped());
        hold(&mut command, turn)?;
        let mut child = command.spawn().map_err(|_| Fault)?;
        let (tell, answers) = mpsc::channel();
        if let Some(output) = child.stdout.take() {
            thread::spawn(move || {
                for line in BufReader::new(output).lines().map_while(Result::ok) {
                    if tell.send(line).is_err() {
                        break;
                    }
                }
            });
        }
        let mut this = Self {
            input: child.stdin.take(),
            child,
            answers,
        };
        let Aim {
            target,
            expected,
            candidate,
            ..
        } = &order.aim;
        this.say("start", "start\n")?;
        let update = format!("update {target} {candidate} {expected}\nprepare\n");
        this.say("prepare", &update)?;
        Ok(this)
    }

    fn say(&mut self, step: &str, words: &str) -> Result<(), Fault> {
        let input = self.input.as_mut().ok_or(Fault)?;
        input.write_all(words.as_bytes()).map_err(|_| Fault)?;
        let answer = self.answers.recv_timeout(MOVE_WITHIN).map_err(|_| Fault)?;
        (answer == format!("{step}: ok")).then_some(()).ok_or(Fault)
    }

    /// False: it isn't known. The exit code is 0 for a dropped move, too.
    fn commit(mut self) -> bool {
        self.say("commit", "commit\n").is_ok()
    }
}

impl Drop for Move {
    fn drop(&mut self) {
        self.input = None;
        // Killing it would leave its locks behind.
        wait(&mut self.child, MOVE_WITHIN);
    }
}
