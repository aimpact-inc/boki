//! Which repository a folder belongs to, from the files that git keeps there. It starts no process.

use std::fs;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Repository {
    /// The main folder, also for a linked worktree.
    pub root: PathBuf,
    /// The linked worktree that the folder is in.
    pub copy: Option<PathBuf>,
    /// What all worktrees of the repository share, as git names it. It may not exist.
    pub common: PathBuf,
}

/// None outside of a repository. `folder` is canonical.
pub fn repository(folder: &Path) -> Option<Repository> {
    let at = folder.ancestors().find(|at| at.join(".git").exists())?;
    let link = fs::read_to_string(at.join(".git")).ok();
    let own = link
        .as_deref()
        .and_then(|link| link.strip_prefix("gitdir:"))
        .map(|own| at.join(own.trim()));
    // The `.git` of a submodule is a file too, but names no common directory.
    let shared = own.as_ref().and_then(|own| {
        let common = fs::read_to_string(own.join("commondir")).ok()?;
        fs::canonicalize(own.join(common.trim())).ok()
    });
    Some(match shared {
        Some(common) => Repository {
            root: match common.parent() {
                Some(main) if common.ends_with(".git") => main.to_owned(),
                _ => common.clone(),
            },
            copy: Some(at.to_owned()),
            common,
        },
        None => Repository {
            root: at.to_owned(),
            copy: None,
            common: own.unwrap_or_else(|| at.join(".git")),
        },
    })
}
