//! Settings → Schedule: what bots do every day, and the nightly tidying of what they remember.

use byok_bot_collaboration::dream::Nightly;
use byok_bot_collaboration::rules::{Edit, Lifecycle, Routine};
use nsh_core::element::locale_settings;
use nsh_core::prelude::*;
use nsh_design::{TimeOfDay, toast_error};

use super::nav::{Nav, active_bots, bot_name, new_id};
use super::settings::list_or_empty;
use crate::board::{Board, Control};
use crate::trf;
use crate::ui::{
    MenuAction, choice_input, confirm, face, form_field, held_dialog, icon_tile, page, primary_btn,
    quiet_btn, row, row_menu, row_text, say, section, text_area, time_input, toggle, tr, when_at,
};

fn at(hour: u32, minute: u32) -> TimeOfDay {
    TimeOfDay(chrono::NaiveTime::from_hms_opt(hour, minute, 0).unwrap_or_default())
}

/// Every day at `time` on this computer's clock.
fn daily(time: TimeOfDay) -> Result<Nightly, String> {
    use chrono::Timelike;
    let zone = untracked(locale_settings).time_zone.to_string();
    Nightly::new(time.0.hour() as i8, time.0.minute() as i8, zone).map_err(|e| e.to_string())
}

pub fn automation_page(nav: Nav) -> impl IntoElement {
    let routines = computed(move || {
        nav.board.with(|b| {
            b.automation
                .routines
                .iter()
                .filter(|r| r.lifecycle != Lifecycle::Ended)
                .map(|r| (r.clone(), bot_name(b, r.bot.as_str())))
                .collect::<Vec<_>>()
        })
    });
    let has_any = computed(move || routines.with(|r| !r.is_empty()));
    // The name of the task being written; one name for one form.
    let adding = signal(None::<String>);
    let add = move || {
        primary_btn(
            "schedule-new",
            move || tr("schedule.add"),
            move || nav.busy(),
            move || match new_id("routine") {
                Ok(id) => adding.set(Some(id)),
                Err(err) => {
                    toast_error(say(err));
                }
            },
        )
    };
    page(
        "automation-panel",
        "nav.automation",
        when(move || has_any.get(), add),
        view()
            .app_class("gap-8")
            .child(list_or_empty(
                routines,
                move |(routine, bot)| routine_row(nav, routine, bot),
                move || crate::ui::surface::resting_empty("schedule.empty", add()),
            ))
            .child(dreaming(nav))
            .child(super::messaging::forwarding(nav.store))
            .child(super::messenger::access(nav.store))
            .child(task_form(nav, adding)),
    )
}

fn routine_row(nav: Nav, routine: Routine, bot: SharedString) -> impl IntoElement {
    let id = routine.id.to_string();
    let paused = routine.lifecycle == Lifecycle::Paused;
    let title = SharedString::from(routine.prompt.title().as_str().to_owned());
    let next = routine.next;
    let edit = |edit: Edit| {
        let id = id.clone();
        move || {
            nav.manage(Control::Routine {
                id: id.clone(),
                edit: edit.clone(),
            });
        }
    };
    let end = std::rc::Rc::new(edit(Edit::End));
    let toggle_pause = edit(if paused { Edit::Resume } else { Edit::Pause });
    let chat = id.clone();
    let asked = title.clone();
    let held = move || nav.busy();
    row()
        .test_id("routine-row")
        .child(icon_tile("calendar-clock"))
        .child(row_text(title, move || {
            let when = next.map_or_else(
                || tr("bots.paused"),
                |at| trf!("schedule.next", time = when_at(at)),
            );
            SharedString::from(format!("{bot} · {when}"))
        }))
        .child(quiet_btn(
            "routine-open",
            move || tr("action.open"),
            false,
            move || nav.open_chat(&chat),
        ))
        .child(row_menu(
            "routine-menu",
            move || tr("action.more"),
            vec![
                MenuAction::new(
                    "routine-pause",
                    if paused { "bots.resume" } else { "bots.pause" },
                    if paused { "play" } else { "pause" },
                    toggle_pause,
                )
                .disabled(held),
                MenuAction::new("routine-end", "action.remove", "trash-2", move || {
                    let end = end.clone();
                    confirm(
                        trf!("providers.removeAsk", name = &asked),
                        None,
                        tr("action.remove"),
                        move || end(),
                    );
                })
                .destructive()
                .disabled(held),
            ],
        ))
}

