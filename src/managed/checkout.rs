//! Git sees an isolated index when collecting evidence, never the user's staging area.
use super::controller::{Run, error};
use crate::tasks::TaskError;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn git(dir: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.current_dir(dir)
        .stdin(Stdio::null())
        .env("GIT_TERMINAL_PROMPT", "0");
    for key in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
        "GIT_OBJECT_DIRECTORY",
    ] {
        cmd.env_remove(key);
    }
    cmd
}

fn checked(cmd: &mut Command) -> Result<Vec<u8>, TaskError> {
    let Output {
        status,
        stdout,
        stderr,
    } = cmd.output().map_err(error)?;
    if !status.success() {
        return Err(error(
            String::from_utf8_lossy(&stderr)
                .chars()
                .take(500)
                .collect::<String>(),
        ));
    }
    Ok(stdout)
}

fn location(dir: &Path, ref_name: &str) -> Result<PathBuf, TaskError> {
    let bytes = checked(git(dir).args(["rev-parse", "--path-format=absolute", ref_name]))?;
    Path::new(String::from_utf8(bytes).map_err(error)?.trim_end())
        .canonicalize()
        .map_err(error)
}

pub(super) fn verify(run: &Run) -> Result<(), TaskError> {
    let dir = Path::new(&run.report.checkout);
    if dir.canonicalize().map_err(error)? != dir
        || location(dir, "--show-toplevel")? != dir
        || location(dir, "--git-common-dir")? != Path::new(&run.common)
        || location(dir, "--git-dir")? != run.git_dir
    {
        return Err(TaskError::BindingChanged);
    }
    Ok(())
}

pub(super) fn idle(dir: &Path) -> Result<(), TaskError> {
    // A result can precede the last worker process exiting, including grandchildren.
    let out = checked(Command::new("/usr/sbin/lsof").args(["-nP", "-w", "-d", "cwd", "-F", "pn"]))?;
    let mut pid = "";
    let text = String::from_utf8_lossy(&out);
    for line in text.lines() {
        if let Some(n) = line.strip_prefix('p') {
            pid = n
        }
        if let Some(cwd) = line.strip_prefix('n')
            && Path::new(cwd).starts_with(dir)
        {
            return Err(error(format!(
                "The working copy is still used by process {pid}."
            )));
        }
    }
    if pid.is_empty() {
        return Err(error("Could not check processes in this working copy."));
    }
    Ok(())
}

pub(super) fn create(root: &str, run: &Run) -> Result<PathBuf, TaskError> {
    let origin = Path::new(root);
    let dir = Path::new(&run.report.checkout);
    if location(origin, "--git-common-dir")? != Path::new(&run.common) {
        return Err(TaskError::BindingChanged);
    }
    let object = format!("{}^{{commit}}", run.report.base);
    checked(git(origin).args(["cat-file", "-e", &object]))
        .map_err(|_| error("Fetch the GitHub target in the selected repository first."))?;
    let parent = dir.parent().ok_or(TaskError::NoRepository)?;
    std::fs::create_dir_all(parent).map_err(error)?;
    if parent.canonicalize().map_err(error)? != parent || dir.try_exists().map_err(error)? {
        return Err(error(
            "The working copy destination is already in use or has moved.",
        ));
    }
    checked(
        git(origin)
            .args(["worktree", "add", "--detach"])
            .arg(dir)
            .arg(&run.report.base),
    )?;
    let mut bound = run.clone();
    bound.git_dir = location(dir, "--git-dir")?;
    verify(&bound)?;
    idle(dir)?;
    Ok(bound.git_dir)
}

pub(super) fn changes(run: &Run) -> Result<(String, String, bool), TaskError> {
    verify(run)?;
    let dir = Path::new(&run.report.checkout);
    idle(dir)?;
    let temp = tempfile::tempdir().map_err(error)?;
    let isolated = || {
        let mut cmd = git(dir);
        cmd.env("GIT_INDEX_FILE", temp.path().join("index"));
        cmd
    };
    let base = &run.report.base;
    checked(isolated().args(["read-tree", base]))?;
    // Include new files and deletions without staging anything in either checkout.
    checked(isolated().args(["add", "-N", "--all", "--", "."]))?;
    let diff = || {
        let mut cmd = isolated();
        cmd.args([
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            base,
        ]);
        cmd
    };
    let mut bytes = checked(diff().args(["--stat", "--patch", "--find-renames", "--"]))?;
    let output = diff().args(["--check", "--"]).output().map_err(error)?;
    if !output.status.success() && output.stdout.is_empty() {
        return Err(error(String::from_utf8_lossy(&output.stderr)));
    }
    let mut check = if output.status.success() {
        "git diff --check ✓".to_owned()
    } else {
        format!(
            "git diff --check ✗\n{}",
            String::from_utf8_lossy(&output.stdout)
                .chars()
                .take(2048)
                .collect::<String>()
        )
    };
    let changed = !bytes.is_empty();
    if !changed {
        check.push_str(" · No file changes");
    }
    // Reconstruct the candidate against an independent base index. A valid
    // whitespace check alone cannot establish that the patch can be applied.
    let patch = checked(diff().args(["--binary", "--full-index", "--"]))?;
    let digest = crate::board::sha256_hex(&patch);
    let mut applies = false;
    if changed {
        let file = temp.path().join("changes.patch");
        std::fs::write(&file, &patch).map_err(error)?;
        checked(isolated().args(["read-tree", base]))?;
        let result = isolated()
            .args(["apply", "--cached", "--check", "--whitespace=nowarn"])
            .arg(file)
            .output()
            .map_err(error)?;
        applies = result.status.success();
        if applies {
            check.push_str("\ngit apply --cached --check ✓");
        } else {
            check.push_str(&format!(
                "\ngit apply --cached --check ✗ {}",
                String::from_utf8_lossy(&result.stderr)
                    .chars()
                    .take(1200)
                    .collect::<String>()
            ));
        }
    }
    check.push_str(&format!(
        "\nBase {base} · patch {digest}\nProject tests not verified"
    ));
    if bytes.len() > 128 * 1024 {
        bytes.truncate(128 * 1024);
        bytes.extend_from_slice(
            b"\n[Diff truncated at 128 KiB. Open the working copy for the full change.]",
        );
    }
    Ok((
        String::from_utf8_lossy(&bytes).into_owned(),
        check,
        output.status.success() && applies,
    ))
}
