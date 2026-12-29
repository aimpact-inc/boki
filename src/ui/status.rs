//! One map from a thread's state to how it looks. A state is always a glyph and a word; color only
//! repeats what they say, and only the states that need the reader have one.

use nsh_core::prelude::*;
use nsh_design::icon;

use super::i18n::tr;
use crate::store::ThreadStatus;

/// How a state shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StatusLook {
    /// Empty for a state with nothing to see.
    pub icon: &'static str,
    /// Text color class of the glyph.
    pub tone: &'static str,
    /// Key of its word.
    pub key: &'static str,
    pub spins: bool,
}

impl StatusLook {
    /// Nothing to see.
    pub const QUIET: Self = Self::of("", "text-status-idle");
    /// Boki is finding out.
    pub const BUSY: Self = Self {
        spins: true,
        ..Self::of("loader-circle", "text-status-working")
    };
    /// It works.
    pub const GOOD: Self = Self::of("circle-check", "text-status-review");
    /// The user has to do something.
    pub const ATTENTION: Self = Self::of("circle-alert", "text-status-attention");

    /// A look whose words come from elsewhere.
    const fn of(icon: &'static str, tone: &'static str) -> Self {
        Self {
            icon,
            tone,
            key: "",
            spins: false,
        }
    }

    pub fn word(self) -> SharedString {
        tr(self.key)
    }
}

/// The look of a thread's state.
pub const fn thread_look(status: ThreadStatus) -> StatusLook {
    let (icon, tone, key) = match status {
        ThreadStatus::Idle => ("", "text-status-idle", "status.idle"),
        ThreadStatus::Waiting => ("circle-pause", "text-status-idle", "status.waiting"),
        ThreadStatus::Working => ("loader-circle", "text-status-working", "status.working"),
        ThreadStatus::NeedsYou => ("circle-alert", "text-status-attention", "status.needsYou"),
        ThreadStatus::ReadyForReview => ("circle-dot", "text-status-review", "status.review"),
        ThreadStatus::Resolved => ("circle-check", "text-status-review", "status.resolved"),
        ThreadStatus::Failed => ("circle-x", "text-destructive", "status.failed"),
        ThreadStatus::Blocked => ("circle-pause", "text-status-attention", "status.blocked"),
        ThreadStatus::Offline => ("circle-x", "text-status-idle", "status.offline"),
    };
    StatusLook {
        icon,
        tone,
        key,
        spins: matches!(status, ThreadStatus::Working),
    }
}

/// The glyph of a state, spinning while work runs; nothing for a quiet one. Decorative: its word
/// stands beside it.
pub fn status_glyph(look: impl Fn() -> StatusLook + Copy + 'static) -> impl IntoElement {
    let shows = computed(move || !look().icon.is_empty());
    when(
        move || shows.get(),
        move || {
            view()
                .accessibility_elements_hidden(true)
                .app_class(move || {
                    Some(SharedString::from(if look().spins && !reduce_motion() {
                        "shrink-0 animate-spin"
                    } else {
                        "shrink-0"
                    }))
                })
                .child(
                    icon()
                        .name(move || SharedString::from(look().icon))
                        .size(14.0)
                        .icon_class(move || Some(SharedString::from(look().tone))),
                )
        },
    )
}
