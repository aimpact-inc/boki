//! Things you press. One solid `primary` button per view; everything else is quieter, and what is
//! rarely used or cannot be undone waits in a row's ⋯ menu.

use std::rc::Rc;
use std::time::Duration;

use nsh_core::element::IntoProp;
use nsh_core::prelude::*;
use nsh_design::{
    ButtonSize, ButtonVariant, CollapsibleOpen, IconButtonElement, MENU_DEFAULT_OFFSET,
    MENU_INDICATOR_CLASS, MenuItemVariant, SwitchSize, alert_dialog, button, collapsible_trigger,
    dropdown_menu, dropdown_menu_checkbox_item, dropdown_menu_item, dropdown_menu_label,
    dropdown_menu_separator, dropdown_menu_sub, icon, icon_button, menu_sub_trigger_classes,
    show_alert_dialog, switch,
};

use super::i18n::tr;
use super::theme::{MOBILE_TOUCH_MIN_PT, is_compact_layout};

/// A labelled button in any variant, small on a desktop and a full touch target on a phone.
pub fn btn<M>(
    test_id: &'static str,
    label: impl IntoReactive<SharedString>,
    variant: ButtonVariant,
    disabled: impl IntoProp<bool, M>,
    on_press: impl Fn() + 'static,
) -> impl IntoElement {
    let compact = untracked(is_compact_layout);
    let el = button()
        .test_id(test_id)
        .variant(variant)
        .size(if compact {
            ButtonSize::Default
        } else {
            ButtonSize::Sm
        })
        .disabled(disabled)
        .on_press(move |_: &()| on_press())
        // A name in it, as of a branch, can be longer than the page is wide.
        .max_w_full()
        .child(text(label).app_class("min-w-0 shrink truncate"));
    if compact {
        el.min_h(px(MOBILE_TOUCH_MIN_PT))
    } else {
        el
    }
}

/// The one solid button of a view.
pub fn primary_btn<M>(
    test_id: &'static str,
    label: impl IntoReactive<SharedString>,
    disabled: impl IntoProp<bool, M>,
    on_press: impl Fn() + 'static,
) -> impl IntoElement {
    btn(test_id, label, ButtonVariant::Default, disabled, on_press)
}

/// Any other button.
pub fn quiet_btn<M>(
    test_id: &'static str,
    label: impl IntoReactive<SharedString>,
    disabled: impl IntoProp<bool, M>,
    on_press: impl Fn() + 'static,
) -> impl IntoElement {
    btn(test_id, label, ButtonVariant::Outline, disabled, on_press)
}

/// An icon alone, its name in a tooltip and for screen readers.
pub fn icon_btn<M>(
    test_id: &'static str,
    icon_name: &'static str,
    label: &'static str,
    disabled: impl IntoProp<bool, M>,
    on_press: impl Fn() + 'static,
) -> IconButtonElement {
    icon_button()
        .test_id(test_id)
        .icon(icon_name)
        .label(move || tr(label))
        .size(Some(16.0))
        .compact(!untracked(is_compact_layout))
        .quiet(true)
        .disabled(disabled)
        .on_press(move |_: &()| on_press())
}

/// An icon that shows or hides something beside it, lit while that shows.
pub fn pane_btn(
    test_id: &'static str,
    icon_name: &'static str,
    label: &'static str,
    shown: Memo<bool>,
    on_press: impl Fn() + 'static,
) -> impl IntoElement {
    icon_btn(test_id, icon_name, label, false, on_press)
        .active(move || shown.get())
        .app_class(move || shown.get().then(|| SharedString::from("bg-accent")))
}

/// Shows or hides what is in a `row_open`: `label` says how much there is, `name` also what it is.
pub fn open_btn(
    test_id: &'static str,
    label: impl Fn() -> SharedString + 'static,
    name: impl Fn() -> SharedString + 'static,
    open: Memo<bool>,
    on_change: impl Fn(bool) + 'static,
) -> impl IntoElement {
    // The button stands at the start of a column where nothing else is said.
    view().child(
        collapsible_trigger()
            .test_id(test_id)
            .label(move || Some(label()))
            .accessibility_label(move || Some(name()))
            .open(move || CollapsibleOpen::Controlled(open.get()))
            .on_open_change(move |next: &bool| on_change(*next)),
    )
}

