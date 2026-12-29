//! What a check of an account's usage can come back with.

use std::time::{SystemTime, UNIX_EPOCH};

use boki_app::quota::{
    Answer, CheckFailure, Credits, Quota, QuotaState, Scope, SignIn, Usage, Used, Who, Window,
};
use boki_app::store::AccountRecord;

use super::account;

const MINUTE: u64 = 60_000;
const HOUR: u64 = 60 * MINUTE;
const DAY: u64 = 24 * HOUR;

fn now() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |since| since.as_millis() as u64)
}

fn checked(answer: Answer, checked_at: u64) -> QuotaState {
    let sign_in = match answer {
        Answer::SignInNeeded => SignIn::Out,
        _ => SignIn::In {
            subscription: true,
            who: Some(Who {
                email: "mira@example.com".into(),
                organization: None,
            }),
        },
    };
    QuotaState {
        last: Some(Quota {
            runtime: "claude".into(),
            account: "default".into(),
            sign_in,
            checked_at,
            answer,
        }),
        ..QuotaState::default()
    }
}

fn window(scope: Scope, label: &str, length_ms: u64, percent: f64, resets_at: u64) -> Window {
    Window {
        scope,
        label: label.into(),
        length_ms: Some(length_ms),
        used: Used::of_ratio(percent / 100.0),
        resets_at: Some(resets_at),
    }
}

fn usage(read_at: u64, short: f64, short_resets_at: u64) -> Usage {
    let week = now() + 3 * DAY;
    Usage {
        read_at,
        plan: Some("Max".into()),
        limited: short >= 100.0,
        credits: None,
        windows: vec![
            window(
                Scope::Account,
                "Current session",
                5 * HOUR,
                short,
                short_resets_at,
            ),
            window(
                Scope::Account,
                "Current week (all models)",
                7 * DAY,
                61.0,
                week,
            ),
            window(
                Scope::Model("Opus".into()),
                "Current week (Opus)",
                7 * DAY,
                88.5,
                week,
            ),
        ],
    }
}

pub fn told() -> QuotaState {
    let now = now();
    checked(Answer::Told(usage(now, 42.0, now + 2 * HOUR)), now)
}

pub fn signed_out() -> QuotaState {
    checked(Answer::SignInNeeded, now())
}

pub fn states() -> Vec<AccountRecord> {
    let now = now();
    let failed = |why, before| checked(Answer::Failed { why, before }, now);
    let mut partly = usage(now, 0.0, now);
    partly.credits = Some(Credits::Balance("12.40".into()));
    partly.windows = vec![
        window(
            Scope::NotStated,
            "Current week (OAuth apps)",
            7 * DAY,
            12.0,
            now + DAY,
        ),
        Window {
            scope: Scope::Account,
            label: "Extra usage".into(),
            length_ms: None,
            used: None,
            resets_at: None,
        },
    ];
    let old = usage(now - 9 * HOUR, 42.0, now - 5 * HOUR);
    let limited = usage(now, 100.0, now + HOUR);
    let mut found = account(
        "default",
        "",
        "codex · system default profile",
        checked(Answer::Told(usage(now, 42.0, now + 2 * HOUR)), now),
    );
    found.look_again = true;
    let other = Answer::OtherPerson(Who {
        email: "sam@example.com".into(),
        organization: None,
    });
    let rest = [
        ("other", "Work", checked(other, now)),
        ("default", "", checked(Answer::Told(limited), now)),
        (
            "old",
            "Old",
            checked(Answer::Told(old.clone()), now - 9 * HOUR),
        ),
        (
            "offline",
            "Offline",
            failed(CheckFailure::NoAnswer, Some(old)),
        ),
        ("partly", "Partly", checked(Answer::Told(partly), now)),
        ("slow", "Slow", failed(CheckFailure::TimedOut, None)),
        (
            "key",
            "API key",
            checked(Answer::NotOffered { by_sign_in: true }, now),
        ),
        (
            "busy",
            "Busy",
            QuotaState {
                checking: true,
                ..QuotaState::default()
            },
        ),
        (
            "dropped",
            "Changed",
            QuotaState {
                dropped: true,
                ..QuotaState::default()
            },
        ),
        (
            "way",
            "No way",
            checked(Answer::NotOffered { by_sign_in: false }, now),
        ),
        ("new", "New", QuotaState::default()),
        ("side", "Signed out", signed_out()),
    ]
    .map(|(id, name, quota)| {
        let detail = if id == "default" {
            "claude · system default profile"
        } else {
            "claude · mira@example.com"
        };
        account(id, name, detail, quota)
    });
    std::iter::once(found).chain(rest).collect()
}
