//! The design system's own rules: words exist in every language, colors can be read, and screens
//! take both from the kit.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use boki_app::store::ThreadStatus;
use boki_app::ui::i18n::locale_tables;
use boki_app::ui::thread_look;
use serde_json::Value;

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn sources(dir: &Path, out: &mut Vec<(PathBuf, String)>) {
    for entry in fs::read_dir(dir).expect("source directory") {
        let path = entry.expect("entry").path();
        if path.is_dir() {
            sources(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            let body = fs::read_to_string(&path).expect("source");
            out.push((path, body));
        }
    }
}

fn placeholders(text: &str) -> BTreeSet<&str> {
    text.split("%{")
        .skip(1)
        .filter_map(|rest| rest.split_once('}').map(|(name, _)| name))
        .collect()
}

#[test]
fn every_language_has_the_same_words_and_values() {
    let tables = locale_tables();
    let en = &tables["en"];
    for locale in ["zh-Hans", "zh-Hant"] {
        let other = &tables[locale];
        let keys = |t: &std::collections::HashMap<String, String>| {
            t.keys().cloned().collect::<BTreeSet<_>>()
        };
        assert_eq!(keys(en), keys(other), "{locale} keys");
        for (key, text) in en {
            assert!(!other[key].trim().is_empty(), "{locale} {key} is empty");
            assert_eq!(
                placeholders(text),
                placeholders(&other[key]),
                "{locale} {key} values"
            );
        }
    }
}

/// Finds string literals that look like word keys, `"nav.settings"`.
#[test]
fn every_key_a_screen_names_exists() {
    let tables = locale_tables();
    let known = &tables["en"];
    let groups: BTreeSet<&str> = known.keys().filter_map(|k| k.split('.').next()).collect();
    let mut files = Vec::new();
    sources(&root().join("src"), &mut files);
    let mut missing = Vec::new();
    for (path, body) in &files {
        // What the phone and the computer say to each other is named the same way.
        if path.ends_with("src/remote_client.rs") {
            continue;
        }
        for literal in body.split('"').skip(1).step_by(2) {
            let Some((group, rest)) = literal.split_once('.') else {
                continue;
            };
            let is_key = groups.contains(group)
                && !rest.is_empty()
                && !["json", "sqlite"].contains(&rest)
                && rest.chars().all(|c| c.is_ascii_alphanumeric());
            if is_key && !known.contains_key(literal) {
                missing.push(format!("{}: {literal}", path.display()));
            }
        }
    }
    assert!(missing.is_empty(), "unknown words: {missing:#?}");
}

/// A name the icon set lacks draws an empty square, so each one is looked up here.
#[test]
fn every_icon_a_screen_names_exists() {
    let mut files = Vec::new();
    sources(&root().join("src"), &mut files);
    let known: BTreeSet<&str> = nsh_design::icon_names().collect();
    let mut seen = 0;
    for (path, text) in &files {
        // Whether a test id comes before the icon.
        for (opener, after_id) in [
            ("icon_tile(", false),
            (" empty(", false),
            ("icon_btn(", true),
            ("pane_btn(", true),
            ("notice(", true),
            ("nav_row(", true),
            ("nav_item(", true),
            ("MenuAction::new(", true),
            (" place(", true),
        ] {
            for call in text.split(opener).skip(1) {
                let arguments = call.split([';', '}']).next().expect("a first part");
                let arguments = arguments.split("class(").next().expect("a first part");
                // The icon is the first plain word: labels have a dot.
                let named = arguments
                    .split('"')
                    .skip(1)
                    .step_by(2)
                    .skip(usize::from(after_id))
                    .take(5)
                    .find(|word| {
                        !word.is_empty()
                            && word
                                .chars()
                                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
                    });
                if let Some(name) = named {
                    seen += 1;
                    assert!(known.contains(name), "{}: no icon {name:?}", path.display());
                }
            }
        }
    }
    for opener in [".name(\"", ".icon(\"", "icon: \""] {
        for (path, text) in &files {
            for name in text
                .split(opener)
                .skip(1)
                .filter_map(|rest| rest.split('"').next())
            {
                seen += 1;
                assert!(known.contains(name), "{}: no icon {name:?}", path.display());
            }
        }
    }
    for status in [
        ThreadStatus::Waiting,
        ThreadStatus::Working,
        ThreadStatus::NeedsYou,
        ThreadStatus::ReadyForReview,
        ThreadStatus::Resolved,
        ThreadStatus::Failed,
        ThreadStatus::Blocked,
        ThreadStatus::Offline,
    ] {
        assert!(known.contains(thread_look(status).icon), "{status:?}");
    }
    assert!(seen > 30, "found only {seen} icons");
}

/// `say` finds a translation by the English sentence the app wrote, so the two must not drift.
#[test]
fn every_translated_sentence_is_one_the_app_says() {
    let mut files = Vec::new();
    sources(&root().join("src"), &mut files);
    let en: BTreeMap<String, String> =
        serde_json::from_str(&fs::read_to_string(root().join("locales/en.json")).expect("en"))
            .expect("json");
    for (key, english) in en.iter().filter(|(key, _)| key.starts_with("said.")) {
        let spoken = english.split("%{value}").next().expect("a first part");
        // An account's allowances are named by the library that reads them.
        if key.starts_with("said.window") {
            continue;
        }
        // What the source has right after the opening, a value's name, differs from the locale's.
        let opening = spoken.trim_end();
        assert!(
            files.iter().any(|(_, text)| text.contains(opening)),
            "nothing says {key}: {english:?}"
        );
    }
}

fn channel(value: u8) -> f64 {
    let v = f64::from(value) / 255.0;
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

type Rgb = [u8; 3];

fn contrast(a: Rgb, b: Rgb) -> f64 {
    let luminance =
        |c: Rgb| 0.2126 * channel(c[0]) + 0.7152 * channel(c[1]) + 0.0722 * channel(c[2]);
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

fn mix(over: Rgb, under: Rgb, alpha: f64) -> Rgb {
    std::array::from_fn(|i| {
        (f64::from(over[i]) * alpha + f64::from(under[i]) * (1.0 - alpha)).round() as u8
    })
}

struct Palette(BTreeMap<String, String>);

impl Palette {
    fn load(scheme: &str) -> Self {
        let json: Value =
            serde_json::from_str(&fs::read_to_string(root().join("theme.json")).unwrap()).unwrap();
        let mut all = BTreeMap::new();
        for part in ["theme", scheme] {
            for (name, value) in json["cssVars"][part].as_object().expect("token table") {
                all.insert(name.clone(), value.as_str().expect("token").to_owned());
            }
        }
        Self(all)
    }

    fn color(&self, name: &str) -> Rgb {
        let value = self.0.get(name).unwrap_or_else(|| panic!("token {name}"));
        if let Some(target) = value
            .strip_prefix("var(--")
            .and_then(|v| v.strip_suffix(')'))
        {
            return self.color(target);
        }
        let hex = value.strip_prefix('#').expect("hex color");
        std::array::from_fn(|i| u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).expect("hex"))
    }
}

#[test]
fn text_reads_in_both_themes() {
    let text_on: &[(&str, &[&str])] = &[
        (
            "foreground",
            &[
                "background",
                "card",
                "muted",
                "accent",
                "sidebar",
                "sidebar-accent",
            ],
        ),
        (
            "muted-foreground",
            &[
                "background",
                "card",
                "muted",
                "accent",
                "sidebar",
                "sidebar-accent",
            ],
        ),
        ("bubble-user-foreground", &["bubble-user"]),
        ("primary-foreground", &["primary"]),
        ("status-unread-foreground", &["status-unread"]),
        ("destructive-foreground", &[]),
        ("link", &["background", "card", "sidebar"]),
        ("success", &["background", "card"]),
        ("warning", &["background", "card"]),
        ("destructive", &["background", "card"]),
        ("status-review", &["background", "sidebar"]),
        ("terminal-foreground", &["terminal"]),
    ];
    for scheme in ["light", "dark"] {
        let palette = Palette::load(scheme);
        for (text, surfaces) in text_on {
            for surface in *surfaces {
                let ratio = contrast(palette.color(text), palette.color(surface));
                assert!(ratio >= 4.5, "{scheme}: {text} on {surface} is {ratio:.2}");
            }
        }
        // The warning card's tint under ordinary text.
        let tint = mix(palette.color("warning"), palette.color("card"), 0.1);
        for text in ["foreground", "muted-foreground"] {
            let ratio = contrast(palette.color(text), tint);
            assert!(
                ratio >= 4.5,
                "{scheme}: {text} on the warning tint is {ratio:.2}"
            );
        }
        // Marks and the focus ring.
        for mark in ["ring", "status-unread", "status-attention", "status-idle"] {
            for surface in ["background", "sidebar"] {
                let ratio = contrast(palette.color(mark), palette.color(surface));
                assert!(ratio >= 3.0, "{scheme}: {mark} on {surface} is {ratio:.2}");
            }
        }
    }
}

#[test]
fn colors_live_in_the_theme_alone() {
    let mut files = Vec::new();
    sources(&root().join("src"), &mut files);
    for (path, body) in &files {
        for literal in body.split('"').skip(1).step_by(2) {
            let hex = literal.split('#').skip(1).any(|rest| {
                let digits = rest.chars().take_while(char::is_ascii_hexdigit).count();
                matches!(digits, 3 | 6 | 8) && rest.len() == digits
            });
            assert!(!hex, "{} holds the color {literal}", path.display());
        }
        assert!(
            !body.contains("rgb(0x") && !body.contains("hsla("),
            "{} builds a color",
            path.display()
        );
    }
}

/// A second `app_class` takes the place of the first, so what a part of the kit gives with its
/// own classes can take no more of them: `column("gap-4")`, not `column("").app_class("gap-4")`.
#[test]
fn no_screen_overwrites_the_classes_of_a_part() {
    let mut files = Vec::new();
    sources(&root().join("src"), &mut files);
    for (path, text) in &files {
        for part in ["row", "rows", "bar", "column", "panel", "centered_panel"] {
            for (at, _) in text.match_indices(&format!("{part}(")) {
                let before = text[..at].chars().next_back();
                if before.is_some_and(|c| c.is_alphanumeric() || "_.".contains(c)) {
                    continue;
                }
                let Some((_, after)) = text[at..].split_once(')') else {
                    continue;
                };
                assert!(
                    !after.trim_start().starts_with(".app_class("),
                    "{}: {part}() already has its classes",
                    path.display()
                );
            }
        }
    }
}
