//! Runs the checks of a project on a version, one at a time, in a fresh copy that is gone afterwards.
//!
//! Boki owns the processes itself. `hc` would keep the output only as lines of a terminal, can't take
//! its own environment away from a program, and leaves what detached itself running when it ends one.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use byok_platform::login_shell;
use byok_platform::process_tree::ProcessTrees;
use byok_platform::shell::bash;
use byok_store::runs::{Place, RunStore as _, write_rows};
use serde::{Deserialize, Serialize};

use super::Checking;
use super::controller::{Controller, blocking, error};
use super::judge::now;
use super::{candidate, checkout};
use crate::command::{Git, Tools, is_ours, working_in};
use crate::rows::{json_change, keys};
use crate::tasks::{
    Basis, By, Check, Evidence, Fact, HostStep, Missing, Opinion, Outcome, Project, RECORD_FULL,
    Step, TaskError, decide,
};

const AREA: &str = "boki.check_run";
const OPEN: &str = "open";
const FORMAT: u32 = 1;

const SHELL_WITHIN: Duration = Duration::from_secs(20);
const LOOK_EVERY: Duration = Duration::from_millis(100);
/// For the helpers of a check that ends well to end by themselves.
const GRACE: Duration = Duration::from_secs(2);
const END_WITHIN: Duration = Duration::from_secs(10);
/// Of the output, from its start and from its end.
const HEAD_MAX: usize = 4 << 20;
const TAIL_MAX: usize = 1 << 20;
/// Of its end, for a person.
const SHOWN_MAX: u64 = 32 * 1024;
const OUTPUT: &str = "check-output";

pub(crate) type Environment = BTreeMap<OsString, OsString>;

/// Stored before the check begins, so that a crash can't lose it or start it twice.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Started {
    format: u32,
    /// Of the evidence, too.
    request: String,
    task: String,
    candidate: String,
    commit: String,
    check: Check,
    copy: PathBuf,
    /// None until the detached checkout was created and its identity committed.
    owner: Option<CheckCopy>,
    output: PathBuf,
    at: u64,
    #[serde(skip)]
    version: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct CheckCopy {
    git_dir: PathBuf,
    directory: (u64, u64),
    admin: (u64, u64),
}

impl CheckCopy {
    fn identify(copy: &Path, git_dir: PathBuf) -> Option<Self> {
        let identity = |path: &Path| {
            let meta = fs::symlink_metadata(path).ok()?;
            (meta.is_dir() && path.canonicalize().ok()? == path).then_some((meta.dev(), meta.ino()))
        };
        Some(Self {
            directory: identity(copy)?,
            admin: identity(&git_dir)?,
            git_dir,
        })
    }
}

struct Ended {
    outcome: Outcome,
    limits: Vec<String>,
}

pub(super) struct Runner {
    /// In place of the one of the login shell.
    environment: Option<Environment>,
    root: PathBuf,
    now: Arc<Mutex<Option<Now>>>,
    /// The task whose last result could not be kept, and why.
    unkept: Mutex<Option<(String, String)>>,
    closed: AtomicBool,
}

struct Now {
    task: String,
    /// None: between two checks.
    checking: Option<(String, Checking)>,
    stop: Arc<AtomicBool>,
}

/// The one place for a check.
struct Turn(Arc<Mutex<Option<Now>>>);

impl Drop for Turn {
    fn drop(&mut self) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }
}

impl Runner {
    pub fn new(root: &Path, environment: Option<Environment>) -> Self {
        Self {
            environment,
            root: root.to_owned(),
            now: Arc::default(),
            unkept: Mutex::default(),
            closed: AtomicBool::new(false),
        }
    }

    fn with<T>(&self, read: impl FnOnce(&mut Option<Now>) -> T) -> T {
        read(&mut self.now.lock().unwrap_or_else(PoisonError::into_inner))
    }

    fn enter(&self, task: &str) -> Option<(Turn, Arc<AtomicBool>)> {
        self.with(|now| {
            if now.is_some() || self.closed.load(Ordering::SeqCst) {
                return None;
            }
            self.lose(None);
            let stop = Arc::new(AtomicBool::new(false));
            *now = Some(Now {
                task: task.to_owned(),
                checking: None,
                stop: stop.clone(),
            });
            Some((Turn(self.now.clone()), stop))
        })
    }

