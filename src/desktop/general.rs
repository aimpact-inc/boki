//! Settings → General: the app's language and look, and how it starts.

use nsh_core::element::desktop::{launch_at_login, set_launch_at_login};
use nsh_core::platform::Locale;
use nsh_core::prelude::*;
use nsh_design::{TabsValue, icon, tabs, tabs_list, tabs_trigger, toast_error};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

use crate::store::{BokiStore, boki_store};
use crate::ui::{Pick, label, page, pick_btn, row, rows, toggle, tr};

#[derive(Default, Serialize, Deserialize, Copy, Clone, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Look {
    Light,
    Dark,
    #[default]
    System,
}

impl Look {
    const ALL: [(Self, &'static str, &'static str, &'static str); 3] = [
        (Self::System, "system", "theme-system", "monitor"),
        (Self::Light, "light", "theme-light", "sun"),
        (Self::Dark, "dark", "theme-dark", "moon"),
    ];

    fn id(self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Dark => "dark",
            Self::System => "system",
        }
    }

    fn apply(self) {
        set_color_scheme(match self {
            Self::Light => Appearance::Light,
            Self::Dark => Appearance::Dark,
            Self::System => Appearance::System,
        });
    }
}

#[derive(Serialize, Deserialize, Copy, Clone, PartialEq, Eq)]
enum Language {
    System,
    English,
    Simplified,
    Traditional,
}

impl Language {
    const ALL: [Self; 4] = [
        Self::System,
        Self::English,
        Self::Simplified,
        Self::Traditional,
    ];

    /// Each language in its own words, so that its readers find it.
    fn name(self) -> SharedString {
        match self {
            Self::System => tr("general.system"),
            Self::English => "English".into(),
            Self::Simplified => "简体中文".into(),
            Self::Traditional => "繁體中文".into(),
        }
    }

    fn apply(self) {
        set_locale(match self {
            Self::System => None,
            Self::English => Locale::parse("en"),
            Self::Simplified => Locale::parse("zh-Hans"),
            Self::Traditional => Locale::parse("zh-Hant"),
        });
    }
}

#[derive(Serialize, Deserialize, Copy, Clone, PartialEq, Eq)]
#[serde(default)]
struct Preferences {
    language: Language,
    /// Whether bots may suggest the owner's next message.
    suggest: bool,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            language: Language::System,
            suggest: true,
        }
    }
}

const LOOK_FILE: &str = "appearance.json";
const FILE: &str = "general.json";

fn read<T: Default + DeserializeOwned>(file: &str) -> T {
    let Some(root) = data_dir() else {
        return T::default();
    };
    match std::fs::read(root.join(file)) {
        Ok(bytes) => {
            if let Ok(saved) = serde_json::from_slice(&bytes) {
                return saved;
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return T::default(),
        Err(_) => {}
    }
    toast_error(tr("general.unreadable"));
    T::default()
}

fn save(file: &str, value: &impl Serialize) -> bool {
    let write = || -> Result<(), Box<dyn std::error::Error>> {
        if let Some(root) = data_dir() {
            let mut f = tempfile::NamedTempFile::new_in(&root)?;
            serde_json::to_writer(f.as_file_mut(), value)?;
            f.as_file().sync_all()?;
            f.persist(root.join(file))?;
        }
        Ok(())
    };
    let saved = write().is_ok();
    if !saved {
        toast_error(tr("general.unsaved"));
    }
    saved
}

/// Applies what was chosen before, for the whole window.
pub fn init() {
    let look: Look = read(LOOK_FILE);
    let prefs: Preferences = read(FILE);
    look.apply();
    prefs.language.apply();
    provide_context(signal(look));
    provide_context(signal(prefs));
    boki_store().set_suggestions(prefs.suggest);
}

/// Whether bots may suggest the owner's next message.
pub fn suggests() -> bool {
    use_context::<Signal<Preferences>>().is_some_and(|p| p.get().suggest)
}

fn change(prefs: Signal<Preferences>, edit: impl FnOnce(&mut Preferences)) {
    let before = prefs.get_untracked();
    let mut next = before;
    edit(&mut next);
    if !save(FILE, &next) {
        return;
    }
    if next.language != before.language {
        next.language.apply();
    }
    if next.suggest != before.suggest {
        boki_store().set_suggestions(next.suggest);
    }
    prefs.set(next);
}

pub fn general_page(store: BokiStore) -> impl IntoElement {
    let look = use_context::<Signal<Look>>().expect("desktop look");
    let prefs = use_context::<Signal<Preferences>>().expect("desktop preferences");
    page(
        "settings-page-general",
        "nav.general",
        view(),
        view()
            .app_class("gap-8")
            .child(
                rows()
                    .child(setting(
                        "general.language",
                        dynamic(move || {
                            let now = prefs.get().language;
                            pick_btn(
                                "language-pick",
                                false,
                                now.name(),
                                Language::ALL
                                    .map(|language| {
                                        Pick::choice(language.name(), language == now, move || {
                                            change(prefs, |p| p.language = language);
                                        })
                                    })
                                    .into(),
                            )
                        }),
                    ))
                    .child(setting("general.look", look_tabs(look)))
                    .child(setting(
                        "general.suggest",
                        toggle(
                            "next-prompt-switch",
                            "general.suggest",
                            move || prefs.get().suggest,
                            move || store.read(|s| s.maintenance_lock.blocks_mutations()),
                            move |on| change(prefs, |p| p.suggest = on),
                        ),
                    ))
                    .child(setting("general.startup", startup_toggle())),
            )
            .child(terminals()),
    )
}

/// What Code mode needs, where there is one.
fn terminals() -> impl IntoElement {
    #[cfg(target_os = "macos")]
    return super::terminals::terminals_section();
    #[cfg(not(target_os = "macos"))]
    view()
}

fn setting(title: &'static str, control: impl IntoElement) -> impl IntoElement {
    row()
        .child(
            view()
                .app_class("min-w-0 flex-1")
                .child(label(move || tr(title))),
        )
        .child(control)
}

fn look_tabs(look: Signal<Look>) -> impl IntoElement {
    let mut list = tabs_list().accessibility_label(move || Some(tr("general.look")));
    for (_, id, test_id, glyph) in Look::ALL {
        list = list.child(
            tabs_trigger()
                .test_id(test_id)
                .value(id)
                .child(icon().name(glyph).size(14.0))
                .child(text(move || {
                    tr(match id {
                        "light" => "general.light",
                        "dark" => "general.dark",
                        _ => "general.system",
                    })
                })),
        );
    }
    tabs()
        .value(move || TabsValue::Controlled(Some(look.get().id().into())))
        .on_value_change(move |id: &SharedString| {
            let Some((next, ..)) = Look::ALL.into_iter().find(|(_, i, ..)| id.as_ref() == *i)
            else {
                return;
            };
            if save(LOOK_FILE, &next) {
                look.set(next);
                next.apply();
            }
        })
        .child(list)
}

fn startup_toggle() -> impl IntoElement {
    let enabled = signal(false);
    let busy = signal(true);
    spawn(async move {
        enabled.set(launch_at_login().await);
        busy.set(false);
    });
    toggle(
        "login-item-switch",
        "general.startup",
        enabled,
        busy,
        move |on| {
            let setting = set_launch_at_login(on);
            busy.set(true);
            spawn(async move {
                if setting.await.is_err() {
                    toast_error(tr("general.startupFailed"));
                }
                enabled.set(launch_at_login().await);
                busy.set(false);
            });
        },
    )
}
