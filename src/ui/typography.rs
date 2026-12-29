//! The type scale. Five sizes: 30 serif page titles, 16 headings, 15 reading, 14 interface, 12
//! captions.

use nsh_core::prelude::*;

/// The size messages are read at.
pub const READING: &str = "text-[15px] leading-relaxed";

/// A page's title: the one place the serif speaks.
pub fn page_title(value: impl IntoReactive<SharedString>) -> impl IntoElement {
    text(value)
        .role(AccessibilityRole::Header)
        .accessibility_level(1)
        .app_class("font-(family-name:--font-serif) text-3xl font-semibold text-foreground")
}

/// A group's title.
pub fn heading(value: impl IntoReactive<SharedString>) -> impl IntoElement {
    text(value)
        .role(AccessibilityRole::Header)
        .accessibility_level(2)
        .app_class("text-base font-semibold text-foreground")
}

/// Interface text.
pub fn label(value: impl IntoReactive<SharedString>) -> impl IntoElement {
    text(value).app_class("text-sm text-foreground")
}

/// The name of a thing in a list or a header.
pub fn label_strong(value: impl IntoReactive<SharedString>) -> impl IntoElement {
    text(value).app_class("min-w-0 shrink text-sm font-medium text-foreground line-clamp-1")
}

/// Secondary text: a state, a time, a count.
pub fn caption(value: impl IntoReactive<SharedString>) -> impl IntoElement {
    text(value).app_class("text-xs text-muted-foreground")
}

/// What a thing is for, in its maker's words: no more than two lines of them.
pub fn summary(value: impl IntoReactive<SharedString>) -> impl IntoElement {
    text(value).app_class("text-xs text-muted-foreground line-clamp-2")
}

/// A code or an address the user may have to read aloud or copy.
pub fn mono(value: impl IntoReactive<SharedString>) -> impl IntoElement {
    text(value).app_class("font-mono text-xs text-muted-foreground")
}
