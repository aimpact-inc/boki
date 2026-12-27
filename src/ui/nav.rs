//! Ways around: the sidebar's rows on a desktop, the tab bar on a phone.

use nsh_base::button as base_button;
use nsh_core::prelude::*;
use nsh_design::{
    InputGroupAddonAlign, ItemSize, icon, input_group, input_group_addon, input_group_input, item,
    kbd, sidebar_menu_button,
};

use super::i18n::tr;
use super::status::{status_glyph, thread_look};
use super::theme::MOBILE_TOUCH_MIN_PT;
use crate::store::{ThreadKind, ThreadStatus, ThreadSummary};

/// A place in the sidebar: an icon and a name.
pub fn nav_row(
    test_id: &'static str,
    icon_name: &'static str,
    label: &'static str,
    selected: Memo<bool>,
    on_press: impl Fn() + 'static,
) -> impl IntoElement {
    sidebar_menu_button()
        .test_id(test_id)
        .label(move || Some(tr(label)))
        .icon(icon_name)
        .active(selected)
        .on_press(move |_: &()| on_press())
}

/// A conversation: its name, then what it is doing. A heavier name and a dot: something new in it.
pub fn thread_row(
    test_id: &'static str,
    thread: Memo<Option<ThreadSummary>>,
    selected: Memo<bool>,
    roomy: bool,
    on_press: impl Fn(&SharedString) + 'static,
) -> impl IntoElement {
    let look =
        move || thread_look(thread.with(|t| t.as_ref().map_or(ThreadStatus::Idle, |t| t.status)));
    let unread = computed(move || thread.with(|t| t.as_ref().is_some_and(|t| t.unread)));
    let title =
        move || thread.with(|t| t.as_ref().map_or_else(SharedString::default, thread_title));
    // The word says enough while something runs or waits; a quiet thread shows its last words and a
    // stopped one its reason.
    let detail = move || {
        let word = look().word();
        thread.with(|t| match t {
            Some(t)
                if matches!(
                    t.status,
                    ThreadStatus::Idle | ThreadStatus::Failed | ThreadStatus::Blocked
                ) && !t.subtitle.is_empty()
                    && t.subtitle != "Ready" =>
            {
                t.subtitle.clone()
            }
            _ => word.clone(),
        })
    };
    item()
        .test_id(test_id)
        .size(ItemSize::Sm)
        .pressable(true)
        .selected(selected)
        .app_class(if roomy {
            "min-h-16 rounded-xl px-3"
        } else {
            "gap-2 px-2.5 py-2"
        })
        .accessibility_label(move || {
            Some(SharedString::from(format!(
                "{}, {}, {}",
                title(),
                look().word(),
                detail()
            )))
        })
        .on_press(move |_: &()| {
            if let Some(id) = thread.with_untracked(|t| t.as_ref().map(|t| t.id.clone())) {
                on_press(&id);
            }
        })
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
                .child(
                    view()
                        .app_class("flex-row items-center gap-1.5")
                        .child(status_glyph(look))
                        .child(text(detail).app_class(if roomy {
                            "min-w-0 flex-1 text-sm text-muted-foreground line-clamp-1"
                        } else {
                            "min-w-0 flex-1 text-xs text-muted-foreground line-clamp-1"
                        })),
                ),
        )
        .child(when(
            move || unread.get(),
            || {
                view()
                    .accessibility_elements_hidden(true)
                    .app_class("size-2 shrink-0 rounded-full bg-status-unread")
            },
        ))
}

/// A thread's name; the main one is called Boki's own chat in every language.
pub fn thread_title(thread: &ThreadSummary) -> SharedString {
    if thread.kind == ThreadKind::Main && thread.title == "Main" {
        tr("chat.main")
    } else {
        thread.title.clone()
    }
}

/// The sidebar's search field, with the keys that reach it.
pub fn sidebar_search(
    test_id: &'static str,
    label: &'static str,
    value: Signal<SharedString>,
) -> impl IntoElement {
    input_group()
        .app_class("h-8 bg-background")
        .child(
            input_group_addon()
                .align(InputGroupAddonAlign::InlineStart)
                .child(
                    icon()
                        .name("search")
                        .size(14.0)
                        .icon_class("text-muted-foreground"),
                ),
        )
        .child(
            input_group_input()
                .test_id(test_id)
                .accessibility_label(move || Some(tr(label)))
                .placeholder(move || Some(tr(label)))
                .value(move || Some(value.get()))
                .on_change(move |next: &SharedString| value.set(next.clone())),
        )
}

/// A keyboard shortcut, written the way this computer writes it.
pub fn shortcut(key: &'static str) -> impl IntoElement {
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
