//! Brings an accepted candidate into a local branch, by fast-forward only. It never pushes, and what
//! it records says nothing about GitHub. See sections 4 and 5 of `docs/boki-code.md`.
//!
//! The caller checks first that `hc` and GitHub are ready, that the account can read the bound
//! repository, that the project allows a local delivery, and that the acceptance is for this
//! candidate on this base. Nothing here looks at any of that, or uses the network.

mod cleanup;
mod command;
mod inspect;
mod records;
mod write;

use std::collections::HashSet;
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use byok_kernel::TenantId;
use byok_store::{SqliteStore, StoreError};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use command::Git;
use records::{Claim, Records};

const ID_MAX: usize = 128;
const PATH_MAX: usize = 4_096;
const REF_MAX: usize = 250;

/// Which commit goes where.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Aim {
    /// The main folder of the project.
    pub root: String,
    /// The canonical Git directory that all its worktrees share.
    pub common_dir: String,
    /// In full, as in `refs/heads/main`.
    pub target: String,
    /// The full id of the commit that the target has to be at: the base of what was accepted.
    pub expected: String,
    /// The full id of the accepted commit.
    pub candidate: String,
}

/// The GitHub repository that the Host found the project bound to. It is only recorded.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Repository {
    pub host: String,
    pub id: u64,
}

/// Where the task worked.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Checkout {
    pub id: String,
    /// Canonical.
    pub folder: String,
}

/// What the user at this computer confirmed. It has no `Deserialize`, so that no message, tool or
/// phone can be read as one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Order {
    /// Made by the caller for one press of the button. It writes at most once, whatever comes of it.
    pub request: String,
    pub acceptance: String,
    pub repository: Repository,
    pub aim: Aim,
    /// The [`Preview::place`] that the user saw. Another one is refused.
    pub place: Option<Place>,
    pub checkout: Option<Checkout>,
}

