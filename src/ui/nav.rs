//! Ways around: the sidebar's rows on a desktop, the tab bar on a phone.

use nsh_base::button as base_button;
use nsh_core::prelude::*;
use nsh_design::{ItemSize, icon, item, kbd, sidebar_menu_button};

use super::i18n::{say, tr};
use super::status::{StatusLook, status_glyph, thread_look};
use super::theme::MOBILE_TOUCH_MIN_PT;
use crate::store::{ThreadStatus, ThreadSummary};
use crate::trf;

/// A place in the sidebar: an icon and a name.
pub fn nav_row(
    test_id: &'static str,
    icon_name: &'static str,
    label: &'static str,
    selected: Memo<bool>,
    on_press: impl Fn() + 'static,
) -> impl IntoElement {
    nav_item(
        test_id,
        icon_name,
        move || tr(label),
        selected,
        computed(|| 0),
        on_press,
    )
}

/// [`nav_row`] for a place the user named, with how many things wait there.
pub fn nav_item(
    test_id: &'static str,
    icon_name: &'static str,
    label: impl Fn() -> SharedString + 'static,
    selected: Memo<bool>,
    waiting: Memo<usize>,
    on_press: impl Fn() + 'static,
) -> impl IntoElement {
    sidebar_menu_button()
        .test_id(test_id)
        .label(move || Some(label()))
        .icon(icon_name)
        .active(selected)
        .on_press(move |_: &()| on_press())
        .child(waiting_count(waiting))
}

/// How many things wait for the user; nothing at zero.
pub fn waiting_count(count: Memo<usize>) -> impl IntoElement {
    when(
        move || count.get() > 0,
        move || {
            view()
                .accessible(true)
                .label(move || trf!("nav.waiting", count = count.get()))
                .app_class(
                    "h-5 min-w-5 shrink-0 items-center justify-center rounded-full bg-status-unread px-1.5",
                )
                .child(
                    text(move || count.get().to_string())
                        .app_class("text-[11px] font-semibold tabular-nums text-background"),
                )
        },
    )
}

/// What a [`line_row`] shows.
#[derive(Clone, Copy)]
pub struct Line {
    pub title: Memo<SharedString>,
    /// Nothing under the title while empty.
    pub detail: Memo<SharedString>,
    pub look: Memo<StatusLook>,
    pub unread: Memo<bool>,
    pub selected: Memo<bool>,
}

/// One thing that has a state: its name, then what it is doing. A heavier name: something new in
/// it.
pub fn line_row(
    test_id: &'static str,
    line: Line,
    roomy: bool,
    lead: impl IntoElement,
    trailing: impl IntoElement,
    on_press: impl Fn() + 'static,
) -> impl IntoElement {
    let Line {
        title,
        detail,
        look,
        unread,
        selected,
    } = line;
    item()
        .test_id(test_id)
        .size(ItemSize::Sm)
        .pressable(true)
        .selected(selected)
        .app_class(if roomy {
            "min-h-16 rounded-xl px-3"
        } else {
            "gap-2.5 px-2 py-1.5"
        })
        .accessibility_label(move || {
            Some(SharedString::from(format!(
                "{}, {}, {}",
                title.get(),
                look.get().word(),
                detail.get()
            )))
        })
        .on_press(move |_: &()| on_press())
        .child(lead)
        .child(
            view()
                .app_class("min-w-0 flex-1 gap-0.5")
                .child(text(title).app_class(move || {
                    Some(SharedString::from(format!(
                        "line-clamp-1 text-foreground {} {}",
                        if roomy { "text-base" } else { "text-sm" },
                        if unread.get() {
                            "font-semibold"
                        } else {
                            "font-medium"
                        },
                    )))
                }))
                .child(when(
                    move || detail.with(|d| !d.is_empty()),
                    move || {
                        view()
                            .app_class("flex-row items-center gap-1.5")
                            .child(status_glyph(move || look.get()))
                            .child(text(detail).app_class(if roomy {
                                "min-w-0 flex-1 text-sm text-muted-foreground line-clamp-1"
                            } else {
                                "min-w-0 flex-1 text-xs text-muted-foreground line-clamp-1"
                            }))
                    },
                )),
        )
        .child(trailing)
}

