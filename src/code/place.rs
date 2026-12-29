//! Which repository a folder belongs to, from the files that git keeps there.

use std::fs;
use std::path::{Path, PathBuf};

/// Where a session works.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Place {
    /// The main folder of the repository; outside of one, the folder itself.
    pub project: String,
    /// The linked worktree, for a session that works in one.
    pub copy: Option<String>,
}

impl Place {
    pub fn of(folder: &str) -> Self {
        let folder = fs::canonicalize(folder).unwrap_or_else(|_| folder.into());
        let word = |path: &Path| path.to_string_lossy().into_owned();
        let Some(root) = folder.ancestors().find(|at| at.join(".git").exists()) else {
            return Self {
                project: word(&folder),
                copy: None,
            };
        };
        match main_folder(root) {
            Some(main) => Self {
                project: word(&main),
                copy: Some(word(root)),
            },
            None => Self {
                project: word(root),
                copy: None,
            },
        }
    }
}

/// The main folder behind the linked worktree at `root`. None for a main folder itself, and for a
/// submodule: its `.git` is a file too, but names no common directory.
fn main_folder(root: &Path) -> Option<PathBuf> {
    let link = fs::read_to_string(root.join(".git")).ok()?;
    let own = root.join(link.strip_prefix("gitdir:")?.trim());
    let common = fs::read_to_string(own.join("commondir")).ok()?;
    let common = fs::canonicalize(own.join(common.trim())).ok()?;
    Some(if common.ends_with(".git") {
        common.parent()?.to_owned()
    } else {
        common
    })
}
