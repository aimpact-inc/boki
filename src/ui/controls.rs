//! Boki's styled control wrappers built exclusively on `nsh-design` and semantic `theme()` tokens.
//!
//! Pages and feature views compose these wrappers instead of raw `nsh_base` controls or ad-hoc
//! style recipes. Every interactive wrapper preserves keyboard focus, accessibility roles/labels,
//! hover/press states, and mobile `44pt` touch targets.

use nsh_base::theme;
use nsh_core::element::IntoProp;
use nsh_core::prelude::*;
use nsh_design::{
    AlertVariant, BadgeVariant, ButtonSize, ButtonVariant, CardSize, CardVariant,
    SeparatorOrientation, StatusTone, SwitchSize, alert, alert_description, alert_title, badge,
    button, card, card_content, card_description, card_header, card_title, field,
    field_description, field_label, icon, icon_button, input, kbd, progress, separator, spinner,
    status_icon, switch, text as design_text, textarea,
};

use super::theme::{MOBILE_TOUCH_MIN_PT, is_compact_layout};

/// Resolves the minimum interactive button height for the current target layout (`44pt` on mobile,
/// default compact height on desktop).
pub fn touch_button_height() -> Option<f32> {
    if is_compact_layout() {
        Some(MOBILE_TOUCH_MIN_PT)
    } else {
        None
    }
}

/// Shared primary/secondary/outline/ghost/destructive action button.
#[allow(clippy::too_many_arguments)]
pub fn action_button<M>(
    test_id: &'static str,
    label: impl IntoReactive<SharedString>,
    variant: ButtonVariant,
    size: ButtonSize,
    leading_icon: Option<&'static str>,
    disabled: impl IntoProp<bool, M>,
    on_press: impl Fn() + 'static,
) -> impl IntoElement {
    let compact = is_compact_layout();
    let mut el = button()
        .test_id(test_id)
        .variant(variant)
        .size(size)
        .disabled(disabled)
        .on_press(move |_: &()| on_press());
    if compact {
        el = el.min_h(px(MOBILE_TOUCH_MIN_PT)).hit_slop(Some(4.0));
    }
    if let Some(name) = leading_icon {
        el = el.child(icon().name(name).size(15.0));
    }
    el.child(text(label))
}

/// Accessible icon-only button enforcing `44pt` touch targets on mobile.
pub fn icon_action<M>(
    test_id: &'static str,
    icon_name: &'static str,
    label: &'static str,
    disabled: impl IntoProp<bool, M>,
    on_press: impl Fn() + 'static,
) -> impl IntoElement {
    let compact_screen = is_compact_layout();
    let mut el = icon_button()
        .test_id(test_id)
        .icon(icon_name)
        .label(label)
        .compact(!compact_screen)
        .disabled(disabled)
        .on_press(move |_: &()| on_press());
    if compact_screen {
        el = el
            .min_w(px(MOBILE_TOUCH_MIN_PT))
            .min_h(px(MOBILE_TOUCH_MIN_PT));
    }
    el
}

/// Semantic card container with header title and optional description.
pub fn card_section(
    test_id: &'static str,
    title: impl IntoReactive<SharedString>,
    description: Option<SharedString>,
    variant: CardVariant,
    size: CardSize,
    body: impl IntoElement,
) -> impl IntoElement {
    card()
        .test_id(test_id)
        .variant(variant)
        .size(size)
        .child(
            card_header()
                .child(card_title().child(text(title)))
                .when_some(description, |h, desc| {
                    h.child(card_description().child(text(desc)))
                }),
        )
        .child(card_content().child(body))
}

/// Accessible status pill badge.
pub fn status_chip(
    test_id: &'static str,
    label: impl IntoReactive<SharedString>,
    variant: BadgeVariant,
) -> impl IntoElement {
    badge()
        .badge_test_id(test_id)
        .variant(variant)
        .child(text(label))
}

/// Accessible semantic status glyph.
pub fn status_dot(test_id: &'static str, tone: StatusTone) -> impl IntoElement {
    status_icon().test_id(test_id).tone(tone)
}

/// Inline semantic alert banner (`live = true` announces state transitions to screen readers).
pub fn inline_notice(
    test_id: &'static str,
    variant: AlertVariant,
    title: impl IntoReactive<SharedString>,
    description: impl IntoReactive<SharedString>,
    live: bool,
) -> impl IntoElement {
    alert()
        .test_id(test_id)
        .variant(variant)
        .live(live)
        .child(alert_title().child(text(title)))
        .child(alert_description().child(text(description)))
}

