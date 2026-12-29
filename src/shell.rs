//! Adaptive root shell choosing Desktop workbench or Mobile remote layout by platform and
//! viewport width while preserving shared store state.

use nsh_base::{Anchor, theme};
use nsh_core::prelude::*;
use nsh_design::toaster;

#[cfg(not(any(target_os = "ios", target_os = "android")))]
use crate::desktop::desktop_shell;
use crate::mobile::mobile_shell;
use crate::ui::{is_compact_layout, is_mobile_platform, title_strip};

/// Switches cleanly between [`desktop_shell`] and [`mobile_shell`] while keeping `BokiStore`
/// alive above the branch boundary.
pub fn shell() -> impl IntoElement {
    let compact = computed(is_compact_layout);

    view()
        .test_id("boki-root")
        .flex_1()
        .bg(move || theme().background)
        .text_color(move || theme().foreground)
        .child(dynamic(move || {
            let use_mobile = compact.get();
            untracked(move || {
                if use_mobile && !is_mobile_platform() {
                    // The phone layout in a narrow window: the window buttons need a place.
                    view()
                        .flex_1()
                        .child(title_strip())
                        .child(mobile_shell())
                        .into_element()
                } else if use_mobile {
                    mobile_shell().into_element()
                } else {
                    #[cfg(not(any(target_os = "ios", target_os = "android")))]
                    {
                        desktop_shell().into_element()
                    }
                    #[cfg(any(target_os = "ios", target_os = "android"))]
                    {
                        mobile_shell().into_element()
                    }
                }
            })
        }))
        .child(toaster().placement(move || {
            if compact.get() {
                Anchor::TopCenter
            } else {
                Anchor::BottomRight
            }
        }))
}
