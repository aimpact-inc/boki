//! The working copies that Boki makes. No filter, no hook and no `git` of the repository runs here:
//! an agent can have written any of them.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::controller::Run;
use crate::command::{Answer, Fault, Git, Tools, run, working_in};
use crate::delivery::inspect::{Target, contains, is_commit, target};
use crate::git::WorktreeIdentity;
use crate::tasks::{Project, TaskError};

/// For writing or reading all files of a large project.
const FILES_WITHIN: Duration = Duration::from_secs(600);

impl From<Fault> for TaskError {
    fn from(_: Fault) -> Self {
        Self::Refused("Git gave no usable answer. Try again.")
    }
}

/// For the project, also inside of the copy at `copy`.
pub(super) fn git(tools: &Tools, project: &Project, copy: Option<&Path>) -> Result<Git, TaskError> {
    let copy_name = copy.and_then(Path::to_str);
    let more: Vec<_> = copy_name.into_iter().collect();
    let git = tools.outside(&project.root, &project.common_dir, &more)?;
    let folder = copy.unwrap_or(Path::new(&project.root));
    Ok(git.without_filters(folder)?.0)
}

/// For a command that writes, or goes through all files.
pub(super) fn work(
    git: &Git,
    folder: &Path,
    arguments: &[&str],
    variables: &[(&str, &OsStr)],
    input: &[u8],
) -> Result<Answer, Fault> {
    let mut command = git.command(folder);
    command
        // The settings of the user may leave out some of the files.
        .args(["-c", "core.sparseCheckout=false"])
        .args(arguments)
        .envs(variables.iter().copied());
    run(command, input, FILES_WITHIN, "TERM")
}

pub(super) fn location(git: &Git, folder: &Path, what: &str) -> Result<PathBuf, TaskError> {
    let answer = git.read(folder, &["rev-parse", "--path-format=absolute", what])?;
    let path = String::from_utf8(answer).map_err(|_| Fault)?;
    let path = Path::new(path.trim_end()).canonicalize();
    path.map_err(|_| TaskError::BindingChanged)
}

/// Git can reuse both a removed worktree's name and the path of its private directory.
pub(super) fn original(run: &Run) -> Result<&Path, TaskError> {
    let dir = Path::new(&run.report.checkout);
    run.owner
        .as_ref()
        .filter(|owner| owner.matches(dir))
        .map(|_| dir)
        .ok_or(TaskError::BindingChanged)
}

/// Whether the copy is still the one that Boki made for this run.
pub(super) fn verify(git: &Git, run: &Run) -> Result<(), TaskError> {
    let dir = original(run)?;
    if location(git, dir, "--show-toplevel")? != dir
        || location(git, dir, "--git-common-dir")? != Path::new(&run.common)
        || location(git, dir, "--git-dir")? != run.git_dir
    {
        return Err(TaskError::BindingChanged);
    }
    Ok(())
}

/// A result can come before the last process has ended, also one that the agent only started.
pub(super) fn idle(dir: &Path) -> Result<(), TaskError> {
    match working_in(dir)?.first() {
        None => Ok(()),
        Some(process) => Err(TaskError::Execution(format!(
            "The working copy is still used by process {process}."
        ))),
    }
}

/// A new copy with the files of `commit`, its private Git directory and their identities.
pub(super) fn open(
    tools: &Tools,
    project: &Project,
    dir: &Path,
    commit: &str,
) -> Result<(PathBuf, WorktreeIdentity), TaskError> {
    let root = Path::new(&project.root);
    let main = git(tools, project, None)?;
    if location(&main, root, "--git-common-dir")? != Path::new(&project.common_dir) {
        return Err(TaskError::BindingChanged);
    }
    let moved = TaskError::Refused("The working copy destination is already in use or has moved.");
    let parent = dir.parent().ok_or(TaskError::NoRepository)?;
    std::fs::create_dir_all(parent).map_err(|e| TaskError::Execution(e.to_string()))?;
    if parent.canonicalize().ok().as_deref() != Some(parent) {
        return Err(moved);
    }
    // Git accepts an empty directory. Keep it open so a move during registration
    // cannot pass a replacement off as the copy we made, even by reusing its inode.
    std::fs::create_dir(dir).map_err(|_| moved)?;
    let created = std::fs::File::open(dir).map_err(|_| TaskError::BindingChanged)?;
    let name = dir.to_str().ok_or(TaskError::NoRepository)?;
    let add = ["worktree", "add", "--no-checkout", "--detach", name, commit];
    work(&main, root, &add, &[], &[])?.success()?;
    let (admin, owner) = WorktreeIdentity::linked(dir).ok_or(TaskError::BindingChanged)?;
    if !owner.was_created_in(&created) {
        return Err(TaskError::BindingChanged);
    }
    // Settings can be for this copy alone, so only now is it known which programs to leave out.
    let own = git(tools, project, Some(dir))?;
    if location(&own, dir, "--git-common-dir")? != Path::new(&project.common_dir)
        || location(&own, dir, "--git-dir")? != admin
        || !owner.matches(dir)
    {
        return Err(TaskError::BindingChanged);
    }
    work(&own, dir, &["reset", "--hard", "--quiet"], &[], &[])?.success()?;
    if !owner.matches(dir) {
        return Err(TaskError::BindingChanged);
    }
    Ok((admin, owner))
}

/// Where the work on a task begins: at the local branch that it goes into, or else where GitHub is.
pub(super) fn base(
    git: &Git,
    project: &Project,
    delivery: Option<&str>,
    github: &str,
) -> Result<String, TaskError> {
    let root = Path::new(&project.root);
    let refused = |why| Err(TaskError::Refused(why));
    let is_here = is_commit(git, root, github)?;
    let Some(branch) = delivery else {
        return if is_here {
            Ok(github.to_owned())
        } else {
            refused("Fetch the GitHub target in the selected repository first.")
        };
    };
    let local = match target(git, root, &format!("refs/heads/{branch}"))? {
        Target::At(commit) => commit,
        Target::Missing => return refused("The delivery branch isn’t in the local repository."),
        Target::Alias => {
            return refused("The delivery branch only points to another one. Choose that one.");
        }
    };
    if !is_here || contains(git, root, github, &local)? && github != local {
        return refused("The local delivery branch is behind GitHub. Update it first.");
    }
    if !contains(git, root, &local, github)? {
        return refused(
            "The local delivery branch and GitHub went different ways. Join them first.",
        );
    }
    Ok(local)
}

/// Where the local branch is now, for judging what goes into it. None: it can't be told.
pub(super) fn tip(git: &Git, project: &Project, branch: &str) -> Option<String> {
    let root = Path::new(&project.root);
    match target(git, root, &format!("refs/heads/{branch}")) {
        Ok(Target::At(commit)) => Some(commit),
        _ => None,
    }
}
