//! What a repository looks like, by reading only. The preview, the checks around the write and the
//! look afterwards all come from here.

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs::{self, Metadata};
use std::io::ErrorKind;
use std::os::unix::ffi::OsStrExt as _;
use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use super::*;
use crate::command::{Fault, Git};

/// How many files a [`Preview`] names.
const FILES_MAX: usize = 20;
/// Other programs hold a lock of Git for a moment all the time.
const LOCK_LOOKS: u32 = 20;
const LOCK_PAUSE: Duration = Duration::from_millis(100);

const STATUS: [&str; 6] = [
    "status",
    "--porcelain=v1",
    "-z",
    "--untracked-files=no",
    "--no-renames",
    // What is inside one is its own matter. The commit that it is at isn't.
    "--ignore-submodules=dirty",
];

/// The paths between two commits.
#[derive(Default)]
pub(crate) struct Paths {
    added: Vec<PathBuf>,
    /// They are there before and after.
    kept: Vec<PathBuf>,
    removed: HashSet<PathBuf>,
    pub submodule: bool,
    /// The ids of the new contents.
    contents: Vec<u8>,
}

impl Paths {
    /// Includes both ends of a move and paths that the candidate removes.
    pub(crate) fn touches(&self, paths: &[String]) -> bool {
        self.added
            .iter()
            .chain(&self.kept)
            .chain(&self.removed)
            .any(|changed| paths.iter().any(|path| changed.starts_with(path)))
    }
}

/// The folder of a [`Place`], once Git agrees that it is one.
struct Tree {
    folder: PathBuf,
    git_dir: PathBuf,
}

pub(super) fn inspect(git: &Git, aim: &Aim) -> Result<Preview, Fault> {
    let mut preview = Preview {
        verdict: Verdict::Ready,
        branch: aim.branch().into(),
        now: None,
        place: None,
        change: None,
        skips_hook: false,
        files: vec![],
        file_count: 0,
    };
    preview.verdict = match judge(git, aim, &mut preview)? {
        Some(verdict) => verdict,
        None => Verdict::Ready,
    };
    Ok(preview)
}

/// None: nothing is in the way.
fn judge(git: &Git, aim: &Aim, preview: &mut Preview) -> Result<Option<Verdict>, Fault> {
    let blocked = |why| Ok(Some(Verdict::Blocked(why)));
    let root = Path::new(&aim.root);
    if !same_repository(git, aim) {
        return blocked(Blocked::RepositoryChanged);
    }
    let now = match target(git, Path::new(&aim.root), &aim.target)? {
        Target::Missing => return blocked(Blocked::TargetMissing),
        Target::Alias => return blocked(Blocked::TargetIsAlias),
        Target::At(now) => now,
    };
    preview.now = Some(now.clone());
    if !is_commit(git, root, &aim.candidate)? {
        return blocked(Blocked::CandidateMissing);
    }
    if contains(git, root, &now, &aim.candidate)? {
        return Ok(Some(Verdict::UpToDate));
    }
    if !contains(git, root, &aim.candidate, &now)? {
        return blocked(Blocked::NotFastForward);
    }
    if now != aim.expected {
        return blocked(Blocked::TargetMoved);
    }

    let paths = compare(git, root, &now, &aim.candidate)?;
    if !has_all(git, root, &paths.contents)? {
        return blocked(Blocked::CandidateMissing);
    }
    preview.change = Some(measure(git, root, &now, &aim.candidate)?);

    if moved_by_operation(aim)? {
        return blocked(Blocked::OperationInProgress);
    }
    let mut places = places(git, aim)?;
    let place = places.pop();
    if !places.is_empty() {
        return blocked(Blocked::CheckedOutTwice);
    }
    preview.place = place.clone();
    let tree = match place {
        None => None,
        Some(place) => match tree(git, aim, &place)? {
            Some(tree) => Some(tree),
            None => return blocked(Blocked::PlaceMissing),
        },
    };
    let folder = tree.as_ref().map_or(root, |tree| &*tree.folder);
    let (forbids, skips) = hooks(git, folder)?;
    if forbids {
        return blocked(Blocked::Hook);
    }
    // Without a folder only the branch moves, and nothing below can go wrong.
    let Some(tree) = tree else {
        return Ok(None);
    };
    preview.skips_hook = skips;
    if in_operation(&tree.git_dir) {
        return blocked(Blocked::OperationInProgress);
    }
    if exists(&tree.git_dir.join("index.lock")) {
        return blocked(Blocked::Locked);
    }
    if paths.submodule {
        return blocked(Blocked::Submodule);
    }
    if needs_filter(git, &tree.folder, &aim.candidate, &paths)? {
        return blocked(Blocked::Filter);
    }
    if one_name_twice(git, &tree.folder, &paths)? {
        return blocked(Blocked::SameName);
    }
    let mut found = |why, files: Vec<PathBuf>| {
        preview.file_count = files.len();
        preview.files = files;
        preview.files.truncate(FILES_MAX);
        (!preview.files.is_empty()).then_some(Verdict::Blocked(why))
    };
    let (git, filters) = &git.without_filters(&tree.folder)?;
    if *filters && let Some(verdict) = found(Blocked::Filter, unsure(git, &tree.folder)?) {
        return Ok(Some(verdict));
    }
    let status = git.read(&tree.folder, &STATUS)?;
    let dirty = entries(&status).filter_map(|entry| entry.get(3..));
    if let Some(verdict) = found(Blocked::Dirty, dirty.map(path).collect()) {
        return Ok(Some(verdict));
    }
    let overlooked = overlooked(git, &tree.folder, &paths)?;
    if let Some(verdict) = found(Blocked::Overlooked, overlooked) {
        return Ok(Some(verdict));
    }
    // Last, so that the write comes right behind it: Git itself overwrites ignored files.
    Ok(found(Blocked::InTheWay, in_the_way(&tree.folder, &paths)?))
}

