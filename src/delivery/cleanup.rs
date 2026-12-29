//! Why the checkout of a delivered task can't go yet, by looking only.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use crate::command::{Fault, Git, Tools, working_in};

use super::inspect::{entries, exists, marked, path, unsure};
use super::*;

pub(super) fn reasons(tools: &Tools, left: &Cleanup) -> Vec<Keep> {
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
