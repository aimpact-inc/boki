//! What comes next for a task that the user has started, and whether Boki does it by itself. Every
//! event only asks [`next`] again, and nothing else decides.

use serde::{Deserialize, Serialize};

use super::Phase;
use crate::tasks::{
    Allowance, Basis, CheckGap, Entry, FailedCheck, Missing, Stage, Step, Switch, TaskState,
    Verdict, Worth,
};

#[cfg(target_os = "macos")]
mod drive;
#[cfg(target_os = "macos")]
mod rows;

#[cfg(target_os = "macos")]
pub(super) use drive::{Driver, Failed};
#[cfg(target_os = "macos")]
pub(super) use rows::Stopped;

/// How often Boki runs one check of one version by itself, as long as it does not finish.
pub const TRIES_MAX: usize = 3;

/// How often Boki sends the work on one task back by itself, for good.
pub const FIXES_MAX: usize = 2;

/// What can come next. Accepting, merging, publishing and all that GitHub would see are for the user
/// alone: there must be no step for them here.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AutoStep {
    Check {
        check: String,
        definition: String,
    },
    AskReviews,
    /// And starts the run that puts it right.
    SendBack,
    Run,
}

impl AutoStep {
    /// Rather than a check.
    pub fn starts_agent(&self) -> bool {
        matches!(self, Self::SendBack | Self::Run)
    }
}

/// Why a step is due.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ground {
    NotRun,
    Unfinished,
    /// The project has changed the check since its last result.
    OtherDefinition,
    /// The user has queued the task.
    Queued,
    /// Its checks have failed.
    Failed,
}

/// Kept before Boki does something by itself, for good. The attempts are counted from these.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Intent {
    pub task: String,
    pub project: String,
    pub candidate: Option<String>,
    /// How far the record of the task went. One step is done once for each.
    pub record: u64,
    pub step: AutoStep,
    pub ground: Ground,
    pub at: u64,
    /// Also the id of its result in the record. For what starts an agent it is the thread.
    #[serde(skip)]
    pub request: String,
}

/// The last thing that the user stopped of a task: the checks of a version, or a run and with it the
/// version that it makes.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stop {
    pub candidate: Option<String>,
    pub run: Option<String>,
}

/// Who has the one place for checks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Place {
    Free,
    /// Boki by itself, for this task and this intent.
    Boki {
        request: String,
    },
    /// The user, for this task.
    User,
    Other,
}

/// A task that another one waits for, and that is not finished.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Before {
    pub title: String,
    /// It was cancelled, or only a newer Boki can read it. Waiting would be for nothing.
    pub is_gone: bool,
}

/// What it depends on whether Boki can start an agent for a task.
#[derive(Clone, Copy, Debug)]
pub struct Queue<'a> {
    /// How many starts the project has left.
    pub left: u32,
    pub before: &'a [Before],
    /// One more agent can work.
    pub has_room: bool,
}