/// What came of a delivery that was begun. `found` is for [`Outcome::Delivered`].
pub(super) fn read_back(git: &Git, aim: &Aim, found: bool) -> Outcome {
    look_back(git, aim, found).unwrap_or_else(|why| Outcome::Unknown { why })
}

impl From<Fault> for Unclear {
    fn from(_: Fault) -> Self {
        Self::Unreadable
    }
}

fn look_back(git: &Git, aim: &Aim, found: bool) -> Result<Outcome, Unclear> {
    let root = Path::new(&aim.root);
    if !same_repository(git, aim) {
        return Err(Unclear::RepositoryChanged);
    }
    let places = places(git, aim)?;
    let mut trees = vec![];
    for place in &places {
        trees.push(tree(git, aim, place)?);
    }
    if !unlocked(aim, trees.iter().flatten()) {
        return Err(Unclear::Locked);
    }
    let now = match target(git, Path::new(&aim.root), &aim.target)? {
        Target::At(now) => Some(now),
        Target::Alias => return Err(Unclear::TargetIsAlias),
        Target::Missing => None,
    };
    let delivered = match &now {
        Some(now) => {
            is_commit(git, root, &aim.candidate)? && contains(git, root, now, &aim.candidate)?
        }
        None => false,
    };
    let after = match &now {
        Some(now) if delivered => now,
        _ => &aim.candidate,
    };
    // In each folder, the first that isn't as it should be. There is hardly ever more than one.
    let mut folder = FolderNow::NotCheckedOut;
    for tree in &trees {
        folder = match tree {
            Some(tree) => folder_now(git, aim, tree, after)?,
            None => FolderNow::Missing,
        };
        if folder != FolderNow::Candidate {
            break;
        }
    }
    Ok(if delivered {
        Outcome::Delivered { folder, found }
    } else {
        let branch = match now {
            None => BranchNow::Missing,
            Some(now) if now == aim.expected => BranchNow::Expected,
            Some(_) => BranchNow::Elsewhere,
        };
        Outcome::NotDelivered { branch, folder }
    })
}

