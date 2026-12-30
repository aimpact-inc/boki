//! Where things stand: pages, sections, rows. Space parts groups, a card holds the rows of one, and
//! hairlines part them.

use nsh_base::{TitleBarElement, title_bar};
use nsh_core::LiveRegion;
use nsh_core::desktop::{TitleBarOptions, TitleBarStyle};
use nsh_core::prelude::*;
use nsh_design::{
    BadgeVariant, CollapsibleOpen, badge, collapsible, empty_content, empty_header, empty_media,
    empty_title, icon, item_media,
};

use super::i18n::tr;
use super::status::{StatusLook, status_glyph};
use super::typography::{caption, heading, label_strong, page_title};

/// A settings page: one readable column under a serif title.
pub fn page(
    test_id: &'static str,
    title: &'static str,
    trailing: impl IntoElement,
    body: impl IntoElement,
) -> impl IntoElement {
    view().app_class("flex-1").child(title_strip()).child(
        scroll().test_id(test_id).app_class("flex-1").child(
            view()
                .app_class("w-full max-w-3xl self-center gap-8 px-8 pb-12")
                .child(
                    view()
                        .app_class("flex-row items-center justify-between gap-4")
                        .child(page_title(move || tr(title)))
                        .child(trailing),
                )
                .child(body),
        ),
    )
}

/// How the window's own title bar gives way to the app's: a [`bar`], or a [`title_strip`] where
/// there is none, stands in its place, and the system's window buttons in the middle of its height.
pub fn window_title_bar() -> TitleBarOptions {
    let mut options = TitleBarOptions::default();
    options.style = TitleBarStyle::Hidden;
    options.height = Some(px(BAR_PT));
    options
}

/// The height of a [`bar`], `h-14`.
const BAR_PT: f32 = 56.0;

/// The empty top of a pane that has no [`bar`]: it moves the window and keeps what is under it
/// clear of the window buttons.
pub fn title_strip() -> impl IntoElement {
    title_bar().app_class("h-11 min-h-0 shrink-0")
}

/// The top of a conversation or a channel, and of the window: what it is, then what can be done
/// with it. Dragging it moves the window. Its sides are margins, as the padding is what keeps its
/// content clear of the window buttons.
pub fn bar() -> TitleBarElement {
    title_bar().app_class("mx-3 h-14 shrink-0 gap-1")
}

/// The [`bar`] of an [`inset`]. As much lower as the inset is, so that both stand on one line.
pub fn inset_bar() -> TitleBarElement {
    title_bar().app_class("mx-2 h-9.5 min-h-0 shrink-0 gap-1")
}

/// What opens beside the page: a rounded sheet a little in from the window's edges.
pub fn inset(content: impl IntoElement) -> impl IntoElement {
    view().app_class("min-w-0 flex-1 py-2 pr-2").child(
        view()
            .app_class("flex-1 overflow-hidden rounded-xl border border-border bg-card")
            .child(content),
    )
}

/// The name in a [`bar`].
pub fn bar_title(title: impl IntoReactive<SharedString>) -> impl IntoElement {
    text(title)
        .role(AccessibilityRole::Header)
        .accessibility_level(1)
        .app_class("min-w-0 flex-1 px-1 text-sm font-semibold text-foreground line-clamp-1")
}

/// The reading column under a [`bar`]. `more` lays out what is in it: a second `app_class` on a
/// view takes the place of the first.
pub fn column(more: &str) -> View {
    view().app_class(format!("w-full max-w-3xl self-center px-6 {more}"))
}

/// A titled group.
pub fn section(title: &'static str, body: impl IntoElement) -> impl IntoElement {
    section_with(title, view(), body)
}

/// A titled group with its action on the title's line.
pub fn section_with(
    title: &'static str,
    trailing: impl IntoElement,
    body: impl IntoElement,
) -> impl IntoElement {
    view()
        .app_class("gap-2")
        .child(
            view()
                .app_class("min-h-8 flex-row flex-wrap items-center justify-between gap-2")
                .child(heading(move || tr(title)))
                .child(trailing),
        )
        .child(body)
}

/// The card that holds a list of [`row`]s.
pub fn rows() -> View {
    view().app_class("overflow-hidden rounded-xl border border-border bg-card")
}

/// One thing and what can be done with it. Rows part with a hairline.
pub fn row() -> View {
    view().app_class(
        "min-h-14 flex-row flex-wrap content-center items-center gap-3 border-t border-border px-4 py-3 first:border-t-0",
    )
}

/// A row's name and, under it, its state.
pub fn row_text(
    title: impl IntoReactive<SharedString>,
    detail: impl IntoReactive<SharedString>,
) -> impl IntoElement {
    let detail = memo(detail);
    view()
        .app_class("min-w-0 flex-1 gap-0.5")
        .child(label_strong(title))
        .child(when(
            move || detail.with(|d| !d.is_empty()),
            move || caption(detail),
        ))
}

/// [`row_text`] whose second line starts with the glyph of a state. `detail` says the state in
/// words; a quiet look has no glyph.
pub fn row_state(
    title: impl IntoReactive<SharedString>,
    look: impl Fn() -> StatusLook + Copy + 'static,
    detail: impl IntoReactive<SharedString>,
) -> impl IntoElement {
    let detail = memo(detail);
    view()
        .app_class("min-w-0 flex-1 gap-0.5")
        .child(label_strong(title))
        .child(when(
            move || detail.with(|d| !d.is_empty()),
            move || {
                view()
                    .app_class("flex-row items-center gap-1.5")
                    .child(status_glyph(look))
                    .child(view().app_class("min-w-0 shrink").child(caption(detail)))
            },
        ))
}

