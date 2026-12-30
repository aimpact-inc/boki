//! Local visual evidence. A preview goes through exactly the same task and evidence lookup as
//! its full-size view. The picker can stay open across navigation, so keep its original version.
use nsh_core::element::ImageSrc;
use nsh_core::prelude::*;
use nsh_design::{
    ButtonVariant, button, dialog, dialog_body, dialog_footer, dialog_header, dialog_title,
    toast_error,
};

use super::{Desk, ask, new_id};
use crate::managed::{Picture, Screenshot, Work, WorkAction};
use crate::tasks::{Fact, Step};
use crate::ui::{caption, quiet_btn, tr};

pub(super) fn attachments(d: Desk, work: &Work) -> impl IntoElement {
    let mut items = view().app_class("flex-row flex-wrap items-center gap-2");
    let Some(version) = work.verdict.candidate.as_ref() else {
        return items;
    };
    let task = work.basis.task.clone();
    for (request, _) in work
        .basis
        .record
        .evidence()
        .filter(|(_, e)| e.candidate == version.id && e.fact == Fact::Screenshot)
    {
        items = items.child(preview(d, task.id.clone(), Some(request.to_owned())));
    }
    if work.verdict.steps.contains(&Step::Accept) {
        let seen = work.seen();
        let candidate = version.id.clone();
        items = items
            .child(quiet_btn(
                "task-add-screenshot",
                move || tr("work.addScreenshot"),
                d.pending,
                move || {
                    let generation = d.generation.get();
                    let prompt = file_dialog()
                        .filter(FileFilter::new("PNG / JPEG", ["png", "jpg", "jpeg"]))
                        .open_file();
                    let (task, candidate) = (task.clone(), candidate.clone());
                    d.owner.run(|| {
                        spawn(async move {
                            let Ok(Some(path)) = prompt.await else { return };
                            let read = blocking(move || Screenshot::pick(&path)).await;
                            if d.generation.get() != generation {
                                return;
                            }
                            let Ok(Ok(picture)) = read else {
                                toast_error(tr("work.badScreenshot"));
                                return;
                            };
                            let Ok(request) = new_id("screenshot") else {
                                toast_error(tr("code.hostGone"));
                                return;
                            };
                            d.act(
                                &task,
                                WorkAction::AttachScreenshot {
                                    request,
                                    candidate,
                                    seen,
                                    picture,
                                },
                            );
                        })
                    });
                },
            ))
            .child(caption(move || tr("work.screenshotLocal")));
    }
    items
}

fn image_of(picture: Picture, width: f32, height: f32) -> impl IntoElement {
    let (w, h) = (picture.width, picture.height);
    let scale = 1f32.min(width / w as f32).min(height / h as f32);
    image(ImageSrc::rgba(w, h, picture.rgba))
        .w(px(w as f32 * scale))
        .h(px(h as f32 * scale))
        .accessibility_label(move || Some(tr("work.screenshot")))
}

pub(super) fn preview(d: Desk, task: String, evidence: Option<String>) -> impl IntoElement {
    let thumb = signal(None::<Picture>);
    let original = signal(None::<Picture>);
    let task_for_preview = task.clone();
    spawn(async move {
        match ask(|answer| {
            d.store
                .screenshot(task_for_preview, evidence, false, answer)
        })
        .await
        {
            Ok(image) => thumb.set(image),
            Err(message) => {
                toast_error(message);
            }
        }
    });
    dynamic(move || {
        let Some(picture) = thumb.get() else {
            return view().into_element();
        };
        let task = task.clone();
        let id = picture.evidence.clone();
        let open = button()
            .test_id("task-screenshot")
            .variant(ButtonVariant::Outline)
            .app_class("h-auto p-1")
            .accessibility_label(move || Some(tr("work.screenshot")))
            .child(image_of(picture, 90., 54.))
            .on_press(move |_: &()| {
                let (task, id) = (task.clone(), id.clone());
                spawn(async move {
                    match ask(|answer| d.store.screenshot(task, Some(id), true, answer)).await {
                        Ok(Some(picture)) => original.set(Some(picture)),
                        _ => {
                            toast_error(tr("work.missingScreenshot"));
                        }
                    }
                });
            });
        let large = dialog()
            .dialog_test_id("task-screenshot-dialog")
            .panel_class("max-w-2xl")
            .open(computed(move || original.with(Option::is_some)))
            .on_open_change(move |next: &bool| {
                if !*next {
                    original.set(None)
                }
            })
            .child(dialog_header().child(dialog_title().child(text(move || tr("work.screenshot")))))
            .child(dialog_body().child(dynamic(move || {
                let Some(full) = original.get() else {
                    return view().into_element();
                };
                let info = format!("{} × {} · {}", full.width, full.height, full.commit);
                view()
                    .app_class("items-center gap-2")
                    .child(image_of(full, 600., 310.))
                    .child(caption(SharedString::from(info)))
                    .into_element()
            })))
            .child(dialog_footer().child(quiet_btn(
                "task-screenshot-close",
                move || tr("action.close"),
                false,
                move || original.set(None),
            )));
        view().child(open).child(large).into_element()
    })
}