/// All that the decision about one task depends on.
#[derive(Clone, Debug)]
pub struct Snapshot<'a> {
    pub basis: &'a Basis,
    pub verdict: &'a Verdict,
    /// Of the last run, whether or not the version is from it. None: it never ran.
    pub phase: Option<Phase>,
    /// See [`TaskAction::Automatic`](crate::tasks::TaskAction).
    pub on: bool,
    /// None: the user has not queued it as it is now.
    pub queue: Option<Queue<'a>>,
    /// They wait for checks of it.
    pub asked: bool,
    /// A reviewer is at work on it, whichever version that is about.
    pub reading: bool,
    /// None: the user has not allowed Boki to put right what fails.
    pub fixes: Option<Queue<'a>>,
    /// See [`TaskAction::PauseAll`](crate::tasks::TaskAction).
    pub paused: bool,
    /// What the user has stopped last.
    pub stop: Option<&'a Stop>,
    /// The thread of the last run.
    pub thread: Option<&'a str>,
    pub place: Place,
    /// Of this task, the oldest first. None: this Boki can't read all of them, or the last run.
    pub intents: Option<&'a [Intent]>,
    /// `hc` and GitHub are there, as far as anybody knows.
    pub ready: bool,
    /// After an attempt that could not begin.
    pub not_before: u64,
    pub now: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Next {
    /// Boki does it by itself right now.
    Runs {
        step: AutoStep,
        attempt: usize,
    },
    /// To be done now.
    Now(Due),
    /// It will be done without the user.
    Waits(Due, Waits),
    /// With a step, that is what Boki would do if it were allowed to.
    NeedsYou(Option<AutoStep>, Need),
    Nothing(Idle),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Due {
    pub step: AutoStep,
    pub ground: Ground,
    /// Out of [`TRIES_MAX`], or of [`FIXES_MAX`].
    pub attempt: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Waits {
    /// Another check runs.
    Turn,
    /// As many agents as can work do so.
    Agent,
    /// For the tasks that come first.
    Tasks,
    /// For `hc` or GitHub.
    Access,
    /// It could not begin. This is when Boki tries again.
    Until(u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Need {
    /// The user has stopped it.
    Stopped,
    /// It didn't finish in [`TRIES_MAX`] attempts.
    Tries,
    /// Boki began it, and could not keep what came of it.
    Unkept,
    /// It takes model use, which nobody has allowed.
    CostsModel,
    /// It is queued or could be put right, and the project has no start left.
    Starts,
    /// It waits for a task that will not be finished.
    Before,
    /// Boki has sent it back [`FIXES_MAX`] times.
    Fixes,
    /// The last repair has brought it no further, as far as Boki can tell.
    NoBetter,
    /// A result is too old. Doing it again before anybody looks would only make another old one.
    Expired,
    Rules,
    /// The version is not for where the task goes now.
    Target,
    Accept,
    Merge,
    /// The last round of reviews found something that has to change.
    Blocked,
    /// Only another version of Boki can read all of this.
    OtherBoki,
    RecordFull,
    /// The page says what is missing.
    Look,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Idle {
    Off,
    AllPaused,
    TaskPaused,
    Cancelled,
    /// The agent works.
    Running,
    /// The user has started the checks.
    Checking,
    Reviewing,
    Merging,
    Done,
}

/// What Boki does by itself for a task, for its page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Automation {
    pub on: bool,
    /// Whether the user has queued it.
    pub queued: Switch,
    /// What Boki may start in its project.
    pub starts: Allowance,
    /// The tasks that this one waits for. Empty once it has a version.
    pub before: Vec<Before>,
    pub next: Next,
    /// Whether one more agent can work, whoever starts it.
    pub has_room: bool,
    /// Why the last try could not begin, until one does.
    pub failed: Option<String>,
    /// All that it has begun so far, the oldest first.
    pub begun: Vec<Intent>,
}

impl Automation {
    /// Which attempt of its step this is.
    pub fn attempt(&self, intent: &Intent) -> usize {
        attempt(&self.begun, intent)
    }
}

fn is_same(it: &Intent, candidate: Option<&str>, step: &AutoStep) -> bool {
    it.candidate.as_deref() == candidate && it.step == *step
}

fn attempt(all: &[Intent], intent: &Intent) -> usize {
    let same = all
        .iter()
        .filter(|it| is_same(it, intent.candidate.as_deref(), &intent.step));
    let until = same.take_while(|it| it.request != intent.request);
    until.count() + 1
}

impl Stop {
    /// A version that Boki put on another base is still the work that the user stopped, and no run
    /// tells so.
    fn holds(&self, it: &Snapshot) -> bool {
        for filed in it.basis.record.entries.iter().rev() {
            match &filed.entry {
                Entry::Candidate(version) if self.candidate.as_ref() == Some(&version.id) => {
                    return true;
                }
                Entry::Candidate(version) if version.is_rebased() => {}
                Entry::Candidate(_) | Entry::SentBack { .. } => break,
                _ => {}
            }
        }
        self.run.is_some() && self.run.as_deref() == it.thread
    }
}

/// What the start of a queued task still needs.
fn start(it: &Snapshot, queue: Queue) -> Next {
    if it.verdict.missing.contains(&Missing::RecordFull) {
        return Next::NeedsYou(None, Need::RecordFull);
    }
    if !it.verdict.allows(Step::Submit) {
        return Next::NeedsYou(None, Need::Look);
    }
    let due = Due {
        step: AutoStep::Run,
        ground: Ground::Queued,
        attempt: 1,
    };
    agent(it, queue, due)
}

/// What a version still needs whose checks have failed.
fn fix(it: &Snapshot, failed: &[&str], expired: bool) -> Next {
    let needs = |why| Next::NeedsYou(Some(AutoStep::SendBack), why);
    let Some(queue) = it.fixes else {
        return needs(Need::CostsModel);
    };
    if it.asked {
        return Next::Nothing(Idle::Checking);
    }
    let record = &it.basis.record;
    // What they find is for the same repair.
    let is_open = |it: &Missing| matches!(it, Missing::OpenReview(_));
    if it.reading || it.verdict.missing.iter().any(is_open) {
        return Next::Nothing(Idle::Reviewing);
    }
    if expired {
        return Next::NeedsYou(None, Need::Expired);
    }
    if !it.verdict.allows(Step::SendBack) {
        return Next::NeedsYou(None, Need::Look);
    }
    if !record.has_room_for_another() {
        return Next::NeedsYou(None, Need::RecordFull);
    }
    let fixes = || record.fixes();
    let times = fixes().count();
    if times >= FIXES_MAX {
        return needs(Need::Fixes);
    }
    if let Some(before) = fixes().next_back() {
        // Every check has a result here. One that is gone, or is another one now, tells nothing.
        let passes = |known: &FailedCheck| {
            let mut rules = it.basis.rules.get().into_iter().flat_map(|it| &it.checks);
            let same = rules.any(|it| it.name == known.check && known.errors == [it.definition()]);
            same && !failed.contains(&known.check.as_str())
        };
        if failed.len() > before.len() || !before.iter().any(passes) {
            return needs(Need::NoBetter);
        }
    }
    let due = Due {
        step: AutoStep::SendBack,
        ground: Ground::Failed,
        attempt: times + 1,
    };
    agent(it, queue, due)
}

fn agent(it: &Snapshot, queue: Queue, due: Due) -> Next {
    let needs = |why| Next::NeedsYou(Some(due.step.clone()), why);
    if queue.left == 0 {
        return needs(Need::Starts);
    }
    if queue.before.iter().any(|it| it.is_gone) {
        return needs(Need::Before);
    }
    if !queue.before.is_empty() {
        Next::Waits(due, Waits::Tasks)
    } else if !it.ready {
        Next::Waits(due, Waits::Access)
    } else if it.now < it.not_before {
        Next::Waits(due, Waits::Until(it.not_before))
    } else if !queue.has_room {
        Next::Waits(due, Waits::Agent)
    } else {
        Next::Now(due)
    }
}

pub fn next(it: &Snapshot) -> Next {
    use Next::{NeedsYou, Nothing};
    let verdict = it.verdict;
    let is_stopped = it.stop.is_some_and(|stop| stop.holds(it));
    let is_missing = |wanted: fn(&Missing) -> bool| verdict.missing.iter().any(wanted);
    let costs = |step| NeedsYou(Some(step), Need::CostsModel);

    // What runs goes on, whatever was switched off since.
    if let Place::Boki { request } = &it.place
        && let Some(intent) = it
            .intents
            .and_then(|all| all.iter().find(|it| it.request == *request))
    {
        return Next::Runs {
            step: intent.step.clone(),
            attempt: attempt(it.intents.unwrap_or_default(), intent),
        };
    }
    let is_open = it.phase.is_some_and(Phase::is_open);
    if !it.on && it.queue.is_none() && !is_open {
        return Nothing(Idle::Off);
    }
    if it.basis.task.state == TaskState::Cancelled {
        return Nothing(Idle::Cancelled);
    }
    if verdict.stage == Stage::Finished {
        return Nothing(Idle::Done);
    }
    if it.basis.task.state == TaskState::Paused {
        return Nothing(Idle::TaskPaused);
    }
    if it.paused {
        return Nothing(Idle::AllPaused);
    }
    let Some(intents) = it
        .intents
        .filter(|_| !is_missing(|it| *it == Missing::OtherBoki))
    else {
        return NeedsYou(None, Need::OtherBoki);
    };
    if is_open {
        return Nothing(Idle::Running);
    }
    let Some(version) = &verdict.candidate else {
        return match it.phase {
            _ if verdict.stage == Stage::Blocked => NeedsYou(None, Need::Blocked),
            Some(Phase::Held) => NeedsYou(None, Need::Look),
            // They queued it after anything that they stopped.
            _ if let Some(queue) = it.queue => start(it, queue),
            Some(Phase::Stopped) => NeedsYou(Some(AutoStep::Run), Need::Stopped),
            _ if is_stopped => NeedsYou(Some(AutoStep::Run), Need::Stopped),
            _ => costs(AutoStep::Run),
        };
    };
    if !it.on {
        return Nothing(Idle::Off);
    }
    if it.place == Place::User {
        return Nothing(Idle::Checking);
    }
    if is_missing(|it| *it == Missing::RecordFull) {
        return NeedsYou(None, Need::RecordFull);
    }
    if verdict.stage == Stage::Blocked {
        return NeedsYou(None, Need::Blocked);
    }
    if verdict.steps.is_empty() {
        return Nothing(Idle::Merging);
    }
    if verdict.stage == Stage::ToDeliver {
        return NeedsYou(None, Need::Merge);
    }
    if is_missing(|it| matches!(it, Missing::Blocking(_))) {
        return costs(AutoStep::SendBack);
    }
    let elsewhere = |it: &Missing| {
        matches!(
            it,
            Missing::OtherRepository | Missing::OtherTarget | Missing::TargetMoved { .. }
        )
    };
    if is_missing(elsewhere) {
        return NeedsYou(None, Need::Target);
    }
    if is_missing(|it| matches!(it, Missing::NoPolicy | Missing::NoChecks)) {
        return NeedsYou(None, Need::Rules);
    }

    let (mut due, mut given_up) = (None::<(AutoStep, Ground, usize)>, None);
    let (mut failed, mut expired) = (vec![], false);
    let rules = it
        .basis
        .rules
        .get()
        .into_iter()
        .flat_map(|rules| &rules.checks);
    for rule in rules.filter(|_| verdict.allows(Step::RunChecks)) {
        let gap = verdict.missing.iter().find_map(|missing| match missing {
            Missing::Check { check, why } if *check == rule.name => Some(why),
            _ => None,
        });
        let ground = match gap {
            None => continue,
            Some(CheckGap::Failed { .. }) => {
                failed.push(rule.name.as_str());
                continue;
            }
            Some(CheckGap::NotCounted { worth, .. }) if *worth == Worth::Expired => {
                expired = true;
                continue;
            }
            Some(CheckGap::Unfinished { .. }) => Ground::Unfinished,
            Some(CheckGap::NotCounted { worth, .. }) if *worth == Worth::OtherDefinition => {
                Ground::OtherDefinition
            }
            Some(CheckGap::NotRun | CheckGap::NotCounted { .. }) => Ground::NotRun,
        };
        let step = AutoStep::Check {
            check: rule.name.clone(),
            definition: rule.definition(),
        };
        let mut tries = 0;
        let mut is_begun = false;
        for intent in intents
            .iter()
            .filter(|it| is_same(it, Some(&version.id), &step))
        {
            tries += 1;
            is_begun |= intent.record == it.basis.record.revision();
        }
        if is_begun || tries >= TRIES_MAX {
            let why = if is_begun { Need::Unkept } else { Need::Tries };
            given_up.get_or_insert((step, why));
            continue;
        }
        // One that didn't finish must not keep the others waiting.
        let is_better = due.as_ref().is_none_or(|(_, known, _)| {
            *known == Ground::Unfinished && ground != Ground::Unfinished
        });
        if is_better {
            due = Some((step, ground, tries + 1));
        }
    }
    if let Some((step, ground, attempt)) = due {
        if is_stopped {
            return NeedsYou(Some(step), Need::Stopped);
        }
        let due = Due {
            step,
            ground,
            attempt,
        };
        return if !it.ready {
            Next::Waits(due, Waits::Access)
        } else if it.now < it.not_before {
            Next::Waits(due, Waits::Until(it.not_before))
        } else if it.place != Place::Free {
            Next::Waits(due, Waits::Turn)
        } else {
            Next::Now(due)
        };
    }
    if let Some((step, why)) = given_up {
        return NeedsYou(Some(step), why);
    }
    if !failed.is_empty() {
        if is_stopped {
            return NeedsYou(Some(AutoStep::SendBack), Need::Stopped);
        }
        return fix(it, &failed, expired);
    }
    if expired {
        return NeedsYou(None, Need::Expired);
    }
    if is_missing(|it| *it == Missing::NoReviewRule) {
        return NeedsYou(None, Need::Rules);
    }
    if is_missing(|it| matches!(it, Missing::OpenReview(_))) {
        return Nothing(Idle::Reviewing);
    }
    if verdict.allows(Step::AskReview) {
        return costs(AutoStep::AskReviews);
    }
    NeedsYou(
        None,
        match verdict.stage {
            Stage::ToAccept => Need::Accept,
            _ if is_missing(|it| *it == Missing::TargetUnknown) => Need::Target,
            _ => Need::Look,
        },
    )
}

/// A task whose [`Next::Now`] waits for the one place, that for checks or that for agents.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ready {
    pub task: String,
    pub project: String,
    /// A check of this version has a result that counts, and the next one is not a retry.
    pub is_begun: bool,
    /// Since when there is this version, or the place of a task that has none among the tasks.
    pub since: u64,
    /// When Boki last began something by itself in this project. 0: not lately.
    pub served: u64,
}

/// Who comes first: a version that is half done, so that something is done soon, then the project
/// that has waited longest.
pub fn first(ready: &[Ready]) -> Option<usize> {
    let order = |it: &Ready| (!it.is_begun, it.served, it.since, it.task.clone());
    let all = ready.iter().enumerate();
    all.min_by_key(|(_, it)| order(it)).map(|(at, _)| at)
}
