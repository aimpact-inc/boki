//! Which repository a session works in.

use std::fs;
use std::path::Path;

use crate::git;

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
        match git::repository(&folder) {
            Some(repository) => Self {
                project: word(&repository.root),
                copy: repository.copy.as_deref().map(word),
            },
            None => Self {
                project: word(&folder),
                copy: None,
            },
        }
    }
}
