//! The interface's words: `locales/<locale>.json` (`en`, `zh-Hans`, `zh-Hant`).
//!
//! Every visible string is a key. A view reads it inside a binding ([`l`], [`tr`]), so it follows
//! the user's language while the app runs.

use std::collections::HashMap;

use nsh_core::i18n::{add_translations, available_locales};
use nsh_core::prelude::*;

mod tables {
    include!(concat!(env!("OUT_DIR"), "/ui_assets.rs"));
}

pub(super) use tables::FONTS;

/// The bundled tables, parsed.
pub fn locale_tables() -> HashMap<String, HashMap<String, String>> {
    tables::LOCALES
        .iter()
        .map(|(locale, json)| {
            let table = serde_json::from_str(json)
                .unwrap_or_else(|err| panic!("locales/{locale}.json: {err}"));
            ((*locale).to_owned(), table)
        })
        .collect()
}

/// Gives the running surface Boki's words, once.
pub(super) fn ensure_translations() {
    let shipped = untracked(available_locales);
    if !shipped.iter().any(|l| l == "zh-Hant") {
        add_translations(locale_tables());
    }
}

/// The words of `key` now.
pub fn tr(key: &str) -> SharedString {
    SharedString::from(nsh_core::t!(key))
}

/// `key` as a binding: `text(l("nav.settings"))`.
pub fn l(key: &'static str) -> impl Fn() -> SharedString + Copy + 'static {
    move || tr(key)
}

/// `key` as an optional binding, for props such as `accessibility_label` and `placeholder`.
pub fn lo(key: &'static str) -> impl Fn() -> Option<SharedString> + Copy + 'static {
    move || Some(tr(key))
}

/// [`tr`] with values: `trf!("phones.expires", secs = 90)`.
#[macro_export]
macro_rules! trf {
    ($key:expr, $($name:ident = $value:expr),+ $(,)?) => {
        ::nsh_core::prelude::SharedString::from(::nsh_core::t!($key, $($name = $value),+))
    };
}
