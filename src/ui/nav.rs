//! Ways around: the sidebar's rows on a desktop, the tab bar on a phone.

use nsh_base::button as base_button;
use nsh_core::prelude::*;
use nsh_design::{ItemSize, collapsible_trigger_style, icon, item, kbd, sidebar_menu_button};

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
        computed(|| Some(0)),
        on_press,
    )
}

/// [`nav_row`] for a place the user named, with how many things wait there.
pub fn nav_item(
    test_id: &'static str,
    icon_name: &'static str,
    label: impl Fn() -> SharedString + 'static,
    selected: Memo<bool>,
    waiting: Memo<Option<usize>>,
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

/// How many things wait for the user; nothing at zero. None: nobody can tell now, and a question
/// mark says so.
pub fn waiting_count(count: Memo<Option<usize>>) -> impl IntoElement {
    when(
        move || count.get() != Some(0),
        move || {
            view()
                .accessible(true)
                .label(move || match count.get() {
                    Some(count) => trf!("nav.waiting", count = count),
                    None => tr("nav.waitingUnknown"),
                })
                .app_class(move || {
                    Some(SharedString::from(format!(
                        "h-5 min-w-5 shrink-0 items-center justify-center rounded-full px-1.5 {}",
                        if count.get().is_some() {
                            "bg-status-unread"
                        } else {
                            "bg-muted"
                        }
                    )))
                })
                .child(
                    text(move || {
                        count
                            .get()
                            .map_or_else(|| "?".to_owned(), |n| n.to_string())
                    })
                    .app_class(move || {
                        Some(SharedString::from(format!(
                            "text-[11px] font-semibold tabular-nums {}",
                            if count.get().is_some() {
                                "text-status-unread-foreground"
                            } else {
                                "text-muted-foreground"
                            }
                        )))
                    }),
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
) -> impl Element {
    line_item(test_id, line, roomy, None, lead, trailing, on_press)
}

/// A [`line_row`] that stands for several, and shows or hides them.
pub fn line_fold(
    test_id: &'static str,
    line: Line,
    open: Memo<bool>,
    lead: impl IntoElement,
    on_press: impl Fn() + 'static,
) -> impl IntoElement {
    let arrow = collapsible_trigger_style();
    let arrow = icon()
        .name(arrow.chevron_icon_name())
        .size(14.0)
        .icon_class(move || Some(arrow.open(open.get()).chevron_class().into()));
    line_item(test_id, line, false, Some(open), lead, arrow, on_press)
}

fn line_item(
    test_id: &'static str,
    line: Line,
    roomy: bool,
    open: Option<Memo<bool>>,
    lead: impl IntoElement,
    trailing: impl IntoElement,
    on_press: impl Fn() + 'static,
) -> impl Element {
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
        .expanded(move || open.map(|open| open.get()))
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

// A roster shares the same animated and static faces across every desktop surface.
#[derive(Clone, Copy)]
struct Portraits(Memo<std::collections::BTreeMap<String, &'static str>>);

#[cfg(not(any(target_os = "ios", target_os = "android")))]
pub(crate) fn install_portraits(board: Memo<crate::board::Board>) {
    provide_context(Portraits(computed(move || {
        board.with(|b| assign_portraits(&b.agents))
    })));
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
fn assign_portraits(
    agents: &[crate::board::Agent],
) -> std::collections::BTreeMap<String, &'static str> {
    use byok_bot_collaboration::rules::Standing;
    const PEERS: [&str; 5] = ["sprout", "tide", "momo", "pico", "luna"];
    let mut roster: Vec<_> = agents.iter().collect();
    // Archived bots still appear in channel history. Visible bots choose first.
    roster.sort_unstable_by_key(|a| (a.standing == Standing::Archived, &a.id));
    let primary = roster
        .iter()
        .find(|a| a.id == crate::bridge::DEFAULT_BOT_ID)
        .or_else(|| roster.iter().find(|a| a.name.eq_ignore_ascii_case("Boki")))
        .map(|a| &a.id);
    let mut uses = [0usize; PEERS.len()];
    let mut assigned = std::collections::BTreeMap::new();
    for agent in roster {
        let family = if Some(&agent.id) == primary {
            "boki"
        } else {
            let hash = agent
                .id
                .bytes()
                .fold(0u32, |n, b| n.wrapping_mul(31).wrapping_add(b.into()));
            let slot = (0..PEERS.len())
                .map(|offset| (hash as usize % PEERS.len() + offset) % PEERS.len())
                .min_by_key(|&i| uses[i])
                .expect("the portrait palette is nonempty");
            uses[slot] += 1;
            PEERS[slot]
        };
        assigned.insert(agent.id.clone(), family);
    }
    assigned
}

fn portrait(bot: &str, unread: bool, waiting: bool, motion: bool) -> String {
    let file = match (waiting, unread, motion) {
        (true, _, true) => "waiting.webp",
        (true, _, false) => "waiting.png",
        (_, true, true) => "unread.webp",
        (_, true, false) => "unread.png",
        _ => "quiet.png",
    };
    format!("brand/bots/product/{bot}/{file}")
}

/// The face of a bot other than the default one, which Boki's own stickers stand for. `None` also
/// where no roster is known, as on a phone.
pub(crate) fn peer_face(id: Memo<SharedString>) -> Memo<Option<&'static str>> {
    let faces = use_context::<Portraits>();
    computed(move || {
        faces?
            .0
            .with(|all| all.get(id.get().as_str()).copied())
            .filter(|family| *family != "boki")
    })
}

/// A quiet portrait, `side` points wide. Screen readers pass over it.
pub(crate) fn still_face(family: &str, side: f32) -> nsh_core::element::Image {
    let path = portrait(family, false, false, false);
    image(bot_image_asset(&path).expect("bundled bot portrait"))
        .w(px(side))
        .h(px(side))
        .accessible(false)
        .accessibility_elements_hidden(true)
}

/// A stationary portrait outside the notification list.
pub fn face(id: impl IntoReactive<SharedString>, small: bool) -> impl IntoElement {
    bot_face(super::surface::memo(id), small, None)
}

/// The sidebar alone reacts to the main thread and the bot's inbox.
pub fn bot_face(
    id: Memo<SharedString>,
    small: bool,
    alerts: Option<(Memo<bool>, Memo<usize>)>,
) -> impl IntoElement {
    let side = if small { 20.0 } else { 32.0 };
    let faces = use_context::<Portraits>().expect("desktop portrait roster");
    image(move || {
        let (unread, waiting) = alerts.map_or((false, false), |(u, w)| (u.get(), w.get() > 0));
        let family = faces
            .0
            .with(|all| all.get(id.get().as_str()).copied().unwrap_or("boki"));
        let path = portrait(
            family,
            unread,
            waiting,
            (unread || waiting) && super::motion::motion_enabled(),
        );
        nsh_core::element::ImageSrc::from(bot_image_asset(&path).expect("bundled bot portrait"))
    })
    .w(px(side))
    .h(px(side))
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
                                    .app_class("absolute -top-1 left-3.5 h-4 min-w-4 items-center justify-center rounded-full bg-status-unread px-1")
                                    .child(
                                        text(move || badge.get().to_string())
                                            .app_class("text-[10px] font-semibold text-status-unread-foreground"),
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
        let path = portrait("boki", unread, waiting, motion);
        assert_eq!(path, format!("brand/bots/product/boki/{expected}"));
        assert!(bot_image_asset(&path).is_some());
    }
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
#[test]
fn visible_bots_get_distinct_faces_even_when_their_names_or_slots_collide() {
    use crate::board::Agent;
    use byok_bot_collaboration::rules::{Mode, Standing};
    let mut roster: Vec<_> = [
        ("boki", "Boki"),
        ("research", "Research"),
        ("writer", "小文"),
        ("notes", "Notes"),
        ("mail", "Mail"),
        ("docs", "Docs"),
    ]
    .into_iter()
    .map(|(id, name)| Agent {
        id: id.into(),
        name: name.into(),
        main: id.into(),
        standing: Standing::Active,
        mode: Mode::Auto,
        instructions: String::new(),
    })
    .collect();
    let faces = assign_portraits(&roster);
    assert_eq!(faces["boki"], "boki");
    assert_ne!(faces["research"], faces["writer"]);
    assert_eq!(
        faces
            .values()
            .collect::<std::collections::BTreeSet<_>>()
            .len(),
        6
    );
    for family in faces.values() {
        assert!(bot_image_asset(&portrait(family, false, false, false)).is_some());
    }
    roster[2].name = "Research".into();
    roster[2].standing = Standing::Suspended;
    roster.reverse();
    assert_eq!(assign_portraits(&roster), faces);
}
