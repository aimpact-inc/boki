//! What runs the coding terminals of Code mode, `hc`: a section of Settings → General that installs
//! and starts it, and what Code shows while it is not there.

use nsh_core::LiveRegion;
use nsh_core::prelude::*;
use nsh_design::{ButtonVariant, spinner};

use crate::code::install::{HcState, HcStore, Step, Trouble};
use crate::code::{CodeStore, Link};
use crate::trf;
use crate::ui::{
    StatusLook, btn, caption, copy_btn, heading, icon_tile, quiet_btn, row, row_state, rows,
    section, tr,
};

/// How the maker names it, also where macOS asks for a permission.
const NAME: &str = "Herdr Core";
const UPDATE: &str = "hc update";

/// What helps.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Act {
    Install,
    Start,
    Update,
}

/// How it stands: the look, its word, and what helps.
fn standing(hc: &HcState, link: Link) -> (StatusLook, &'static str, Option<Act>) {
    use StatusLook as Look;
    match (hc.step, link) {
        (Step::Installing, _) => (Look::BUSY, "hc.installing", None),
        (Step::Starting, _) => (Look::BUSY, "hc.starting", None),
        // What answers is there, wherever it is from.
        (_, Link::Ready) => (Look::GOOD, "hc.running", None),
        (_, Link::Outdated) if hc.managed => (Look::ATTENTION, "hc.managed", None),
        (_, Link::Outdated) => (Look::ATTENTION, "hc.unsupported", Some(Act::Update)),
        (Step::Looking, _) => (Look::BUSY, "hc.looking", None),
        (Step::Missing, _) if hc.copy => (Look::ATTENTION, "hc.missing", Some(Act::Install)),
        (Step::Unknown, _) if hc.copy => (Look::ATTENTION, "hc.unknown", Some(Act::Install)),
        (Step::Unknown, _) => (Look::ATTENTION, "hc.unknownNoCopy", None),
        (Step::Missing, _) => (Look::ATTENTION, "hc.noCopy", None),
        (Step::Elsewhere, _) => (Look::ATTENTION, "hc.elsewhere", None),
        (Step::Broken, _) => (Look::ATTENTION, "hc.broken", None),
        // Another try would find the same copy.
        (Step::Failed(Trouble::Damaged), _) => (Look::ATTENTION, "hc.damaged", None),
        (Step::Failed(Trouble::NotInstalled), _) => {
            (Look::ATTENTION, "hc.failed", Some(Act::Install))
        }
        (Step::Failed(Trouble::NotStarted), _) => {
            (Look::ATTENTION, "hc.unstarted", Some(Act::Start))
        }
        (Step::Installed, Link::Connecting) => (Look::BUSY, "hc.connecting", None),
        (Step::Installed, Link::Down) => (Look::QUIET, "hc.stopped", Some(Act::Start)),
    }
}

/// The word, with the link that leads to nothing where there is one.
fn words(hc: &HcState, key: &'static str) -> SharedString {
    match &hc.broken {
        Some(link) if key == "hc.broken" => trf!(key, link = link.display().to_string()),
        _ => tr(key),
    }
}

/// The button for `act`, in Settings and in Code.
fn help(hc: HcStore, act: Act) -> AnyElement {
    let (id, variant, label, press): (_, _, _, fn(HcStore)) = match act {
        Act::Install => (
            "hc-install",
            ButtonVariant::Default,
            "hc.install",
            HcStore::install,
        ),
        Act::Start => (
            "hc-start",
            ButtonVariant::Outline,
            "hc.start",
            HcStore::start,
        ),
        Act::Update => {
            return copy_btn("hc-copy-update", "hc.copyUpdate", || Some(UPDATE.into()))
                .into_element();
        }
    };
    let busy = computed(move || hc.read(HcState::busy));
    let failed = computed(move || hc.read(|s| matches!(s.step, Step::Failed(_))));
    let words = move || tr(if failed.get() { "action.retry" } else { label });
    btn(id, words, variant, busy, move || press(hc)).into_element()
}

