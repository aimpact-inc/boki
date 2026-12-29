//! Adding a model: pick its service from the runtime's catalog, then give the key.

use nsh_core::prelude::*;
use nsh_design::{ItemSize, item, item_media, spinner};

use super::settings::{blank, clear};
use crate::store::{
    BokiStore, Lookup, ProviderAccess, ProviderDraft, ProviderModel, ProviderPreset,
};
use crate::ui::{
    caption, choice_input, form_field, held_dialog, icon_btn, label_strong, page, quiet_btn,
    secret_input, section, text_input, tr,
};

/// How many models the form lists at once. Typing narrows them.
const MOST_MODELS: usize = 50;

/// The parts of the catalog, in order.
const PARTS: [&str; 4] = [
    "providers.services",
    "providers.plans",
    "providers.gateways",
    "providers.local",
];

/// A coding plan is paid like a subscription, but Boki reaches it with a key like any service.
fn part_of(preset: &ProviderPreset) -> &'static str {
    match (preset.access, &preset.plan) {
        (ProviderAccess::Api, None) => "providers.services",
        (ProviderAccess::Api, Some(_)) => "providers.plans",
        (ProviderAccess::Gateway, _) => "providers.gateways",
        (ProviderAccess::Local, _) => "providers.local",
    }
}

/// The open form. The key leaves it only for the backend.
#[derive(Clone, Copy)]
struct Form {
    /// `None` for a service that the catalog lacks.
    preset: Signal<Option<ProviderPreset>>,
    open: Signal<bool>,
    name: Signal<SharedString>,
    protocol: Signal<SharedString>,
    url: Signal<SharedString>,
    model: Signal<SharedString>,
    limit: Signal<SharedString>,
    key: Signal<SharedString>,
}

impl Form {
    fn new() -> Self {
        Self {
            preset: signal(None),
            open: signal(false),
            name: signal(SharedString::default()),
            protocol: signal(SharedString::default()),
            url: signal(SharedString::default()),
            model: signal(SharedString::default()),
            limit: signal(SharedString::default()),
            key: signal(SharedString::default()),
        }
    }

    fn start(self, store: BokiStore, preset: Option<ProviderPreset>) {
        clear(&[self.name, self.url, self.model, self.limit, self.key]);
        self.protocol.set("openai-chat".into());
        if let Some(preset) = &preset {
            self.name.set(free_name(store, preset));
            if let Some(route) = preset.routes.first() {
                self.url.set(route.base_url.clone());
            }
        }
        self.preset.set(preset);
        self.open.set(true);
    }

    fn close(self) {
        clear(&[self.key]);
        self.open.set(false);
    }

    fn key_optional(self) -> bool {
        self.preset
            .with(|p| p.as_ref().is_some_and(|p| p.access != ProviderAccess::Api))
    }

    /// A key that the service needs and the owner has not given. A service of the owner's own may
    /// need none, so there the list says it afterwards.
    fn lacks_key(self) -> bool {
        self.preset.with(Option::is_some) && !self.key_optional() && blank(self.key)
    }

    fn draft(self, store: BokiStore) -> ProviderDraft {
        let model = self.model.get_untracked();
        let mut draft = ProviderDraft {
            name: self.name.get_untracked().to_string(),
            protocol: self.protocol.get_untracked().to_string(),
            base_url: self.url.get_untracked().to_string(),
            model: model.to_string(),
            answer_limit: self.limit.get_untracked().to_string(),
            key_optional: untracked(|| self.key_optional()),
            ..ProviderDraft::default()
        };
        let Some(preset) = self.preset.get_untracked() else {
            return draft;
        };
        draft.vendor = Some(preset.vendor.to_string());
        draft.plan = preset.plan.as_ref().map(ToString::to_string);
        let Some(first) = preset.routes.first() else {
            return draft;
        };
        // The other routes have other addresses, so a typed one stays with the first.
        let route = if draft.base_url.trim() == first.base_url.as_ref() {
            let speaks = store.read_untracked(|s| match &s.provider_models {
                Lookup::Ready(models) => models
                    .iter()
                    .find(|m| m.id.as_ref() == model.trim())
                    .map(|m| m.protocols.clone())
                    .unwrap_or_default(),
                _ => Vec::new(),
            });
            let route = preset.route(&speaks).unwrap_or(first);
            draft.base_url = route.base_url.to_string();
            route
        } else {
            first
        };
        draft.protocol = route.protocol.to_owned();
        draft
    }
}