/// Copies `value`; its own words say that it did.
pub fn copy_btn(
    test_id: &'static str,
    label: &'static str,
    value: impl Fn() -> Option<SharedString> + 'static,
) -> impl IntoElement {
    let copied = signal(false);
    let reset = stored(None::<Spawned<()>>);
    button()
        .test_id(test_id)
        .variant(ButtonVariant::Outline)
        .size(ButtonSize::Sm)
        .on_press(move |_: &()| {
            let Some(value) = untracked(&value) else {
                return;
            };
            drop(set_clipboard_text(value.to_string()));
            copied.set(true);
            announce_for_accessibility(tr("action.copied").to_string());
            if let Some(task) = reset.replace(None) {
                task.cancel();
            }
            reset.replace(Some(set_timeout(Duration::from_secs(2), move || {
                copied.set(false);
            })));
        })
        .child(
            icon()
                .name(move || SharedString::from(if copied.get() { "check" } else { "copy" }))
                .size(14.0),
        )
        .child(text(move || {
            tr(if copied.get() { "action.copied" } else { label })
        }))
}

/// [`copy_btn`] as an icon alone, for under a message.
pub fn copy_icon(test_id: &'static str, value: SharedString) -> impl IntoElement {
    nsh_design::copy_button()
        .test_id(test_id)
        .label(move || tr("action.copy"))
        .value(value)
        .compact(true)
        .quiet(true)
}

/// Where a service signs people in: the only pages Boki opens in the browser (ADR-0001 D2).
const SIGN_IN_ORIGINS: [&str; 5] = [
    "https://claude.ai",
    "https://console.anthropic.com",
    "https://platform.claude.com",
    "https://auth.openai.com",
    "https://accounts.google.com",
];

/// Whether [`open_link`] opens `url`.
pub fn may_open(url: &str) -> bool {
    SIGN_IN_ORIGINS.iter().any(|origin| {
        url.strip_prefix(origin)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(['/', '?', '#']))
    })
}

/// Opens `url` in the browser. Every link out of the app goes through here; one that
/// [`may_open`] refuses does nothing.
pub fn open_link(
    test_id: &'static str,
    label: &'static str,
    url: SharedString,
) -> impl IntoElement {
    button()
        .test_id(test_id)
        .size(ButtonSize::Sm)
        .on_press(move |_: &()| {
            if may_open(&url) {
                drop(open_url(url.to_string()));
            }
        })
        .child(text(move || tr(label)))
        .child(icon().name("arrow-up-right").size(14.0))
}

/// On or off, now. The row beside it says what.
pub fn toggle<M1, M2>(
    test_id: &'static str,
    label: &'static str,
    checked: impl IntoProp<bool, M1>,
    disabled: impl IntoProp<bool, M2>,
    on_change: impl Fn(bool) + 'static,
) -> impl IntoElement {
    toggle_named(test_id, move || tr(label), checked, disabled, on_change)
}

/// [`toggle`] where many of one kind stand together: its name says which one it is.
pub fn toggle_named<M1, M2>(
    test_id: &'static str,
    label: impl Fn() -> SharedString + 'static,
    checked: impl IntoProp<bool, M1>,
    disabled: impl IntoProp<bool, M2>,
    on_change: impl Fn(bool) + 'static,
) -> impl IntoElement {
    switch()
        .test_id(test_id)
        .size(if untracked(is_compact_layout) {
            SwitchSize::Lg
        } else {
            SwitchSize::Default
        })
        .accessibility_label(move || Some(label()))
        .checked(checked)
        .disabled(disabled)
        .on_change(move |next: &bool| on_change(*next))
}

/// One entry of [`row_menu`].
#[derive(Clone)]
pub struct MenuAction {
    test_id: &'static str,
    label: &'static str,
    icon: &'static str,
    destructive: bool,
    disabled: Rc<dyn Fn() -> bool>,
    on_select: Rc<dyn Fn()>,
}

impl MenuAction {
    pub fn new(
        test_id: &'static str,
        label: &'static str,
        icon: &'static str,
        on_select: impl Fn() + 'static,
    ) -> Self {
        Self {
            test_id,
            label,
            icon,
            destructive: false,
            disabled: Rc::new(|| false),
            on_select: Rc::new(on_select),
        }
    }