/// The section of Settings; nothing where Code mode is not followed.
pub fn terminals_section() -> impl IntoElement {
    let (Some(hc), Some(code)) = (use_context::<HcStore>(), use_context::<CodeStore>()) else {
        return view().into_element();
    };
    hc.look();
    let now = computed(move || hc.read(|s| standing(s, code.read(|c| c.link))));
    // The button stays while it works, so the keyboard keeps its place.
    let act = signal(untracked(|| now.get().2));
    effect(move || {
        let (_, _, next) = now.get();
        if !hc.read(HcState::busy) {
            act.set(next);
        }
    });
    section(
        "hc.title",
        rows().child(
            row()
                .test_id("hc-row")
                .child(icon_tile("square-terminal"))
                .child(
                    view()
                        .app_class("min-w-0 flex-1")
                        .accessibility_live_region(|| LiveRegion::Polite)
                        .child(row_state(
                            NAME,
                            move || now.get().0,
                            move || {
                                let words = hc.read(|s| words(s, now.get().1));
                                match hc.read(|s| s.version.clone()) {
                                    Some(version) => format!("hc {version} · {words}").into(),
                                    None => words,
                                }
                            },
                        )),
                )
                .child(dynamic(move || {
                    let act = act.get();
                    untracked(|| act.map_or_else(|| view().into_element(), |act| help(hc, act)))
                })),
        ),
    )
    .into_element()
}

/// The page of Code while Boki looks, installs or starts.
pub fn working() -> impl IntoElement {
    let hc = use_context::<HcStore>();
    view()
        .test_id("code-setting-up")
        .app_class("items-center gap-3")
        .accessibility_live_region(|| LiveRegion::Polite)
        .child(spinner())
        .child(caption(move || {
            tr(match hc.map(|hc| hc.read(|s| s.step)) {
                Some(Step::Installing) => "hc.installing",
                Some(Step::Starting) => "hc.starting",
                _ => "code.checking",
            })
        }))
}

/// The page of Code while something is wrong: what, why, and what helps.
pub fn blocked(
    what: SharedString,
    why: Option<SharedString>,
    helps: impl IntoElement,
) -> impl IntoElement {
    let page = view().app_class("items-center gap-4").child(heading(what));
    match why {
        Some(why) => {
            page.child(text(why).app_class("max-w-md text-center text-xs text-muted-foreground"))
        }
        None => page,
    }
    .child(helps)
}

pub fn retry(code: CodeStore) -> impl IntoElement {
    // [`unusable`] looks for `hc` when it shows again.
    quiet_btn(
        "code-retry",
        || tr("action.retry"),
        false,
        move || code.try_again(),
    )
}

/// The page of Code while no core can be used, as `link` says.
pub fn unusable(code: CodeStore, link: Link) -> impl IntoElement {
    let Some(hc) = use_context::<HcStore>() else {
        let what = match link {
            Link::Outdated => "code.coreOutdated",
            _ => "code.coreUnavailable",
        };
        return blocked(tr(what), Some(tr("code.unsure")), retry(code)).into_element();
    };
    hc.look();
    let state = computed(move || hc.read(HcState::clone));
    dynamic(move || {
        let state = state.get();
        untracked(move || {
            if state.busy() {
                return working().into_element();
            }
            let (_, key, act) = standing(&state, link);
            let (what, why) = match (link, state.step) {
                (Link::Outdated, _) => ("code.coreOutdated", Some(key)),
                (_, Step::Elsewhere) => ("code.another", None),
                (_, Step::Installed) => ("code.coreUnavailable", Some("code.unsure")),
                (_, Step::Failed(Trouble::NotStarted)) => ("code.coreUnavailable", Some(key)),
                (_, Step::Missing) if act.is_some() => ("code.coreMissing", None),
                _ => ("code.coreMissing", Some(key)),
            };
            let helps = view()
                .app_class("flex-row items-center gap-2")
                .child(match act {
                    Some(act) => help(hc, act),
                    None => view().into_element(),
                })
                .child(match act {
                    // Another look may tell more.
                    Some(Act::Install | Act::Start) if state.step != Step::Unknown => {
                        view().into_element()
                    }
                    _ => retry(code).into_element(),
                });
            blocked(tr(what), why.map(|key| words(&state, key)), helps).into_element()
        })
    })
    .into_element()
}
