//! What comes next for a task that the user has started, and whether Boki does it by itself. Every
//! event only asks [`next`] again, and nothing else decides.

use serde::{Deserialize, Serialize};

use super::Phase;
use crate::tasks::{Basis, CheckGap, Entry, Missing, Stage, Step, TaskState, Verdict, Worth};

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

/// What can come next. Accepting, merging, publishing and all that GitHub would see are for the user
/// alone: there must be no step for them here.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AutoStep {
    Check { check: String, definition: String },
    AskReviews,
    SendBack,
    Run,
}

/// Why a step is due.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Ground {
    NotRun,
    Unfinished,
    /// The project has changed the check since its last result.
    OtherDefinition,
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
    /// Also the id of its result in the record.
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

/// All that the decision about one task depends on.
#[derive(Clone, Debug)]
pub struct Snapshot<'a> {
    pub basis: &'a Basis,
    pub verdict: &'a Verdict,
    /// Of the last run, whether or not the version is from it. None: it never ran.
    pub phase: Option<Phase>,
    /// See [`TaskAction::Automatic`](crate::tasks::TaskAction).
    pub on: bool,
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
    /// Out of [`TRIES_MAX`].
    pub attempt: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Waits {
    /// Another check runs.
    Turn,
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
    pub next: Next,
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
    if !it.on {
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
    if it.phase.is_some_and(Phase::is_open) {
        return Nothing(Idle::Running);
    }
    let Some(version) = &verdict.candidate else {
        return match it.phase {
            _ if verdict.stage == Stage::Blocked => NeedsYou(None, Need::Blocked),
            Some(Phase::Held) => NeedsYou(None, Need::Look),
            Some(Phase::Stopped) => NeedsYou(Some(AutoStep::Run), Need::Stopped),
            _ if is_stopped => NeedsYou(Some(AutoStep::Run), Need::Stopped),
            _ => costs(AutoStep::Run),
        };
    };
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
    let (mut failed, mut expired) = (false, false);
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
                failed = true;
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
    if failed {
        return costs(AutoStep::SendBack);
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

/// A task whose [`Next::Now`] waits for the one place.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ready {
    pub task: String,
    pub project: String,
    /// A check of this version has a result that counts, and the next one is not a retry.
    pub is_begun: bool,
    /// Since when there is this version.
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