/// A folder that has the target checked out.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Place {
    pub folder: String,
    /// It is a linked worktree and not the main folder.
    pub linked: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Preview {
    pub verdict: Verdict,
    /// The short name, for a button.
    pub branch: String,
    /// Where the target is now.
    pub now: Option<String>,
    /// The folder whose files would change. None: the target is checked out nowhere.
    pub place: Option<Place>,
    /// From the target to the candidate. None when it was not compared.
    pub change: Option<Change>,
    /// Git would run a hook after such a change, and Boki runs none.
    pub skips_hook: bool,
    /// The first files behind the verdict, relative to the place, and how many there are.
    pub files: Vec<PathBuf>,
    pub file_count: usize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Change {
    pub commits: u64,
    pub files: usize,
    pub added_lines: u64,
    pub removed_lines: u64,
    pub binary_files: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Ready,
    /// The target has the candidate already.
    UpToDate,
    Blocked(Blocked),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Blocked {
    /// The folder isn't the main folder of the repository any more.
    RepositoryChanged,
    TargetMissing,
    /// The target only points to another branch.
    TargetIsAlias,
    /// The commit, or a file of it, isn't in the local repository.
    CandidateMissing,
    NotFastForward,
    /// It could still be a fast-forward, but not from the accepted base.
    TargetMoved,
    /// The target is checked out in another place than the user saw.
    PlaceChanged,
    /// Git knows a folder for the target that can't be read.
    PlaceMissing,
    CheckedOutTwice,
    /// A merge, rebase, cherry-pick, revert or bisect.
    OperationInProgress,
    /// Another Git command runs, or one that crashed left its lock.
    Locked,
    /// A hook that can forbid the change. Boki runs none, and doesn't go around it either.
    Hook,
    /// A changed file needs a program such as Git LFS.
    Filter,
    Submodule,
    /// Tracked files have changes that aren't committed.
    Dirty,
    /// Git was told to overlook changes in a file that would be written.
    Overlooked,
    /// Untracked or ignored files would be overwritten.
    InTheWay,
    /// Two files of the candidate would be one on this disk.
    SameName,
    /// Git gave no usable answer.
    Unreadable,
    /// Git didn't take the change, and nothing is different.
    GitRefused,
}

/// One delivery to a local branch.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Delivery {
    pub request: String,
    pub kind: Kind,
    pub acceptance: String,
    pub repository: Repository,
    pub aim: Aim,
    pub place: Option<Place>,
    pub checkout: Option<Checkout>,
    pub outcome: Outcome,
    pub created_at: u64,
    pub settled_at: Option<u64>,
    /// This Boki works on it right now.
    #[serde(skip)]
    pub running: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// Only on this computer. GitHub has not heard of it.
    LocalFastForward,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Outcome {
    /// It was begun, and nobody has seen yet what came of it. [`Deliveries::reconcile`] looks.
    Unknown,
    /// Neither the branch nor a file changed.
    Refused { why: Blocked },
    /// The branch has the candidate.
    Delivered {
        folder: FolderNow,
        /// It was only found there: the branch had it before, or the answer was lost.
        found: bool,
    },
    /// The branch doesn't have the candidate, and this delivery is over.
    NotDelivered {
        branch: BranchNow,
        folder: FolderNow,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BranchNow {
    Expected,
    Elsewhere,
    Missing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FolderNow {
    NotCheckedOut,
    /// It has the files from before. With a delivered branch, Git shows the candidate taken back
    /// as a staged change there.
    Expected,
    /// It has the files of the candidate, or of what the branch moved on to. Without a delivered
    /// branch they are staged there, and `git merge --ff-only <candidate>` finishes it.
    Candidate,
    /// Anything else: a part of the change, or what somebody edited since.
    Changed,
}

/// The checkout of a delivered task, which is still there. Nothing here deletes it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cleanup {
    pub checkout: Checkout,
    pub common_dir: String,
    /// The delivered commit, and the request that delivered it.
    pub candidate: String,
    pub request: String,
    /// Why it can't go yet. Empty: nothing was seen at [`Self::looked_at`].
    pub reasons: Vec<Keep>,
    pub looked_at: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Keep {
    /// Nobody could look, or not yet.
    NotChecked,
    /// It is gone, or not a linked worktree of the project.
    NotAWorktree,
    /// Processes work in it.
    InUse,
    /// It has commits, changes or untracked files that the candidate doesn't.
    NotInCandidate,
}

/// Deliveries in the order they were made, and the ids of those that need a newer Boki.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Listed {
    pub deliveries: Vec<Delivery>,
    pub newer: Vec<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum DeliveryError {
    /// The caller has to pass something else.
    #[error("{0}")]
    Refused(&'static str),
    #[error("This request was already used for something else.")]
    RequestReused,
    /// The request that has to be settled first.
    #[error("Another delivery to this branch isn’t finished.")]
    Busy { request: String },
    #[error("This delivery isn’t in Boki.")]
    NoDelivery,
    #[error("This was saved by a newer Boki. Update Boki to change it.")]
    NeedsNewerBoki,
    #[error("Git gave no usable answer. Try again.")]
    Unreadable,
    #[error(transparent)]
    Store(#[from] StoreError),
}

/// One per data directory. Clones share it.
#[derive(Clone)]
pub struct Deliveries {
    records: Arc<Records>,
    git: Arc<Git>,
    /// The requests that this process works on.
    live: watch::Sender<HashSet<String>>,
}

impl Deliveries {
    /// `environment` is the one of the user's login shell. It says where `git` and the user's
    /// settings are.
    pub fn new(
        store: Arc<SqliteStore>,
        tenant: TenantId,
        environment: impl IntoIterator<Item = (OsString, OsString)>,
    ) -> Self {
        Self {
            records: Arc::new(Records::new(store, tenant)),
            git: Arc::new(Git::new(environment)),
            live: watch::Sender::new(HashSet::new()),
        }
    }

    /// It changes nothing, not even an index.
    pub async fn preview(&self, aim: Aim) -> Result<Preview, DeliveryError> {
        aim.check()?;
        let git = self.git.clone();
        blocking(move || inspect::inspect(&git, &aim))
            .await?
            .map_err(|_| DeliveryError::Unreadable)
    }

    /// Goes on when the caller stops waiting. A request that is known already writes nothing: the
    /// answer is what came of it, looked up again when that is unknown.
    pub async fn deliver(&self, order: Order, now: u64) -> Result<Delivery, DeliveryError> {
        order.check()?;
        let this = self.clone();
        let done = tokio::spawn(async move { this.run(order, now).await });
        done.await.map_err(stopped)?
    }

    async fn run(&self, order: Order, now: u64) -> Result<Delivery, DeliveryError> {
        let began = Instant::now();
        let _live = self.enter(&order.request).await;
        let delivery = match self.records.claim(&order, now).await? {
            Claim::Known(known) => return self.look(known, now).await,
            Claim::New(delivery) => delivery,
        };
        let git = self.git.clone();
        let outcome = blocking(move || write::deliver(&git, &order)).await?;
        let now = now.saturating_add(began.elapsed().as_millis() as u64);
        self.settle(delivery, outcome, now).await
    }

    /// Only reads the repository. What is still unknown afterwards needs another look later, for
    /// one when a Git command that Boki began still runs.
    pub async fn reconcile(&self, request: &str, now: u64) -> Result<Delivery, DeliveryError> {
        let _live = self.enter(request).await;
        let known = self.records.delivery(request).await?;
        self.look(known.ok_or(DeliveryError::NoDelivery)?, now)
            .await
    }

    async fn look(&self, delivery: Delivery, now: u64) -> Result<Delivery, DeliveryError> {
        if delivery.outcome != Outcome::Unknown {
            return Ok(delivery);
        }
        let (git, aim) = (self.git.clone(), delivery.aim.clone());
        let outcome = blocking(move || inspect::read_back(&git, &aim, true)).await?;
        self.settle(delivery, outcome, now).await
    }

    async fn settle(
        &self,
        delivery: Delivery,
        outcome: Outcome,
        now: u64,
    ) -> Result<Delivery, DeliveryError> {
        if outcome == Outcome::Unknown {
            return Ok(delivery);
        }
        let delivery = self.records.settle(&delivery.request, outcome, now).await?;
        if let (Outcome::Delivered { .. }, Some(checkout)) = (outcome, &delivery.checkout) {
            // The delivery is done whatever comes of this, and the row says that nobody looked.
            let _ = self.cleanup(&checkout.id, now).await;
        }
        Ok(delivery)
    }

    /// What the Host has to [`Self::reconcile`] after a start and after a lost answer.
    pub async fn unsettled(&self) -> Result<Listed, DeliveryError> {
        let listed = self.records.unsettled().await?;
        Ok(self.with_running(listed))
    }

    pub async fn of(&self, acceptance: &str) -> Result<Listed, DeliveryError> {
        let listed = self.records.of(acceptance).await?;
        Ok(self.with_running(listed))
    }

    /// Looks again whether the checkout could go. None: nothing from it was delivered.
    pub async fn cleanup(
        &self,
        checkout: &str,
        now: u64,
    ) -> Result<Option<Cleanup>, DeliveryError> {
        let Some(known) = self.records.cleanup(checkout).await? else {
            return Ok(None);
        };
        let git = self.git.clone();
        let seen = known.clone();
        let reasons = blocking(move || cleanup::reasons(&git, &seen)).await?;
        let found = Cleanup {
            reasons,
            looked_at: now,
            ..known.clone()
        };
        self.records.looked(&known, found).await.map(Some)
    }

    fn with_running(&self, mut listed: Listed) -> Listed {
        let live = self.live.borrow();
        for delivery in &mut listed.deliveries {
            delivery.running =
                delivery.outcome == Outcome::Unknown && live.contains(&delivery.request);
        }
        listed
    }

    /// Waits for whoever works on the same request in this process.
    async fn enter(&self, request: &str) -> Live {
        let mut seen = self.live.subscribe();
        loop {
            let entered = self
                .live
                .send_if_modified(|live| live.insert(request.to_owned()));
            if entered {
                return Live {
                    all: self.live.clone(),
                    request: request.to_owned(),
                };
            }
            // It can't fail while this has a sender.
            let _ = seen.wait_for(|live| !live.contains(request)).await;
        }
    }
}

struct Live {
    all: watch::Sender<HashSet<String>>,
    request: String,
}

impl Drop for Live {
    fn drop(&mut self) {
        self.all.send_modify(|live| {
            live.remove(&self.request);
        });
    }
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, DeliveryError> {
    tokio::task::spawn_blocking(work).await.map_err(stopped)
}

fn stopped(error: tokio::task::JoinError) -> DeliveryError {
    StoreError::Backend(error.into()).into()
}

impl Order {
    fn check(&self) -> Result<(), DeliveryError> {
        self.aim.check()?;
        let checkout = self.checkout.as_ref();
        let ids = [Some(&self.request), Some(&self.acceptance)]
            .into_iter()
            .chain([Some(&self.repository.host), checkout.map(|it| &it.id)])
            .flatten();
        for id in ids {
            if id.is_empty() || id.len() > ID_MAX || !id.bytes().all(|b| b.is_ascii_graphic()) {
                return Err(DeliveryError::Refused("This delivery has no usable id."));
            }
        }
        let place = self.place.as_ref().map(|it| &it.folder);
        for folder in place.into_iter().chain(checkout.map(|it| &it.folder)) {
            check_path(folder)?;
        }
        Ok(())
    }
}

impl Aim {
    fn check(&self) -> Result<(), DeliveryError> {
        check_path(&self.root)?;
        check_path(&self.common_dir)?;
        // These go into the input of `git update-ref`, one to a line and parted by spaces.
        let target = self.target.strip_prefix("refs/heads/");
        if !target.is_some_and(|name| !name.is_empty())
            || self.target.len() > REF_MAX
            || self
                .target
                .contains(|c: char| c.is_whitespace() || c.is_control() || "~^:?*[\\\"".contains(c))
        {
            return Err(DeliveryError::Refused("Choose another branch."));
        }
        for commit in [&self.expected, &self.candidate] {
            // Zeros would mean a branch that doesn't exist yet.
            if ![40, 64].contains(&commit.len())
                || !commit
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                || commit.bytes().all(|b| b == b'0')
            {
                return Err(DeliveryError::Refused(
                    "This isn’t the full id of a commit.",
                ));
            }
        }
        Ok(())
    }

    fn branch(&self) -> &str {
        self.target
            .strip_prefix("refs/heads/")
            .unwrap_or(&self.target)
    }
}

fn check_path(path: &str) -> Result<(), DeliveryError> {
    if !path.starts_with('/') || path.len() > PATH_MAX || path.contains('\0') {
        return Err(DeliveryError::Refused(
            "Boki can’t use a folder with this name.",
        ));
    }
    Ok(())
}
