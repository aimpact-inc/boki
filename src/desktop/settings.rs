use crate::{
    store::{BokiStore, DesktopTab},
    ui::*,
};
use nsh_core::{
    element::desktop::{launch_at_login, set_launch_at_login},
    platform::Locale,
    prelude::*,
};
use nsh_design::{
    ButtonSize, ButtonVariant, TabsValue, tabs, tabs_list, tabs_trigger, toast_error,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};

#[derive(Default, Serialize, Deserialize, Copy, Clone, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Style {
    Light,
    Dark,
    #[default]
    System,
}
impl Style {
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
        })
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
    fn code(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::English => "en",
            Self::Simplified => "zh-Hans",
            Self::Traditional => "zh-Hant",
        }
    }
    fn apply(self) {
        set_locale(if self == Self::System {
            None
        } else {
            Locale::parse(self.code())
        })
    }
}
#[derive(Serialize, Deserialize, Copy, Clone, PartialEq, Eq)]
enum Direction {
    System,
    GreenUp,
    RedUp,
}
impl Direction {
    fn id(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::GreenUp => "green_up",
            Self::RedUp => "red_up",
        }
    }
}
#[derive(Serialize, Deserialize, Copy, Clone, PartialEq, Eq)]
struct Preferences {
    language: Language,
    direction: Direction,
    suggest: bool,
}
impl Default for Preferences {
    fn default() -> Self {
        Self {
            language: Language::System,
            direction: Direction::System,
            suggest: true,
        }
    }
}
const FILE: &str = "appearance.json";
const GENERAL: &str = "general.json";

fn read<T: Default + DeserializeOwned>(file: &str) -> T {
    let Some(root) = data_dir() else {
        return T::default();
    };
    match std::fs::read(root.join(file)) {
        Ok(bytes) => match serde_json::from_slice(&bytes) {
            Ok(saved) => return saved,
            Err(_) => {
                toast_error(crate::ui::locale::l("Saved settings could not be read."));
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => {
            toast_error(crate::ui::locale::l("Could not open saved settings."));
        }
    }
    T::default()
}
pub(super) fn init() {
    add_translations(
        serde_json::from_str(include_str!("settings.json")).expect("settings translations"),
    );
    let style: Style = read(FILE);
    let prefs: Preferences = read(GENERAL);
    style.apply();
    prefs.language.apply();
    provide_context(signal(style));
    provide_context(signal(prefs));
    crate::store::boki_store().set_suggestions(prefs.suggest);
}
pub(super) fn tr(key: &str) -> SharedString {
    nsh_core::i18n::translate(key, None, &[]).into()
}
pub(crate) fn suggests() -> bool {
    use_context::<Signal<Preferences>>().is_some_and(|p| p.get().suggest)
}
fn save(file: &str, value: &impl Serialize) -> Result<(), Box<dyn std::error::Error>> {
    if let Some(root) = data_dir() {
        let mut f = tempfile::NamedTempFile::new_in(&root)?;
        serde_json::to_writer(f.as_file_mut(), value)?;
        f.as_file().sync_all()?;
        f.persist(root.join(file))?;
    }
    Ok(())
}
fn change(prefs: Signal<Preferences>, edit: impl FnOnce(&mut Preferences)) {
    let mut next = prefs.get_untracked();
    edit(&mut next);
    if save(GENERAL, &next).is_err() {
        toast_error(crate::ui::locale::l("Settings could not be saved."));
        return;
    }
    if next.language != prefs.get_untracked().language {
        next.language.apply()
    }
    if next.suggest != prefs.get_untracked().suggest {
        crate::store::boki_store().set_suggestions(next.suggest);
    }
    prefs.set(next)
}
fn choices(
    id: &'static str,
    label: &'static str,
    value: impl Fn() -> &'static str + 'static,
    options: &'static [(&'static str, &'static str, &'static str)],
    select: impl Fn(&str) + 'static,
) -> impl IntoElement {
    let mut row = tabs_list()
        .test_id(id)
        .accessibility_label(move || tr(label));
    for &(key, test, title) in options {
        row = row.child(tabs_trigger().test_id(test).value(key).child(text(move || {
            if let Some(literal) = title.strip_prefix('@') {
                SharedString::from(literal)
            } else {
                tr(title)
            }
        })))
    }
    view().gap_1().child(body_text(move || tr(label))).child(
        scroll().horizontal().h(px(44.)).child(
            tabs()
                .value(move || TabsValue::Controlled(Some(value().into())))
                .on_value_change(move |v: &SharedString| select(v))
                .child(row),
        ),
    )
}
fn startup() -> impl IntoElement {
    let enabled = signal(false);
    let busy = signal(true);
    spawn(async move {
        enabled.set(launch_at_login().await);
        busy.set(false)
    });
    view()
        .flex_row()
        .justify_between()
        .items_center()
        .child(body_text(|| tr("loginItem.open")))
        .child(labelled_switch(
            "login-item-switch",
            crate::ui::locale::l("Launch at login"),
            enabled,
            busy,
            move |v| {
                let setting = set_launch_at_login(*v);
                busy.set(true);
                spawn(async move {
                    if setting.await.is_err() {
                        toast_error(tr("loginItem.unsupported"));
                    }
                    enabled.set(launch_at_login().await);
                    busy.set(false);
                });
            },
        ))
}
pub fn general(store: BokiStore) -> impl IntoElement {
    let style = use_context::<Signal<Style>>().expect("desktop appearance");
    let prefs = use_context::<Signal<Preferences>>().expect("desktop preferences");
    view()
        .test_id("settings-page-general")
        .gap_4()
        .child(section_heading(|| tr("settings.page.general"), 1))
        .child(section_heading(|| tr("settings.appearance"), 2))
        .child(choices(
            "language-tabs",
            "language.label",
            move || prefs.get().language.code(),
            &[
                ("system", "language-system", "language.system"),
                ("en", "language-en", "@English"),
                ("zh-Hans", "language-zh-hans", "@简体中文"),
                ("zh-Hant", "language-zh-hant", "@繁體中文"),
            ],
            move |s| {
                change(prefs, |p| {
                    p.language = match s {
                        "en" => Language::English,
                        "zh-Hans" => Language::Simplified,
                        "zh-Hant" => Language::Traditional,
                        _ => Language::System,
                    }
                })
            },
        ))
        .child(choices(
            "appearance-tabs",
            "settings.theme",
            move || style.get().id(),
            &[
                ("light", "theme-light", "app.light"),
                ("dark", "theme-dark", "app.dark"),
                ("system", "theme-system", "app.system"),
            ],
            move |s| {
                let next = match s {
                    "light" => Style::Light,
                    "dark" => Style::Dark,
                    _ => Style::System,
                };
                if save(FILE, &next).is_err() {
                    toast_error(crate::ui::locale::l("Could not save appearance."));
                    return;
                }
                style.set(next);
                next.apply()
            },
        ))
        .child(choices(
            "price-convention",
            "priceConvention.label",
            move || prefs.get().direction.id(),
            &[
                ("system", "prices-auto", "priceConvention.system"),
                ("green_up", "prices-green", "priceConvention.greenUp"),
                ("red_up", "prices-red", "priceConvention.redUp"),
            ],
            move |s| {
                change(prefs, |p| {
                    p.direction = match s {
                        "red_up" => Direction::RedUp,
                        "green_up" => Direction::GreenUp,
                        _ => Direction::System,
                    }
                })
            },
        ))
        .child(caption_text(move || {
            tr(match prefs.get().direction {
                Direction::RedUp => "priceConvention.redUp",
                Direction::GreenUp => "priceConvention.greenUp",
                Direction::System if tr("language.name") == "简体中文" => {
                    "priceConvention.redUp"
                }
                _ => "priceConvention.greenUp",
            })
        }))
        .child(
            view()
                .flex_row()
                .items_center()
                .justify_between()
                .child(body_text(|| tr("settings.nextPrompt")))
                .child(labelled_switch(
                    "next-prompt-switch",
                    crate::ui::locale::l("Suggest next message"),
                    move || prefs.get().suggest,
                    move || store.read(|s| s.maintenance_lock.blocks_mutations()),
                    move |value| change(prefs, |p| p.suggest = *value),
                )),
        )
        .child(
            view()
                .flex_row()
                .justify_between()
                .child(body_text(|| tr("notify.label")))
                .child(caption_text(|| tr("nav.disabled"))),
        )
        .child(section_heading(|| tr("settings.startup"), 2))
        .child(startup())
        .child(super::actions::dream_settings(store))
        .child(section_heading(crate::ui::locale::l("Personal Host"), 2))
        .children(
            [
                DesktopTab::Accounts,
                DesktopTab::Device,
                DesktopTab::Channels,
                DesktopTab::Updates,
            ]
            .into_iter()
            .map(move |tab| {
                action_button(
                    "settings-link",
                    move || tr(&format!("nav.{}", tab.id())),
                    ButtonVariant::Outline,
                    ButtonSize::Sm,
                    Some(tab.icon()),
                    false,
                    move || store.set_desktop_tab(tab),
                )
            }),
        )
}

