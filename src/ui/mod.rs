//! App-owned UI foundation wrapping `nsh-design` controls, semantic theme tokens, and
//! reduced-motion-aware motion tokens.

pub mod controls;
pub mod motion;
pub mod theme;

pub use controls::{
    action_button, body_text, caption_text, card_section, divider, field_group_input,
    field_group_textarea, icon_action, inline_notice, key_hint, labelled_switch, loading_spinner,
    mono_text, progress_bar, section_heading, setting_switch, status_chip, status_dot,
    touch_button_height,
};
pub use motion::{
    BASE_MS, DIST_LG, DIST_MD, DIST_SM, FAST_MS, INSTANT_MS, SCALE_ENTER, SCALE_ICON_PRESS,
    SCALE_PRESS, SLOW_MS, SLOWER_MS, effective_duration_ms, motion_enabled, press_scale_class,
};
pub use theme::{
    MOBILE_BREAKPOINT_PT, MOBILE_TOUCH_MIN_PT, ensure_boki_theme, is_compact_layout,
    is_mobile_platform,
};
pub(crate) mod locale;
