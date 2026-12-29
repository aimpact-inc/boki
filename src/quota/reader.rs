//! The last [`Quota`] of every account of this computer. In memory only: after a restart nobody
//! knows whether the sign-in is still the same.

use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard, PoisonError};

use byok_runtime::{
    AccountCredits, AccountIdentity, AccountStatus, AccountUsage, AccountUsageScope,
    AccountUsageWindow,
};
use tokio::sync::watch;

use super::{
    Answer, CheckFailure, Credits, Quota, QuotaState, Scope, SignIn, Usage, Used, Who, Window,
};

/// The runtime and the account.
type Key = (String, String);

#[derive(Default)]
pub struct Readings {
    accounts: Mutex<BTreeMap<Key, Account>>,
}

#[derive(Default)]
struct Account {
    /// Counts the changes of the sign-in. A check that began before one says nothing about now.
    sign_ins: u64,
    /// Open while a check runs.
    check: Option<watch::Receiver<()>>,
    last: Option<Quota>,
    dropped: bool,
}

/// What the runtime said, as far as it got.
pub struct Heard {
    pub status: Option<AccountStatus>,
    pub usage: Result<AccountUsage, CheckFailure>,
}

impl Readings {
    /// Asks about one account, or waits for the check that already runs. `None` when the sign-in
    /// changed meanwhile, as the answer is about the one before.
    pub async fn check(
        &self,
        runtime: &str,
        account: &str,
        ask: impl Future<Output = Heard>,
        now: impl Fn() -> u64,
        changed: impl Fn(),
    ) -> Option<Quota> {
        let key = (runtime.to_owned(), account.to_owned());
        loop {
            let mut running = match self.begin(&key) {
                Ok(check) => {
                    changed();
                    let kept = check.finish(ask.await, now());
                    changed();
                    return kept;
                }
                Err(running) => running,
            };
            // An error means that it ended without an answer to share.
            if running.changed().await.is_ok()
                && let Some(last) = self.state(runtime, account).last
            {
                return Some(last);
            }
        }
    }

    pub fn state(&self, runtime: &str, account: &str) -> QuotaState {
        let accounts = self.accounts();
        let found = accounts.get(&(runtime.to_owned(), account.to_owned()));
        found.map_or_else(QuotaState::default, |account| QuotaState {
            checking: account.check.is_some(),
            last: account.last.clone(),
            dropped: account.dropped,
        })
    }

    /// The sign-in of the account changes, changed or is gone.
    pub fn forget(&self, runtime: &str, account: &str) {
        let key = (runtime.to_owned(), account.to_owned());
        let mut accounts = self.accounts();
        let account = accounts.entry(key).or_default();
        account.sign_ins += 1;
        account.dropped |= account.last.take().is_some();
    }

    /// Somebody else asked the runtime who is signed in. An answer about another sign-in goes.
    pub fn saw(&self, runtime: &str, account: &str, status: &AccountStatus) {
        let last = self.state(runtime, account).last;
        let is_other = last.is_some_and(|last| match (&last.sign_in, sign_in(status)) {
            (SignIn::In { .. }, SignIn::Out) | (SignIn::Out, SignIn::In { .. }) => true,
            (SignIn::In { who: Some(was), .. }, SignIn::In { who: Some(is), .. }) => {
                !same(was, &is)
            }
            _ => false,
        });
        if is_other {
            self.forget(runtime, account);
        }
    }

    fn begin(&self, key: &Key) -> Result<Check<'_>, watch::Receiver<()>> {
        let mut accounts = self.accounts();
        let account = accounts.entry(key.clone()).or_default();
        if let Some(running) = &account.check {
            return Err(running.clone());
        }
        let (done, running) = watch::channel(());
        account.check = Some(running);
        Ok(Check {
            readings: self,
            key: key.clone(),
            sign_ins: account.sign_ins,
            done,
        })
    }

    fn accounts(&self) -> MutexGuard<'_, BTreeMap<Key, Account>> {
        self.accounts.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The one check of an account that runs. Another can begin when it is dropped.
struct Check<'a> {
    readings: &'a Readings,
    key: Key,
    sign_ins: u64,
    done: watch::Sender<()>,
}

impl Check<'_> {
    fn finish(self, heard: Heard, now: u64) -> Option<Quota> {
        let done = self.done.clone();
        let kept = {
            let mut accounts = self.readings.accounts();
            let account = accounts.get_mut(&self.key)?;
            if account.sign_ins != self.sign_ins {
                return None;
            }
            account.dropped = false;
            let quota = quota(&self.key, heard, account.last.take(), now);
            account.last.insert(quota).clone()
        };
        // It has ended before those who wait hear of it.
        drop(self);
        done.send_replace(());
        Some(kept)
    }
}

