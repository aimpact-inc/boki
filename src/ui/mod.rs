//! Boki's design system: tokens, type, and the components every screen is built from.
//!
//! Screens compose this kit. They never pick a color, a font size, a radius or a raw control on
//! their own; `DESIGN.md` says which piece to use when, and `gallery/` draws all of them.

pub mod action;
pub mod chat;
pub mod form;
pub mod i18n;
pub mod motion;
pub mod nav;
pub mod prose;
pub mod qr;
pub mod status;
pub mod surface;
#[cfg(target_os = "macos")]
pub mod terminal;
pub mod theme;
pub mod typography;

pub use action::{
    MenuAction, Pick, btn, confirm, copy_btn, copy_icon, icon_btn, may_open, open_btn, open_link,
    pane_btn, pick_btn, pick_btn_at, plus_menu, primary_btn, quiet_btn, row_menu, toggle,
    toggle_named,
};
pub use chat::{
    Approval, ApprovalAction, Composer, ComposerIds, approval_card, chat_empty, composer,
    owner_bubble, remark, turn_progress,
};
pub use form::{
    choice_input, field_row, folder_input, form_dialog, form_field, held_dialog, secret_input,
    text_area, text_input, text_input_bound, time_input,
};
pub use i18n::{l, lo, say, say_each, service_name, tr, when_at};
pub use nav::{
    Line, TabItem, face, host_status, line_fold, line_row, nav_item, nav_row, search_row, tab_bar,
    thread_line, unread_dot, waiting_count,
};
pub use prose::{PlainLines, prose};
pub use qr::{qr_code, qr_svg};
pub use status::{StatusLook, status_glyph, thread_look};
pub use surface::{
    badge_text, bar, bar_title, centered_panel, column, empty, empty_pane, figure_line, icon_tile,
    inner_row, inset, inset_bar, notice, page, panel, row, row_below, row_open, row_state,
    row_text, rows, section, section_with, title_strip, window_title_bar,
};
#[cfg(target_os = "macos")]
pub use terminal::{terminal_colors, terminal_screen};
pub use theme::{
    MOBILE_BREAKPOINT_PT, MOBILE_TOUCH_MIN_PT, ensure_boki_theme, is_compact_layout,
    is_mobile_platform, ui_font_class,
};
pub use typography::{caption, heading, label, label_strong, mono, page_title, summary};