/// The runtime's name for the service, numbered when a model already has it: saving under a name
/// that is taken replaces what has it.
fn free_name(store: BokiStore, preset: &ProviderPreset) -> SharedString {
    let base = match &preset.plan {
        Some(plan) => format!("{}-{plan}", preset.vendor),
        None => preset.vendor.to_string(),
    };
    store.read_untracked(|s| {
        let is_free = |name: &str| !s.providers.iter().any(|p| p.name.as_ref() == name);
        std::iter::once(base.clone())
            .chain((2..).map(|n| format!("{base}-{n}")))
            .find(|name| is_free(name))
            .unwrap_or_default()
            .into()
    })
}

/// The page that takes the place of the models while one is added.
pub(super) fn add_model_page(store: BokiStore, adding: Signal<bool>) -> impl IntoElement {
    store.list_provider_presets();
    let query = signal(SharedString::default());
    let form = Form::new();
    page(
        "desktop-provider-catalog",
        "providers.add",
        view(),
        view()
            .app_class("gap-6")
            .child(
                view()
                    .app_class("flex-row items-center gap-2")
                    .child(icon_btn(
                        "desktop-provider-back",
                        "chevron-left",
                        "action.back",
                        false,
                        move || adding.set(false),
                    ))
                    .child(view().app_class("min-w-0 flex-1").child(text_input(
                        "desktop-provider-search",
                        "providers.search",
                        "providers.search",
                        true,
                        query,
                    )))
                    .child(quiet_btn(
                        "desktop-provider-custom-btn",
                        || tr("providers.custom"),
                        false,
                        move || form.start(store, None),
                    )),
            )
            .child(catalog(store, query, move |preset| {
                form.start(store, Some(preset));
            }))
            .child(model_dialog(store, form, adding)),
    )
}

fn catalog(
    store: BokiStore,
    query: Signal<SharedString>,
    on_pick: impl Fn(ProviderPreset) + Copy + 'static,
) -> impl IntoElement {
    let presets = computed(move || store.read(|s| s.provider_presets.clone()));
    dynamic(move || match presets.get() {
        Lookup::Idle | Lookup::Running => view()
            .app_class("flex-row items-center gap-2")
            .child(spinner())
            .child(caption(|| tr("providers.loading")))
            .into_element(),
        Lookup::Failed => caption(|| tr("providers.unavailable")).into_element(),
        Lookup::Ready(presets) => {
            let wanted = query.with(|q| q.trim().to_lowercase());
            let shown: Vec<_> = presets
                .into_iter()
                .filter(|p| {
                    p.name.to_lowercase().contains(&wanted) || p.vendor.contains(wanted.as_str())
                })
                .collect();
            if shown.is_empty() {
                return caption(|| tr("providers.noMatch")).into_element();
            }
            untracked(move || {
                let parts = PARTS.into_iter().filter_map(|title| {
                    let part: Vec<_> = shown
                        .iter()
                        .filter(|p| part_of(p) == title)
                        .cloned()
                        .collect();
                    (!part.is_empty()).then(|| {
                        section(
                            title,
                            view()
                                .app_class("-mx-2 flex-row flex-wrap")
                                .children(part.into_iter().map(|p| preset_cell(p, on_pick))),
                        )
                    })
                });
                view().app_class("gap-6").children(parts).into_element()
            })
        }
    })
}

fn preset_cell(
    preset: ProviderPreset,
    on_pick: impl Fn(ProviderPreset) + 'static,
) -> impl IntoElement {
    let name = preset.name.clone();
    let initial: SharedString = name.chars().take(1).collect::<String>().into();
    view().app_class("w-1/3").child(
        item()
            .test_id("desktop-provider-preset")
            .size(ItemSize::Sm)
            .pressable(true)
            .app_class("gap-2.5 px-2 py-1.5")
            .accessibility_label(Some(name.clone()))
            .on_press(move |_: &()| on_pick(preset.clone()))
            .child(
                item_media()
                    .icon(true)
                    .app_class("self-center")
                    .child(caption(initial)),
            )
            .child(view().app_class("min-w-0 flex-1").child(label_strong(name))),
    )
}

fn model_dialog(store: BokiStore, form: Form, adding: Signal<bool>) -> impl IntoElement {
    // What another key or address offers says nothing about this one.
    effect(move || {
        let _ = (form.key.get(), form.url.get(), form.protocol.get());
        let _ = form.open.get();
        untracked(|| store.forget_provider_models());
    });
    held_dialog(
        "desktop-provider-dialog",
        move || {
            form.preset.with(|p| {
                p.as_ref()
                    .map_or_else(|| tr("providers.add"), |p| p.name.clone())
            })
        },
        form.open,
        move || form.close(),
        ("desktop-provider-save-btn", || tr("action.save")),
        move || blank(form.name) || blank(form.url) || blank(form.model) || form.lacks_key(),
        move || {
            let draft = form.draft(store);
            // The key leaves the form before anything else can read it.
            let key = form.key.get_untracked();
            form.close();
            store.save_provider(draft, &key);
            adding.set(false);
        },
        dynamic(move || {
            let preset = form.preset.get();
            untracked(move || form_fields(store, form, preset).into_element())
        }),
    )
}