pub fn connections(store: BokiStore) -> impl IntoElement {
    view()
        .test_id("connections-page")
        .gap_3()
        .child(section_heading(|| tr("settings.page.connectors"), 1))
        .child(super::connections::services(store))
        .child(section_heading(|| tr("nav.device"), 2))
        .child(caption_text(crate::ui::locale::l(
            "Select a connection to review accounts, credentials and access on this device.",
        )))
        .child(dynamic(move || {
            store.read(|s| {
                let mut rows = view().gap_3();
                for (tab, n) in [
                    (
                        DesktopTab::Accounts,
                        s.accounts.iter().filter(|a| a.active).count(),
                    ),
                    (
                        DesktopTab::Providers,
                        s.providers.iter().filter(|p| p.enabled).count(),
                    ),
                    (
                        DesktopTab::Channels,
                        s.board.automation.routes.len()
                            + usize::from(matches!(
                                s.wechat,
                                crate::wechat::State::Connected
                                    | crate::wechat::State::Sent
                                    | crate::wechat::State::Sending
                            )),
                    ),
                    (
                        DesktopTab::Mcp,
                        s.mcp_servers.iter().filter(|m| m.enabled).count(),
                    ),
                    (
                        DesktopTab::Plugins,
                        s.plugins.iter().filter(|m| m.enabled).count(),
                    ),
                    (DesktopTab::Remote, s.paired_phones.len()),
                ] {
                    rows = rows.child(action_button(
                        "connection-link",
                        format!("{} · {n}", tr(&format!("nav.{}", tab.id()))),
                        ButtonVariant::Outline,
                        ButtonSize::Sm,
                        Some(tab.icon()),
                        false,
                        move || store.set_desktop_tab(tab),
                    ));
                }
                rows
            })
        }))
}
