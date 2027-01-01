//! The Host owns the readiness decision. A repository check also reads its viewer and target in
//! the same GitHub response, so a switch of accounts cannot reuse the earlier identity.

use super::{GitHubBinding, GitHubObject, GitHubType, Project, TaskError, git_ref};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::AsyncWriteExt as _;
use tokio::process::Command;
use tokio::sync::{Mutex, watch};

#[cfg(target_os = "macos")]
use crate::command::Tools;

pub(crate) mod pull;

const HOST: &str = "github.com";
const TIMEOUT: Duration = Duration::from_secs(10);

/// Where the one core of this run listens. Everything of Code goes by it: the list, the terminals,
/// and through [`Ready`] the tasks and their workers. It is said once, see
/// `docs/adr/0008-hc-distribution.md`, point 9.
#[derive(Clone, Debug)]
pub struct CoreSocket(watch::Receiver<Option<PathBuf>>);

/// Says where, once.
pub struct Settle(watch::Sender<Option<PathBuf>>);

impl CoreSocket {
    /// For a Boki that still has to look.
    pub fn settling() -> (Settle, Self) {
        let (tell, socket) = watch::channel(None);
        (Settle(tell), Self(socket))
    }

    fn now(&self) -> Option<PathBuf> {
        self.0.borrow().clone()
    }

    /// Waits for it; none when nobody is left to say.
    pub async fn settled(&mut self) -> Option<PathBuf> {
        self.0.wait_for(Option::is_some).await.ok()?.clone()
    }
}

impl From<PathBuf> for CoreSocket {
    fn from(socket: PathBuf) -> Self {
        Self(watch::channel(Some(socket)).1)
    }
}

impl Settle {
    pub fn at(self, socket: PathBuf) {
        self.0.send_replace(Some(socket));
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ready {
    /// Changes on loss of readiness or a different account, core or socket.
    pub(crate) identity: u64,
    pub socket: PathBuf,
    pub core_id: String,
    pub account_id: u64,
    pub login: String,
    pub checked_at: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum CodeAccess {
    #[default]
    Checking,
    Ready(Ready),
    Unavailable(DependencyError),
}

#[derive(Clone, Copy, Debug, thiserror::Error, PartialEq, Eq)]
pub enum DependencyError {
    /// Boki has not settled on a core yet, so nothing is known to be missing.
    #[error("Checking coding terminals and GitHub…")]
    Checking,
    #[error("Set up coding terminals to use Code.")]
    CoreMissing,
    #[error("Start your coding terminals to continue.")]
    CoreUnavailable,
    #[error("Update your coding terminals to continue.")]
    CoreOutdated,
    #[error("Install the GitHub CLI to connect GitHub.")]
    GhMissing,
    #[error("Sign in with gh auth login to use Code.")]
    GhLogin,
    #[error("GitHub is unavailable. Check your connection and try again.")]
    GhOffline,
    #[error("GitHub’s rate limit was reached. Try again later.")]
    GhLimited,
}

impl DependencyError {
    pub fn key(&self) -> &'static str {
        match self {
            Self::Checking => "code.checking",
            Self::CoreMissing => "code.coreMissing",
            Self::CoreUnavailable => "code.coreUnavailable",
            Self::CoreOutdated => "code.coreOutdated",
            Self::GhMissing => "code.ghMissing",
            Self::GhLogin => "code.ghLogin",
            Self::GhOffline => "code.ghOffline",
            Self::GhLimited => "code.ghLimited",
        }
    }
}

#[derive(Clone)]
pub struct Dependencies {
    socket: Option<CoreSocket>,
    gh: PathBuf,
    #[cfg(target_os = "macos")]
    pub(crate) tools: Arc<Tools>,
    state: watch::Sender<CodeAccess>,
    checked: Arc<Mutex<Option<Instant>>>,
}

impl CodeAccess {
    /// Whether nothing but the time of the last look differs.
    pub(crate) fn is_as(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Ready(one), Self::Ready(other)) => one.identity == other.identity,
            (one, other) => one == other,
        }
    }
}

