//! Forms. A form opens in a dialog from the button that needs it; none stands open on a page.

use nsh_core::element::IntoProp;
use nsh_core::file_dialog::FileDialog;
use nsh_core::prelude::*;
use nsh_design::{
    ButtonVariant, InputType, SelectItem, SelectValue, TextareaElement, TimeOfDay, dialog,
    dialog_body, dialog_footer, dialog_header, dialog_title, input, select, textarea, time_field,
};

use super::action::{btn, primary_btn, quiet_btn};
use super::i18n::{self, tr};
use super::surface::{row, row_text};
use super::theme::{MOBILE_TOUCH_MIN_PT, is_compact_layout};

/// A labelled control.
pub fn form_field(label: &'static str, control: impl IntoElement) -> impl IntoElement {
    view()
        .app_class("gap-1.5")
        .child(text(move || tr(label)).app_class("text-sm font-medium text-foreground"))
        .child(control)
}

/// A labelled control on a [`row`] of a settings card: its name and where to find what goes in
/// it, then the control.
pub fn field_row(
    label: &'static str,
    hint: impl IntoReactive<SharedString>,
    control: impl IntoElement,
) -> impl IntoElement {
    row()
        .child(row_text(move || tr(label), hint))
        .child(view().app_class("w-72 max-w-full").child(control))
}

fn base_input(
    test_id: &'static str,
    label: &'static str,
    placeholder: impl Fn() -> Option<SharedString> + 'static,
    verbatim: bool,
    secret: bool,
    value: impl Fn() -> Option<SharedString> + 'static,
    on_change: impl Fn(&SharedString) + 'static,
) -> impl IntoElement {
    let mut el = input()
        .test_id(test_id)
        .accessibility_label(move || Some(tr(label)))
        .placeholder(placeholder)
        .value(value)
        .on_change(on_change);
    if secret {
        el = el.input_type(InputType::Password);
    }
    if verbatim || secret {
        el = el.auto_correct(false).auto_capitalize(AutoCapitalize::None);
    }
    if untracked(is_compact_layout) {
        el = el.min_h(px(MOBILE_TOUCH_MIN_PT));
    }
    el
}

/// One line of text kept in `value`. `example` is shown while it is empty; `verbatim` keeps the
/// keyboard from correcting addresses and codes.
pub fn text_input(
    test_id: &'static str,
    label: &'static str,
    example: &'static str,
    verbatim: bool,
    value: Signal<SharedString>,
) -> impl IntoElement {
    base_input(
        test_id,
        label,
        move || i18n::example(example),
        verbatim,
        false,
        move || Some(value.get()),
        move |next: &SharedString| value.set(next.clone()),
    )
}

/// [`text_input`] whose value lives in the store.
pub fn text_input_bound(
    test_id: &'static str,
    label: &'static str,
    example: &'static str,
    value: impl Fn() -> SharedString + 'static,
    on_change: impl Fn(&SharedString) + 'static,
) -> impl IntoElement {
    base_input(
        test_id,
        label,
        move || i18n::example(example),
        true,
        false,
        move || Some(value()),
        on_change,
    )
}

/// A key, token or code: never shown as typed.
pub fn secret_input(
    test_id: &'static str,
    label: &'static str,
    value: Signal<SharedString>,
) -> impl IntoElement {
    base_input(
        test_id,
        label,
        || None,
        true,
        true,
        move || Some(value.get()),
        move |next: &SharedString| value.set(next.clone()),
    )
}

/// Several lines of text kept in `value`; `example` is the key of what it shows while empty.
pub fn text_area(
    test_id: &'static str,
    label: &'static str,
    example: &'static str,
    value: Signal<SharedString>,
) -> TextareaElement {
    textarea()
        .test_id(test_id)
        .accessibility_label(move || Some(tr(label)))
        .placeholder(move || i18n::example(example))
        .value(move || Some(value.get()))
        .on_change(move |next: &SharedString| value.set(next.clone()))
}

/// A time of day, on this computer's clock.
pub fn time_input(
    test_id: &'static str,
    label: &'static str,
    value: Signal<TimeOfDay>,
) -> impl IntoElement {
    time_field()
        .test_id(test_id)
        .accessibility_label(move || Some(tr(label)))
        .value(move || Some(value.get()))
        .on_change(move |next: &TimeOfDay| value.set(*next))
}

/// One of a few: `(id, label)`.
pub fn choice_input(
    test_id: &'static str,
    label: &'static str,
    options: Vec<(SharedString, SharedString)>,
    value: Signal<SharedString>,
) -> impl IntoElement {
    select()
        .trigger_test_id(test_id)
        .trigger_class("w-full")
        .accessibility_label(move || Some(tr(label)))
        .items(
            options
                .into_iter()
                .map(|(id, label)| SelectItem::new(id, label))
                .collect::<Vec<_>>(),
        )
        .value(move || SelectValue::Controlled(Some(value.get())))
        .on_value_change(move |next: &Option<SharedString>| {
            if let Some(next) = next {
                value.set(next.clone());
            }
        })
}

/// A folder on this computer: typed, or picked in the system's dialog.
pub fn folder_input(
    test_id: &'static str,
    choose_test_id: &'static str,
    label: &'static str,
    value: Signal<SharedString>,
) -> impl IntoElement {
    view()
        .app_class("flex-row items-center gap-2")
        .child(
            view()
                .app_class("min-w-0 flex-1")
                .child(text_input(test_id, label, "", true, value)),
        )
        .child(quiet_btn(
            choose_test_id,
            move || tr("action.choose"),
            false,
            move || {
                let picked = FileDialog::new().open_folder();
                spawn(async move {
                    if let Ok(Some(path)) = picked.await {
                        value.set(SharedString::from(path.display().to_string()));
                    }
                });
            },
        ))
}

/// A dialog with a form in it. `on_submit` runs from its solid button and closes it.
pub fn form_dialog<M>(
    test_id: &'static str,
    title: &'static str,
    open: Signal<bool>,
    submit: (&'static str, &'static str),
    disabled: impl IntoProp<bool, M>,
    on_submit: impl Fn() + 'static,
    body: impl IntoElement,
) -> impl IntoElement {
    held_dialog(
        test_id,
        move || tr(title),
        open,
        move || open.set(false),
        (submit.0, move || tr(submit.1)),
        disabled,
        move || {
            on_submit();
            open.set(false);
        },
        body,
    )
}

/// [`form_dialog`] that stays until what it asked for is done; `on_close` runs when the user
/// gives up on it.
#[expect(clippy::too_many_arguments, reason = "a dialog has this many parts")]
pub fn held_dialog<M1, M2>(
    test_id: &'static str,
    title: impl Fn() -> SharedString + 'static,
    open: impl IntoProp<bool, M1>,
    on_close: impl Fn() + Copy + 'static,
    submit: (&'static str, impl Fn() -> SharedString + 'static),
    disabled: impl IntoProp<bool, M2>,
    on_submit: impl Fn() + 'static,
    body: impl IntoElement,
) -> impl IntoElement {
    dialog()
        .dialog_test_id(test_id)
        .panel_class("max-w-md")
        .open(open)
        .on_open_change(move |next: &bool| {
            if !*next {
                on_close();
            }
        })
        .child(dialog_header().child(dialog_title().child(text(title))))
        .child(dialog_body().child(view().app_class("gap-4").child(body)))
        .child(
            dialog_footer()
                .child(btn(
                    "dialog-cancel",
                    move || tr("action.cancel"),
                    ButtonVariant::Ghost,
                    false,
                    on_close,
                ))
                .child(primary_btn(submit.0, submit.1, disabled, on_submit)),
        )
}