fn task_form(nav: Nav, adding: Signal<Option<String>>) -> impl IntoElement {
    let open = computed(move || adding.with(Option::is_some));
    // The board has it: the form has done its work.
    effect(move || {
        let id = adding.get();
        if id.is_some()
            && nav.board.with(|b| {
                b.automation
                    .routines
                    .iter()
                    .any(|r| Some(r.id.as_str()) == id.as_deref())
            })
        {
            adding.set(None);
        }
    });
    when(
        move || open.get(),
        move || {
            let time = signal(at(9, 0));
            let task = signal(SharedString::default());
            let (bots, first) = nav.board.with_untracked(|b| {
                let bots: Vec<_> = active_bots(b)
                    .map(|a| {
                        (
                            SharedString::from(a.id.clone()),
                            SharedString::from(a.name.clone()),
                        )
                    })
                    .collect();
                let shown = untracked(|| nav.active()).map(|a| SharedString::from(a.id));
                let first = shown
                    .filter(|id| bots.iter().any(|(b, _)| b == id))
                    .or_else(|| bots.first().map(|(id, _)| id.clone()))
                    .unwrap_or_default();
                (bots, first)
            });
            let bot = signal(first);
            held_dialog(
                "schedule-dialog",
                move || tr("schedule.add"),
                true,
                move || adding.set(None),
                ("schedule-create", move || tr("action.create")),
                move || {
                    nav.busy() || task.with(|t| t.trim().is_empty()) || bot.with(|b| b.is_empty())
                },
                move || {
                    let Some(id) = adding.get_untracked() else {
                        return;
                    };
                    match daily(time.get_untracked()) {
                        Ok(schedule) => nav.manage(Control::Schedule {
                            bot: bot.get_untracked().to_string(),
                            id,
                            prompt: task.get_untracked().trim().to_owned(),
                            hour: schedule.hour(),
                            minute: schedule.minute(),
                            zone: schedule.tz().to_string(),
                        }),
                        Err(err) => {
                            toast_error(say(&err));
                        }
                    }
                },
                view()
                    .app_class("gap-4")
                    .child(form_field(
                        "schedule.task",
                        text_area("schedule-prompt", "schedule.task", "schedule.example", task),
                    ))
                    .child(form_field(
                        "schedule.time",
                        time_input("schedule-time", "schedule.time", time),
                    ))
                    .child(form_field(
                        "schedule.bot",
                        choice_input("schedule-bot", "schedule.bot", bots, bot),
                    )),
            )
        },
    )
}

fn dreaming(nav: Nav) -> impl IntoElement {
    let bots = computed(move || {
        nav.board.with(|b| {
            active_bots(b)
                .map(|a| (a.id.clone(), a.name.clone(), night_of(b, &a.id)))
                .collect::<Vec<_>>()
        })
    });
    let none = computed(move || bots.with(Vec::is_empty));
    when(
        move || !none.get(),
        move || {
            view().test_id("settings-dreaming-form").child(section(
                "schedule.tidy",
                list_or_empty(
                    bots,
                    move |(id, name, night)| dream_row(nav, id, name, night),
                    view,
                ),
            ))
        },
    )
}

/// When a bot tidies up what it remembers: the hour and the minute, if it does.
pub(super) fn night_of(board: &Board, bot: &str) -> Option<(u32, u32)> {
    let dreams = &board.automation.dreams;
    let (_, dream) = dreams.iter().find(|(id, _)| id.as_str() == bot)?;
    let night = dream.schedule().filter(|_| dream.is_enabled())?;
    Some((night.hour() as u32, night.minute() as u32))
}

fn dream_row(nav: Nav, id: String, name: String, night: Option<(u32, u32)>) -> impl IntoElement {
    row()
        .child(face(SharedString::from(id.clone()), false))
        .child(row_text(SharedString::from(name), SharedString::default()))
        .child(tidy_controls(nav, id, night))
}

/// The switch of the nightly tidying, and its time while it is on.
pub(super) fn tidy_controls(nav: Nav, id: String, night: Option<(u32, u32)>) -> impl IntoElement {
    let now = night.map(|(hour, minute)| at(hour, minute));
    let time = signal(now.unwrap_or_else(|| at(3, 0)));
    let set = move |on: bool| {
        let night = if on {
            match daily(time.get_untracked()) {
                Ok(night) => Some(night),
                Err(err) => {
                    toast_error(say(&err));
                    return;
                }
            }
        } else {
            None
        };
        nav.manage(Control::Dream {
            bot: id.clone(),
            night,
        });
    };
    let again = set.clone();
    let on = now.is_some();
    view()
        .app_class("flex-row items-center gap-3")
        .child(when(
            move || now.is_some_and(|now| time.get() != now),
            move || {
                let again = again.clone();
                quiet_btn(
                    "reschedule-dream",
                    move || tr("action.save"),
                    move || nav.busy(),
                    move || again(true),
                )
            },
        ))
        .child(on.then(|| time_input("dream-time", "schedule.time", time).into_element()))
        .child(toggle(
            "settings-dreaming-switch",
            "schedule.tidy",
            on,
            move || nav.busy(),
            set,
        ))
}
