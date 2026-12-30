//! Which repository a folder belongs to, from the files that git keeps there. It starts no process.

use std::fs;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Repository {
    /// The main folder, also for a linked worktree. Good enough to show: without a work tree that
    /// git's usual names give away it is the Git directory, see [`Self::main_folder`].
    pub root: PathBuf,
    /// The linked worktree that the folder is in.
    pub copy: Option<PathBuf>,
    /// What all worktrees of the repository share, as git names it. It may not exist.
    pub common: PathBuf,
}

/// The two directories of a linked worktree can be replaced independently.
#[cfg(target_os = "macos")]
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct WorktreeIdentity {
    directory: (u64, u64),
    admin: (u64, u64),
}

#[cfg(target_os = "macos")]
impl WorktreeIdentity {
    /// Both directions must still name this checkout before running Git there.
    pub(crate) fn linked(copy: &Path) -> Option<(PathBuf, Self)> {
        let link = copy.join(".git");
        if !link.symlink_metadata().ok()?.is_file() {
            return None;
        }
        let admin = linked_dir(copy)?.canonicalize().ok()?;
        let back = fs::read_to_string(admin.join("gitdir")).ok()?;
        if admin.join(back.trim_end()).canonicalize().ok()? != link {
            return None;
        }
        let owner = Self::identify(copy, &admin)?;
        Some((admin, owner))
    }

    pub(crate) fn matches(&self, copy: &Path) -> bool {
        Self::linked(copy).is_some_and(|(_, found)| found == *self)
    }

    pub(crate) fn was_created_in(&self, folder: &fs::File) -> bool {
        use std::os::unix::fs::MetadataExt as _;

        folder
            .metadata()
            .is_ok_and(|m| (m.dev(), m.ino()) == self.directory)
    }

    pub fn identify(copy: &Path, git_dir: &Path) -> Option<Self> {
        use std::os::unix::fs::MetadataExt as _;

        let identity = |path: &Path| {
            let meta = fs::symlink_metadata(path).ok()?;
            (meta.is_dir() && path.canonicalize().ok()? == path).then_some((meta.dev(), meta.ino()))
        };
        Some(Self {
            directory: identity(copy)?,
            admin: identity(git_dir)?,
        })
    }
}

fn linked_dir(at: &Path) -> Option<PathBuf> {
    let link = fs::read_to_string(at.join(".git")).ok()?;
    Some(at.join(link.strip_prefix("gitdir:")?.trim()))
}

/// None outside of a repository. `folder` is canonical.
pub fn repository(folder: &Path) -> Option<Repository> {
    let at = folder.ancestors().find(|at| at.join(".git").exists())?;
    let own = linked_dir(at);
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

impl Repository {
    /// The canonical [`Self::common`], when git would take it for one.
    pub fn git_dir(&self) -> Option<PathBuf> {
        let common = fs::canonicalize(&self.common).ok()?;
        let whole = common.join("HEAD").is_file()
            && common.join("objects").is_dir()
            && common.join("refs").is_dir();
        whole.then_some(common)
    }

    /// The work tree that has [`Self::git_dir`] as its own. None for a bare repository, and when no
    /// file of git tells where it is, as in a worktree of one with a separate Git directory.
    pub fn main_folder(&self) -> Option<PathBuf> {
        let common = self.git_dir()?;
        let (mut bare, mut root) = (false, self.root.clone());
        // Git keeps both keys in the second file once worktrees have settings of their own.
        for file in ["config", "config.worktree"] {
            let config = fs::read_to_string(common.join(file)).unwrap_or_default();
            for (key, value) in core(&config) {
                match key.as_str() {
                    "bare" => {
                        bare =
                            !matches!(value.to_lowercase().as_str(), "false" | "no" | "off" | "0")
                    }
                    "worktree" => root = common.join(value),
                    _ => {}
                }
            }
        }
        let root = fs::canonicalize(root).ok()?;
        let back = repository(&root)?;
        let own = back.copy.is_none() && back.root == root && back.git_dir()? == common;
        (own && !bare).then_some(root)
    }
}

/// The settings of the `core` section, their names in lower case.
fn core(config: &str) -> Vec<(String, String)> {
    let mut inside = false;
    let mut found = vec![];
    for line in config.lines().map(str::trim) {
        if line.starts_with('[') {
            inside = line.eq_ignore_ascii_case("[core]");
        } else if inside && !line.starts_with(['#', ';']) {
            // A name alone means true.
            let (key, value) = line.split_once('=').unwrap_or((line, "true"));
            found.push((key.trim().to_lowercase(), unquoted(value.trim())));
        }
    }
    found
}

fn unquoted(value: &str) -> String {
    let mut out = String::new();
    let mut quoted = false;
    let mut chars = value.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => quoted = !quoted,
            '\\' => out.extend(chars.next()),
            '#' | ';' if !quoted => return out.trim_end().to_owned(),
            c => out.push(c),
        }
    }
    out
}
