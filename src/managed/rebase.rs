//! Puts a version on the commit that its target has moved to, without an agent. Git merges in its
//! own store: no folder, index or branch of the user is touched. What comes of it is a version like
//! any other, and only its record says where it is from.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use super::OnNewBase;
use super::candidate::{self, tree_of};
use super::checkout;
use super::controller::{Controller, blocking};
use crate::board::sha256_hex;
use crate::command::{Fault, Git, Merged};
use crate::delivery::inspect::{attribute, sharing_a_name};
use crate::tasks::{
    Basis, Candidate, Facts, HostStep, Rebase, SAME_AGAIN, Step, TaskError, Verdict, carries,
    decide,
};

/// How many files an [`OnNewBase`] names.
const FILES_MAX: usize = 20;

const NOT_NOW: &str = "This can’t be done with this task now.";
const TOO_OLD: &str = "Boki needs Git 2.41 or newer to put this change on the new base.";
const JOINS: &str = "The .git/info/attributes of this repository joins both sides of a conflict without asking, so Boki can’t tell whether the change is right on the new base.";
const THERE: &str = "The delivery branch already has everything that this version changes.";
const SAME_NAME: &str = "On the new base two files would have names that differ only by case, and this disk can’t keep both.";
const CONFLICT: &str = "This change doesn’t go together with the new base. Nothing was changed.";

/// What came of the merge.
#[derive(Clone)]
enum Plan {
    Fits {
        tree: String,
        /// The digest of the patch, when it is exactly the one of before.
        same_patch: Option<String>,
    },
    Conflict {
        files: Vec<PathBuf>,
        /// For one of them the project has a program that merges it, and Boki runs none.
        program: bool,
    },
    /// It would change nothing.
    There,
}

/// The last plan of each task, with its version and the new base. The page looks every other second
/// while something runs. A press never relies on it.
#[derive(Default)]
pub(super) struct Plans(Mutex<HashMap<String, (String, String, Plan)>>);

impl Plans {
    fn get(&self, task: &str, version: &str, onto: &str) -> Option<Plan> {
        let all = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let (of, to, plan) = all.get(task)?;
        (of == version && to == onto).then(|| plan.clone())
    }

    fn set(&self, task: &str, version: &str, onto: &str, plan: &Plan) {
        let mut all = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let known = (version.to_owned(), onto.to_owned(), plan.clone());
        all.insert(task.to_owned(), known);
    }
}

/// It only writes objects, which Git deletes by itself when nothing comes of them. `back` are the
/// versions that were sent back.
fn plan(
    git: &Git,
    root: &Path,
    of: &Candidate,
    onto: &str,
    back: &[Candidate],
) -> Result<Plan, TaskError> {
    let tree = match git.merge(root, &of.base, onto, &of.commit)? {
        Merged::Tree(tree) => tree,
        Merged::Conflict(names) => {
            let program = has_program(git, root, onto, &names)?;
            let files = names.iter().map(|it| crate::delivery::inspect::path(it));
            return Ok(Plan::Conflict {
                files: files.collect(),
                program,
            });
        }
        Merged::Joins => return Err(TaskError::Refused(JOINS)),
        Merged::TooOld => return Err(TaskError::Refused(TOO_OLD)),
    };
    if tree == tree_of(git, root, onto)? {
        return Ok(Plan::There);
    }
    // It would be one of them again, see [`candidate::keep`].
    for old in back.iter().filter(|old| old.base == onto) {
        if tree_of(git, root, &old.commit)? == tree {
            return Err(TaskError::Refused(SAME_AGAIN));
        }
    }
    if !sharing_a_name(git, root, onto, &tree)?.is_empty() {
        return Err(TaskError::Refused(SAME_NAME));
    }
    candidate::can_take(git, root, onto, &tree)?;
    let before = patch(git, root, &of.base, &of.commit);
    let after = patch(git, root, onto, &tree);
    // One that is too large to be read is not known to be the same.
    let same = before
        .ok()
        .zip(after.ok())
        .filter(|(before, after)| before == after);
    Ok(Plan::Fits {
        same_patch: same.map(|(patch, _)| sha256_hex(&patch)),
        tree,
    })
}

