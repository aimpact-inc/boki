//! Brings an accepted candidate into a local branch, by fast-forward only. It never pushes, and what
//! it records says nothing about GitHub. See sections 4 and 5 of `docs/boki-code.md`.
//!
//! The caller checks first that `hc` and GitHub are ready, that the account can read the bound
//! repository, that the project allows a local delivery, and that the acceptance is for this
//! candidate on this base. Nothing here looks at any of that, or uses the network.
//!
//! Known limits: a file or setting that appears between the last check and the write can be missed,
//! and an ignored file is then overwritten. What is recorded about the acceptance after the claim
//! stops nothing. A damaged row that holds a branch has no way out yet. A disk that can't lock a
//! folder is refused. The clean-up sees no process that left the folder, and can't judge one with a
//! submodule.

mod cleanup;
pub(crate) mod inspect;
mod records;
mod turn;
mod write;

use std::collections::HashSet;
use std::ffi::OsString;
use std::fs::{self, File};
use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use byok_kernel::TenantId;
use byok_store::runs::RowCheck;
use byok_store::{SqliteStore, StoreError};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use crate::command::Tools;
use records::{Claim, Records};
use turn::Turn;

const ID_MAX: usize = 128;
const PATH_MAX: usize = 4_096;
const REF_MAX: usize = 250;
/// How often to ask again for a [`Turn`]. Another delivery to the repository is soon done.
const TURN_LOOKS: u32 = 20;
const TURN_PAUSE: Duration = Duration::from_millis(100);

/// Which commit goes where.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Aim {
    /// The main folder of the project.
    pub root: String,
    /// The Git directory that all its worktrees share.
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
    /// Only the original run can establish ownership. Older records cannot authorize removal.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner: Option<crate::git::WorktreeIdentity>,
    /// Canonical.
    pub folder: String,
}

/// What the user at this computer confirmed. It has no `Deserialize`, so that no message, tool or
/// phone can be read as one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Order {
    /// Made by the caller for one press of the button. It writes at most once, whatever comes of it.
    pub request: String,
    /// The task that was accepted, and the request that did it.
    pub task: String,
    pub acceptance: String,
    pub repository: Repository,
    pub aim: Aim,
    /// The [`Preview::place`] that the user saw. Another one is refused.
    pub place: Option<Place>,
    pub checkout: Option<Checkout>,
}

/// What the user at this computer gave up on. Like an [`Order`], it can't be read from a message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Close {
    pub request: String,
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
    /// A changed file needs a program such as Git LFS. Or one that isn't in the change does, and may
    /// itself have been edited: Boki doesn't run the program to find out.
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
    pub task: String,
    pub acceptance: String,
    pub repository: Repository,
    pub aim: Aim,
    pub place: Option<Place>,
    pub checkout: Option<Checkout>,
    pub outcome: Outcome,
    pub created_at: u64,
    pub settled_at: Option<u64>,
    /// Somebody works on it right now: this Boki, another one, or a Git command that was left over
    /// from one that crashed. A list only knows of this Boki.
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
    /// It was begun, and nobody knows yet what came of it. [`Deliveries::reconcile`] looks.
    Unknown { why: Unclear },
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
    /// The user gave up on finding out. It says nothing about the branch, and isn't a delivery.
    Closed { why: Unclear },
}

/// What kept the last look from an answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Unclear {
    /// Nobody has looked since it was begun.
    NotLooked,
    /// Another Git command runs, or one that crashed left its lock.
    Locked,
    /// The folder is gone, or isn't the main folder of the repository any more.
    RepositoryChanged,
    /// The target only points to another branch by now.
    TargetIsAlias,
    /// Git gave no usable answer.
    Unreadable,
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
    /// Git still lists a folder for the branch, and it is gone or can't be read.
    Missing,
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
    pub root: String,
    pub common_dir: String,
    /// The delivered commit, and the request that delivered it.
    pub candidate: String,
    pub request: String,
    /// Why it can't go yet. Empty: nothing was seen at [`Self::looked_at`].
    pub reasons: Vec<Keep>,
    pub looked_at: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Keep {
    /// Nobody could look at all of it, or not yet. One with a submodule stays like this.
    NotChecked,
    /// The original linked worktree of this task could not be verified.
    NotAWorktree,
    /// Processes work in it.
    InUse,
    /// It has commits, changes or untracked files that the candidate doesn't.
    NotInCandidate,
    /// It has files that Git ignores. That can be a build, and just as well a `.env`.
    Ignored,
    /// Git was told to overlook changes in some of its files.
    Overlooked,
    /// Its `HEAD` was at commits that no branch has. Only the log in there still names them.
    TakenBack,
    /// Its index is locked: a Git command runs there, or one was killed.
    Locked,
}

