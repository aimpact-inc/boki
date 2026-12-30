//! What Boki says of the usage of an account: a line for each window, then how fresh the figures
//! are. The accounts page has it in each row, and the foot of the Code sidebar opens on all of them.
//! It only shows what the Host has; the user asks for more.

use std::time::Duration;

use nsh_core::prelude::*;
use nsh_core::time::unix_ms;
#[cfg(target_os = "macos")]
use nsh_design::{ButtonSize, ButtonVariant, button, popover};

#[cfg(target_os = "macos")]
use crate::quota::Used;
use crate::quota::{
    Answer, CheckFailure, Credits, Length, Quota, QuotaState, Scope, SignIn, Usage, Window,
};
use crate::store::AccountRecord;
#[cfg(target_os = "macos")]
use crate::store::{BokiStore, DesktopTab};
use crate::trf;
use crate::ui::{
    StatusLook, caption, figure_line, say_each, service_name, status_glyph, tr, when_at,
};
#[cfg(target_os = "macos")]
use crate::ui::{label_strong, quiet_btn};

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

/// What the user knows the account by.
pub(super) fn account_name(account: &AccountRecord) -> SharedString {
    if account.is_default {
        service_name(&account.runtime)
    } else {
        account.display_name.clone()
    }
}

/// The lines of one account, in `place`.
pub(super) fn usage_lines(place: View, state: QuotaState, now: Signal<u64>) -> impl IntoElement {
    let usage = state.last.as_ref().and_then(|last| last.usage()).cloned();
    let limited = usage.clone();
    let limited = computed(move || limited.as_ref().is_some_and(|u| u.is_limited(now.get())));
    let windows = usage.iter().flat_map(|usage| usage.windows.clone());
    let windows: Vec<_> = windows.map(|window| window_line(window, now)).collect();
    let is_empty = usage.is_some() && windows.is_empty();
    place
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

/// The one line at the foot of the Code sidebar.
#[cfg(target_os = "macos")]
#[derive(Clone, PartialEq)]
enum Foot {
    UsedUp(SharedString),
    /// The account that has used up most of its week.
    Week {
        name: SharedString,
        used: Used,
        /// It is from a while ago, or the last check brought nothing newer.
        is_old: bool,
    },
    Checking,
    NotChecked,
    NoWeek,
}

#[cfg(target_os = "macos")]
impl Foot {
    fn of(accounts: &[AccountRecord], now: u64) -> Self {
        let figures = || {
            accounts.iter().filter_map(|account| {
                let last = account.quota.last.as_ref()?;
                Some((account, last, last.usage()?))
            })
        };
        if let Some((account, ..)) = figures().find(|(.., usage)| usage.is_limited(now)) {
            return Self::UsedUp(account_name(account));
        }
        let weeks = figures().filter_map(|(account, last, usage)| {
            let is_old = usage.is_old(now) || !matches!(last.answer, Answer::Told(_));
            Some((usage.week(now)?, account, is_old))
        });
        if let Some((used, account, is_old)) = weeks.max_by_key(|(used, ..)| *used) {
            return Self::Week {
                name: account_name(account),
                used,
                is_old,
            };
        }
        if accounts.iter().any(|account| account.quota.checking) {
            Self::Checking
        } else if accounts.iter().all(|account| account.quota.last.is_none()) {
            Self::NotChecked
        } else {
            Self::NoWeek
        }
    }

    fn look(&self) -> StatusLook {
        match self {
            Self::UsedUp(_) => StatusLook::ATTENTION,
            Self::Checking => StatusLook::BUSY,
            Self::Week { .. } | Self::NotChecked | Self::NoWeek => StatusLook::QUIET,
        }
    }

    fn name(&self) -> SharedString {
        match self {
            Self::UsedUp(name) | Self::Week { name, .. } => name.clone(),
            Self::Checking | Self::NotChecked | Self::NoWeek => tr("quota.accounts"),
        }
    }

    fn figure(&self) -> SharedString {
        match self {
            Self::UsedUp(_) => tr("quota.usedUp"),
            Self::Week { used, is_old, .. } => {
                let key = if *is_old {
                    "quota.weekUsedOld"
                } else {
                    "quota.weekUsed"
                };
                trf!(key, percent = used.percent())
            }
            Self::Checking => tr("quota.checkingShort"),
            Self::NotChecked => tr("quota.noneShort"),
            Self::NoWeek => tr("quota.noWeek"),
        }
    }
}

/// How much of their week the accounts on this computer have used, and all of their windows once it
/// is open. Neither asks a service, only the button in it does.
#[cfg(target_os = "macos")]
pub(super) fn usage_foot(store: BokiStore) -> impl IntoElement {
    let accounts = computed(move || {
        store.read(|s| {
            // An added account stays when its program is removed, and has nothing to say then.
            let is_here = |id: &str| s.agents.iter().any(|agent| agent.id == id);
            let shown = s.accounts.iter().filter(|account| {
                account.supports_quota_probe && !account.paused && is_here(&account.runtime)
            });
            shown.cloned().collect::<Vec<_>>()
        })
    });
    let now = clock(accounts);
    let foot = computed(move || accounts.with(|accounts| Foot::of(accounts, now.get())));
    when(
        move || accounts.with(|accounts| !accounts.is_empty()),
        move || {
            popover()
                .placement(Placement::Top)
                .align(Align::Start)
                .popup_class("w-[480px] gap-4 p-4")
                .trigger(
                    button()
                        .test_id("code-usage")
                        .variant(ButtonVariant::Ghost)
                        .size(ButtonSize::Sm)
                        .app_class("w-full justify-start gap-2 px-2")
                        .accessibility_label(move || {
                            Some(foot.with(|foot| {
                                SharedString::from(format!("{} · {}", foot.name(), foot.figure()))
                            }))
                        })
                        .child(status_glyph(move || foot.with(Foot::look)))
                        .child(
                            text(move || foot.with(Foot::name)).app_class(
                                "min-w-0 flex-1 text-xs text-muted-foreground line-clamp-1",
                            ),
                        )
                        .child(
                            text(move || foot.with(Foot::figure))
                                .app_class("shrink-0 text-xs text-muted-foreground tabular-nums"),
                        ),
                )
                .child(usage_of_all(store, accounts, now))
        },
    )
}

#[cfg(target_os = "macos")]
fn usage_of_all(
    store: BokiStore,
    accounts: Memo<Vec<AccountRecord>>,
    now: Signal<u64>,
) -> impl IntoElement {
    let checking = move || accounts.with(|all| all.iter().any(|account| account.quota.checking));
    let check = move || {
        for account in accounts.get_untracked() {
            let id = (!account.is_default).then_some(account.id.as_ref());
            store.refresh_account_quota(&account.runtime, id);
        }
    };
    let of_one = move |account: AccountRecord| {
        let place = view().app_class("w-full gap-1");
        let name = account_name(&account);
        // Accounts of two services can have the same name.
        let title = if account.is_default {
            name
        } else {
            SharedString::from(format!("{name} · {}", service_name(&account.runtime)))
        };
        view()
            .test_id("code-usage-account")
            .app_class("gap-1")
            .child(label_strong(title))
            .child(usage_lines(place, account.quota, now))
    };
    view()
        .test_id("code-usage-all")
        .app_class("gap-4")
        .child(scroll().app_class("max-h-80").child(dynamic(move || {
            let all = accounts.get();
            untracked(|| {
                view()
                    .app_class("gap-4")
                    .children(all.into_iter().map(of_one))
                    .into_element()
            })
        })))
        .child(
            view()
                .app_class("flex-row justify-end gap-2")
                .child(quiet_btn(
                    "code-usage-accounts",
                    || tr("nav.accounts"),
                    false,
                    move || store.set_desktop_tab(DesktopTab::Accounts),
                ))
                .child(quiet_btn(
                    "code-usage-check",
                    || tr("accounts.usage"),
                    checking,
                    check,
                )),
        )
}
