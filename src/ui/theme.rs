//! Semantic theme bootstrap and responsive target classification.
//!
//! All colors come from `theme.json` and `nsh-design` tokens (`theme()`). Presentation code never
//! embeds raw hex, RGB/RGBA, or HSL/HSLA literals.

use nsh_core::platform::Os;
use nsh_core::prelude::*;
use nsh_design::{
    ControlDefaults, DarkSelection, StatusColors, ensure_fonts, set_control_defaults,
};

/// Viewport width threshold (in logical points) below which the adaptive shell switches from the
/// Desktop workbench to the Mobile shell.
pub const MOBILE_BREAKPOINT_PT: f32 = 768.0;

/// Minimum touch target height (in logical points) enforced on mobile controls (`44pt`/`48dp`).
pub const MOBILE_TOUCH_MIN_PT: f32 = 44.0;

/// Initializes per-runtime `nsh-design` defaults and bundled font registration without overwriting
/// the host's `theme.json` semantic token palette.
pub fn ensure_boki_theme() {
    ensure_fonts();
    let target = ControlDefaults {
        status_colors: Some(StatusColors::SeparateText),
        dark_selection: Some(DarkSelection::Input),
        ..ControlDefaults::default()
    };
    untracked(|| {
        if nsh_design::control_defaults() != target {
            set_control_defaults(target);
        }
    });
}

/// Returns `true` when running on iOS or Android (reactive-free OS check).
pub fn is_mobile_platform() -> bool {
    matches!(try_os(), Some(Os::Ios | Os::Android))
}

/// Returns `true` when the active surface should render the Mobile shell (phone/tablet OS or
/// narrow viewport below [`MOBILE_BREAKPOINT_PT`]).
pub fn is_compact_layout() -> bool {
    is_mobile_platform() || window().width.0 < MOBILE_BREAKPOINT_PT
}
