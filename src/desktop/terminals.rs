//! What runs the coding terminals of Code mode, `hc`: a section of Settings → General that installs
//! and starts it, and what Code shows while it is not there.

use nsh_core::LiveRegion;
use nsh_core::prelude::*;
use nsh_design::{ButtonVariant, spinner};

use crate::code::install::{HcState, HcStore, Step, Trouble};
use crate::code::{CodeStore, Link};
use crate::store::{BokiStore, DesktopTab};
use crate::trf;
use crate::ui::{
    StatusLook, btn, caption, copy_btn, empty, icon_tile, quiet_btn, row, row_state, rows, section,
    tr,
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
    let busy = computed(move || hc.read(HcState::busy));
    let failed = computed(move || hc.read(|s| matches!(s.step, Step::Failed(_))));
    let button = move |id, variant, label: &'static str, press: fn(HcStore)| {
        let words = move || tr(if failed.get() { "action.retry" } else { label });
        btn(id, words, variant, busy, move || press(hc)).into_element()
    };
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
                    untracked(|| match act {
                        Some(Act::Install) => button(
                            "hc-install",
                            ButtonVariant::Default,
                            "hc.install",
                            HcStore::install,
                        ),
                        Some(Act::Start) => button(
                            "hc-start",
                            ButtonVariant::Outline,
                            "hc.start",
                            HcStore::start,
                        ),
                        Some(Act::Update) => {
                            copy_btn("hc-copy-update", "hc.copyUpdate", || Some(UPDATE.into()))
                                .into_element()
                        }
                        None => view().into_element(),
                    })
                })),
        ),
    )
    .into_element()
}

/// The page of Code while Boki looks, installs or starts.
pub fn working(hc: HcStore) -> impl IntoElement {
    view()
        .test_id("code-setting-up")
        .app_class("items-center gap-3")
        .accessibility_live_region(|| LiveRegion::Polite)
        .child(spinner())
        .child(caption(move || tr(hc.read(|s| standing(s, Link::Down).1))))
}

/// The page of Code while nothing answers.
pub fn not_running(store: BokiStore, hc: HcStore) -> impl IntoElement {
    hc.look();
    #[derive(Clone, Copy, PartialEq)]
    enum Shown {
        Busy,
        Stopped,
        Elsewhere,
        /// The settings tell why, and what helps.
        Unclear,
        Missing,
    }
    let shown = computed(move || {
        hc.read(|s| match s.step {
            Step::Looking | Step::Installing | Step::Starting => Shown::Busy,
            Step::Installed | Step::Failed(Trouble::NotStarted) => Shown::Stopped,
            Step::Elsewhere => Shown::Elsewhere,
            Step::Unknown | Step::Broken => Shown::Unclear,
            Step::Missing | Step::Failed(_) => Shown::Missing,
        })
    });
    dynamic(move || {
        let shown = shown.get();
        untracked(move || match shown {
            Shown::Busy => working(hc).into_element(),
            Shown::Stopped => empty(
                "square-terminal",
                "code.down",
                view()
                    .app_class("items-center gap-4")
                    .child(caption(|| tr("code.unsure")))
                    .child(quiet_btn(
                        "code-start",
                        || tr("hc.start"),
                        false,
                        move || hc.start(),
                    )),
            )
            .into_element(),
            Shown::Elsewhere | Shown::Unclear | Shown::Missing => empty(
                "square-terminal",
                match shown {
                    Shown::Elsewhere => "code.another",
                    Shown::Missing => "code.missing",
                    _ => "code.down",
                },
                quiet_btn(
                    "code-to-settings",
                    || tr("code.setUp"),
                    false,
                    move || store.set_desktop_tab(DesktopTab::General),
                ),
            )
            .into_element(),
        })
    })
}