/// Controlled single-line text field with accessible label, optional description, and verbatim
/// mode (`auto_correct = false` for URLs, pairing codes, and technical identifiers).
#[allow(clippy::too_many_arguments)]
pub fn field_group_input<M1, M2>(
    test_id: &'static str,
    label_text: &'static str,
    placeholder_text: &'static str,
    description_text: Option<&'static str>,
    verbatim: bool,
    value: impl IntoProp<Option<SharedString>, M1>,
    disabled: impl IntoProp<bool, M2>,
    on_change: impl Fn(&SharedString) + 'static,
) -> impl IntoElement {
    let mut el = input()
        .test_id(test_id)
        .accessibility_label(label_text)
        .placeholder(placeholder_text)
        .disabled(disabled)
        .value(value)
        .on_change(on_change);
    if verbatim {
        el = el.auto_correct(false).auto_capitalize(AutoCapitalize::None);
    }
    if is_compact_layout() {
        el = el.min_h(px(MOBILE_TOUCH_MIN_PT));
    }
    field()
        .child(field_label().child(label_text))
        .child(el)
        .when_some(description_text, |f, desc| {
            f.child(field_description().child(desc))
        })
}

/// Controlled multi-line text field for message composition.
pub fn field_group_textarea<M1, M2>(
    test_id: &'static str,
    label_text: &'static str,
    placeholder_text: &'static str,
    value: impl IntoProp<Option<SharedString>, M1>,
    disabled: impl IntoProp<bool, M2>,
    on_change: impl Fn(&SharedString) + 'static,
) -> impl IntoElement {
    field().child(field_label().child(label_text)).child(
        textarea()
            .test_id(test_id)
            .accessibility_label(label_text)
            .placeholder(placeholder_text)
            .disabled(disabled)
            .value(value)
            .on_change(on_change),
    )
}

/// Controlled switch enforcing larger touch target on mobile.
pub fn setting_switch<M1, M2>(
    test_id: &'static str,
    label_text: &'static str,
    checked: impl IntoProp<bool, M1>,
    disabled: impl IntoProp<bool, M2>,
    on_change: impl Fn(&bool) + 'static,
) -> impl IntoElement {
    let size = if is_compact_layout() {
        SwitchSize::Lg
    } else {
        SwitchSize::Default
    };
    switch()
        .test_id(test_id)
        .size(size)
        .label(label_text)
        .checked(checked)
        .disabled(disabled)
        .on_change(on_change)
}

/// For settings whose visible title and description already sit beside the rail.
pub fn labelled_switch<M1, M2>(
    test_id: &'static str,
    name: &'static str,
    checked: impl IntoProp<bool, M1>,
    disabled: impl IntoProp<bool, M2>,
    on_change: impl Fn(&bool) + 'static,
) -> impl IntoElement {
    switch()
        .test_id(test_id)
        .accessibility_label(name)
        .checked(checked)
        .disabled(disabled)
        .on_change(on_change)
}

/// Semantic horizontal or vertical hairline divider.
pub fn divider(orientation: SeparatorOrientation) -> impl IntoElement {
    separator().orientation(orientation)
}

/// Semantic determinate progress bar.
pub fn progress_bar<M1, M2, M3>(
    test_id: &'static str,
    value: impl IntoProp<Option<f32>, M1>,
    label_text: impl IntoProp<Option<SharedString>, M2>,
    value_text: impl IntoProp<SharedString, M3>,
) -> impl IntoElement {
    progress()
        .test_id(test_id)
        .value(value)
        .label(label_text)
        .value_text(value_text)
}

/// Semantic loading spinner with accessible label.
pub fn loading_spinner(test_id: &'static str, label_text: &'static str) -> impl IntoElement {
    spinner().test_id(test_id).label(label_text)
}

/// Keyboard shortcut hint chip.
pub fn key_hint(shortcut: &'static str) -> impl IntoElement {
    kbd().child(shortcut)
}

/// Semantic section heading (`role="heading"`).
pub fn section_heading(label: impl IntoReactive<SharedString>, level: u32) -> impl IntoElement {
    view()
        .role(AccessibilityRole::Header)
        .accessibility_level(level)
        .child(
            design_text()
                .app_class(match level {
                    1 => "text-lg font-semibold text-foreground",
                    2 => "text-base font-semibold text-foreground",
                    _ => "text-sm font-medium text-foreground",
                })
                .child(text(label)),
        )
}

/// Primary readable body text using semantic foreground color.
pub fn body_text(label: impl IntoReactive<SharedString>) -> impl IntoElement {
    design_text()
        .app_class("text-sm text-foreground")
        .child(text(label))
}

/// Secondary muted metadata caption text.
pub fn caption_text(label: impl IntoReactive<SharedString>) -> impl IntoElement {
    text(label)
        .text_xs()
        .text_color(move || theme().muted_foreground)
}

/// Monospace identifier/token text (e.g. `RequestKey`, `TurnId`, loopback address).
pub fn mono_text(label: impl IntoReactive<SharedString>) -> impl IntoElement {
    design_text()
        .app_class("text-xs text-muted-foreground font-mono")
        .child(text(label))
}