impl Dependencies {
    pub fn new(socket: Option<CoreSocket>, gh: PathBuf) -> Self {
        Self {
            socket,
            gh,
            #[cfg(target_os = "macos")]
            tools: Arc::new(Tools::new(std::env::vars_os())),
            state: watch::channel(CodeAccess::Checking).0,
            checked: Arc::default(),
        }
    }

    pub fn subscribe(&self) -> watch::Receiver<CodeAccess> {
        self.state.subscribe()
    }

    fn publish(&self, mut value: CodeAccess) -> CodeAccess {
        use std::sync::atomic::{AtomicU64, Ordering};

        // Even an A → B → A change invalidates a read started under the first A.
        static NEXT: AtomicU64 = AtomicU64::new(1);
        self.state.send_if_modified(|old| {
            if let CodeAccess::Ready(next) = &mut value {
                next.identity = match old {
                    CodeAccess::Ready(previous)
                        if previous.account_id == next.account_id
                            && previous.core_id == next.core_id
                            && previous.socket == next.socket =>
                    {
                        previous.identity
                    }
                    _ => NEXT.fetch_add(1, Ordering::Relaxed),
                };
            }
            if *old == value {
                return false;
            }
            *old = value.clone();
            true
        });
        value
    }

    pub async fn refresh(&self) -> CodeAccess {
        let began = Instant::now();
        let mut last = self.checked.lock().await;
        if last.is_some_and(|at| at >= began) {
            return self.state.borrow().clone();
        }
        let answer = match self.check().await {
            Ok(ready) => CodeAccess::Ready(ready),
            Err(DependencyError::Checking) => return self.publish(CodeAccess::Checking),
            Err(error) => CodeAccess::Unavailable(error),
        };
        *last = Some(Instant::now());
        self.publish(answer)
    }

    /// A read may reuse the latest observation. Commands always recheck both providers.
    pub(crate) async fn readable(&self) -> Result<Ready, TaskError> {
        let entered = match &*self.state.borrow() {
            CodeAccess::Ready(current) => Some(current.clone()),
            _ => None,
        };
        let fresh = self
            .checked
            .lock()
            .await
            .is_some_and(|at| at.elapsed() < Duration::from_secs(15));
        let ready = match &entered {
            Some(current) if fresh => current.clone(),
            _ => self.require().await?,
        };
        self.still_current(entered.as_ref().unwrap_or(&ready))?;
        Ok(ready)
    }

    pub(crate) fn still_current(&self, previous: &Ready) -> Result<(), TaskError> {
        match &*self.state.borrow() {
            CodeAccess::Ready(current) if current.identity == previous.identity => Ok(()),
            CodeAccess::Unavailable(error) => Err((*error).into()),
            _ => Err(TaskError::BindingChanged),
        }
    }

    pub async fn require(&self) -> Result<Ready, TaskError> {
        match self.refresh().await {
            CodeAccess::Ready(ready) => Ok(ready),
            CodeAccess::Unavailable(error) => Err(error.into()),
            // Not a wait: the caller may hold what a stop needs.
            CodeAccess::Checking => Err(DependencyError::Checking.into()),
        }
    }

    async fn check(&self) -> Result<Ready, DependencyError> {
        let socket = self.socket.as_ref().ok_or(DependencyError::CoreMissing)?;
        let socket = socket.now().ok_or(DependencyError::Checking)?;
        let core_id = core_id(&socket).await?;
        #[derive(Deserialize)]
        struct Viewer {
            id: u64,
            login: String,
        }
        let user: Viewer = self.github(&["user"], None).await?;
        if user.id == 0 || user.login.trim().is_empty() {
            return Err(DependencyError::GhLogin);
        }
        Ok(Ready {
            identity: 0,
            core_id,
            socket,
            account_id: user.id,
            login: user.login,
            checked_at: chrono::Utc::now()
                .timestamp_millis()
                .try_into()
                .unwrap_or_default(),
        })
    }

    /// Not the one of the repository, for a question about one.
    #[cfg(target_os = "macos")]
    fn gh(&self, repository: Option<(&str, &str)>) -> Result<Command, DependencyError> {
        let mut places = vec![self.gh.as_path()];
        if self.gh == Path::new("gh") {
            // Finder does not include Homebrew in PATH.
            places.extend(["/opt/homebrew/bin/gh", "/usr/local/bin/gh"].map(Path::new));
        }
        let mut found = places
            .iter()
            .filter_map(|gh| self.tools.gh(gh, repository).ok());
        found
            .next()
            .map(Command::from)
            .ok_or(DependencyError::GhMissing)
    }