fn folder_now(git: &Git, aim: &Aim, tree: &Tree, after: &str) -> Result<FolderNow, Fault> {
    let (git, filters) = &git.without_filters(&tree.folder)?;
    if *filters && !unsure(git, &tree.folder)?.is_empty() {
        return Ok(FolderNow::Changed);
    }
    let status = git.read(&tree.folder, &STATUS)?;
    // The second letter compares the files with the index.
    if entries(&status).any(|entry| entry.get(1) != Some(&b' ')) {
        return Ok(FolderNow::Changed);
    }
    // Git fails for a commit that is gone, and that is no longer what the index can be compared to.
    let index_is = |commit: &str| {
        let compare = ["diff-index", "--cached", "--quiet", commit, "--"];
        let answer = git.ask(&tree.folder, &compare, &[])?;
        Ok(answer.code == Some(0))
    };
    if index_is(after)? {
        return Ok(FolderNow::Candidate);
    }
    if !index_is(&aim.expected)? || !is_commit(git, &tree.folder, &aim.candidate)? {
        return Ok(FolderNow::Changed);
    }
    // Git writes the files first and the index last. A new file from a write that broke off is
    // untracked, so the status doesn't tell.
    let paths = compare(git, &tree.folder, &aim.expected, &aim.candidate)?;
    Ok(if in_the_way(&tree.folder, &paths)?.is_empty() {
        FolderNow::Expected
    } else {
        FolderNow::Changed
    })
}

fn unlocked<'a>(aim: &Aim, trees: impl Iterator<Item = &'a Tree>) -> bool {
    let common = Path::new(&aim.common_dir);
    let mut locks = vec![
        common.join(format!("{}.lock", aim.target)),
        common.join("reftable/tables.list.lock"),
    ];
    for tree in trees {
        locks.extend(["index.lock", "HEAD.lock"].map(|lock| tree.git_dir.join(lock)));
    }
    (0..LOCK_LOOKS).any(|look| {
        if look > 0 {
            thread::sleep(LOCK_PAUSE);
        }
        !locks.iter().any(|lock| exists(lock))
    })
}

/// The path may be of another repository by now, or inside of one.
fn same_repository(git: &Git, aim: &Aim) -> bool {
    let root = Path::new(&aim.root);
    let question = [
        "rev-parse",
        "--path-format=absolute",
        "--git-common-dir",
        "--git-dir",
    ];
    let Ok(answer) = git.read(root, &question) else {
        return false;
    };
    let mut lines = answer.split(|b| *b == b'\n').map(path);
    let mut is_common = || {
        lines
            .next()
            .and_then(|it| fs::canonicalize(it).ok())
            .is_some_and(|it| it == Path::new(&aim.common_dir))
    };
    is_common() && is_common()
}

pub(crate) enum Target {
    Missing,
    Alias,
    At(String),
}

/// Where a branch is, named in full.
pub(crate) fn target(git: &Git, root: &Path, target: &str) -> Result<Target, Fault> {
    // This compares the name letter by letter. A lookup would find `main` for `Main` on a Mac.
    let format = "--format=%(refname)%00%(objectname)%00%(symref)";
    let answer = git.read(root, &["for-each-ref", format, target])?;
    let answer = String::from_utf8_lossy(&answer);
    for line in answer.lines() {
        if let [name, commit, alias] = line.split('\0').collect::<Vec<_>>()[..]
            && name == target
        {
            return Ok(if alias.is_empty() {
                Target::At(commit.into())
            } else {
                Target::Alias
            });
        }
    }
    Ok(Target::Missing)
}

pub(crate) fn is_commit(git: &Git, root: &Path, id: &str) -> Result<bool, Fault> {
    let answer = git
        .ask(root, &["cat-file", "--batch-check"], id.as_bytes())?
        .success()?;
    Ok(answer.starts_with(format!("{id} commit ").as_bytes()))
}

fn has_all(git: &Git, root: &Path, ids: &[u8]) -> Result<bool, Fault> {
    if ids.is_empty() {
        return Ok(true);
    }
    let question = ["cat-file", "--batch-check=%(objecttype)"];
    let answer = git.ask(root, &question, ids)?.success()?;
    let mut lines = answer.split(|b| *b == b'\n').filter(|it| !it.is_empty());
    Ok(lines.all(|line| line == b"blob"))
}

/// Whether `inner` is `outer` or comes before it.
pub(crate) fn contains(git: &Git, root: &Path, outer: &str, inner: &str) -> Result<bool, Fault> {
    git.yes(root, &["merge-base", "--is-ancestor", inner, outer])
}

const COMPARE: [&str; 6] = [
    "diff-tree",
    "-r",
    "-z",
    "--no-renames",
    "--no-ext-diff",
    "--no-textconv",
];

