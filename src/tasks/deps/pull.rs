//! Pull requests, as GitHub tells of them. Reading is one thing, and each write another: what came of
//! a write is only ever known from a read after it.

use serde::{Deserialize, Serialize};
use serde_json::json;

use super::{Dependencies, DependencyError, HOST, Ready};
use crate::tasks::{Project, TaskError};

/// GitHub gives no more in one answer. With more of them nobody can say that all are fine.
const PAGE: usize = 100;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PullStatus {
    #[serde(alias = "OPEN")]
    Open,
    #[serde(alias = "CLOSED")]
    Closed,
    #[serde(alias = "MERGED")]
    Merged,
}

/// How GitHub would bring it in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Method {
    Merge,
    Squash,
    Rebase,
}

impl Method {
    fn word(self) -> &'static str {
        match self {
            Self::Merge => "merge",
            Self::Squash => "squash",
            Self::Rebase => "rebase",
        }
    }
}

/// Why it can't go in now. The words of GitHub that Boki doesn't know are one of them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Gap {
    /// It has other commits than the version that the user accepted.
    OtherHead,
    OtherBase,
    Draft,
    Conflict,
    /// The project wants it on the newest commit of its target.
    Behind,
    ChecksFailed {
        names: Vec<String>,
    },
    ChecksPending {
        names: Vec<String>,
    },
    ChangesRequested,
    ReviewRequired,
    Unresolved {
        count: usize,
    },
    NotAllowed,
    /// A rule of the project is in the way, and GitHub doesn't say which.
    Blocked,
    /// GitHub is still working it out, or said something that Boki can't judge.
    Unknown,
}

/// What GitHub said about one pull request, all in one answer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullSeen {
    pub number: i32,
    pub status: PullStatus,
    /// The commit that it brings.
    pub head: String,
    pub base: String,
    pub method: Method,
    /// Empty only when nothing is in the way. Only of an open one.
    pub gaps: Vec<Gap>,
    /// How many checks GitHub knows for the commit. None can also mean that they are still to come.
    pub checks: usize,
    pub merge_commit: Option<String>,
    pub at: u64,
}

/// A branch of Boki, and the pull request from it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BranchSeen {
    /// None: there is no such branch.
    pub tip: Option<String>,
    pub pull: Option<PullSeen>,
}

/// What a pull request is about.
pub struct Wanted<'a> {
    pub branch: &'a str,
    pub base: &'a str,
    pub commit: &'a str,
    /// None: it isn't known whether there is one.
    pub number: Option<i32>,
}

const FIND: &str = "query=query($owner:String!, $name:String!, $head:String!, $branch:String!) {
    viewer { databaseId }
    repository(owner:$owner, name:$name) {
        databaseId
        head:ref(qualifiedName:$branch) { target { oid } }
        pullRequests(headRefName:$head, first:20, orderBy:{field:CREATED_AT, direction:DESC}) {
            nodes { number state isCrossRepository baseRefName headRefOid }
        }
    }
}";

const READ: &str = "query=query($owner:String!, $name:String!, $branch:String!, $pull:Int!) {
    viewer { databaseId }
    repository(owner:$owner, name:$name) {
        databaseId viewerPermission viewerDefaultMergeMethod
        head:ref(qualifiedName:$branch) { target { oid } }
        pullRequest(number:$pull) {
            number state isDraft isCrossRepository headRefName headRefOid baseRefName
            mergeStateStatus reviewDecision
            mergeCommit { oid }
            reviewThreads(first:100) { totalCount nodes { isResolved } }
            commits(last:1) { nodes { commit { oid statusCheckRollup {
                contexts(first:100) { totalCount nodes {
                    __typename
                    ... on CheckRun { name status conclusion }
                    ... on StatusContext { context state }
                } }
            } } } }
        }
    }
}";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct FoundRepository {
    database_id: u64,
    head: Option<Reference>,
    pull_requests: Nodes<Found>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Found {
    number: i32,
    state: PullStatus,
    is_cross_repository: bool,
    base_ref_name: String,
    head_ref_oid: String,
}

