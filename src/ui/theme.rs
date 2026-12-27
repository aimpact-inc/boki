//! Theme bootstrap: fonts, words, control defaults, and which of the two layouts to draw.
//!
//! Colors live in `theme.json` and are read as classes (`bg-card`, `text-muted-foreground`); no
//! Rust file holds a color literal.

use nsh_core::platform::Os;
use nsh_core::prelude::*;
use nsh_design::{
    ControlDefaults, DarkSelection, StatusColors, ensure_fonts, provide_control_defaults,
};

use super::i18n::{FONTS, ensure_translations};

/// Below this window width the phone layout shows.
pub const MOBILE_BREAKPOINT_PT: f32 = 768.0;

/// Smallest touch target on a phone.
pub const MOBILE_TOUCH_MIN_PT: f32 = 44.0;

/// Registers fonts and words and sets the control defaults. Called once by the root component.
pub fn ensure_boki_theme() {
    ensure_translations();
    // JetBrains Mono, for codes and addresses.
    ensure_fonts();
    for font in FONTS {
        let registered = register_font(*font);
        spawn(async move {
            let _ = registered.await;
        });
    }
    provide_control_defaults(ControlDefaults {
        status_colors: Some(StatusColors::SeparateText),
        dark_selection: Some(DarkSelection::Input),
        ..ControlDefaults::default()
    });
}

/// The window's font: Geist, then the Chinese sans of the script the app shows, so one label never
/// mixes two Chinese faces.
pub fn ui_font_class() -> Option<SharedString> {
    let hant = super::tr("meta.script").as_str() == "hant";
    Some(SharedString::from(if hant {
        "font-(family-name:--font-ui-hant)"
    } else {
        "font-(family-name:--font-ui-hans)"
    }))
}

/// `true` on iOS and Android.
pub fn is_mobile_platform() -> bool {
    matches!(try_os(), Some(Os::Ios | Os::Android))
}

/// `true` when the phone layout shows: a phone, or a narrow window.
pub fn is_compact_layout() -> bool {
    is_mobile_platform() || window().width.0 < MOBILE_BREAKPOINT_PT
}