pub(crate) fn compare(git: &Git, folder: &Path, from: &str, to: &str) -> Result<Paths, Fault> {
    let question = [&COMPARE[..], &["--raw", "--no-abbrev", from, to]].concat();
    let answer = git.read(folder, &question)?;
    let mut paths = Paths::default();
    let mut entries = entries(&answer);
    while let Some(entry) = entries.next() {
        // Old mode, new mode, old id, new id and what happened.
        let words: Vec<_> = entry.split(|b| *b == b' ').collect();
        let ([old, new, _, id, what], Some(name)) = (&words[..], entries.next()) else {
            return Err(Fault);
        };
        let name = path(name);
        let submodule = *old == b":160000" || *new == b"160000";
        paths.submodule |= submodule;
        if !submodule && *what != b"D" {
            paths.contents.extend_from_slice(id);
            paths.contents.push(b'\n');
        }
        match *what {
            b"A" => paths.added.push(name),
            b"D" => _ = paths.removed.insert(name),
            _ => paths.kept.push(name),
        }
    }
    Ok(paths)
}

/// How much of what the candidate changed is still so at a later commit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Left {
    All,
    /// Some of its files are others by now.
    Part,
    /// Every one is again as it was in the base, so that the candidate was taken back.
    Nothing,
}

pub(crate) fn left(
    git: &Git,
    folder: &Path,
    base: &str,
    candidate: &str,
    now: &str,
) -> Result<Left, Fault> {
    let changed = |from, to| -> Result<HashSet<PathBuf>, Fault> {
        let paths = compare(git, folder, from, to)?;
        let names = paths.added.into_iter().chain(paths.kept);
        Ok(names.chain(paths.removed).collect())
    };
    let its = changed(base, candidate)?;
    Ok(if its.is_disjoint(&changed(base, now)?) {
        Left::Nothing
    } else if its.is_disjoint(&changed(candidate, now)?) {
        Left::All
    } else {
        Left::Part
    })
}

/// It reads the contents, so they have to be there.
fn measure(git: &Git, folder: &Path, from: &str, to: &str) -> Result<Change, Fault> {
    let range = format!("{from}..{to}");
    let commits = git.read(folder, &["rev-list", "--count", &range])?;
    let commits = String::from_utf8_lossy(&commits);
    let mut change = Change {
        commits: commits.trim().parse().map_err(|_| Fault)?,
        ..Change::default()
    };
    let question = [&COMPARE[..], &["--numstat", from, to]].concat();
    for entry in entries(&git.read(folder, &question)?) {
        let mut numbers = entry
            .split(|b| *b == b'\t')
            .map(|word| std::str::from_utf8(word).ok()?.parse::<u64>().ok());
        change.files += 1;
        // A binary file has none.
        match (numbers.next().flatten(), numbers.next().flatten()) {
            (Some(added), Some(removed)) => {
                change.added_lines += added;
                change.removed_lines += removed;
            }
            _ => change.binary_files += 1,
        }
    }
    Ok(change)
}

/// The folders that have the target checked out.
fn places(git: &Git, aim: &Aim) -> Result<Vec<Place>, Fault> {
    let question = ["worktree", "list", "--porcelain", "-z"];
    let answer = git.read(Path::new(&aim.root), &question)?;
    let branch = format!("branch {}", aim.target);
    let (mut places, mut folder, mut linked) = (vec![], None, false);
    for entry in answer.split(|b| *b == 0) {
        if let Some(name) = entry.strip_prefix(b"worktree ") {
            linked = folder.is_some();
            folder = Some(name);
        } else if entry == branch.as_bytes() {
            // Git only guesses the path of the main one.
            let folder = match folder {
                Some(name) if linked => String::from_utf8(name.to_vec()).map_err(|_| Fault)?,
                _ => aim.root.clone(),
            };
            places.push(Place { folder, linked });
        }
    }
    Ok(places)
}

/// None: the folder is gone, or something else is there.
fn tree(git: &Git, aim: &Aim, place: &Place) -> Result<Option<Tree>, Fault> {
    let Ok(folder) = fs::canonicalize(&place.folder) else {
        return Ok(None);
    };
    let question = [
        "rev-parse",
        "--path-format=absolute",
        "--show-toplevel",
        "--git-common-dir",
        "--git-dir",
    ];
    let answer = git.ask(&folder, &question, &[])?;
    if answer.code != Some(0) {
        return Ok(None);
    }
    let mut lines = answer.out.split(|b| *b == b'\n').map(path);
    let mut next = || fs::canonicalize(lines.next()?).ok();
    let (Some(top), Some(common), Some(git_dir)) = (next(), next(), next()) else {
        return Ok(None);
    };
    let is_it = top == folder && common == Path::new(&aim.common_dir);
    Ok(is_it.then_some(Tree { folder, git_dir }))
}