/// A [`row`] that opens on what is in it. `line` is the row with its `open_btn`; `inside` stands under the row's name on a ground of its own.
pub fn row_open(
    test_id: &'static str,
    open: Memo<bool>,
    line: impl IntoElement,
    inside: impl IntoElement,
) -> impl IntoElement {
    view()
        .test_id(test_id)
        .app_class("border-t border-border first:border-t-0")
        .child(
            collapsible()
                .open(move || CollapsibleOpen::Controlled(open.get()))
                .trigger(line)
                .child(
                    view().app_class("pr-4 pb-4 pl-15").child(
                        view()
                            .app_class("rounded-lg bg-muted px-4 py-2")
                            .child(inside),
                    ),
                ),
        )
}

/// One of the things inside a [`row_open`]: closer together than rows, and without hairlines.
pub fn inner_row() -> View {
    view().app_class("flex-row items-center gap-4 py-2")
}

/// What stands under a [`row`]'s name when it is more than a line. The last child of the row.
pub fn row_below(test_id: &'static str) -> View {
    view().test_id(test_id).app_class("w-full gap-1 pl-11")
}

/// A name, its figure and a remark on the figure. The columns line up from one line to the next.
pub fn figure_line(
    name: impl IntoReactive<SharedString>,
    figure: impl IntoReactive<SharedString>,
    remark: impl IntoReactive<SharedString>,
) -> impl IntoElement {
    view()
        .app_class("flex-row items-baseline gap-3")
        .child(text(name).app_class("min-w-0 flex-1 text-xs text-foreground line-clamp-1"))
        .child(text(figure).app_class("text-xs text-foreground tabular-nums"))
        .child(text(remark).app_class("w-48 text-right text-xs text-muted-foreground tabular-nums"))
}

pub(super) fn memo(value: impl IntoReactive<SharedString>) -> Memo<SharedString> {
    match value.into_reactive() {
        Reactive::Static(value) => computed(move || value.clone()),
        Reactive::Bound(read) => computed(move || read()),
    }
}

/// The square that leads a row.
pub fn icon_tile(name: impl IntoReactive<SharedString>) -> impl IntoElement {
    let name = memo(name);
    item_media()
        .icon(true)
        .app_class("self-center")
        .child(icon().name(name).size(16.0))
}

/// A list with nothing in it yet, and the way to put something there.
pub fn empty(
    icon_name: &'static str,
    title: &'static str,
    action: impl IntoElement,
) -> impl IntoElement {
    empty_with_media(
        empty_media()
            .icon(true)
            .child(icon().name(icon_name).size(20.0)),
        title,
        action,
    )
}

pub(crate) fn resting_empty(title: &'static str, action: impl IntoElement) -> impl IntoElement {
    empty_with_media(crate::corgi::Scene::Nap.sticker(80.0), title, action)
}

fn empty_with_media(
    media: impl IntoElement,
    title: &'static str,
    action: impl IntoElement,
) -> impl IntoElement {
    nsh_design::empty()
        .app_class("py-12")
        .child(
            empty_header().child(media).child(
                empty_title()
                    .text(move || Some(tr(title)))
                    .app_class("text-base"),
            ),
        )
        .child(empty_content().child(action))
}

/// A pane with nothing to show: [`empty`] in its middle.
pub fn empty_pane(icon_name: &'static str, title: &'static str) -> View {
    view()
        .app_class("flex-1 justify-center p-4")
        .child(empty(icon_name, title, view()))
}

/// One object of its own on a page: a sign-in, a pairing code.
pub fn panel(test_id: &'static str) -> View {
    view()
        .test_id(test_id)
        .app_class("gap-4 rounded-xl border border-border bg-card p-5")
}

/// A [`panel`] whose content stands in the middle: a code to scan and what to do with it.
pub fn centered_panel(test_id: &'static str) -> View {
    view()
        .test_id(test_id)
        .app_class("items-center gap-4 rounded-xl border border-border bg-card p-5")
}

/// A state that needs reading before going on: one line and, at most, one button.
pub fn notice(
    test_id: &'static str,
    icon_name: &'static str,
    urgent: bool,
    message: impl IntoReactive<SharedString>,
    action: impl IntoElement,
) -> impl IntoElement {
    view()
        .test_id(test_id)
        .accessibility_live_region(move || if urgent {
            LiveRegion::Assertive
        } else {
            LiveRegion::Polite
        })
        .app_class(if urgent {
            "min-h-11 flex-row items-center gap-2.5 rounded-lg border border-warning/40 bg-warning/10 px-3 py-2"
        } else {
            "min-h-11 flex-row items-center gap-2.5 rounded-lg bg-muted px-3 py-2"
        })
        .child(
            view()
                .accessibility_elements_hidden(true)
                .child(icon().name(icon_name).size(16.0).icon_class(if urgent {
                    "text-warning"
                } else {
                    "text-muted-foreground"
                })),
        )
        .child(text(message).app_class("min-w-0 flex-1 text-sm text-foreground"))
        .child(action)
}

/// A short state in a pill.
pub fn badge_text(
    test_id: &'static str,
    variant: BadgeVariant,
    value: impl IntoReactive<SharedString>,
) -> impl IntoElement {
    badge()
        .badge_test_id(test_id)
        .variant(variant)
        .child(text(value))
}
