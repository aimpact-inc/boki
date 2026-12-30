//! Makes a commit of what a run left in its working copy. Boki commits the files as they are: neither
//! the index nor the commits of the agent count, so that it can't hide a change in either.

use std::collections::{HashMap, HashSet};
use std::ffi::{OsStr, OsString};
use std::fs;
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::checkout::{idle, original, verify, work};
use super::controller::{Run, error};
use crate::command::{Answer, Fault, Git};
use crate::delivery::inspect::{compare, entries, filtered, needs_filter, path};
use crate::tasks::{Candidate, TaskError};

const DIFF_MAX: usize = 128 * 1024;
/// So many ignored files are named, and so much of each name.
const NAMED_MAX: usize = 20;
const NAME_MAX: usize = 120;

pub(super) const NO_CHANGES: &str = "Nothing was changed, so there is no new version.";
const NOT_EVERY_FILE: &str = "Git can’t take every file of the working copy.";

/// The content of a run, kept in the repository.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Made {
    pub commit: String,
    /// What the working copy had and the commit doesn't.
    pub limits: String,
}

fn line(answer: Vec<u8>) -> Result<String, TaskError> {
    let text = String::from_utf8(answer).map_err(error)?;
    Ok(text.trim_end().to_owned())
}

/// An index of Boki alone.
struct Index(tempfile::TempDir);

impl Index {
    fn run(&self, git: &Git, dir: &Path, arguments: &[&str]) -> Result<Answer, Fault> {
        self.tell(git, dir, arguments, &[])
    }

    fn tell(
        &self,
        git: &Git,
        dir: &Path,
        arguments: &[&str],
        input: &[u8],
    ) -> Result<Answer, Fault> {
        let index = self.0.path().join("index");
        let variables = [("GIT_INDEX_FILE", index.as_os_str())];
        work(git, dir, arguments, &variables, input)
    }

    /// On a disk that doesn't tell upper from lower case Git keeps the names of the base. They get
    /// the case that they have on the disk.
    fn rename(&self, git: &Git, dir: &Path, base: &str) -> Result<(), TaskError> {
        let base = git.read(dir, &["ls-tree", "-r", "-z", "--name-only", base])?;
        let mut disk = Disk::of(entries(&base).map(path));
        let all = self
            .run(git, dir, &["ls-files", "--stage", "-z"])?
            .success()?;
        let (mut removed, mut added) = (vec![], vec![]);
        for entry in entries(&all) {
            // Mode, id and stage, a tab, and the name.
            let tab = entry.iter().position(|b| *b == b'\t').ok_or(Fault)?;
            let (about, old) = (&entry[..tab], &entry[tab + 1..]);
            let new = disk.name(dir, &path(old))?;
            let new = new.as_os_str().as_bytes();
            if new == old {
                continue;
            }
            let id = about.split(|b| *b == b' ').nth(1).ok_or(Fault)?;
            removed.extend([b"0 ", &*vec![b'0'; id.len()], b"\t", old, b"\0"].concat());
            added.extend([about, b"\t", new, b"\0"].concat());
        }
        if removed.is_empty() {
            return Ok(());
        }
        removed.extend(added);
        let change = ["update-index", "-z", "--index-info"];
        self.tell(git, dir, &change, &removed)?.success()?;
        Ok(())
    }
}

/// How the names of the base are written on the disk.
struct Disk {
    /// The files of the base and all their folders.
    base: HashSet<PathBuf>,
    /// The names in each folder of the working copy, as far as they were asked for.
    folders: HashMap<PathBuf, HashSet<OsString>>,
}

impl Disk {
    fn of(files: impl Iterator<Item = PathBuf>) -> Self {
        let mut base = HashSet::new();
        for file in files {
            for part in file.ancestors() {
                if !base.insert(part.to_owned()) {
                    break;
                }
            }
        }
        Self {
            base,
            folders: HashMap::new(),
        }
    }

