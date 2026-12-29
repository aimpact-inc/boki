//! Why the checkout of a delivered task can't go yet, by looking only.

use std::os::unix::ffi::OsStringExt as _;
use std::path::{Path, PathBuf};
use std::time::Duration;
use std::{ffi::OsString, fs};

use super::command::{Fault, Git, run};
use super::*;

const LSOF: &str = "/usr/sbin/lsof";
const PROCESSES_WITHIN: Duration = Duration::from_secs(20);

pub(super) fn reasons(git: &Git, left: &Cleanup) -> Vec<Keep> {
    let folder = Path::new(&left.checkout.folder);
    if !is_worktree(folder, Path::new(&left.common_dir)) {
        return vec![Keep::NotAWorktree];
    }
    let mut reasons = vec![];
    match in_use(git, folder) {
        Ok(true) => reasons.push(Keep::InUse),
        Ok(false) => {}
        Err(Fault) => reasons.push(Keep::NotChecked),
    }
    match all_in(git, folder, &left.candidate) {
        Ok(true) => {}
        Ok(false) => reasons.push(Keep::NotInCandidate),
        Err(Fault) if reasons.contains(&Keep::NotChecked) => {}
        Err(Fault) => reasons.push(Keep::NotChecked),
    }
    reasons
}

/// From the files of Git, before a command runs there: whoever worked in the folder can have pointed
/// it to a repository with settings of its own.
fn is_worktree(folder: &Path, common: &Path) -> bool {
    fs::canonicalize(folder).is_ok_and(|real| real == folder)
        && crate::git::repository(folder).is_some_and(|found| {
            found.copy.as_deref() == Some(folder) && found.git_dir().as_deref() == Some(common)
        })
}

fn all_in(git: &Git, folder: &Path, candidate: &str) -> Result<bool, Fault> {
    let status = [
        "status",
        "--porcelain=v1",
        "-z",
        "--untracked-files=normal",
        "--ignore-submodules=none",
    ];
    Ok(git.read(folder, &status)?.is_empty()
        && git.yes(folder, &["merge-base", "--is-ancestor", "HEAD", candidate])?)
}

/// Processes of this user whose working folder is in there. One that only has a file open, or left
/// for another folder, isn't seen.
fn in_use(git: &Git, folder: &Path) -> Result<bool, Fault> {
    let mut command = git.plain(LSOF, Path::new("/"));
    command.args(["-w", "-n", "-P", "-a", "-d", "cwd", "-Fpn"]);
    // Its exit code is 1 also when it only couldn't read some process.
    let answer = run(command, &[], PROCESSES_WITHIN, "KILL")?.out;
    let mut lines = answer.split(|b| *b == b'\n');
    // It always sees Boki itself, unless it didn't work.
    let own = format!("p{}", std::process::id());
    if !lines.clone().any(|line| line == own.as_bytes()) {
        return Err(Fault);
    }
    Ok(lines.any(|line| {
        line.strip_prefix(b"n")
            .is_some_and(|name| plain(name).starts_with(folder))
    }))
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