/// A rebase or bisect of the target. Its folder then has no branch checked out, so that the list of
/// worktrees doesn't show it.
fn moved_by_operation(aim: &Aim) -> Result<bool, Fault> {
    let common = PathBuf::from(&aim.common_dir);
    let mut git_dirs = vec![];
    match fs::read_dir(common.join("worktrees")) {
        Ok(entries) => {
            for entry in entries {
                git_dirs.push(entry.map_err(|_| Fault)?.path());
            }
        }
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(_) => return Err(Fault),
    }
    git_dirs.push(common);
    let files = [
        "rebase-merge/head-name",
        "rebase-merge/update-refs",
        "rebase-apply/head-name",
        "BISECT_START",
    ];
    Ok(git_dirs.iter().any(|git_dir| {
        files.iter().any(|file| {
            let names = fs::read_to_string(git_dir.join(file)).unwrap_or_default();
            names
                .lines()
                .any(|line| line == aim.target || line == aim.branch())
        })
    }))
}

fn in_operation(git_dir: &Path) -> bool {
    let signs = [
        "MERGE_HEAD",
        "CHERRY_PICK_HEAD",
        "REVERT_HEAD",
        "sequencer",
        "rebase-merge",
        "rebase-apply",
    ];
    signs.iter().any(|sign| exists(&git_dir.join(sign)))
}

/// Whether one can forbid the change, and whether another would only follow it.
fn hooks(git: &Git, folder: &Path) -> Result<(bool, bool), Fault> {
    let question = ["rev-parse", "--path-format=absolute", "--git-path", "hooks"];
    let answer = git.about_hooks(folder, &question)?.success()?;
    let hooks = path(answer.strip_suffix(b"\n").unwrap_or(&answer));
    let runs = |name| {
        fs::metadata(hooks.join(name))
            .is_ok_and(|hook| hook.is_file() && hook.permissions().mode() & 0o111 != 0)
    };
    // A newer Git also takes them from its settings, where `core.hooksPath` doesn't stop them.
    let question = ["config", "-z", "--get-regexp", r"^hook\..*\.event$"];
    let answer = git.about_hooks(folder, &question)?;
    let set = match answer.code {
        Some(0) => entries(&answer.out).any(|entry| {
            [&b"\nreference-transaction"[..], b"\npost-index-change"]
                .iter()
                .any(|event| entry.ends_with(event))
        }),
        Some(1) => false,
        _ => return Err(Fault),
    };
    let skips = runs("post-merge") || runs("post-index-change");
    Ok((set || runs("reference-transaction"), skips))
}

/// Whether a file that is in `to` and not the same before it is to go through a filter.
pub(crate) fn needs_filter(
    git: &Git,
    folder: &Path,
    to: &str,
    paths: &Paths,
) -> Result<bool, Fault> {
    let mut names = vec![];
    for name in paths.added.iter().chain(&paths.kept) {
        names.extend_from_slice(name.as_os_str().as_bytes());
        names.push(0);
    }
    // The candidate brings its own `.gitattributes`. The folder can have one that isn't tracked.
    let source = format!("--source={to}");
    Ok(!filtered(git, folder, &[&source], &names)?.is_empty()
        || !filtered(git, folder, &[], &names)?.is_empty())
}

/// Those of the files, each name with a NUL behind it, that are to go through a filter.
pub(crate) fn filtered(
    git: &Git,
    folder: &Path,
    options: &[&str],
    names: &[u8],
) -> Result<Vec<PathBuf>, Fault> {
    let plain = |value: &[u8]| value == b"unspecified" || value == b"unset";
    let mut all = attribute(git, folder, options, "filter", names)?;
    all.retain(|(_, value)| !plain(value));
    Ok(all.into_iter().map(|(name, _)| name).collect())
}