impl Drop for Check<'_> {
    fn drop(&mut self) {
        if let Some(account) = self.readings.accounts().get_mut(&self.key) {
            account.check = None;
        }
    }
}

fn quota((runtime, account): &Key, heard: Heard, last: Option<Quota>, now: u64) -> Quota {
    let mut sign_in = heard.status.as_ref().map_or(SignIn::Unknown, sign_in);
    let failed = |why, sign_in: &SignIn| Answer::Failed {
        why,
        before: last.and_then(|last| figures_of(last, sign_in)),
    };
    let answer = match heard.usage {
        _ if sign_in == SignIn::Out => Answer::SignInNeeded,
        Err(why) => failed(why, &sign_in),
        Ok(AccountUsage::ReauthRequired { .. }) => Answer::SignInNeeded,
        Ok(AccountUsage::Unsupported { .. }) => Answer::NotOffered,
        Ok(AccountUsage::Unavailable { .. }) => failed(CheckFailure::NoAnswer, &sign_in),
        Ok(AccountUsage::Available {
            plan,
            email,
            rate_limited,
            windows,
            credits,
            ..
        }) => {
            let told = stated(email);
            let known = match &sign_in {
                SignIn::In { who, .. } => who.as_ref().map(|who| who.email.clone()),
                SignIn::Out | SignIn::Unknown => None,
            };
            if let (Some(known), Some(told)) = (&known, &told)
                && !known.eq_ignore_ascii_case(told)
            {
                // Somebody else signed in between the two questions, so neither answer holds.
                sign_in = SignIn::Unknown;
                failed(CheckFailure::NoAnswer, &sign_in)
            } else {
                if let (SignIn::In { who, .. }, None, Some(email)) = (&mut sign_in, known, told) {
                    *who = Some(Who {
                        email,
                        organization: None,
                    });
                }
                Answer::Told(Usage {
                    read_at: now,
                    plan: stated(plan),
                    limited: rate_limited,
                    credits: credits.and_then(credits_left),
                    windows: windows.into_iter().map(window).collect(),
                })
            }
        }
    };
    Quota {
        runtime: runtime.clone(),
        account: account.clone(),
        sign_in,
        checked_at: now,
        answer,
    }
}

/// The figures of `last` when the one who is signed in now is certainly the one they are about.
fn figures_of(last: Quota, now: &SignIn) -> Option<Usage> {
    let (SignIn::In { who: Some(was), .. }, SignIn::In { who: Some(is), .. }) =
        (&last.sign_in, now)
    else {
        return None;
    };
    if !same(was, is) {
        return None;
    }
    match last.answer {
        Answer::Told(usage) => Some(usage),
        Answer::Failed { before, .. } => before,
        Answer::SignInNeeded | Answer::NotOffered => None,
    }
}

fn same(one: &Who, other: &Who) -> bool {
    one.email.eq_ignore_ascii_case(&other.email) && one.organization == other.organization
}

fn sign_in(status: &AccountStatus) -> SignIn {
    match status {
        AccountStatus::SignedIn {
            subscription,
            identity,
        } => SignIn::In {
            subscription: *subscription,
            who: identity.as_ref().and_then(who),
        },
        AccountStatus::SignedOut { .. } => SignIn::Out,
        AccountStatus::Unknown { .. } => SignIn::Unknown,
    }
}

fn who(identity: &AccountIdentity) -> Option<Who> {
    Some(Who {
        email: stated(identity.email.clone())?,
        organization: stated(identity.organization.clone()),
    })
}

fn window(told: AccountUsageWindow) -> Window {
    Window {
        scope: match told.scope {
            Some(AccountUsageScope::Account) => Scope::Account,
            Some(AccountUsageScope::Model { name } | AccountUsageScope::Models { name }) => {
                Scope::Model(name)
            }
            None => Scope::NotStated,
        },
        label: told.label,
        length_ms: told.duration_ms,
        used: Used::of_ratio(told.used_ratio),
        resets_at: told
            .resets_at
            .and_then(|at| chrono::DateTime::parse_from_rfc3339(&at).ok())
            .and_then(|at| u64::try_from(at.timestamp_millis()).ok()),
    }
}

fn credits_left(told: AccountCredits) -> Option<Credits> {
    if !told.available {
        return None;
    }
    if told.unlimited == Some(true) {
        return Some(Credits::Unlimited);
    }
    stated(told.balance).map(Credits::Balance)
}

fn stated(text: Option<String>) -> Option<String> {
    text.map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty())
}
