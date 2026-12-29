//! What a row of the accounts page says of the account's usage: a line for each window, then how
//! fresh the figures are. It only shows what the Host has; the row's menu asks for more.

use std::time::Duration;

use nsh_core::prelude::*;
use nsh_core::time::unix_ms;

use crate::quota::{
    Answer, CheckFailure, Credits, Length, Quota, QuotaState, Scope, SignIn, Usage, Window,
};
use crate::store::AccountRecord;
use crate::trf;
use crate::ui::{StatusLook, caption, figure_line, row_below, say_each, status_glyph, tr, when_at};

/// How often the page looks at the clock. It asks no service.
const TICK: Duration = Duration::from_secs(30);

/// The time now, while the page is open: figures get old, and windows start anew. A change of
/// `accounts` brings the newest figures, and they are compared with the time they came.
pub(super) fn clock(accounts: Memo<Vec<AccountRecord>>) -> Signal<u64> {
    let read = || unix_ms() as u64;
    let now = signal(read());
    set_interval(TICK, move || now.set(read()));
    effect(move || {
        accounts.with(|_| ());
        now.set(read());
    });
    now
}

/// What the last check says of the account as a whole. A row that needs a sign-in says that instead.
pub(super) fn headline(quota: &Quota) -> Option<SharedString> {
    if quota.needs_sign_in() {
        return None;
    }
    let mut facts = Vec::new();
    if let SignIn::In { subscription, .. } = quota.sign_in {
        facts.push(tr(if subscription {
            "said.subscribed"
        } else {
            "said.signedIn"
        }));
    }
    if let Some(usage) = quota.usage() {
        facts.extend(
            usage
                .plan
                .as_ref()
                .map(|name| trf!("quota.plan", name = name)),
        );
        facts.extend(usage.credits.as_ref().map(|credits| match credits {
            Credits::Unlimited => tr("quota.creditsUnlimited"),
            Credits::Balance(left) => trf!("quota.credits", left = left),
        }));
    }
    (!facts.is_empty()).then(|| SharedString::from(facts.join(" · ")))
}

pub(super) fn usage_lines(state: QuotaState, now: Signal<u64>) -> impl IntoElement {
    let usage = state.last.as_ref().and_then(|last| last.usage()).cloned();
    let limited = usage.clone();
    let limited = computed(move || limited.as_ref().is_some_and(|u| u.is_limited(now.get())));
    let windows = usage.iter().flat_map(|usage| usage.windows.clone());
    let windows: Vec<_> = windows.map(|window| window_line(window, now)).collect();
    let is_empty = usage.is_some() && windows.is_empty();
    row_below("desktop-account-usage")
        .child(when(
            move || limited.get(),
            || state_line(|| StatusLook::ATTENTION, || tr("said.quota")),
        ))
        .children(windows)
        .when(is_empty, |el| el.child(caption(|| tr("quota.noWindows"))))
        .child(freshness(state, usage, now))
}

fn state_line(
    look: impl Fn() -> StatusLook + Copy + 'static,
    words: impl Fn() -> SharedString + 'static,
) -> impl IntoElement {
    view()
        .app_class("flex-row items-center gap-1.5")
        .child(status_glyph(look))
        .child(view().app_class("min-w-0 shrink").child(caption(words)))
}

fn freshness(state: QuotaState, usage: Option<Usage>, now: Signal<u64>) -> impl IntoElement {
    let checking = state.checking;
    let went_wrong = matches!(
        state.last.as_ref().map(|last| &last.answer),
        Some(Answer::Failed { .. } | Answer::OtherPerson(_))
    );
    let look = move || match (checking, went_wrong) {
        (true, _) => StatusLook::BUSY,
        (false, true) => StatusLook::ATTENTION,
        (false, false) => StatusLook::QUIET,
    };
    let words = move || {
        if checking {
            return tr("quota.checking");
        }
        let Some(last) = &state.last else {
            return tr(if state.dropped {
                "quota.dropped"
            } else {
                "quota.none"
            });
        };
        match (&last.answer, &usage) {
            (Answer::SignInNeeded, _) => tr("quota.signIn"),
            (Answer::OtherPerson(who), _) => {
                let organization = who.organization.iter().map(|name| format!(" · {name}"));
                let who = std::iter::once(who.email.clone()).chain(organization);
                trf!("quota.otherPerson", who = who.collect::<String>())
            }
            (Answer::NotOffered { by_sign_in }, _) => tr(if *by_sign_in {
                "quota.notOffered"
            } else {
                "quota.noWay"
            }),
            (Answer::Failed { .. }, Some(usage)) => trf!(
                "quota.failedOld",
                time = when_at(last.checked_at),
                before = when_at(usage.read_at)
            ),
            (Answer::Failed { why, .. }, None) => tr(match why {
                CheckFailure::TimedOut => "quota.tooSlow",
                CheckFailure::NoAnswer => "quota.failed",
            }),
            (Answer::Told(usage), _) => {
                let key = if usage.is_old(now.get()) {
                    "quota.readOld"
                } else {
                    "quota.readAt"
                };
                trf!(key, time = when_at(usage.read_at))
            }
        }
    };
    state_line(look, words)
}

fn window_line(window: Window, now: Signal<u64>) -> impl IntoElement {
    let named = window.clone();
    let has_reset = {
        let window = window.clone();
        computed(move || window.has_reset(now.get()))
    };
    let (used, resets_at) = (window.used, window.resets_at);
    figure_line(
        move || window_name(&named),
        move || match used {
            // The figure is of the window before.
            _ if has_reset.get() => tr("quota.again"),
            Some(used) => trf!("quota.used", percent = used.percent()),
            None => tr("quota.noFigure"),
        },
        move || match resets_at {
            None => tr("quota.noReset"),
            Some(at) if has_reset.get() => trf!("quota.hasReset", time = when_at(at)),
            Some(at) => trf!("quota.resets", time = when_at(at)),
        },
    )
}

/// Its length and what it limits. Where the service leaves one of them out, its own name for the
/// window stands in, next to what is missing.
fn window_name(window: &Window) -> SharedString {
    let length = match window.length() {
        Some(Length::Days(7)) => tr("quota.week"),
        Some(Length::Hours(count @ 2..)) => trf!("quota.hours", count = count),
        Some(Length::Days(count @ 2..)) => trf!("quota.days", count = count),
        _ => say_each(&window.label),
    };
    match &window.scope {
        Scope::Account => trf!("quota.wholeAccount", window = length),
        Scope::Model(name) => trf!("quota.modelOnly", window = length, name = name),
        Scope::NotStated => trf!("quota.noScope", window = say_each(&window.label)),
    }
}