/// What an attribute is for each of the files, whose names are as for [`filtered`].
pub(crate) fn attribute(
    git: &Git,
    folder: &Path,
    options: &[&str],
    what: &str,
    names: &[u8],
) -> Result<Vec<(PathBuf, Vec<u8>)>, Fault> {
    if names.is_empty() {
        return Ok(vec![]);
    }
    let question = [&["check-attr"], options, &["-z", "--stdin", what]].concat();
    let answer = git.ask(folder, &question, names)?.success()?;
    // Path, attribute and value. The value can be empty.
    let words: Vec<_> = answer.split(|b| *b == 0).collect();
    let (answers, _) = words.as_chunks::<3>();
    let answers = answers.iter();
    Ok(answers
        .map(|[name, _, value]| (path(name), value.to_vec()))
        .collect())
}

/// Tracked files that only a filter could compare: Git can't tell from their size and times that
/// they are as it wrote them. A `git status` of the user settles that. `git` runs no filter.
pub(super) fn unsure(git: &Git, folder: &Path) -> Result<Vec<PathBuf>, Fault> {
    let mut files = filtered(git, folder, &[], &git.read(folder, &["ls-files", "-z"])?)?;
    if files.is_empty() {
        return Ok(files);
    }
    let answer = touched(git, folder)?;
    let touched: HashSet<_> = entries(&answer).map(path).collect();
    // For a file as new as the index it does, because the times don't tell then.
    let question = ["rev-parse", "--path-format=absolute", "--git-path", "index"];
    let index = git.read(folder, &question)?;
    let index = path(index.strip_suffix(b"\n").unwrap_or(&index));
    let written = fs::metadata(index).map_err(|_| Fault)?.mtime();
    files.retain(|name| {
        touched.contains(name)
            || fs::symlink_metadata(folder.join(name)).is_ok_and(|file| file.mtime() >= written)
    });
    Ok(files)
}

/// Tracked files with another size or other times than Git knows, each with a NUL behind it. This
/// doesn't look into them.
fn touched(git: &Git, folder: &Path) -> Result<Vec<u8>, Fault> {
    let question = ["diff-files", "-z", "--name-only", "--ignore-submodules=all"];
    git.read(folder, &question)
}

/// Those of them that Git can compare without a filter. The others have to stay in doubt.
pub(super) fn only_touched(git: &Git, folder: &Path) -> Result<Vec<u8>, Fault> {
    let names = touched(git, folder)?;
    let filtered: HashSet<_> = filtered(git, folder, &[], &names)?.into_iter().collect();
    let plain = entries(&names).filter(|name| !filtered.contains(&path(name)));
    Ok(plain.flat_map(|name| [name, b"\0"].concat()).collect())
}

/// Whether two names that differ only by case are one on the disk of this repository.
fn ignores_case(git: &Git, folder: &Path) -> Result<bool, Fault> {
    let question = ["config", "--type=bool", "core.ignorecase"];
    Ok(git.ask(folder, &question, &[])?.out == b"true\n")
}

/// The files of `after` that would share their place on this disk with another one, and don't in
/// `before`.
pub(crate) fn sharing_a_name(
    git: &Git,
    folder: &Path,
    before: &str,
    after: &str,
) -> Result<Vec<PathBuf>, Fault> {
    if !ignores_case(git, folder)? {
        return Ok(vec![]);
    }
    let shared = |tree| -> Result<HashSet<PathBuf>, Fault> {
        let names = git.read(folder, &["ls-tree", "-r", "-z", "--name-only", tree])?;
        let mut files: HashMap<String, Vec<PathBuf>> = HashMap::new();
        for name in entries(&names).map(path) {
            files.entry(folded(&name)).or_default().push(name);
        }
        let mut shared = HashSet::new();
        for (name, same) in &files {
            if same.len() > 1 {
                shared.extend(same.iter().cloned());
            }
            // A file `Foo` and a folder `foo`.
            for above in Path::new(name).ancestors().skip(1) {
                let files = above.to_str().and_then(|above| files.get(above));
                shared.extend(files.into_iter().flatten().cloned());
            }
        }
        Ok(shared)
    };
    let known = shared(before)?;
    let mut new: Vec<_> = shared(after)?.difference(&known).cloned().collect();
    new.sort();
    Ok(new)
}