    #[cfg(not(target_os = "macos"))]
    fn gh(&self, _: Option<(&str, &str)>) -> Result<Command, DependencyError> {
        Ok(Command::new(&self.gh))
    }

    /// `repository` is its main folder and its common Git directory.
    async fn github<T: DeserializeOwned>(
        &self,
        args: &[&str],
        repository: Option<(&str, &str)>,
    ) -> Result<T, DependencyError> {
        match self.reply(args, None, repository).await? {
            (200, body) => serde_json::from_str(&body).map_err(|_| DependencyError::GhOffline),
            _ => Err(DependencyError::GhOffline),
        }
    }

    /// The status and the body of an answer that isn't about the account.
    async fn reply(
        &self,
        args: &[&str],
        input: Option<Vec<u8>>,
        repository: Option<(&str, &str)>,
    ) -> Result<(u16, String), DependencyError> {
        use DependencyError::*;
        let mut command = self.gh(repository)?;
        command
            .args(["api", "--hostname", HOST, "--include"])
            .args(args)
            .env("GH_PROMPT_DISABLED", "1")
            .stdin(if input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let answer = async {
            let mut child = command.spawn()?;
            if let (Some(mut stdin), Some(input)) = (child.stdin.take(), input) {
                // It stops reading when it fails, and then the answer says so.
                let _ = stdin.write_all(&input).await;
            }
            child.wait_with_output().await
        };
        let reply = tokio::time::timeout(TIMEOUT, answer)
            .await
            .map_err(|_| GhOffline)?
            .map_err(|e| match e.kind() {
                std::io::ErrorKind::NotFound => GhMissing,
                _ => GhOffline,
            })?;
        // gh api --include writes the HTTP status even when the request was refused.
        // Never forward a raw CLI diagnostic, account record or repository response to the UI.
        let raw = std::str::from_utf8(&reply.stdout).map_err(|_| GhOffline)?;
        let Some((headers, body)) = raw.split_once("\r\n\r\n") else {
            return Err(
                if reply.status.code() == Some(4)
                    || reply.stderr.windows(13).any(|s| s == b"gh auth login")
                {
                    GhLogin
                } else {
                    GhOffline
                },
            );
        };
        let status = headers.split_whitespace().nth(1);
        let status: u16 = status.and_then(|it| it.parse().ok()).ok_or(GhOffline)?;
        let good = reply.status.success();
        if status == 401 {
            return Err(GhLogin);
        }
        if status == 429
            || headers
                .lines()
                .any(|h| h.eq_ignore_ascii_case("x-ratelimit-remaining: 0"))
                && !good
        {
            return Err(GhLimited);
        }
        if good != (200..300).contains(&status) {
            return Err(GhOffline);
        }
        Ok((status, body.to_owned()))
    }

    // A late error from an earlier session must not clear a newer login.
    fn unavailable(&self, ready: &Ready, error: DependencyError) -> TaskError {
        self.state.send_if_modified(|current| {
            if !matches!(current, CodeAccess::Ready(now) if now.identity == ready.identity) {
                return false;
            }
            *current = CodeAccess::Unavailable(error);
            true
        });
        error.into()
    }

    async fn repository_query<T: DeserializeOwned>(
        &self,
        ready: &Ready,
        folders: (&str, &str),
        args: &[&str],
    ) -> Result<T, TaskError> {
        let graph = match self.github::<Graph<T>>(args, Some(folders)).await {
            Ok(graph) => graph.data,
            Err(DependencyError::GhOffline) => return Err(TaskError::RepositoryUnavailable),
            Err(error) => return Err(self.unavailable(ready, error)),
        };
        if graph.viewer.database_id != ready.account_id {
            return Err(self.unavailable(ready, DependencyError::GhLogin));
        }
        self.still_current(ready)?;
        graph.repository.ok_or(TaskError::RepositoryUnavailable)
    }

    pub(super) async fn github_object(
        &self,
        ready: &Ready,
        project: &Project,
        number: i32,
    ) -> Result<GitHubObject, TaskError> {
        let missing =
            || TaskError::Refused("Check the issue or pull request number in this repository.");
        if number < 1 {
            return Err(missing());
        }
        let binding = project.binding.as_ref().ok_or(TaskError::BindingChanged)?;
        let (owner, name) = binding
            .full_name
            .split_once('/')
            .ok_or(TaskError::BindingChanged)?;
        let repo: ObjectRepository = self
            .repository_query(
                ready,
                (&project.root, &project.common_dir),
                &[
                    "graphql",
                    "-f",
                    OBJECT_QUERY,
                    "-f",
                    &format!("owner={owner}"),
                    "-f",
                    &format!("name={name}"),
                    "-F",
                    &format!("number={number}"),
                ],
            )
            .await
            .map_err(|error| match error {
                TaskError::RepositoryUnavailable => TaskError::Refused(
                    "Check repository access and the issue or pull request number.",
                ),
                other => other,
            })?;
        if repo.database_id != binding.repository_id {
            return Err(TaskError::BindingChanged);
        }
        let object = repo.issue_or_pull_request.ok_or_else(missing)?;
        if object.repository.database_id != binding.repository_id {
            return Err(TaskError::BindingChanged);
        }
        if object.number != number || object.id.trim().is_empty() || object.id.len() > super::ID_MAX
        {
            return Err(missing());
        }
        Ok(GitHubObject {
            host: binding.host.clone(),
            repository_id: repo.database_id,
            node_id: object.id,
            number,
            object_type: object.object_type,
        })
    }

    pub(crate) async fn repository(
        &self,
        ready: &Ready,
        (root, common_dir): (&str, &str),
        remote: Option<&str>,
        target: Option<&str>,
    ) -> Result<(GitHubBinding, String), TaskError> {
        let (remote, owner, name) = self.remote_name((root, common_dir), remote).await?;
        let branch = target.map(|s| git_ref(s.to_owned())).transpose()?;
        let requested = branch.as_deref().unwrap_or_default();
        let repo: Repository = self
            .repository_query(
                ready,
                (root, common_dir),
                &[
                    "graphql",
                    "-f",
                    QUERY,
                    "-f",
                    &format!("owner={owner}"),
                    "-f",
                    &format!("name={name}"),
                    "-f",
                    &format!("branch=refs/heads/{requested}"),
                ],
            )
            .await?;
        let chosen = if branch.is_some() {
            repo.requested
        } else {
            repo.default_branch_ref
        };
        let reference = chosen.ok_or(TaskError::RepositoryUnavailable)?;
        let oid = reference.target.oid;
        if repo.database_id == 0
            || !repo
                .name_with_owner
                .eq_ignore_ascii_case(&format!("{owner}/{name}"))
            || branch.is_some_and(|b| b != reference.name)
            || oid.len() != 40
            || !oid.bytes().all(|x| x.is_ascii_hexdigit())
        {
            return Err(TaskError::RepositoryUnavailable);
        }
        let binding = GitHubBinding {
            host: HOST.into(),
            repository_id: repo.database_id,
            full_name: repo.name_with_owner,
            account_id: ready.account_id,
            remote,
            base_sha: oid,
        };
        Ok((binding, git_ref(reference.name)?))
    }
}

#[cfg(target_os = "macos")]
async fn core_id(socket: &Path) -> Result<String, DependencyError> {
    use herdr_client as hc;
    let (_, events) = hc::subscribe(socket).await.map_err(|error| match error {
        hc::Fault::Outdated => DependencyError::CoreOutdated,
        _ => DependencyError::CoreUnavailable,
    })?;
    Ok(events.core_id().to_owned())
}

#[cfg(not(target_os = "macos"))]
async fn core_id(_: &Path) -> Result<String, DependencyError> {
    Err(DependencyError::CoreMissing)
}

const QUERY: &str = "query=query($owner:String!, $name:String!, $branch:String!) {
    viewer { databaseId }
    repository(owner:$owner, name:$name) {
        databaseId nameWithOwner
        defaultBranchRef { name target { oid } }
        requested:ref(qualifiedName:$branch) { name target { oid } }
    }
}";

