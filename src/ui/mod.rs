//! Boki's design system: tokens, type, and the components every screen is built from.
//!
//! Screens compose this kit. They never pick a color, a font size, a radius or a raw control on
//! their own; `DESIGN.md` says which piece to use when, and `gallery/` draws all of them.

pub mod action;
pub mod chat;
pub mod controls;
pub mod form;
pub mod i18n;
pub mod motion;
pub mod nav;
pub mod qr;
pub mod status;
pub mod surface;
pub mod theme;
pub mod typography;

pub use action::{
    MenuAction, btn, confirm, copy_btn, icon_btn, open_link, primary_btn, quiet_btn, row_menu,
    toggle,
};
pub use chat::{
    Approval, ApprovalAction, ComposerIds, approval_card, bubble, chat_empty, composer, hairline,
    turn_progress,
};
pub use controls::*;
pub use form::{
    choice_input, folder_input, form_dialog, form_field, secret_input, text_input, text_input_bound,
};
pub use i18n::{l, lo, tr};
pub use nav::{
    TabItem, host_status, nav_row, shortcut, sidebar_search, tab_bar, thread_row, thread_title,
};
pub use qr::{qr_code, qr_svg};
pub use status::{StatusLook, status_glyph, thread_look};
pub use surface::{
    badge_text, empty, icon_tile, notice, page, row, row_text, rows, section, section_with,
};
pub use theme::{
    MOBILE_BREAKPOINT_PT, MOBILE_TOUCH_MIN_PT, ensure_boki_theme, is_compact_layout,
    is_mobile_platform, ui_font_class,
};
pub use typography::{caption, heading, label, label_strong, mono, page_title};