/// Deliveries in the order they were made.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Listed {
    pub deliveries: Vec<Delivery>,
    /// The requests of those that only a newer Boki can read, and of those that nobody can.
    pub newer: Vec<String>,
    pub damaged: Vec<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum DeliveryError {
    /// The caller has to pass something else.
    #[error("{0}")]
    Refused(&'static str),
    #[error("This request was already used for something else.")]
    RequestReused,
    /// The request that has to be settled first. None: something else writes to the repository.
    #[error("Another delivery to this project isn’t finished.")]
    Busy { request: Option<String> },
    /// A row that the caller decided on has another revision by now.
    #[error("Something changed since this was accepted. Check it, then try again.")]
    AcceptanceChanged,
    #[error("This delivery isn’t in Boki.")]
    NoDelivery,
    #[error("This was saved by a newer Boki. Update Boki to change it.")]
    NeedsNewerBoki,
    #[error("This delivery can’t be read.")]
    Damaged,
    #[error("Git gave no usable answer. Try again.")]
    Unreadable,
    #[error(transparent)]
    Store(#[from] StoreError),
}

type Busy = watch::Sender<HashSet<String>>;

/// One per data directory. Clones share it.
#[derive(Clone)]
pub struct Deliveries {
    records: Arc<Records>,
    tools: Arc<Tools>,
    /// The requests that this process works on.
    live: Busy,
    /// The Git directories that it works on. Others only see the [`Turn`].
    repositories: Busy,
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
            tools: Arc::new(Tools::new(environment)),
            live: watch::Sender::new(HashSet::new()),
            repositories: watch::Sender::new(HashSet::new()),
        }
    }

    /// It changes nothing, not even an index.
    pub async fn preview(&self, aim: Aim) -> Result<Preview, DeliveryError> {
        let tools = self.tools.clone();
        let aim = blocking(move || aim.checked()).await??;
        let seen = blocking(move || {
            let git = tools.outside(&aim.root, &aim.common_dir, &[])?;
            inspect::inspect(&git, &aim)
        });
        seen.await?.map_err(|_| DeliveryError::Unreadable)
    }

    /// Goes on when the caller stops waiting. A request that is known already writes nothing: the
    /// answer is what came of it, looked up again when that is unknown.
    ///
    /// `checks` are the rows that made the caller sure of the acceptance. When one of them has
    /// changed, nothing is begun.
    pub async fn deliver(
        &self,
        order: Order,
        checks: Vec<RowCheck>,
        now: u64,
    ) -> Result<Delivery, DeliveryError> {
        self.deliver_verified(order, checks, now, async { Ok(()) })
            .await
    }

    /// The caller rechecks its authority after any wait for the repository turn.
    pub(crate) async fn deliver_verified(
        &self,
        order: Order,
        checks: Vec<RowCheck>,
        now: u64,
        verify: impl Future<Output = Result<(), DeliveryError>> + Send + 'static,
    ) -> Result<Delivery, DeliveryError> {
        let this = self.clone();
        let done = tokio::spawn(async move { this.run(order, checks, now, verify).await });
        done.await.map_err(stopped)?
    }

    async fn run(
        &self,
        order: Order,
        checks: Vec<RowCheck>,
        now: u64,
        verify: impl Future<Output = Result<(), DeliveryError>>,
    ) -> Result<Delivery, DeliveryError> {
        let began = Instant::now();
        let input = records::digest(&order)?;
        let order = blocking(move || order.checked()).await??;
        let _live = enter(&self.live, &order.request).await;
        // Before the claim, so that nobody can take this for a delivery that broke off.
        let (turn, _queue) = self.turn(&order.aim, &order.request, false).await?;
        let turn = match turn {
            Turn::Held(turn) => Some(turn),
            Turn::Unusable => None,
            Turn::Taken => {
                return match self.records.known(&order.request, &input).await? {
                    Some(known) => Ok(known.in_other_hands()),
                    None => Err(DeliveryError::Busy {
                        request: self.records.open(&order.aim).await?,
                    }),
                };
            }
        };
        if let Some(known) = self.records.known(&order.request, &input).await? {
            return self.look(known, turn, now).await;
        }
        verify.await?;
        let claim = self.records.claim(&order, &input, &checks, now);
        let delivery = match claim.await? {
            Claim::Known(known) => return self.look(known, turn, now).await,
            Claim::New(delivery) => delivery,
        };
        let tools = self.tools.clone();
        // The turn comes back, because it ends after the receipt.
        let (outcome, _turn) = blocking(move || {
            let folders = folders(order.place.as_ref(), order.checkout.as_ref());
            let git = tools.outside(&order.aim.root, &order.aim.common_dir, &folders);
            let outcome = match (git, &turn) {
                (Ok(git), Some(turn)) => write::deliver(&git, &order, turn),
                _ => Outcome::Refused {
                    why: Blocked::Unreadable,
                },
            };
            (outcome, turn)
        })
        .await?;
        let now = now.saturating_add(began.elapsed().as_millis() as u64);
        self.records.settle(&delivery.request, outcome, now).await
    }

    /// Only reads the repository. What is still unknown afterwards needs another look later, or
    /// [`Self::close`].
    pub async fn reconcile(&self, request: &str, now: u64) -> Result<Delivery, DeliveryError> {
        let _live = enter(&self.live, request).await;
        let known = self.known(request).await?;
        if known.outcome.is_settled() {
            return Ok(known);
        }
        let (turn, _queue) = self.turn(&known.aim, request, true).await?;
        let turn = match turn {
            Turn::Held(turn) => Some(turn),
            Turn::Unusable => None,
            Turn::Taken => return Ok(self.known(request).await?.in_other_hands()),
        };
        // Whoever had the turn can have settled it.
        self.look(self.known(request).await?, turn, now).await
    }

    /// Ends a delivery that stays unknown, so that its branch is free for another. It looks once
    /// more, and an answer that this gives is recorded instead. It never writes to the repository.
    /// While somebody works on the delivery it is [`DeliveryError::Busy`].
    pub async fn close(&self, close: Close, now: u64) -> Result<Delivery, DeliveryError> {
        let seen = self.reconcile(&close.request, now).await?;
        if seen.running {
            let request = Some(close.request);
            return Err(DeliveryError::Busy { request });
        }
        let Outcome::Unknown { why } = seen.outcome else {
            return Ok(seen);
        };
        let closed = Outcome::Closed { why };
        self.records.settle(&close.request, closed, now).await
    }

    async fn known(&self, request: &str) -> Result<Delivery, DeliveryError> {
        let known = self.records.delivery(request).await?;
        known.ok_or(DeliveryError::NoDelivery)
    }

    /// `_turn` is held until the answer is saved.
    async fn look(
        &self,
        delivery: Delivery,
        _turn: Option<File>,
        now: u64,
    ) -> Result<Delivery, DeliveryError> {
        if delivery.outcome.is_settled() {
            return Ok(delivery);
        }
        let (tools, request) = (self.tools.clone(), delivery.request.clone());
        let outcome = blocking(move || {
            let aim = &delivery.aim;
            let folders = folders(delivery.place.as_ref(), delivery.checkout.as_ref());
            match tools.outside(&aim.root, &aim.common_dir, &folders) {
                Ok(git) => inspect::read_back(&git, aim, true),
                Err(fault) => Outcome::Unknown { why: fault.into() },
            }
        });
        self.records.settle(&request, outcome.await?, now).await
    }

    /// Whatever this process does in the repository comes first. That can take as long as a write,
    /// so without `queue` another delivery to the same branch isn't waited for. Others get a moment.
    async fn turn(
        &self,
        aim: &Aim,
        request: &str,
        queue: bool,
    ) -> Result<(Turn, Option<Live>), DeliveryError> {
        let mut seen = self.repositories.subscribe();
        let place = loop {
            if let Some(place) = try_enter(&self.repositories, &aim.common_dir) {
                break place;
            }
            if !queue && self.is_open_to_another(aim, request).await? {
                return Ok((Turn::Taken, None));
            }
            let free = seen.wait_for(|busy| !busy.contains(&aim.common_dir));
            let _ = tokio::time::timeout(TURN_PAUSE, free).await;
        };
        for look in 0..TURN_LOOKS {
            if look > 0 {
                tokio::time::sleep(TURN_PAUSE).await;
            }
            let common_dir = aim.common_dir.clone();
            let turn = blocking(move || turn::take(&common_dir)).await?;
            if !matches!(turn, Turn::Taken) {
                return Ok((turn, Some(place)));
            }
            if self.is_open_to_another(aim, request).await? {
                break;
            }
        }
        Ok((Turn::Taken, None))
    }

    async fn is_open_to_another(&self, aim: &Aim, request: &str) -> Result<bool, DeliveryError> {
        let open = self.records.open(aim).await?;
        Ok(open.is_some_and(|open| open != request))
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

    /// What [`Self::cleanup`] found last, without another look.
    pub async fn left(&self, checkout: &str) -> Result<Option<Cleanup>, DeliveryError> {
        self.records.cleanup(checkout).await
    }

    /// Looks whether the checkout could go, and saves that. A delivery only notes that nobody has
    /// looked yet. None: nothing from it was delivered.
    ///
    /// `made` is the commit of what the checkout had when its work was done. That is the delivered
    /// one, or one with the same change on another base, which the caller keeps.
    pub async fn cleanup(
        &self,
        checkout: &str,
        made: &str,
        now: u64,
    ) -> Result<Option<Cleanup>, DeliveryError> {
        let Some(known) = self.records.cleanup(checkout).await? else {
            return Ok(None);
        };
        let (tools, seen, made) = (self.tools.clone(), known.clone(), made.to_owned());
        let reasons = blocking(move || cleanup::reasons(&tools, &seen, &made)).await?;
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
            delivery.running = !delivery.outcome.is_settled() && live.contains(&delivery.request);
        }
        listed
    }
}