const OBJECT_QUERY: &str = "query=query($owner:String!, $name:String!, $number:Int!) {
    viewer { databaseId }
    repository(owner:$owner, name:$name) {
        databaseId
        issueOrPullRequest(number:$number) {
            __typename
            ... on Issue { id number repository { databaseId } }
            ... on PullRequest { id number repository { databaseId } }
        }
    }
}";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ObjectRepository {
    database_id: u64,
    issue_or_pull_request: Option<Object>,
}

#[derive(Deserialize)]
struct Object {
    repository: RepositoryId,
    id: String,
    number: i32,
    #[serde(rename = "__typename")]
    object_type: GitHubType,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RepositoryId {
    database_id: u64,
}

#[derive(Deserialize)]
struct Graph<T> {
    data: Data<T>,
}

#[derive(Deserialize)]
struct Data<T> {
    viewer: Viewer,
    repository: Option<T>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Viewer {
    database_id: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Repository {
    database_id: u64,
    name_with_owner: String,
    default_branch_ref: Option<Reference>,
    requested: Option<Reference>,
}

#[derive(Deserialize)]
struct Reference {
    name: String,
    target: Target,
}

#[derive(Deserialize)]
struct Target {
    oid: String,
}

impl Dependencies {
    #[cfg(target_os = "macos")]
    async fn git(
        &self,
        (root, common_dir): (&str, &str),
        args: &'static [&'static str],
        name: &str,
    ) -> Result<String, TaskError> {
        let tools = self.tools.clone();
        let (root, common, name) = (root.to_owned(), common_dir.to_owned(), name.to_owned());
        let asked = tokio::task::spawn_blocking(move || {
            let git = tools.outside(&root, &common, &[])?;
            let name = Some(name.as_str()).filter(|name| !name.is_empty());
            let args: Vec<_> = args.iter().copied().chain(name).collect();
            git.read(Path::new(&root), &args)
        });
        let answer = asked.await.ok().and_then(Result::ok);
        answer
            .and_then(|answer| String::from_utf8(answer).ok())
            .ok_or(TaskError::Refused("Check the project’s Git remotes."))
    }

    /// Without a core nobody gets here.
    #[cfg(not(target_os = "macos"))]
    async fn git(
        &self,
        _: (&str, &str),
        _: &'static [&'static str],
        _: &str,
    ) -> Result<String, TaskError> {
        Err(DependencyError::CoreMissing.into())
    }

