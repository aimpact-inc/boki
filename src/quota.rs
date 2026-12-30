//! What is left of an account's allowance, as its service told it at one moment.
//!
//! Only what the service states is here: a figure, a length or a scope that it leaves out stays
//! `None` or [`Scope::NotStated`], and nothing is worked out from its wording. Nothing here starts,
//! retries or wakes a task.

#[cfg(not(any(target_os = "ios", target_os = "android")))]
mod reader;

#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub use reader::{Heard, Readings};

const HOUR_MS: u64 = 60 * 60_000;
const DAY_MS: u64 = 24 * HOUR_MS;

/// Figures older than this may be far from the truth: half an hour of work uses up a good part of a
/// window of five hours.
pub const OLD_AFTER_MS: u64 = HOUR_MS / 2;

/// How far a reading may be ahead of the clock that it is compared with, as a page looks at its
/// clock only now and then.
const AHEAD_MS: u64 = 60_000;

/// The last answer about an account, and whether another one is on its way.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QuotaState {
    pub checking: bool,
    /// `None` when nobody has asked since Boki started or since the sign-in changed.
    pub last: Option<Quota>,
    /// There was an answer, and it went because the sign-in changed or may have.
    pub dropped: bool,
}

/// How one check of one account ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Quota {
    pub runtime: String,
    pub account: String,
    pub sign_in: SignIn,
    /// Milliseconds since 1970.
    pub checked_at: u64,
    pub answer: Answer,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignIn {
    In {
        subscription: bool,
        who: Option<Who>,
    },
    Out,
    Unknown,
}

/// Whose sign-in it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Who {
    pub email: String,
    pub organization: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    Told(Usage),
    SignInNeeded,
    /// Somebody is signed in who is not the one this account was added for. Their figures are left
    /// out.
    OtherPerson(Who),
    /// There is no way to figures here.
    NotOffered {
        /// Another kind of sign-in has some.
        by_sign_in: bool,
    },
    Failed {
        why: CheckFailure,
        /// The figures from before, only when this check still saw the same person signed in.
        before: Option<Usage>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckFailure {
    TimedOut,
    NoAnswer,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Usage {
    /// Milliseconds since 1970.
    pub read_at: u64,
    pub plan: Option<String>,
    /// The service refuses work now.
    pub limited: bool,
    pub credits: Option<Credits>,
    pub windows: Vec<Window>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Credits {
    Unlimited,
    Balance(String),
}

/// One allowance and when it starts anew.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Window {
    pub scope: Scope,
    /// What the service calls it. It decides nothing.
    pub label: String,
    pub length_ms: Option<u64>,
    pub used: Option<Used>,
    /// Milliseconds since 1970.
    pub resets_at: Option<u64>,
}

/// What a [`Window`] limits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Scope {
    Account,
    /// One model, or a family of them.
    Model(String),
    NotStated,
}

/// The part that is gone, in hundredths of a percent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Used(u16);

impl Used {
    const ALL: Self = Self(10_000);

    /// `None` for what is no part of a whole.
    pub fn of_ratio(ratio: f64) -> Option<Self> {
        (0.0..=1.0)
            .contains(&ratio)
            .then(|| match (ratio * 10_000.0).round() as u16 {
                // Only a full window reads as one.
                10_000 if ratio < 1.0 => Self(9_999),
                part => Self(part),
            })
    }

    /// Such as `42` or `99.6`. It never rounds up to a full window.
    pub fn percent(self) -> String {
        match (self.0 / 100, self.0 % 100 / 10) {
            (whole, 0) => whole.to_string(),
            (whole, tenth) => format!("{whole}.{tenth}"),
        }
    }
}

impl Window {
    /// Whole hours below a day, or whole days.
    pub fn length(&self) -> Option<Length> {
        let length = self.length_ms.filter(|length| *length > 0)?;
        if length % DAY_MS == 0 {
            Some(Length::Days(length / DAY_MS))
        } else {
            (length < DAY_MS && length % HOUR_MS == 0).then_some(Length::Hours(length / HOUR_MS))
        }
    }

    /// The figure belongs to a window that is over by `now`.
    pub fn has_reset(&self, now: u64) -> bool {
        self.resets_at.is_some_and(|at| at <= now)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Length {
    Hours(u64),
    Days(u64),
}

impl Usage {
    /// Also when the clock was set back, as nobody knows the age then.
    pub fn is_old(&self, now: u64) -> bool {
        self.read_at > now + AHEAD_MS || now.saturating_sub(self.read_at) >= OLD_AFTER_MS
    }

    /// What is gone of the week of the whole account. A window for one model, or one whose scope or
    /// length the service leaves out, says nothing about that.
    pub fn week(&self, now: u64) -> Option<Used> {
        let is_week = |window: &&Window| {
            window.scope == Scope::Account
                && window.length() == Some(Length::Days(7))
                && !window.has_reset(now)
        };
        let weeks = self.windows.iter().filter(is_week);
        weeks.filter_map(|window| window.used).max()
    }

    /// The service refused work, and not every window that could be the reason has started anew.
    pub fn is_limited(&self, now: u64) -> bool {
        let is_reason = |window: &&Window| {
            window.used == Some(Used::ALL) && !matches!(window.scope, Scope::Model(_))
        };
        let mut reasons = self.windows.iter().filter(is_reason).peekable();
        let is_over = reasons.peek().is_some() && reasons.all(|window| window.has_reset(now));
        self.limited && !self.is_old(now) && !is_over
    }
}

impl Quota {
    pub fn needs_sign_in(&self) -> bool {
        matches!(self.answer, Answer::SignInNeeded | Answer::OtherPerson(_))
    }

    /// The last figures of this account, however old they are.
    pub fn usage(&self) -> Option<&Usage> {
        match &self.answer {
            Answer::Told(usage) => Some(usage),
            Answer::Failed { before, .. } => before.as_ref(),
            Answer::SignInNeeded | Answer::OtherPerson(_) | Answer::NotOffered { .. } => None,
        }
    }
}