    /// Its test id.
    pub const fn id(&self) -> &'static str {
        self.test_id
    }

    /// Takes something away: drawn in red, last, after a hairline.
    pub fn destructive(mut self) -> Self {
        self.destructive = true;
        self
    }

    pub fn disabled(mut self, disabled: impl Fn() -> bool + 'static) -> Self {
        self.disabled = Rc::new(disabled);
        self
    }
}

/// A row's ⋯ menu: everything that is not the row's one main action.
pub fn row_menu(
    test_id: &'static str,
    label: impl Fn() -> SharedString + 'static,
    actions: Vec<MenuAction>,
) -> impl IntoElement {
    let place = (Placement::Bottom, Align::End);
    icon_menu(test_id, "ellipsis", place, label, || false, actions)
}

/// The + at the left foot of a message box: what can go along with the words.
pub fn plus_menu(
    test_id: &'static str,
    label: &'static str,
    disabled: impl Fn() -> bool + 'static,
    actions: Vec<MenuAction>,
) -> impl IntoElement {
    icon_menu(
        test_id,
        "plus",
        // The box stands at the foot of the window.
        (Placement::Top, Align::Start),
        move || tr(label),
        disabled,
        actions,
    )
}

fn icon_menu(
    test_id: &'static str,
    icon_name: &'static str,
    (placement, align): (Placement, Align),
    label: impl Fn() -> SharedString + 'static,
    disabled: impl Fn() -> bool + 'static,
    actions: Vec<MenuAction>,
) -> impl IntoElement {
    let first_destructive = actions
        .iter()
        .position(|a| a.destructive)
        .filter(|at| *at > 0);
    let mut menu = dropdown_menu().placement(placement).align(align).trigger(
        button()
            .test_id(test_id)
            .variant(ButtonVariant::Ghost)
            .size(if untracked(is_compact_layout) {
                ButtonSize::IconLg
            } else {
                ButtonSize::IconSm
            })
            .accessibility_label(move || Some(label()))
            .disabled(disabled)
            .child(
                icon()
                    .name(icon_name)
                    .size(16.0)
                    .icon_class("text-muted-foreground"),
            ),
    );
    for (at, action) in actions.into_iter().enumerate() {
        if first_destructive == Some(at) {
            menu = menu.child(dropdown_menu_separator());
        }
        let (key, disabled, select) = (action.label, action.disabled, action.on_select);
        menu = menu.child(
            dropdown_menu_item()
                .test_id(action.test_id)
                .label(move || tr(key))
                .icon(action.icon)
                .variant(if action.destructive {
                    MenuItemVariant::Destructive
                } else {
                    MenuItemVariant::Default
                })
                .disabled(move || disabled())
                .on_select(move |_: &()| select()),
        );
    }
    menu
}

/// One line of a [`pick_btn`].
pub enum Pick {
    /// The name of the choices below it.
    Title(SharedString),
    /// Another choice, in a menu of its own.
    More {
        id: &'static str,
        label: SharedString,
        picks: Vec<Pick>,
    },
    /// One of the choices, which comes in kinds. They are in a menu beside it.
    Kinds {
        id: SharedString,
        label: SharedString,
        checked: bool,
        picks: Vec<Pick>,
    },
    Choice {
        label: SharedString,
        checked: bool,
        disabled: bool,
        on_select: Box<dyn Fn()>,
    },
    /// Leads elsewhere, after a hairline.
    Link(&'static str, Box<dyn Fn()>),
}

impl Pick {
    pub fn choice(
        label: impl Into<SharedString>,
        checked: bool,
        on_select: impl Fn() + 'static,
    ) -> Self {
        Self::Choice {
            label: label.into(),
            checked,
            disabled: false,
            on_select: Box::new(on_select),
        }
    }

    pub fn disabled(mut self, off: bool) -> Self {
        if let Self::Choice { disabled, .. } = &mut self {
            *disabled = off;
        }
        self
    }

    pub fn link(label: &'static str, on_select: impl Fn() + 'static) -> Self {
        Self::Link(label, Box::new(on_select))
    }

