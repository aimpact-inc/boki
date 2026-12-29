//! Why the checkout of a delivered task can't go yet, by looking only.

use std::collections::BTreeSet;
use std::os::unix::ffi::OsStringExt as _;
use std::path::{Path, PathBuf};
use std::time::Duration;
use std::{ffi::OsString, fs};

use super::command::{Fault, Git, Tools, run};
use super::inspect::{entries, exists, marked, path};
use super::*;

const LSOF: &str = "/usr/sbin/lsof";
const PROCESSES_WITHIN: Duration = Duration::from_secs(20);

pub(super) fn reasons(tools: &Tools, left: &Cleanup) -> Vec<Keep> {
    let folder = Path::new(&left.checkout.folder);
    if !is_worktree(folder, Path::new(&left.common_dir)) {
        return vec![Keep::NotAWorktree];
    }
    let Ok(git) = tools.outside(&left.root, &left.common_dir, &[&left.checkout.folder]) else {
        return vec![Keep::NotChecked];
    };
    let mut reasons = BTreeSet::new();
    match in_use(&git, folder) {
        Ok(true) => _ = reasons.insert(Keep::InUse),
        Ok(false) => {}
        Err(Fault) => _ = reasons.insert(Keep::NotChecked),
    }
    match contents(&git, folder, &left.candidate) {
        Ok(found) => reasons.extend(found),
        Err(Fault) => _ = reasons.insert(Keep::NotChecked),
    }
    reasons.into_iter().collect()
}

/// From the files of Git, before a command runs there: whoever worked in the folder can have pointed
/// it to a repository with settings of its own.
fn is_worktree(folder: &Path, common: &Path) -> bool {
    fs::canonicalize(folder).is_ok_and(|real| real == folder)
        && crate::git::repository(folder).is_some_and(|found| {
            found.copy.as_deref() == Some(folder) && found.git_dir().as_deref() == Some(common)
        })
}

/// What is in there and nowhere else. An agent wrote the folder and could write the settings of
/// the repository, so nothing that these name may run.
fn contents(git: &Git, folder: &Path, candidate: &str) -> Result<Vec<Keep>, Fault> {
    let question = [
        "config",
        "-z",
        "--name-only",
        "--get-regexp",
        r"^filter\..*\.(clean|smudge|process)$",
    ];
    let answer = git.ask(folder, &question, &[])?;
    let filters: Vec<_> = match answer.code {
        Some(0) => entries(&answer.out)
            .map(|name| String::from_utf8(name.to_vec()).map_err(|_| Fault))
            .collect::<Result<_, _>>()?,
        Some(1) => vec![],
        _ => return Err(Fault),
    };
    // At worst a file then looks changed that isn't.
    let git = &git.without_filters(&filters);
    // Git would look into a submodule with the settings that are in there.
    let staged = git.read(folder, &["ls-files", "-s", "-z"])?;
    let submodule = entries(&staged)
        .filter(|entry| entry.starts_with(b"160000 "))
        .filter_map(|entry| entry.splitn(2, |b| *b == b'\t').nth(1))
        .any(|name| exists(&folder.join(path(name)).join(".git")));
    if submodule {
        return Err(Fault);
    }

    let mut found = vec![];
    if !marked(git, folder)?.is_empty() {
        found.push(Keep::Overlooked);
    }
    let status = [
        "status",
        "--porcelain=v1",
        "-z",
        "--untracked-files=normal",
        "--ignored=traditional",
        "--no-renames",
        "--ignore-submodules=dirty",
    ];
    let status = git.read(folder, &status)?;
    let (ignored, changed): (Vec<_>, Vec<_>) =
        entries(&status).partition(|entry| entry.starts_with(b"!! "));
    if !ignored.is_empty() {
        found.push(Keep::Ignored);
    }
    if !changed.is_empty()
        || !git.yes(folder, &["merge-base", "--is-ancestor", "HEAD", candidate])?
    {
        found.push(Keep::NotInCandidate);
    }
    Ok(found)
}

/// Processes of this user whose working folder is in there. One that only has a file open, or left
/// for another folder, isn't seen.
fn in_use(git: &Git, folder: &Path) -> Result<bool, Fault> {
    let mut command = git.plain(Path::new(LSOF), Path::new("/"));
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