    pub fn checking(&self, task: &str) -> Option<Checking> {
        self.with(|now| {
            let now = now.as_ref().filter(|now| now.task == task)?;
            now.checking.as_ref().map(|(_, checking)| checking.clone())
        })
    }

    fn lose(&self, unkept: Option<(String, String)>) {
        *self.unkept.lock().unwrap_or_else(PoisonError::into_inner) = unkept;
    }

    pub fn unkept(&self, task: &str) -> Option<String> {
        let unkept = self.unkept.lock().unwrap_or_else(PoisonError::into_inner);
        let (_, why) = unkept.as_ref().filter(|(of, _)| of == task)?;
        Some(why.clone())
    }

    pub fn stop(&self, task: &str) {
        self.with(|now| {
            if let Some(now) = now.as_ref().filter(|now| now.task == task) {
                now.stop.store(true, Ordering::SeqCst);
            }
        });
    }

    fn trees(&self) -> PathBuf {
        self.root.join("check-processes")
    }
}

impl Controller {
    /// Those that began and have no result, as far as this Boki can read them.
    pub(super) async fn open_checks(&self) -> Result<Vec<Started>, TaskError> {
        let mut open = vec![];
        for key in keys(&*self.db, &self.tenant, AREA, OPEN, "").await? {
            match self.started(&key).await {
                Ok(started) => open.push(started),
                Err(TaskError::NeedsNewerBoki) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(open)
    }

    async fn started(&self, key: &str) -> Result<Started, TaskError> {
        let row = self.db.load_row(&self.tenant, AREA, key).await?;
        let row = row.ok_or(TaskError::Stale)?;
        let started: Started =
            serde_json::from_str(&row.value).map_err(|_| TaskError::NeedsNewerBoki)?;
        if started.format != FORMAT {
            return Err(TaskError::NeedsNewerBoki);
        }
        Ok(Started {
            version: Some(row.revision),
            ..started
        })
    }

    async fn save_check(&self, started: &mut Started, open: bool) -> Result<(), TaskError> {
        let place = Place {
            index: OPEN.into(),
            group: String::new(),
            at: started.at,
        };
        let places = open.then_some(place).into_iter().collect();
        let change = json_change(
            AREA,
            started.request.clone(),
            started.version,
            started,
            places,
        )?;
        write_rows(&*self.db, &self.tenant, vec![], vec![change]).await?;
        started.version = Some(started.version.unwrap_or(0) + 1);
        Ok(())
    }

    /// Returns once the first one is on record. The gate is free while they run.
    pub(super) async fn run_checks(
        self: &Arc<Self>,
        task: &str,
        candidate: &str,
    ) -> Result<(), TaskError> {
        self.tasks.verified_task(task).await?;
        let busy = TaskError::Refused("Another check is still running.");
        let Some((turn, stop)) = self.checks.enter(task) else {
            return Err(busy);
        };
        // This process runs none, so what is open was never put on record.
        self.recover_checks().await?;
        let mut done = vec![];
        let Some((basis, started)) = self.begin(task, candidate, &mut done).await? else {
            return Err(TaskError::Refused("This can’t be done with this task now."));
        };
        let this = self.clone();
        tokio::spawn(async move {
            let _turn = turn;
            let mut next = Some((basis, started));
            while let Some((basis, mut started)) = next.take() {
                let ended = this.run_one(&basis.project, &mut started, &stop).await;
                if let Err(why) = this.end_check(&mut started, ended).await {
                    let unkept = (started.task.clone(), why.to_string());
                    this.checks.lose(Some(unkept));
                    return;
                }
                if stop.load(Ordering::SeqCst)
                    || this.tasks.verified_task(&started.task).await.is_err()
                {
                    return;
                }
                let begun = this.begin(&started.task, &started.candidate, &mut done);
                next = begun.await.ok().flatten();
            }
        });
        Ok(())
    }

    /// The next check of this version that is missing and not in `done`. None: there is none, or the
    /// version is not to be checked any more.
    async fn begin(
        &self,
        task: &str,
        candidate: &str,
        done: &mut Vec<String>,
    ) -> Result<Option<(Basis, Started)>, TaskError> {
        let _guard = self.gate.lock().await;
        let basis = self.tasks.basis(task).await?;
        let verdict = decide(&basis.record, &self.facts(&basis).await?);
        let Some(version) = verdict.candidate.as_ref().filter(|it| it.id == candidate) else {
            return Err(TaskError::Stale);
        };
        if !verdict.allows(Step::RunChecks) {
            return Ok(None);
        }
        let mut missing = verdict.missing.iter().filter_map(|missing| match missing {
            Missing::Check { check, .. } if !done.contains(check) => Some(check),
            _ => None,
        });
        let rules = basis.rules.get();
        let check = missing.next().and_then(|name| {
            let mut checks = rules?.checks.iter();
            checks.find(|check| check.name == *name)
        });
        let Some(check) = check.cloned() else {
            return Ok(None);
        };
        done.push(check.name.clone());
        let mut token = [0u8; 16];
        getrandom::fill(&mut token).map_err(error)?;
        let request = format!("check-{:032x}", u128::from_le_bytes(token));
        let root = self.root.canonicalize().map_err(error)?;
        let mut started = Started {
            format: FORMAT,
            task: task.to_owned(),
            candidate: candidate.to_owned(),
            commit: version.commit.clone(),
            copy: root.join("worktrees").join(&request),
            owner: None,
            output: root.join(OUTPUT).join(format!("{request}.log")),
            at: now(),
            check,
            request,
            version: None,
        };
        // Before the row, which is taken for one of a crash unless it is known here.
        self.checks.with(|now| {
            if let Some(now) = now {
                let checking = Checking {
                    candidate: started.candidate.clone(),
                    check: started.check.name.clone(),
                    since: started.at,
                };
                now.checking = Some((started.request.clone(), checking));
            }
        });
        self.save_check(&mut started, true).await?;
        Ok(Some((basis, started)))
    }

    async fn run_one(
        &self,
        project: &Project,
        started: &mut Started,
        stop: &Arc<AtomicBool>,
    ) -> Ended {
        let (tools, repo, copy, commit) = (
            self.tools(),
            project.clone(),
            started.copy.clone(),
            started.commit.clone(),
        );
        let opened = blocking(move || {
            let admin = checkout::open(&tools, &repo, &copy, &commit)?;
            CheckCopy::identify(&copy, admin).ok_or(TaskError::BindingChanged)
        })
        .await;
        let Ok(owner) = opened else {
            let mut ended = Ended::unfinished("There was no copy to run it in.");
            // Git can fail after it has made a part of it.
            if fs::symlink_metadata(&started.copy).is_ok() {
                ended.limits.push(kept(&started.copy));
            }
            return ended;
        };
        started.owner = Some(owner);
        if self.save_check(started, true).await.is_err() {
            return Ended::unfinished(&kept(&started.copy));
        }
        let (tools, project, started) = (self.tools(), project.clone(), started.clone());
        let (trees, stop) = (self.checks.trees(), stop.clone());
        let environment = self.checks.environment.clone();
        let ran = blocking(move || Ok(run(&tools, &project, &started, &trees, environment, &stop)));
        ran.await
            .unwrap_or_else(|_| Ended::unfinished("Boki failed while it ran."))
    }

    /// The result first, because only the row leads back to it.
    async fn end_check(&self, started: &mut Started, ended: Ended) -> Result<(), TaskError> {
        let basis = self.tasks.basis(&started.task).await?;
        let mut entries = basis.record.entries.iter();
        if !entries.any(|filed| filed.request == started.request) {
            let at = now();
            let evidence = Evidence {
                candidate: started.candidate.clone(),
                fact: Fact::Check {
                    check: started.check.name.clone(),
                    definition: started.check.definition(),
                    outcome: ended.outcome,
                },
                by: By::Boki,
                covers: started.check.command.clone(),
                limits: ended.limits.join("\n"),
                at,
                artifact: started.output.to_string_lossy().into_owned(),
            };
            let facts = basis.facts(None, at)?;
            let evidence = HostStep::Report(evidence);
            let store = self.tasks.evidence();
            match store.host(&started.request, evidence, &facts).await {
                // Without room the check stays missing, and the verdict says why.
                Ok(_) | Err(TaskError::Refused(RECORD_FULL)) => {}
                Err(error @ (TaskError::Refused(_) | TaskError::OtherBoki)) => {
                    // It would be refused again each time, and an open one holds up all projects.
                    self.save_check(started, false).await?;
                    return Err(error);
                }
                Err(error) => return Err(error),
            }
        }
        self.save_check(started, false).await
    }

    /// What was running when Boki broke off proves nothing. Its processes are ended first.
    pub(super) async fn recover_checks(&self) -> Result<(), TaskError> {
        let open = self.open_checks().await?;
        if open.is_empty() {
            return Ok(());
        }
        let trees = self.checks.trees();
        let ended = blocking(move || {
            let trees = ProcessTrees::open(&trees).map_err(error)?;
            trees.end_orphans(END_WITHIN).map_err(error)
        });
        let ended = ended.await.is_ok();
        for started in open {
            let mine = self.checks.with(|now| {
                let checking = now.as_ref().and_then(|now| now.checking.as_ref());
                checking.is_some_and(|(request, _)| *request == started.request)
            });
            // One that can't be put on record must not hold up the checks of all other tasks.
            if !mine && self.recover_check(started, ended).await.is_err() {
                log::warn!("A check that broke off could not be put on record");
            }
        }
        Ok(())
    }

    async fn recover_check(&self, mut started: Started, ended: bool) -> Result<(), TaskError> {
        let project = self.tasks.basis(&started.task).await?.project;
        let (tools, saved) = (self.tools(), started.clone());
        let gone = blocking(move || {
            let git = checkout::git(&tools, &project, None)?;
            Ok(ended && remove(&git, &project, &saved))
        });
        let mut result = Ended::unfinished("Boki ended while it ran.");
        if !gone.await.unwrap_or(false) {
            result.limits.push(kept(&started.copy));
        }
        self.end_check(&mut started, result).await
    }

    /// The end of what a check of the task printed, or what a reviewer said. It is for the window of
    /// this computer alone.
    pub(crate) async fn output(&self, task: &str, evidence: &str) -> Result<String, TaskError> {
        self.tasks.dependencies().readable().await?;
        let gone = TaskError::Refused("The output is no longer here.");
        let record = self.tasks.evidence().record(task).await?;
        let mut all = record.evidence();
        let found = all.find(|(id, _)| *id == evidence);
        // The answer of a review has the name of its seat, whether it is on record or not.
        let mut seats = record.rounds().flat_map(|round| &round.seats);
        if seats.any(|seat| seat.id == evidence) {
            let may_lack = found.is_none_or(|(_, it)| {
                matches!(&it.fact, Fact::Review { opinion, .. } if *opinion == Opinion::Ended)
            });
            return self.answer(evidence, may_lack).await;
        }
        // Only a file that Boki wrote for this result.
        let name = Path::new(&format!("{evidence}.log")).to_owned();
        if found.is_none_or(|(_, it)| Path::new(&it.artifact).file_name() != name.file_name()) {
            return Err(gone);
        }
        let path = self.root.join(OUTPUT).join(name);
        blocking(move || end_of(&path).map_err(|_| gone)).await
    }

    /// Ends the check and the review that run, and waits until that is on record.
    pub(crate) async fn close(&self) {
        self.close_reviews().await;
        self.checks.closed.store(true, Ordering::SeqCst);
        let until = Instant::now() + 3 * END_WITHIN;
        while self.checks.with(|now| {
            now.as_ref()
                .map(|now| now.stop.store(true, Ordering::SeqCst))
                .is_some()
        }) && Instant::now() < until
        {
            tokio::time::sleep(LOOK_EVERY / 2).await;
        }
    }
}

fn end_of(path: &Path) -> std::io::Result<String> {
    let mut file = File::open(path)?;
    let more = file.metadata()?.len().saturating_sub(SHOWN_MAX);
    file.seek(SeekFrom::Start(more))?;
    let mut end = vec![];
    file.take(SHOWN_MAX).read_to_end(&mut end)?;
    let end = String::from_utf8_lossy(&end);
    let start = if more > 0 { "[…]\n" } else { "" };
    Ok(format!("{start}{}", end.trim_end()))
}

impl Ended {
    fn unfinished(why: &str) -> Self {
        Self {
            outcome: Outcome::Unfinished,
            limits: vec![why.to_owned()],
        }
    }
}

fn kept(copy: &Path) -> String {
    format!("Its copy could not be removed: {}", copy.display())
}

fn run(
    tools: &Tools,
    project: &Project,
    started: &Started,
    trees: &Path,
    environment: Option<Environment>,
    stop: &AtomicBool,
) -> Ended {
    let environment = environment.or_else(|| login_shell::environment(SHELL_WITHIN).ok());
    // Anew each time: whatever ran since can have set up more programs.
    let git = |copy| checkout::git(tools, project, copy);
    let copy = &*started.copy;
    let is_version = git(Some(copy)).is_ok_and(|git| {
        owned(&git, project, started) && candidate::is_in(&git, copy, &started.commit)
    });
    let mut ended = if !is_version {
        Ended::unfinished("The files of its copy were not those of this version.")
    } else if let Some(environment) = environment {
        let mut ended = in_copy(started, trees, clean(environment), stop);
        if git(Some(copy)).is_ok_and(|git| changed(&git, copy)) {
            let why = "It changed files in its copy. This version doesn’t have those changes.";
            ended.limits.push(why.into());
        }
        ended
    } else {
        Ended::unfinished("The login shell gave no environment.")
    };
    if !git(None).is_ok_and(|git| remove(&git, project, started)) {
        ended.limits.push(kept(copy));
    }
    ended
}

fn in_copy(started: &Started, trees: &Path, environment: Environment, stop: &AtomicBool) -> Ended {
    let Ok(mut output) = Output::create(&started.output) else {
        return Ended::unfinished("There was no place for its output.");
    };
    let spawned = ProcessTrees::open(trees).map_err(|_| ()).and_then(|trees| {
        // Else a line that fails would count for nothing when the last one ends well.
        let command = format!("set -e\n{}", started.check.command);
        let root = bash(&command, environment, started.copy.clone()).map_err(|_| ())?;
        trees.spawn_without_input(root).map_err(|_| ())
    });
    let Ok((mut tree, mut pipes)) = spawned else {
        return Ended::unfinished("It could not be started.");
    };
    let until = Instant::now() + Duration::from_secs(started.check.limit_s);
    let mut ended = loop {
        // An error here only costs output.
        let read = pipes.read(LOOK_EVERY, |_, bytes| output.add(bytes));
        if pipes.has_ended() || read.is_err() {
            std::thread::sleep(LOOK_EVERY / 10);
        }
        match tree.try_wait() {
            // Only this decides, whatever it printed.
            Ok(Some(status)) => match status.code() {
                Some(code) => {
                    let passed = code == 0;
                    break Ended {
                        outcome: if passed {
                            Outcome::Passed
                        } else {
                            Outcome::Failed
                        },
                        limits: vec![],
                    };
                }
                None => break Ended::unfinished("Something ended it before it was done."),
            },
            Ok(None) => {}
            Err(_) => break Ended::unfinished("Boki lost sight of it."),
        }
        if stop.load(Ordering::SeqCst) {
            break Ended::unfinished("It was stopped before it was done.");
        }
        if Instant::now() >= until {
            break Ended::unfinished("It took longer than its time limit.");
        }
    };
    if ended.outcome != Outcome::Unfinished {
        let until = Instant::now() + GRACE;
        while !tree.is_gone() {
            if Instant::now() >= until {
                ended
                    .limits
                    .push("It left processes running, which Boki ended.".into());
                break;
            }
            let _ = pipes.read(LOOK_EVERY, |_, bytes| output.add(bytes));
        }
    }
    if tree.end(END_WITHIN).is_err() {
        ended
            .limits
            .push("Some of its processes may still run.".into());
    }
    // What is still in the pipes. Somebody who got away could write on, so there is an end to it.
    let until = Instant::now() + GRACE;
    while !pipes.has_ended() && Instant::now() < until {
        if !pipes
            .read(LOOK_EVERY, |_, bytes| output.add(bytes))
            .unwrap_or(false)
        {
            break;
        }
    }
    if !output.finish() {
        ended.limits.push("Its output is not complete.".into());
    }
    ended
}

/// The environment of the user, without what is for Boki and `hc`, or aims Git at another repository.
fn clean(environment: Environment) -> Environment {
    const AIMED: [&str; 15] = [
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_CONFIG",
        "GIT_CONFIG_PARAMETERS",
        "GIT_CONFIG_COUNT",
        "GIT_OBJECT_DIRECTORY",
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_IMPLICIT_WORK_TREE",
        "GIT_GRAFT_FILE",
        "GIT_INDEX_FILE",
        "GIT_NO_REPLACE_OBJECTS",
        "GIT_REPLACE_REF_BASE",
        "GIT_PREFIX",
        "GIT_SHALLOW_FILE",
        "GIT_COMMON_DIR",
    ];
    let mut environment = byok_device::environment::of_agents(environment);
    environment.retain(|name, _| !is_ours(name) && !AIMED.contains(&&*name.to_string_lossy()));
    if let Some(path) = environment.get_mut(OsStr::new("PATH")) {
        // A relative folder would be one of the version itself.
        let folders = std::env::split_paths(path).filter(|folder| folder.is_absolute());
        *path = std::env::join_paths(folders).unwrap_or_default();
    }
    environment
}

/// Whether tracked files are others than in the version, as far as that can be told.
fn changed(git: &Git, copy: &Path) -> bool {
    let question = ["status", "--porcelain=v1", "-z", "--untracked-files=no"];
    git.read(copy, &question)
        .is_ok_and(|answer| !answer.is_empty())
}

// Common Git storage is shared by all of a project's worktrees. It cannot prove
// which checkout occupies a path after a crash or a move.
fn owned(git: &Git, project: &Project, started: &Started) -> bool {
    let Some(expected) = &started.owner else {
        return false;
    };
    let copy = &started.copy;
    let Ok(admin) = checkout::location(git, copy, "--git-dir") else {
        return false;
    };
    CheckCopy::identify(copy, admin).as_ref() == Some(expected)
        && checkout::location(git, copy, "--show-toplevel")
            .as_ref()
            .ok()
            == Some(copy)
        && checkout::location(git, copy, "--git-common-dir")
            .is_ok_and(|d| d == Path::new(&project.common_dir))
        && fs::read_to_string(expected.git_dir.join("HEAD"))
            .is_ok_and(|head| head.trim_end() == started.commit)
}

/// Only the copy that Boki made for this check, still at the version, and in which nothing runs. Then
/// it holds nothing but the version and what the check wrote, and all of it goes.
fn remove(git: &Git, project: &Project, started: &Started) -> bool {
    let copy = &started.copy;
    if let Err(e) = fs::symlink_metadata(copy) {
        return e.kind() == std::io::ErrorKind::NotFound;
    }
    let Some(name) = copy.to_str() else {
        return false;
    };
    if started.owner.is_none()
        || !working_in(copy).is_ok_and(|found| found.is_empty())
        || !owned(git, project, started)
    {
        return false;
    }
    let root = Path::new(&project.root);
    let remove = ["worktree", "remove", "--force", name];
    let done = checkout::work(git, root, &remove, &[], &[]);
    done.is_ok_and(|answer| answer.code == Some(0))
}

/// The start of what a check printed goes to the file at once, and the end when it is over.
struct Output {
    file: File,
    head: usize,
    tail: Vec<u8>,
    lost: usize,
    whole: bool,
}

impl Output {
    fn create(path: &Path) -> std::io::Result<Self> {
        let folder = path.parent().ok_or(std::io::ErrorKind::InvalidInput)?;
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(folder)?;
        let mut options = OpenOptions::new();
        Ok(Self {
            file: options
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(path)?,
            head: 0,
            tail: vec![],
            lost: 0,
            whole: true,
        })
    }

    fn add(&mut self, bytes: &[u8]) {
        let (head, tail) = bytes.split_at(bytes.len().min(HEAD_MAX - self.head));
        self.whole &= self.file.write_all(head).is_ok();
        self.head += head.len();
        self.tail.extend_from_slice(tail);
        if self.tail.len() > 2 * TAIL_MAX {
            self.shorten();
        }
    }

    fn shorten(&mut self) {
        let more = self.tail.len().saturating_sub(TAIL_MAX);
        self.tail.drain(..more);
        self.lost += more;
    }

    /// Whether all of it is in the file.
    fn finish(mut self) -> bool {
        self.shorten();
        if self.lost > 0 {
            self.whole = false;
            let _ = writeln!(self.file, "\n[… {} bytes left out …]", self.lost);
        }
        self.whole & self.file.write_all(&self.tail).is_ok()
    }
}
