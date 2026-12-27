use crate::{
    store::{BokiStore, DesktopTab},
    ui::*,
};
use nsh_core::prelude::*;
use nsh_design::{ButtonSize, ButtonVariant, tabs, tabs_list, tabs_trigger, toast_error};
use serde::{Deserialize, Serialize};

#[derive(Default, Serialize, Deserialize, Copy, Clone, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Style {
    Light,
    Dark,
    #[default]
    System,
}
impl Style {
    fn apply(self) {
        set_color_scheme(match self {
            Self::Light => Appearance::Light,
            Self::Dark => Appearance::Dark,
            Self::System => Appearance::System,
        })
    }
}
const FILE: &str = "appearance.json";
pub(super) fn init() {
    let mut style = Style::System;
    if let Some(root) = data_dir() {
        match std::fs::read(root.join(FILE)) {
            Ok(bytes) => match serde_json::from_slice(&bytes) {
                Ok(saved) => style = saved,
                Err(_) => {
                    toast_error("Could not read saved appearance.");
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => {
                toast_error("Could not open saved appearance.");
            }
        }
    }
    style.apply();
    provide_context(signal(style));
}
fn save(style: Style) -> Result<(), Box<dyn std::error::Error>> {
    if let Some(root) = data_dir() {
        let mut f = tempfile::NamedTempFile::new_in(&root)?;
        serde_json::to_writer(f.as_file_mut(), &style)?;
        f.as_file().sync_all()?;
        f.persist(root.join(FILE))?;
    }
    Ok(())
}
pub fn general(store: BokiStore) -> impl IntoElement {
    let style = use_context::<Signal<Style>>().expect("desktop appearance");
    let current = match style.get_untracked() {
        Style::Light => "light",
        Style::Dark => "dark",
        Style::System => "system",
    };
    view()
        .test_id("settings-page-general")
        .gap_4()
        .child(section_heading("General", 1))
        .child(section_heading("Appearance", 2))
        .child(
            tabs()
                .default_value(Some(SharedString::from(current)))
                .on_value_change(move |value: &SharedString| {
                    let next = match value.as_ref() {
                        "light" => Style::Light,
                        "dark" => Style::Dark,
                        "system" => Style::System,
                        _ => return,
                    };
                    style.set(next);
                    next.apply();
                    if save(next).is_err() {
                        toast_error("Appearance changed for this session only.");
                    }
                })
                .child(
                    tabs_list()
                        .test_id("appearance-tabs")
                        .accessibility_label("Theme")
                        .child(
                            tabs_trigger()
                                .test_id("theme-light")
                                .value("light")
                                .child(text("Light")),
                        )
                        .child(
                            tabs_trigger()
                                .test_id("theme-dark")
                                .value("dark")
                                .child(text("Dark")),
                        )
                        .child(
                            tabs_trigger()
                                .test_id("theme-system")
                                .value("system")
                                .child(text("System")),
                        ),
                ),
        )
        .child(section_heading("Personal Host", 2))
        .child(caption_text(
            "Closing the window keeps your bots running. Quit Boki from the tray to stop the host.",
        ))
        .children(
            [
                (DesktopTab::Automation, "Routines and dreaming"),
                (DesktopTab::Device, "Device and standing rules"),
                (DesktopTab::Channels, "Channels"),
                (DesktopTab::Updates, "App updates"),
            ]
            .into_iter()
            .map(move |(tab, name)| {
                action_button(
                    "settings-link",
                    name,
                    ButtonVariant::Outline,
                    ButtonSize::Sm,
                    Some(tab.icon()),
                    false,
                    move || store.set_desktop_tab(tab),
                )
            }),
        )
}