/// Its key is taken in this process until it is dropped.
struct Live {
    all: Busy,
    key: String,
}

fn try_enter(all: &Busy, key: &str) -> Option<Live> {
    let entered = all.send_if_modified(|busy| busy.insert(key.to_owned()));
    entered.then(|| Live {
        all: all.clone(),
        key: key.to_owned(),
    })
}

async fn enter(all: &Busy, key: &str) -> Live {
    let mut seen = all.subscribe();
    loop {
        if let Some(live) = try_enter(all, key) {
            return live;
        }
        // It can't fail while `all` is a sender.
        let _ = seen.wait_for(|busy| !busy.contains(key)).await;
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        self.all.send_modify(|live| {
            live.remove(&self.key);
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

fn folders<'a>(place: Option<&'a Place>, checkout: Option<&'a Checkout>) -> Vec<&'a str> {
    let place = place.map(|it| &*it.folder);
    let checkout = checkout.map(|it| &*it.folder);
    place.into_iter().chain(checkout).collect()
}

impl Outcome {
    /// It stays as it is, and the branch is free for the next delivery.
    pub fn is_settled(self) -> bool {
        !matches!(self, Self::Unknown { .. })
    }
}

impl Delivery {
    fn in_other_hands(self) -> Self {
        Self {
            running: !self.outcome.is_settled(),
            ..self
        }
    }
}

impl Order {
    fn checked(mut self) -> Result<Self, DeliveryError> {
        self.aim = self.aim.checked()?;
        let checkout = self.checkout.as_ref();
        let ids = [&self.request, &self.task, &self.acceptance]
            .map(Some)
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
        Ok(self)
    }
}

impl Aim {
    /// With one spelling of the Git directory, because the turn to write goes by it.
    fn checked(mut self) -> Result<Self, DeliveryError> {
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
        let real = fs::canonicalize(&self.common_dir).ok();
        if let Some(real) = real.as_ref().and_then(|real| real.to_str()) {
            self.common_dir = real.into();
        }
        Ok(self)
    }

    pub fn branch(&self) -> &str {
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
