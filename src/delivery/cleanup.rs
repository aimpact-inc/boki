//! Why the checkout of a delivered task can't go yet, by looking only.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::time::Duration;

use crate::command::{Fault, Git, Tools, run, working_in};

use super::inspect::{entries, exists, marked, path, unsure};
use super::*;

const LOOK_WITHIN: Duration = Duration::from_secs(60);

pub(super) fn reasons(tools: &Tools, left: &Cleanup, made: &str) -> Vec<Keep> {
    let folder = Path::new(&left.checkout.folder);
    if !is_worktree(folder, Path::new(&left.common_dir)) {
        return vec![Keep::NotAWorktree];
    }
    let Ok(git) = tools.outside(&left.root, &left.common_dir, &[&left.checkout.folder]) else {
        return vec![Keep::NotChecked];
    };
    let mut reasons = BTreeSet::new();
    match working_in(&git, folder) {
        Ok(found) if !found.is_empty() => _ = reasons.insert(Keep::InUse),
        Ok(_) => {}
        Err(Fault) => _ = reasons.insert(Keep::NotChecked),
    }
    match contents(&git, folder, made) {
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

/// What is in there and nowhere else. An agent wrote the folder, so nothing that it could have set
/// up may run.
fn contents(git: &Git, folder: &Path, candidate: &str) -> Result<Vec<Keep>, Fault> {
    let (git, filters) = &git.without_filters(folder)?;
    if *filters && !unsure(git, folder)?.is_empty() {
        return Err(Fault);
    }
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
    let lock = [
        "rev-parse",
        "--path-format=absolute",
        "--git-path",
        "index.lock",
    ];
    let lock = git.read(folder, &lock)?;
    if exists(&path(lock.strip_suffix(b"\n").unwrap_or(&lock))) {
        found.push(Keep::Locked);
    }
    if !marked(git, folder)?.is_empty() {
        found.push(Keep::Overlooked);
    }
    let (ignored, changed) = files(git, folder, candidate)?;
    if ignored {
        found.push(Keep::Ignored);
    }
    if changed || is_only_staged(git, folder, candidate)? || !has_head(git, folder, candidate)? {
        found.push(Keep::NotInCandidate);
    }
    if has_taken_back(git, folder, candidate)? {
        found.push(Keep::TakenBack);
    }
    Ok(found)
}

/// Whether there are ignored files, and others that the candidate doesn't have like that. It is asked
/// with an index of its own: the one there, and the branch that is checked out there, stay as they are.
fn files(git: &Git, folder: &Path, candidate: &str) -> Result<(bool, bool), Fault> {
    let question = ["rev-parse", "--path-format=absolute", "--git-path", "index"];
    let real = git.read(folder, &question)?;
    let own = tempfile::tempdir().map_err(|_| Fault)?;
    let index = own.path().join("index");
    // What Git has measured there saves reading every file again.
    fs::copy(path(real.strip_suffix(b"\n").unwrap_or(&real)), &index).map_err(|_| Fault)?;
    let ask = |arguments: &[&str]| {
        let mut command = git.command(folder);
        command
            .args(["--no-optional-locks", "-c", "core.sparseCheckout=false"])
            .args(arguments)
            .env("GIT_INDEX_FILE", &index);
        run(command, &[], LOOK_WITHIN, "KILL")?.success()
    };
    ask(&["read-tree", "-i", "-m", candidate])?;
    let status = ask(&[
        "status",
        "--porcelain=v1",
        "-z",
        "--untracked-files=normal",
        "--ignored=traditional",
        "--no-renames",
        "--ignore-submodules=dirty",
    ])?;
    let (mut ignored, mut changed) = (false, false);
    for entry in entries(&status) {
        match entry {
            [b'!', b'!', ..] => ignored = true,
            // The first letter only compares the candidate with `HEAD`.
            [_, b' ', ..] => {}
            _ => changed = true,
        }
    }
    Ok((ignored, changed))
}

/// Something that was staged there and then changed again is in no file.
fn is_only_staged(git: &Git, folder: &Path, candidate: &str) -> Result<bool, Fault> {
    let staged = |than| -> Result<BTreeSet<Vec<u8>>, Fault> {
        let names = [
            "diff-index",
            "--cached",
            // After `git add -N` there is only a name, and no content that could be lost.
            "--ita-invisible-in-index",
            "--name-only",
            "-z",
            than,
            "--",
        ];
        let names = git.read(folder, &names)?;
        Ok(entries(&names).map(Vec::from).collect())
    };
    Ok(!staged("HEAD")?.is_disjoint(&staged(candidate)?))
}

/// Whether its commits are in the candidate, or in an earlier one that Boki keeps.
fn has_head(git: &Git, folder: &Path, candidate: &str) -> Result<bool, Fault> {
    let elsewhere = ["HEAD", "--not", candidate, "--glob=refs/boki/candidates/*"];
    let question = [&["rev-list", "--max-count=1"], &elsewhere[..]].concat();
    Ok(git.read(folder, &question)?.is_empty())
}

/// Whether `HEAD` was at a commit that nothing outside of the folder reaches. The log that names it
/// goes with the folder.
fn has_taken_back(git: &Git, folder: &Path, candidate: &str) -> Result<bool, Fault> {
    let was_at = git.read(folder, &["rev-list", "--walk-reflogs", "HEAD", "--"])?;
    let question = [
        "rev-list",
        "--max-count=1",
        // One that Git has deleted is not lost with the folder.
        "--ignore-missing",
        "--stdin",
        "--not",
        // Its own commits are for `has_head`.
        "HEAD",
        candidate,
        // These are only of this folder.
        "--exclude=refs/bisect/*",
        "--exclude=refs/worktree/*",
        "--exclude=refs/rewritten/*",
        "--glob=refs/*",
    ];
    Ok(!git.ask(folder, &question, &was_at)?.success()?.is_empty())
}