fn form_fields(store: BokiStore, form: Form, preset: Option<ProviderPreset>) -> impl IntoElement {
    let is_custom = preset.is_none();
    // The makers' addresses are known, except where each customer has their own.
    let asks_address = preset.is_none_or(|p| {
        p.access != ProviderAccess::Api || p.routes.first().is_none_or(|r| r.base_url.is_empty())
    });
    let name_field = move || {
        form_field(
            "providers.name",
            text_input(
                "desktop-provider-name-input",
                "providers.name",
                "work",
                true,
                form.name,
            ),
        )
    };
    view()
        .app_class("gap-4")
        .when(is_custom, |el| {
            el.child(name_field()).child(form_field(
                "providers.kind",
                choice_input(
                    "desktop-provider-protocol",
                    "providers.kind",
                    [
                        ("openai-chat", "OpenAI Chat"),
                        ("openai-responses", "OpenAI Responses"),
                        ("anthropic-messages", "Anthropic"),
                        ("google-generative-ai", "Google AI"),
                    ]
                    .map(|(id, label)| (id.into(), label.into()))
                    .to_vec(),
                    form.protocol,
                ),
            ))
        })
        .when(asks_address, |el| {
            el.child(form_field(
                "providers.url",
                text_input(
                    "desktop-provider-url-input",
                    "providers.url",
                    "https://",
                    true,
                    form.url,
                ),
            ))
        })
        .child(form_field(
            if untracked(|| form.key_optional()) {
                "providers.keyOptional"
            } else {
                "providers.key"
            },
            secret_input("desktop-provider-key-input", "providers.key", form.key),
        ))
        .child(form_field("providers.model", model_input(store, form)))
        .when(!is_custom, |el| el.child(name_field()))
        .child(form_field(
            "providers.limit",
            text_input(
                "desktop-provider-limit-input",
                "providers.limit",
                "256–32768",
                true,
                form.limit,
            ),
        ))
}

/// The model's name: typed, or picked from what the service says it has.
fn model_input(store: BokiStore, form: Form) -> impl IntoElement {
    let models = computed(move || store.read(|s| s.provider_models.clone()));
    view()
        .app_class("gap-1.5")
        .child(
            view()
                .app_class("flex-row items-center gap-2")
                .child(view().app_class("min-w-0 flex-1").child(text_input(
                    "desktop-provider-model-input",
                    "providers.model",
                    "",
                    true,
                    form.model,
                )))
                .child(quiet_btn(
                    "desktop-provider-models-btn",
                    || tr("providers.listModels"),
                    move || {
                        blank(form.url)
                            || form.lacks_key()
                            || models.with(|m| *m == Lookup::Running)
                    },
                    move || {
                        store.list_provider_models(form.draft(store), &form.key.get_untracked());
                    },
                )),
        )
        .child(when(
            move || models.with(|m| *m != Lookup::Idle),
            move || model_choices(models, form.model),
        ))
}

fn model_choices(
    models: Memo<Lookup<Vec<ProviderModel>>>,
    model: Signal<SharedString>,
) -> impl IntoElement {
    dynamic(move || {
        let found = match models.get() {
            Lookup::Idle | Lookup::Running => {
                return caption(|| tr("providers.listingModels")).into_element();
            }
            Lookup::Ready(found) if !found.is_empty() => found,
            Lookup::Ready(_) | Lookup::Failed => {
                return caption(|| tr("providers.noModels")).into_element();
            }
        };
        let typed = model.with(|m| m.trim().to_lowercase());
        if found.iter().any(|m| m.id.to_lowercase() == typed) {
            return view().into_element();
        }
        let shown = found
            .into_iter()
            .filter(|m| m.id.to_lowercase().contains(&typed))
            .take(MOST_MODELS);
        untracked(|| {
            scroll()
                .test_id("desktop-provider-models")
                .app_class("max-h-40 rounded-md border border-border")
                .child(view().app_class("p-1").children(shown.map(|m| {
                    let id = m.id.clone();
                    item()
                        .test_id("desktop-provider-model")
                        .size(ItemSize::Sm)
                        .pressable(true)
                        .app_class("px-2 py-1")
                        .accessibility_label(Some(m.id.clone()))
                        .on_press(move |_: &()| model.set(id.clone()))
                        .child(label_strong(m.id))
                })))
                .into_element()
        })
    })
}
