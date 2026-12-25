//! Centralized motion tokens honoring the system `reduce_motion()` preference.

use nsh_core::prelude::reduce_motion;

/// Hover wash and color response (ms).
pub const INSTANT_MS: u64 = 120;
/// Press feedback and control state swap (ms).
pub const FAST_MS: u64 = 180;
/// Selection slide, glyph swap, and exit transitions (ms).
pub const BASE_MS: u64 = 240;
/// Overlay and dialog reveal (ms).
pub const SLOW_MS: u64 = 360;
/// Unhurried wave entrance (ms).
pub const SLOWER_MS: u64 = 500;

/// Small label lift distance (pt).
pub const DIST_SM: f32 = 4.0;
/// Popup slide distance (pt).
pub const DIST_MD: f32 = 8.0;
/// Section/list entrance distance (pt).
pub const DIST_LG: f32 = 16.0;

/// Standard control press scale.
pub const SCALE_PRESS: f32 = 0.97;
/// Icon-only button press scale.
pub const SCALE_ICON_PRESS: f32 = 0.95;
/// Overlay/dialog enter scale.
pub const SCALE_ENTER: f32 = 0.95;

/// Returns `true` when animations should run (reactive on `reduce_motion()`).
pub fn motion_enabled() -> bool {
    !reduce_motion()
}

/// Resolves a motion duration token to `0` when reduced motion is active.
pub fn effective_duration_ms(base_ms: u64) -> u64 {
    if motion_enabled() { base_ms } else { 0 }
}

/// Returns the Tailwind transition class recipe respecting reduced motion.
pub fn press_scale_class() -> &'static str {
    "transition-transform duration-150 ease-out active:scale-[0.97] motion-reduce:transition-none motion-reduce:active:scale-100"
}