/// The dot of a row with something new in it.
pub fn unread_dot(unread: Memo<bool>) -> impl IntoElement {
    when(
        move || unread.get(),
        || {
            view()
                .accessibility_elements_hidden(true)
                .app_class("size-2 shrink-0 rounded-full bg-status-unread")
        },
    )
}

/// What a conversation is doing, in a few words: a quiet one shows its last words and a stopped one
/// its reason.
fn thread_detail(thread: &ThreadSummary) -> SharedString {
    match thread.status {
        ThreadStatus::Idle | ThreadStatus::Failed | ThreadStatus::Blocked
            if !thread.subtitle.is_empty() && thread.subtitle != "Ready" =>
        {
            say(&thread.subtitle)
        }
        ThreadStatus::Idle => SharedString::default(),
        status => thread_look(status).word(),
    }
}

/// How a conversation called `title` shows in a list.
pub fn thread_line(
    thread: Memo<Option<ThreadSummary>>,
    title: Memo<SharedString>,
    selected: Memo<bool>,
) -> Line {
    Line {
        title,
        detail: computed(move || {
            thread.with(|t| t.as_ref().map_or_else(SharedString::default, thread_detail))
        }),
        look: computed(move || {
            thread_look(thread.with(|t| t.as_ref().map_or(ThreadStatus::Idle, |t| t.status)))
        }),
        unread: computed(move || thread.with(|t| t.as_ref().is_some_and(|t| t.unread))),
        selected,
    }
}

include!(concat!(env!("OUT_DIR"), "/bot_assets.rs"));

/// The portraits are drawn on 32 squares, so this size keeps every square whole.
const FACE_PT: f32 = 32.0;

fn portrait(name: &str, unread: bool, waiting: bool, motion: bool) -> String {
    // All list surfaces carry the display name, including archived topic authors.
    let bot = if name.eq_ignore_ascii_case("Boki") {
        "boki"
    } else {
        let peers = ["sprout", "luna", "momo", "tide", "pico"];
        let hash = name
            .bytes()
            .fold(0u32, |n, b| n.wrapping_mul(31).wrapping_add(b.into()));
        peers[hash as usize % peers.len()]
    };
    let file = match (waiting, unread, motion) {
        (true, _, true) => "waiting.webp",
        (true, _, false) => "waiting.png",
        (_, true, true) => "unread.webp",
        (_, true, false) => "unread.png",
        _ => "quiet.png",
    };
    format!("brand/bots/product/{bot}/{file}")
}

/// A stationary portrait outside the notification list.
pub fn face(name: impl IntoReactive<SharedString>) -> impl IntoElement {
    bot_face(super::surface::memo(name), None)
}

/// The sidebar alone reacts to the main thread and the bot's inbox.
pub fn bot_face(
    name: Memo<SharedString>,
    alerts: Option<(Memo<bool>, Memo<usize>)>,
) -> impl IntoElement {
    image(move || {
        let (unread, waiting) = alerts.map_or((false, false), |(u, w)| (u.get(), w.get() > 0));
        let path = portrait(
            &name.get(),
            unread,
            waiting,
            (unread || waiting) && super::motion::motion_enabled(),
        );
        nsh_core::element::ImageSrc::from(bot_image_asset(&path).expect("bundled bot portrait"))
    })
    .w(px(FACE_PT))
    .h(px(FACE_PT))
    .accessible(false)
    .accessibility_elements_hidden(true)
}