    /// The name of a file with the case that it has now.
    fn name(&mut self, dir: &Path, name: &Path) -> Result<PathBuf, TaskError> {
        let (mut new, mut there) = (PathBuf::new(), PathBuf::new());
        for part in name {
            let names = self.folders.entry(there.clone()).or_insert_with(|| {
                let names = fs::read_dir(dir.join(&there)).into_iter().flatten();
                names.filter_map(|it| Some(it.ok()?.file_name())).collect()
            });
            let lower = |name: &OsStr| name.to_string_lossy().to_lowercase();
            let other = if names.contains(part) {
                None
            } else {
                names.iter().find(|it| lower(it) == lower(part))
            };
            there.push(other.map_or(part, |it| it));
            // The base can have both names of a folder. Then nobody has renamed it.
            let renamed = other.filter(|_| !self.base.contains(&there));
            new.push(renamed.map_or(part, |it| it));
        }
        // Two files of the base that are one on this disk.
        if there != name && self.base.contains(&there) && self.base.contains(name) {
            return Err(TaskError::Refused(NOT_EVERY_FILE));
        }
        Ok(new)
    }
}

/// All files in `dir` that Git doesn't ignore, or has in `base`.
fn tree(git: &Git, dir: &Path, base: &str) -> Result<(Index, String), TaskError> {
    let index = Index(tempfile::tempdir().map_err(error)?);
    index.run(git, dir, &["read-tree", base])?.success()?;
    let all = ["-c", "add.ignoreErrors=false", "add", "--all", "--", "."];
    if index.run(git, dir, &all)?.code != Some(0) {
        return Err(TaskError::Refused(NOT_EVERY_FILE));
    }
    index.rename(git, dir, base)?;
    let tree = line(index.run(git, dir, &["write-tree"])?.success()?)?;
    Ok((index, tree))
}

pub(super) fn tree_of(git: &Git, dir: &Path, commit: &str) -> Result<String, TaskError> {
    let name = format!("{commit}^{{tree}}");
    line(git.read(dir, &["rev-parse", "--verify", &name])?)
}

/// Whether the files in `dir` would make this very commit.
pub(super) fn is_in(git: &Git, dir: &Path, commit: &str) -> bool {
    let made = tree(git, dir, commit);
    made.is_ok_and(|(_, made)| tree_of(git, dir, commit).is_ok_and(|tree| tree == made))
}

/// Doing it again with the same files gives the same commit, also after a crash. `known` are the
/// versions that there were.
pub(super) fn make<'a>(
    git: &Git,
    run: &Run,
    title: &str,
    known: impl Iterator<Item = &'a Candidate>,
) -> Result<Made, TaskError> {
    verify(git, run)?;
    let dir = Path::new(&run.report.checkout);
    idle(dir)?;
    let base = &run.report.base;
    let (index, tree) = tree(git, dir, base)?;
    if tree == tree_of(git, dir, base)? {
        return Err(TaskError::Refused(NO_CHANGES));
    }
    can_take(git, dir, base, &tree)?;
    let words: Vec<_> = title.split(char::is_control).collect();
    let message = format!("{}\n\nBoki-Task: {}\n", words.join(" ").trim(), run.task);
    let commit = keep(
        git,
        dir,
        &run.task,
        (base, &tree),
        message.as_bytes(),
        known,
        || original(run).map(|_| ()),
    )?;

    let ignored = [
        "ls-files",
        "-z",
        "--others",
        "--ignored",
        "--exclude-standard",
        "--directory",
    ];
    let ignored = index.run(git, dir, &ignored)?.success()?;
    let ignored: Vec<_> = entries(&ignored)
        .map(|name| {
            path(name)
                .to_string_lossy()
                .chars()
                .take(NAME_MAX)
                .collect()
        })
        .collect();
    let mut limits = left_out(&ignored);
    let names = git.read(dir, &["ls-tree", "-r", "-z", "--name-only", &tree])?;
    if !filtered(git, dir, &[], &names)?.is_empty() {
        limits.push("Files that need a filter such as Git LFS are only pointers.".to_owned());
    }
    Ok(Made {
        commit,
        limits: limits.join("\n"),
    })
}

/// Refuses a change that would not be what the files say.
pub(super) fn can_take(git: &Git, dir: &Path, base: &str, tree: &str) -> Result<(), TaskError> {
    let changed = compare(git, dir, base, tree)?;
    if changed.submodule {
        return Err(TaskError::Refused(
            "The change has a submodule or another repository in it, which Boki can’t take over.",
        ));
    }
    if needs_filter(git, dir, tree, &changed)? {
        return Err(TaskError::Refused(
            "A changed file needs a filter such as Git LFS, which Boki doesn’t run.",
        ));
    }
    Ok(())
}