fn one_name_twice(git: &Git, folder: &Path, paths: &Paths) -> Result<bool, Fault> {
    if !ignores_case(git, folder)? {
        return Ok(false);
    }
    let mut files = HashSet::new();
    if !paths.added.iter().all(|name| files.insert(folded(name))) {
        return Ok(true);
    }
    // A file `Foo` and a folder `foo`.
    let mut folders = paths.added.iter().flat_map(|name| name.ancestors().skip(1));
    Ok(folders.any(|name| files.contains(&folded(name))))
}

/// Changed files with a mark for Git not to look at them, as far as they are on the disk.
fn overlooked(git: &Git, folder: &Path, paths: &Paths) -> Result<Vec<PathBuf>, Fault> {
    let changed: HashSet<_> = paths.kept.iter().chain(&paths.removed).collect();
    let mut marked = marked(git, folder)?;
    marked.retain(|name| changed.contains(name));
    Ok(marked)
}

/// All such files.
pub(super) fn marked(git: &Git, folder: &Path) -> Result<Vec<PathBuf>, Fault> {
    let answer = git.read(folder, &["ls-files", "-v", "-z"])?;
    Ok(entries(&answer)
        .filter_map(|entry| match entry {
            [mark, b' ', name @ ..] if *mark == b'S' || mark.is_ascii_lowercase() => {
                Some(path(name))
            }
            _ => None,
        })
        .filter(|name| exists(&folder.join(name)))
        .collect())
}

/// What is at the place of a file that the candidate adds, without being a file that it removes.
fn in_the_way(folder: &Path, paths: &Paths) -> Result<Vec<PathBuf>, Fault> {
    let mut by_name: HashMap<String, Vec<&PathBuf>> = HashMap::new();
    for name in &paths.removed {
        by_name.entry(folded(name)).or_default().push(name);
    }
    // On most Macs the old and the new name of a file can differ only by case and be one file.
    let goes = |name: &Path, found: &Metadata| {
        paths.removed.contains(name)
            || by_name.get(&folded(name)).into_iter().flatten().any(|old| {
                fs::symlink_metadata(folder.join(old))
                    .is_ok_and(|old| (old.dev(), old.ino()) == (found.dev(), found.ino()))
            })
    };
    let mut files = vec![];
    // Many files can be behind the same one.
    let mut seen = HashSet::new();
    for added in &paths.added {
        let mut above: Vec<_> = added
            .ancestors()
            .filter(|it| *it != Path::new(""))
            .collect();
        while let Some(name) = above.pop() {
            let Some(found) = look(&folder.join(name))? else {
                break;
            };
            if !found.is_dir() {
                if !goes(name, &found) && seen.insert(name.to_owned()) {
                    files.push(name.to_owned());
                }
                break;
            }
            if above.is_empty() {
                // The file is to replace a whole folder.
                files.extend(first_that_stays(folder, name, &goes)?);
            }
        }
    }
    Ok(files)
}

fn first_that_stays(
    folder: &Path,
    name: &Path,
    goes: &impl Fn(&Path, &Metadata) -> bool,
) -> Result<Option<PathBuf>, Fault> {
    for entry in fs::read_dir(folder.join(name)).map_err(|_| Fault)? {
        let name = name.join(entry.map_err(|_| Fault)?.file_name());
        let Some(found) = look(&folder.join(&name))? else {
            continue;
        };
        if found.is_dir() {
            if let Some(stays) = first_that_stays(folder, &name, goes)? {
                return Ok(Some(stays));
            }
        } else if !goes(&name, &found) {
            return Ok(Some(name));
        }
    }
    Ok(None)
}

/// None: nothing is there. A path that can't be looked at is not nothing.
fn look(path: &Path) -> Result<Option<Metadata>, Fault> {
    match fs::symlink_metadata(path) {
        Ok(found) => Ok(Some(found)),
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            Ok(None)
        }
        Err(_) => Err(Fault),
    }
}

pub(super) fn exists(path: &Path) -> bool {
    !matches!(look(path), Ok(None))
}

fn folded(name: &Path) -> String {
    name.to_string_lossy().to_lowercase()
}

/// The parts of an output that ends each one with a NUL.
pub(crate) fn entries(answer: &[u8]) -> impl Iterator<Item = &[u8]> {
    answer.split(|b| *b == 0).filter(|entry| !entry.is_empty())
}

pub(crate) fn path(name: &[u8]) -> PathBuf {
    OsStr::from_bytes(name).into()
}