    pub(super) async fn remotes(&self, repository: (&str, &str)) -> Result<Vec<String>, TaskError> {
        let list = self.git(repository, &["remote"], "").await?;
        Ok(list.lines().map(str::to_owned).collect())
    }

    /// Resolve the fetch URL as Git sees it. A fork with multiple remotes needs an explicit choice.
    async fn remote_name(
        &self,
        repository: (&str, &str),
        selected: Option<&str>,
    ) -> Result<(String, String, String), TaskError> {
        let missing = || TaskError::Refused("Choose a GitHub remote for this project.");
        let remotes = self.remotes(repository).await?;
        let name = match selected {
            Some(name) if remotes.iter().any(|remote| remote == name) => name,
            None if remotes.len() == 1 => remotes[0].as_str(),
            _ => return Err(missing()),
        };
        let urls = self
            .git(repository, &["remote", "get-url", "--all", "--"], name)
            .await?;
        let mut urls = urls.lines();
        let url = urls.next().ok_or_else(missing)?;
        if urls.next().is_some() {
            return Err(missing());
        }
        let path = [
            "git@github.com:",
            "https://github.com/",
            "ssh://git@github.com/",
        ]
        .iter()
        .find_map(|prefix| url.strip_prefix(prefix))
        .ok_or_else(missing)?;
        let path = path.trim_end_matches('/');
        let (owner, repo) = path
            .strip_suffix(".git")
            .unwrap_or(path)
            .split_once('/')
            .ok_or_else(missing)?;
        if [owner, repo].iter().any(|s| {
            s.is_empty()
                || matches!(*s, "." | "..")
                || !s
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-._".contains(&b))
        }) {
            return Err(missing());
        }
        Ok((name.to_owned(), owner.to_owned(), repo.to_owned()))
    }
}
