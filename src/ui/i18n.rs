//! The interface's words: `locales/<locale>.json` (`en`, `zh-Hans`, `zh-Hant`).
//!
//! Every visible string is a key. A view reads it inside a binding ([`l`], [`tr`]), so it follows
//! the user's language while the app runs.

use std::collections::HashMap;
use std::rc::Rc;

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

/// What an empty field shows: the words of `example` when it is a key, `example` itself when it
/// is an address or a name that reads the same everywhere.
pub(super) fn example(example: &'static str) -> Option<SharedString> {
    thread_local! {
        static KEYS: std::collections::HashSet<String> =
            locale_tables().remove("en").unwrap_or_default().into_keys().collect();
    }
    if example.is_empty() {
        None
    } else if KEYS.with(|keys| keys.contains(example)) {
        Some(tr(example))
    } else {
        Some(example.into())
    }
}

/// `key` as a binding: `text(l("nav.settings"))`.
pub fn l(key: &'static str) -> impl Fn() -> SharedString + Copy + 'static {
    move || tr(key)
}

/// `key` as an optional binding, for props such as `accessibility_label` and `placeholder`.
pub fn lo(key: &'static str) -> impl Fn() -> Option<SharedString> + Copy + 'static {
    move || Some(tr(key))
}

/// What the rest of the app has to say (an error, why a task stopped) in the user's language. It
/// arrives as an English sentence; `said.*` holds the ones Boki writes, `%{value}` standing for the
/// part that varies. Anything else, such as a runtime's own error, shows as it came.
pub fn say(raw: &str) -> SharedString {
    for (key, english) in SAID.with(Rc::clone).iter() {
        match english.split_once("%{value}") {
            None if raw == english => return tr(key),
            Some((before, after)) => {
                if let Some(value) = raw
                    .strip_prefix(before)
                    .and_then(|rest| rest.strip_suffix(after))
                    .filter(|value| !value.is_empty())
                {
                    return SharedString::from(nsh_core::t!(key, value = say(value)));
                }
            }
            None => {}
        }
    }
    SharedString::from(
        moment(raw, chrono::Local::now())
            .or_else(|| used(raw))
            .unwrap_or_else(|| raw.to_owned()),
    )
}

/// An instant as the reader's clock shows it: the time today, the day as well otherwise.
fn moment<Z: chrono::TimeZone>(raw: &str, now: chrono::DateTime<Z>) -> Option<String> {
    use chrono::{Datelike, Timelike};
    let at = chrono::DateTime::parse_from_rfc3339(raw)
        .ok()?
        .with_timezone(&now.timezone());
    let time = format!("{:02}:{:02}", at.hour(), at.minute());
    Some(if at.date_naive() == now.date_naive() {
        time
    } else {
        nsh_core::t!(
            "time.onDay",
            month = at.month(),
            day = at.day(),
            time = time
        )
        .to_string()
    })
}

/// An instant in milliseconds since 1970, as [`moment`] writes it.
pub fn when_at(ms: u64) -> SharedString {
    i64::try_from(ms)
        .ok()
        .and_then(chrono::DateTime::from_timestamp_millis)
        .and_then(|at| moment(&at.to_rfc3339(), chrono::Local::now()))
        .unwrap_or_default()
        .into()
}

/// How much of an account's allowance is gone, as `Current session: 42% used`.
fn used(raw: &str) -> Option<String> {
    let (window, percent) = raw.strip_suffix("% used")?.rsplit_once(": ")?;
    Some(nsh_core::t!("accounts.used", window = say(window), percent = percent).to_string())
}

/// [`say`] for a line of facts parted by `·`.
pub fn say_each(raw: &str) -> SharedString {
    SharedString::from(
        raw.split(" · ")
            .map(|part| say(part).to_string())
            .collect::<Vec<_>>()
            .join(" · "),
    )
}

thread_local! {
    static SAID: Rc<Vec<(String, String)>> = Rc::new({
        let mut said: Vec<_> = locale_tables()
            .remove("en")
            .unwrap_or_default()
            .into_iter()
            .filter(|(key, _)| key.starts_with("said."))
            .collect();
        // Whole sentences before the ones with a value, longer openings before shorter.
        said.sort_by_key(|(_, english)| {
            (
                english.contains("%{value}"),
                std::cmp::Reverse(english.find("%{value}")),
            )
        });
        said
    });
}

/// The name people know a service by.
pub fn service_name(runtime: &str) -> SharedString {
    SharedString::from(match runtime {
        "claude" | "claude-code" => "Claude".to_owned(),
        "codex" => "Codex".to_owned(),
        "gemini" => "Gemini".to_owned(),
        "pi" => "Pi".to_owned(),
        crate::store::LocalAgent::GROK_BUILD => "Grok Build".to_owned(),
        "opencode" => "OpenCode".to_owned(),
        "agy" | "antigravity" => "Antigravity CLI".to_owned(),
        crate::store::LocalAgent::RETIRED_CURSOR => return tr("agents.selectAgain"),
        "dsh" => "DeepSeek Harness".to_owned(),
        "hermes" => "Hermes".to_owned(),
        "omp" => "Oh My Pi".to_owned(),
        "qwen" => "Qwen Code".to_owned(),
        "kimi" => "Kimi Code".to_owned(),
        "copilot" => "GitHub Copilot CLI".to_owned(),
        "codebuddy" => "CodeBuddy".to_owned(),
        "kilo" => "Kilocode".to_owned(),
        "mimo" => "MiMo Code".to_owned(),
        "goose" => "Goose".to_owned(),
        "kiro" => "Kiro CLI".to_owned(),
        "auggie" => "Auggie".to_owned(),
        "droid" => "Factory Droid".to_owned(),
        "cline" => "Cline CLI".to_owned(),
        "devin" => "Devin CLI".to_owned(),
        "qoder-cn" | "qoder" => "Qoder CLI".to_owned(),
        other => other.to_owned(),
    })
}

/// [`tr`] with values: `trf!("phones.expires", secs = 90)`.
#[macro_export]
macro_rules! trf {
    ($key:expr, $($name:ident = $value:expr),+ $(,)?) => {
        ::nsh_core::prelude::SharedString::from(::nsh_core::t!($key, $($name = $value),+))
    };
}

#[cfg(test)]
mod tests {
    use super::moment;

    #[test]
    fn an_instant_reads_as_the_time_on_the_readers_clock() {
        let now = chrono::DateTime::parse_from_rfc3339("2026-12-26T09:00:00+08:00").unwrap();
        assert_eq!(
            moment("2026-12-26T10:05:00Z", now).as_deref(),
            Some("18:05")
        );
        assert!(moment("18:00", now).is_none());
    }
}