#[derive(Deserialize)]
struct Reference {
    target: Commit,
}

#[derive(Deserialize)]
struct Commit {
    oid: String,
}

#[derive(Deserialize)]
struct Nodes<T> {
    nodes: Vec<T>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Page<T> {
    total_count: usize,
    nodes: Vec<T>,
}

impl<T> Page<T> {
    fn all(&self) -> bool {
        self.total_count == self.nodes.len() && self.nodes.len() <= PAGE
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReadRepository {
    database_id: u64,
    viewer_permission: Option<String>,
    viewer_default_merge_method: String,
    head: Option<Reference>,
    pull_request: Option<Pull>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Pull {
    number: i32,
    state: PullStatus,
    is_draft: bool,
    is_cross_repository: bool,
    head_ref_name: String,
    head_ref_oid: String,
    base_ref_name: String,
    merge_state_status: String,
    review_decision: Option<String>,
    merge_commit: Option<Commit>,
    review_threads: Page<Thread>,
    commits: Nodes<Last>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Thread {
    is_resolved: bool,
}

#[derive(Deserialize)]
struct Last {
    commit: Checked,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Checked {
    oid: String,
    status_check_rollup: Option<Rollup>,
}

#[derive(Deserialize)]
struct Rollup {
    contexts: Page<Context>,
}

#[derive(Deserialize)]
#[serde(tag = "__typename")]
enum Context {
    CheckRun {
        name: String,
        status: String,
        conclusion: Option<String>,
    },
    StatusContext {
        context: String,
        state: String,
    },
}

impl Context {
    /// None: it is not over. What Boki doesn't know is no pass.
    fn passed(&self) -> Option<bool> {
        match self {
            Self::CheckRun {
                status, conclusion, ..
            } => (status == "COMPLETED").then(|| {
                let good = ["SUCCESS", "NEUTRAL", "SKIPPED"];
                conclusion.as_deref().is_some_and(|it| good.contains(&it))
            }),
            Self::StatusContext { state, .. } => match state.as_str() {
                "PENDING" | "EXPECTED" => None,
                state => Some(state == "SUCCESS"),
            },
        }
    }

    fn name(&self) -> String {
        match self {
            Self::CheckRun { name, .. } => name.clone(),
            Self::StatusContext { context, .. } => context.clone(),
        }
    }
}

impl Pull {
    /// The rules of the project are GitHub's to judge. Beyond them Boki wants every check to pass,
    /// also one that GitHub would let fail, and every comment settled.
    fn gaps(&self, wanted: &Wanted<'_>, permission: Option<&str>) -> Vec<Gap> {
        let mut gaps = vec![];
        if self.head_ref_oid != wanted.commit {
            gaps.push(Gap::OtherHead);
        }
        if self.base_ref_name != wanted.base {
            gaps.push(Gap::OtherBase);
        }
        if !matches!(permission, Some("ADMIN" | "MAINTAIN" | "WRITE")) {
            gaps.push(Gap::NotAllowed);
        }
        // GitHub can call a draft clean.
        if self.is_draft {
            gaps.push(Gap::Draft);
        }
        let mut unclear = !self.review_threads.all();
        match self.commits.nodes.as_slice() {
            [last] if last.commit.oid == self.head_ref_oid => {
                if let Some(rollup) = &last.commit.status_check_rollup {
                    unclear |= !rollup.contexts.all();
                    let names = |is: Option<bool>| {
                        let some = rollup.contexts.nodes.iter();
                        let some = some.filter(|it| it.passed() == is).map(Context::name);
                        some.collect::<Vec<_>>()
                    };
                    let (failed, pending) = (names(Some(false)), names(None));
                    if !failed.is_empty() {
                        gaps.push(Gap::ChecksFailed { names: failed });
                    }
                    if !pending.is_empty() {
                        gaps.push(Gap::ChecksPending { names: pending });
                    }
                }
            }
            _ => unclear = true,
        }
        match self.review_decision.as_deref() {
            None | Some("APPROVED") => {}
            Some("CHANGES_REQUESTED") => gaps.push(Gap::ChangesRequested),
            Some("REVIEW_REQUIRED") => gaps.push(Gap::ReviewRequired),
            Some(_) => unclear = true,
        }
        let threads = self.review_threads.nodes.iter();
        let count = threads.filter(|it| !it.is_resolved).count();
        if count > 0 {
            gaps.push(Gap::Unresolved { count });
        }
        match self.merge_state_status.as_str() {
            "CLEAN" | "HAS_HOOKS" => {}
            "DIRTY" => gaps.push(Gap::Conflict),
            "BEHIND" => gaps.push(Gap::Behind),
            // One of the others says why, as far as GitHub tells.
            "BLOCKED" if gaps.is_empty() => gaps.push(Gap::Blocked),
            "BLOCKED" => {}
            "UNSTABLE" | "DRAFT" if !gaps.is_empty() => {}
            _ => unclear = true,
        }
        if unclear {
            gaps.push(Gap::Unknown);
        }
        gaps
    }

    fn seen(
        self,
        wanted: &Wanted<'_>,
        permission: Option<&str>,
        method: Method,
        at: u64,
    ) -> PullSeen {
        let status = self.state;
        let last = self.commits.nodes.first();
        let rollup = last.and_then(|it| it.commit.status_check_rollup.as_ref());
        PullSeen {
            checks: rollup.map_or(0, |it| it.contexts.total_count),
            number: self.number,
            status,
            gaps: match status {
                PullStatus::Open => self.gaps(wanted, permission),
                _ => vec![],
            },
            method,
            merge_commit: self.merge_commit.map(|it| it.oid),
            head: self.head_ref_oid,
            base: self.base_ref_name,
            at,
        }
    }
}

fn binding(project: &Project) -> Result<(u64, &str, &str), TaskError> {
    let binding = project.binding.as_ref().ok_or(TaskError::BindingChanged)?;
    let (owner, name) = binding
        .full_name
        .split_once('/')
        .ok_or(TaskError::BindingChanged)?;
    Ok((binding.repository_id, owner, name))
}

impl Dependencies {
    /// `ready` is from a check that this press has made.
    pub(crate) async fn branch(
        &self,
        ready: &Ready,
        project: &Project,
        wanted: &Wanted<'_>,
        now: u64,
    ) -> Result<BranchSeen, TaskError> {
        let (id, owner, name) = binding(project)?;
        let folders = (project.root.as_str(), project.common_dir.as_str());
        let (owner, name) = (format!("owner={owner}"), format!("name={name}"));
        let branch = format!("branch=refs/heads/{}", wanted.branch);
        let known = match wanted.number {
            Some(number) => number,
            None => {
                let head = format!("head={}", wanted.branch);
                let args = ["graphql", "-f", FIND, "-f", &owner, "-f", &name];
                let args = [&args[..], &["-f", &head, "-f", &branch]].concat();
                let found: FoundRepository = self.repository_query(ready, folders, &args).await?;
                if found.database_id != id {
                    return Err(TaskError::BindingChanged);
                }
                let mut pulls = found.pull_requests.nodes.into_iter();
                // One that is over is only of interest when it brought this very version.
                let pull = pulls.find(|it| {
                    !it.is_cross_repository
                        && it.base_ref_name == wanted.base
                        && (it.state == PullStatus::Open
                            || it.state == PullStatus::Merged && it.head_ref_oid == wanted.commit)
                });
                let Some(pull) = pull else {
                    return Ok(BranchSeen {
                        tip: found.head.map(|it| it.target.oid),
                        pull: None,
                    });
                };
                pull.number
            }
        };
        let number = format!("pull={known}");
        let args = ["graphql", "-f", READ, "-f", &owner, "-f", &name];
        let args = [&args[..], &["-f", &branch, "-F", &number]].concat();
        let read: ReadRepository = self.repository_query(ready, folders, &args).await?;
        if read.database_id != id {
            return Err(TaskError::BindingChanged);
        }
        let method = match read.viewer_default_merge_method.as_str() {
            "MERGE" => Method::Merge,
            "SQUASH" => Method::Squash,
            "REBASE" => Method::Rebase,
            _ => return Err(TaskError::RepositoryUnavailable),
        };
        let pull = read.pull_request.ok_or(TaskError::RepositoryUnavailable)?;
        if pull.number != known || pull.is_cross_repository || pull.head_ref_name != wanted.branch {
            return Err(TaskError::BindingChanged);
        }
        Ok(BranchSeen {
            tip: read.head.map(|it| it.target.oid),
            pull: Some(pull.seen(wanted, read.viewer_permission.as_deref(), method, now)),
        })
    }

    /// The status of the answer. An error doesn't mean that nothing was done.
    async fn write(
        &self,
        ready: &Ready,
        project: &Project,
        method: &str,
        path: &str,
        body: serde_json::Value,
    ) -> Result<u16, TaskError> {
        let (_, owner, name) = binding(project)?;
        self.still_current(ready)?;
        let path = format!("repos/{owner}/{name}/{path}");
        // What the user wrote is nothing for the list of processes.
        let args = ["--method", method, &path, "--input", "-"];
        let folders = (project.root.as_str(), project.common_dir.as_str());
        let body = body.to_string().into_bytes();
        let (status, _) = self.reply(&args, Some(body), Some(folders)).await?;
        Ok(status)
    }

    pub(crate) async fn open_pull(
        &self,
        ready: &Ready,
        project: &Project,
        wanted: &Wanted<'_>,
        (title, body): (&str, &str),
    ) -> Result<u16, TaskError> {
        let body = json!({
            "title": title,
            "body": body,
            "head": wanted.branch,
            "base": wanted.base,
            "maintainer_can_modify": false,
        });
        self.write(ready, project, "POST", "pulls", body).await
    }

    /// GitHub refuses it when the pull request has another commit by then.
    pub(crate) async fn merge_pull(
        &self,
        ready: &Ready,
        project: &Project,
        seen: &PullSeen,
    ) -> Result<u16, TaskError> {
        let body = json!({ "sha": seen.head, "merge_method": seen.method.word() });
        let path = format!("pulls/{}/merge", seen.number);
        self.write(ready, project, "PUT", &path, body).await
    }

    /// Puts `commit` at the branch, if that is still at `before`, or not there at all. It goes to
    /// the repository that the project is bound to, as the account that `gh` uses, and neither the
    /// remotes nor the settings of the repository have a say.
    #[cfg(target_os = "macos")]
    pub(crate) async fn push(
        &self,
        ready: &Ready,
        project: &Project,
        wanted: &Wanted<'_>,
        before: Option<&str>,
    ) -> Result<(), TaskError> {
        let (_, owner, name) = binding(project)?;
        self.still_current(ready)?;
        let folders = (project.root.as_str(), project.common_dir.as_str());
        let gh = self.gh(Some(folders))?;
        let push = crate::command::Push {
            gh: gh.as_std().get_program().into(),
            to: format!("https://{HOST}/{owner}/{name}.git"),
            branch: format!("refs/heads/{}", wanted.branch),
            commit: wanted.commit.to_owned(),
            before: before.map(str::to_owned),
        };
        let (tools, project) = (self.tools.clone(), project.clone());
        let pushed = tokio::task::spawn_blocking(move || {
            let git = tools.outside(&project.root, &project.common_dir, &[])?;
            git.push(project.common_dir.as_ref(), &push)
        });
        let failed = TaskError::from(DependencyError::GhOffline);
        pushed.await.ok().and_then(Result::ok).ok_or(failed)
    }
}