/// Opens the search over chats and settings, with the keys that do the same.
pub fn search_row(test_id: &'static str, on_press: impl Fn() + 'static) -> impl IntoElement {
    sidebar_menu_button()
        .test_id(test_id)
        .label(move || Some(tr("nav.search")))
        .icon("search")
        .on_press(move |_: &()| on_press())
        .child(shortcut("K"))
}

/// A keyboard shortcut, written the way this computer writes it.
fn shortcut(key: &'static str) -> impl IntoElement {
    let mac = matches!(try_os(), Some(nsh_core::platform::Os::MacOs));
    kbd().child(if mac {
        format!("⌘{key}")
    } else {
        format!("Ctrl {key}")
    })
}

/// Whether Boki runs, in the sidebar's foot.
pub fn host_status(
    test_id: &'static str,
    ready: Memo<bool>,
    label: impl IntoReactive<SharedString>,
) -> impl IntoElement {
    view()
        .test_id(test_id)
        .app_class("min-w-0 flex-1 flex-row items-center gap-2")
        .child(
            view()
                .accessibility_elements_hidden(true)
                .app_class(move || {
                    Some(SharedString::from(if ready.get() {
                        "size-2 rounded-full bg-status-review"
                    } else {
                        "size-2 rounded-full bg-status-idle"
                    }))
                }),
        )
        .child(text(label).app_class("min-w-0 flex-1 text-xs text-muted-foreground line-clamp-1"))
}

/// One place in a phone's [`tab_bar`].
#[derive(Clone, Copy)]
pub struct TabItem {
    pub test_id: &'static str,
    pub icon: &'static str,
    pub label: &'static str,
    pub selected: Memo<bool>,
    /// Things waiting there.
    pub badge: Option<Memo<usize>>,
}

/// The phone's bottom bar.
pub fn tab_bar(
    items: Vec<TabItem>,
    on_select: impl Fn(usize) + Clone + 'static,
) -> impl IntoElement {
    view()
        .role(AccessibilityRole::Tablist)
        .app_class("flex-row border-t border-border bg-card")
        .pb(move || px(safe_area().bottom.0))
        .children(items.into_iter().enumerate().map(move |(at, item)| {
            let on_select = on_select.clone();
            let tone = move || {
                SharedString::from(if item.selected.get() {
                    "text-foreground"
                } else {
                    "text-muted-foreground"
                })
            };
            let badge = computed(move || item.badge.map_or(0, |b| b.get()));
            base_button()
                .test_id(item.test_id)
                .role(AccessibilityRole::Tab)
                .selected(item.selected)
                .accessibility_label(move || tr(item.label))
                .min_h(px(MOBILE_TOUCH_MIN_PT + 8.0))
                .app_class("flex-1 items-center justify-center gap-1 py-1.5 active:opacity-70")
                .on_press(move || on_select(at))
                .child(
                    view()
                        .child(icon().name(item.icon).size(22.0).icon_class(move || Some(tone())))
                        .child(when(
                            move || badge.get() > 0,
                            move || {
                                view()
                                    .app_class("absolute -top-1 left-3.5 h-4 min-w-4 items-center justify-center rounded-full bg-link px-1")
                                    .child(
                                        text(move || badge.get().to_string())
                                            .app_class("text-[10px] font-semibold text-primary-foreground"),
                                    )
                            },
                        )),
                )
                .child(text(move || tr(item.label)).app_class(move || {
                    Some(SharedString::from(format!("text-[11px] font-medium {}", tone())))
                }))
        }))
}

#[test]
fn notification_portraits_keep_pending_work_visible_before_unread_messages() {
    for (unread, waiting, motion, expected) in [
        (false, false, true, "quiet.png"),
        (true, false, true, "unread.webp"),
        (true, true, true, "waiting.webp"),
        (false, true, false, "waiting.png"),
        (true, false, false, "unread.png"),
    ] {
        let path = portrait("Boki", unread, waiting, motion);
        assert_eq!(path, format!("brand/bots/product/boki/{expected}"));
        assert!(bot_image_asset(&path).is_some());
    }
}