    fn into_item(self) -> AnyElement {
        match self {
            Self::Choice {
                label,
                checked,
                disabled,
                on_select,
            } => dropdown_menu_checkbox_item()
                .label(label)
                .checked(checked)
                .disabled(disabled)
                .on_select(move |_: &()| on_select())
                .into_element(),
            Self::Link(key, on_select) => dropdown_menu_item()
                .label(move || tr(key))
                .on_select(move |_: &()| on_select())
                .into_element(),
            Self::Title(title) => dropdown_menu_label().child(text(title)).into_element(),
            Self::More { id, label, picks } => dropdown_menu_sub()
                .trigger_test_id(id)
                .label(label)
                .children(items(picks))
                .into_element(),
            // `dropdown_menu_sub` has no place for a check, and its name would not stand below the
            // names of the other choices.
            Self::Kinds {
                id,
                label,
                checked,
                picks,
            } => nsh_base::submenu()
                .offset(Points(MENU_DEFAULT_OFFSET))
                .trigger(
                    view()
                        .test_id(&id)
                        .label(label.clone())
                        .app_class(menu_sub_trigger_classes())
                        .child(
                            view()
                                .app_class(MENU_INDICATOR_CLASS)
                                .when(checked, |mark| {
                                    mark.child(
                                        icon().name("check").icon_class("text-popover-foreground"),
                                    )
                                }),
                        )
                        .child(
                            text(label).app_class("min-w-0 flex-1 text-sm text-popover-foreground"),
                        )
                        .child(
                            icon()
                                .name("chevron-right")
                                .icon_class("text-muted-foreground"),
                        ),
                )
                .children(items(picks))
                .into_element(),
        }
    }
}

fn items(picks: Vec<Pick>) -> Vec<AnyElement> {
    let mut items = Vec::new();
    let mut apart = false;
    for pick in picks {
        // The menus of their own stand together, apart from the choices.
        let is_apart = match pick {
            Pick::More { .. } => !std::mem::replace(&mut apart, true),
            Pick::Link(..) => true,
            Pick::Title(_) | Pick::Kinds { .. } | Pick::Choice { .. } => false,
        };
        if is_apart {
            items.push(dropdown_menu_separator().into_element());
        }
        items.push(pick.into_item());
    }
    items
}

/// A choice in place: it shows what is chosen, and opens on the rest.
pub fn pick_btn(
    test_id: &'static str,
    quiet: bool,
    label: SharedString,
    picks: Vec<Pick>,
) -> impl IntoElement {
    pick_btn_at(Align::Start, test_id, quiet, label, picks)
}

/// [`pick_btn`] at the right of its place, where a wide menu would leave the window.
pub fn pick_btn_at(
    align: Align,
    test_id: &'static str,
    quiet: bool,
    label: SharedString,
    picks: Vec<Pick>,
) -> impl IntoElement {
    dropdown_menu()
        .align(align)
        .trigger(
            button()
                .test_id(test_id)
                .variant(if quiet {
                    ButtonVariant::Ghost
                } else {
                    ButtonVariant::Outline
                })
                .size(ButtonSize::Sm)
                .app_class("max-w-56")
                .child(text(label).app_class("min-w-0 shrink line-clamp-1"))
                .child(icon().name("chevron-down").size(14.0)),
        )
        .children(items(picks))
}

/// Asks before something that cannot be undone, in the platform's own dialog, then does it.
pub fn confirm(
    title: SharedString,
    description: Option<SharedString>,
    action: SharedString,
    on_action: impl Fn() + 'static,
) {
    let mut options = alert_dialog()
        .title(title)
        .cancel("cancel", tr("action.cancel"))
        .destructive("confirm", action);
    if let Some(description) = description {
        options = options.description(description);
    }
    let answer = show_alert_dialog(options);
    spawn(async move {
        if let Ok(result) = answer.await
            && result.action.as_deref() == Some("confirm")
        {
            on_action();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::may_open;

    #[test]
    fn only_sign_in_pages_open() {
        assert!(may_open("https://claude.ai/oauth/authorize?code=true"));
        assert!(may_open("https://auth.openai.com?x=1"));
        for refused in [
            "http://claude.ai/",
            "https://claude.ai.example.com/",
            "https://claude.ai@example.com/",
            "https://claude.ai:8443/",
            "https://example.com/https://claude.ai/",
        ] {
            assert!(!may_open(refused), "{refused}");
        }
    }
}