fn has_program(git: &Git, root: &Path, onto: &str, names: &[Vec<u8>]) -> Result<bool, Fault> {
    let names: Vec<u8> = names
        .iter()
        .flat_map(|name| [name.as_slice(), b"\0"].concat())
        .collect();
    let source = format!("--source={onto}");
    let mut drivers = attribute(git, root, &[&source], "merge", &names)?;
    drivers.extend(attribute(git, root, &[], "merge", &names)?);
    for (_, driver) in drivers {
        let key = format!("merge.{}.driver", String::from_utf8_lossy(&driver));
        if git.yes(root, &["config", "--get", &key])? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The whole change, with three lines around each part and where that is, whatever the settings and
/// attributes say. Of the files themselves it leaves out only the ids, which are others as soon as
/// anything else in them is.
fn patch(git: &Git, root: &Path, from: &str, to: &str) -> Result<Vec<u8>, Fault> {
    let question = [
        "-c",
        "diff.suppressBlankEmpty=false",
        "diff",
        "--patch",
        // Of a file that isn't text Git would only say that it differs.
        "--text",
        "--unified=3",
        "--inter-hunk-context=0",
        "--diff-algorithm=myers",
        "--no-indent-heuristic",
        "--no-renames",
        "--no-ext-diff",
        "--no-textconv",
        "--no-color",
        "--no-relative",
        "--ignore-submodules=none",
        "--submodule=short",
        "--src-prefix=a/",
        "--dst-prefix=b/",
        from,
        to,
        "--",
    ];
    let whole = git.read(root, &question)?;
    let (mut patch, mut in_head) = (vec![], false);
    for line in whole.split_inclusive(|b| *b == b'\n') {
        // Every line of a file has a sign in front.
        if line.starts_with(b"diff --git ") {
            in_head = true;
        } else if line.starts_with(b"@@ ") {
            in_head = false;
        }
        match line.strip_prefix(b"index ").filter(|_| in_head) {
            // Behind the ids is the mode, when that stays.
            Some(rest) => {
                let ids = rest.iter().position(|b| b" \n".contains(b));
                patch.extend_from_slice(&rest[ids.ok_or(Fault)?..]);
            }
            None => patch.extend_from_slice(line),
        }
    }
    Ok(patch)
}

/// The same versions give the same commit, also after a crash.
fn commit(
    git: &Git,
    root: &Path,
    task: &str,
    of: &Candidate,
    (onto, tree): (&str, &str),
    known: &[Candidate],
) -> Result<String, TaskError> {
    let message = [
        "-c",
        "i18n.logOutputEncoding=UTF-8",
        "show",
        "--no-patch",
        "--no-show-signature",
        "--format=%B",
        &of.commit,
    ];
    let mut message = git.read(root, &message)?.trim_ascii_end().to_vec();
    message.push(b'\n');
    let (change, known) = ((onto, tree), known.iter());
    // No copy has a part in it.
    candidate::keep(git, root, task, change, &message, known, || Ok(()))
}

impl Controller {
    /// None: the version is where its target is, or nothing may be done with it now.
    pub(super) async fn on_new_base(
        &self,
        basis: &Basis,
        facts: &Facts,
        verdict: &Verdict,
    ) -> Option<OnNewBase> {
        let version = verdict.candidate.as_ref();
        let version = version.filter(|_| verdict.allows(Step::Rebase))?;
        let onto = facts.tip.clone()?;
        let task = &basis.task.id;
        let plan = match self.plans.get(task, &version.id, &onto) {
            Some(plan) => plan,
            None => {
                let (tools, project) = (self.tools(), basis.project.clone());
                let (of, to) = (version.clone(), onto.clone());
                let back: Vec<_> = basis.record.sent_back().cloned().collect();
                let planned = blocking(move || {
                    let git = checkout::git(&tools, &project, None)?;
                    plan(&git, Path::new(&project.root), &of, &to, &back)
                });
                match planned.await {
                    Ok(plan) => {
                        self.plans.set(task, &version.id, &onto, &plan);
                        plan
                    }
                    // It can be another answer the next time.
                    Err(why) => return Some(OnNewBase::Cant(why.to_string())),
                }
            }
        };
        Some(match plan {
            Plan::There => OnNewBase::There,
            Plan::Fits { same_patch, .. } => OnNewBase::Fits {
                reviews: match same_patch {
                    Some(_) => carries(&basis.record, facts, version).len(),
                    None => 0,
                },
                same: same_patch.is_some(),
            },
            Plan::Conflict { mut files, program } => {
                let file_count = files.len();
                files.truncate(FILES_MAX);
                OnNewBase::Conflict {
                    files,
                    file_count,
                    program,
                }
            }
        })
    }

    pub(super) async fn rebase(&self, task: &str, candidate: &str) -> Result<(), TaskError> {
        let basis = self.tasks.basis(task).await?;
        let version = basis.record.candidate().ok_or(TaskError::Stale)?.clone();
        let (onto, ready) = self.verified_tip(&basis).await?;
        let onto = onto.ok_or(TaskError::Refused(NOT_NOW))?;
        let facts = self.facts_at(&basis, Some(onto.clone())).await?;
        // Another window was faster.
        if version.is_of(candidate) && onto == version.base {
            return Ok(());
        }
        if version.id != candidate {
            return Err(TaskError::Stale);
        }
        let allowed = decide(&basis.record, &facts).allows(Step::Rebase);
        if !allowed || self.is_merging(task) {
            return Err(TaskError::Refused(NOT_NOW));
        }
        let (tools, project) = (self.tools(), basis.project.clone());
        let known: Vec<_> = basis.record.candidates().cloned().collect();
        let back: Vec<_> = basis.record.sent_back().cloned().collect();
        let (id, of, to) = (task.to_owned(), version.clone(), onto.clone());
        let (plan, commit) = blocking(move || {
            let git = checkout::git(&tools, &project, None)?;
            let root = Path::new(&project.root);
            let plan = plan(&git, root, &of, &to, &back)?;
            let made = match &plan {
                Plan::Fits { tree, .. } => Some(commit(&git, root, &id, &of, (&to, tree), &known)?),
                Plan::Conflict { .. } | Plan::There => None,
            };
            Ok((plan, made))
        })
        .await?;
        self.plans.set(task, &version.id, &onto, &plan);
        let (same_patch, commit) = match (plan, commit) {
            (Plan::Fits { same_patch, .. }, Some(commit)) => (same_patch, commit),
            (Plan::There, _) => return Err(TaskError::Refused(THERE)),
            _ => return Err(TaskError::Refused(CONFLICT)),
        };

        let _guard = self.gate.lock().await;
        self.tasks.dependencies().still_current(&ready)?;
        if self.is_merging(task) {
            return Err(TaskError::Refused(NOT_NOW));
        }
        let project = basis.project.revision;
        let basis = self.tasks.basis(task).await?;
        if basis.project.revision != project {
            return Err(TaskError::BindingChanged);
        }
        let facts = self.facts(&basis).await?;
        // The same version can come to the same base again, after the branch was put back.
        let count = basis.record.candidates().count();
        let place = sha256_hex(format!("{candidate} {onto}").as_bytes());
        let request = format!("rebase-{count}-{}", &place[..32]);
        let step = HostStep::Rebase(Rebase {
            of: candidate.to_owned(),
            base: onto,
            commit,
            same_patch,
        });
        self.tasks.evidence().host(&request, step, &facts).await?;
        Ok(())
    }

    /// What a version that Boki put on another base changes there. None: its run shows that.
    pub(super) async fn rebased(&self, basis: &Basis) -> Option<String> {
        let version = basis.record.candidate().filter(|it| it.is_rebased())?;
        let (tools, project) = (self.tools(), basis.project.clone());
        let (base, commit) = (version.base.clone(), version.commit.clone());
        let diff = blocking(move || {
            let git = checkout::git(&tools, &project, None)?;
            let root = Path::new(&project.root);
            Ok(candidate::diff(&git, root, &base, &commit))
        });
        diff.await.ok()
    }
}
