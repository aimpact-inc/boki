//! Motion: short, and off when the user asks for less of it.

use nsh_core::prelude::reduce_motion;

/// Hover and color response.
pub const COLOR: &str = "transition-colors duration-100 ease-out motion-reduce:transition-none";
/// Press response of a whole row or chip.
pub const PRESS: &str = "transition-all duration-150 ease-out active:scale-[0.98] motion-reduce:transition-none motion-reduce:active:scale-100";

/// `true` when things may move.
pub fn motion_enabled() -> bool {
    !reduce_motion()
}