/// The commit of `tree` on `base`, with a ref. One of the `known` versions with the same content is
/// taken again. `still` is asked before each of the two writes.
pub(super) fn keep<'a>(
    git: &Git,
    dir: &Path,
    task: &str,
    (base, tree): (&str, &str),
    message: &[u8],
    known: impl Iterator<Item = &'a Candidate>,
    still: impl Fn() -> Result<(), TaskError>,
) -> Result<String, TaskError> {
    let mut commit = None;
    for known in known.filter(|known| known.base == base) {
        if tree_of(git, dir, &known.commit)? == tree {
            commit = Some(known.commit.clone());
        }
    }
    still()?;
    let commit = match commit {
        Some(commit) => commit,
        None => write(git, dir, base, tree, message)?,
    };
    still()?;
    // Without a ref Git would delete it one day.
    let name = format!("refs/boki/candidates/{task}/{commit}");
    let update = ["update-ref", "--no-deref", &name, &commit];
    work(git, dir, &update, &[], &[])?.success()?;
    Ok(commit)
}

fn left_out(ignored: &[String]) -> Vec<String> {
    if ignored.is_empty() {
        return vec![];
    }
    let mut names = ignored[..ignored.len().min(NAMED_MAX)].join(", ");
    if ignored.len() > NAMED_MAX {
        names.push_str(&format!(" … (+{})", ignored.len() - NAMED_MAX));
    }
    vec![format!(
        "Ignored by Git and not in it: {}",
        names.replace(char::is_control, " ")
    )]
}

fn write(
    git: &Git,
    dir: &Path,
    base: &str,
    tree: &str,
    message: &[u8],
) -> Result<String, TaskError> {
    // Not the time of now, which would make another commit of the same files.
    let time = line(git.read(dir, &["rev-list", "-1", "--timestamp", base])?)?;
    let time = time.split_whitespace().next().unwrap_or_default();
    let time = format!("@{time} +0000");
    let mut variables = vec![];
    for who in ["AUTHOR", "COMMITTER"] {
        for (what, value) in [
            ("NAME", "Boki"),
            ("EMAIL", "boki@localhost"),
            ("DATE", &*time),
        ] {
            variables.push((format!("GIT_{who}_{what}"), OsStr::new(value)));
        }
    }
    let variables: Vec<_> = variables
        .iter()
        .map(|(name, value)| (&**name, *value))
        .collect();
    let commit = [
        "-c",
        "i18n.commitEncoding=UTF-8",
        "commit-tree",
        "--no-gpg-sign",
        "-p",
        base,
        tree,
    ];
    line(work(git, dir, &commit, &variables, message)?.success()?)
}

/// What a run changed that made no version, as [`diff`] shows it.
pub(super) fn unfinished(git: &Git, run: &Run) -> Result<String, TaskError> {
    verify(git, run)?;
    let dir = Path::new(&run.report.checkout);
    let (_, tree) = tree(git, dir, &run.report.base)?;
    Ok(diff(git, dir, &run.report.base, &tree))
}

/// For a person to look at, so a part is enough. The commit has all of it.
pub(super) fn diff(git: &Git, dir: &Path, base: &str, commit: &str) -> String {
    let question = [
        "diff",
        "--no-ext-diff",
        "--no-textconv",
        "--no-color",
        "--src-prefix=a/",
        "--dst-prefix=b/",
        "--stat",
        "--patch",
        "--find-renames",
        base,
        commit,
        "--",
    ];
    let Ok(mut answer) = git.read(dir, &question) else {
        return "[The change is too large to show here.]".to_owned();
    };
    let whole = answer.len() <= DIFF_MAX;
    answer.truncate(DIFF_MAX);
    let mut diff = String::from_utf8_lossy(&answer).into_owned();
    if !whole {
        diff.push_str("\n[Diff truncated at 128 KiB. Open the working copy for the full change.]");
    }
    diff
}
