//! Code mode: what the coding agents in the user's terminals need of the user, the agents by
//! project, and the terminal of the one at hand.

use nsh_base::{Terminal, TerminalApi};
use nsh_core::{element::after_answer, prelude::*};
use nsh_design::{
    ButtonSize, ButtonVariant, CollapsibleOpen, CollapsibleTriggerLook, CommandItem, TabsValue,
    ToggleGroupValue, ToggleSize, button, collapsible, collapsible_trigger, sidebar_content,
    sidebar_group, sidebar_group_label, sidebar_header, sidebar_menu, tabs, tabs_list,
    tabs_trigger, toggle, toggle_group,
};
use std::time::Duration;
use tokio::sync::{mpsc, watch};

use super::nav::{Nav, sidebar_btn};
use super::terminals;
use crate::code::hc::{self, Input, Viewer};
use crate::code::install::{HcState, HcStore};
use crate::code::{Class, CodeState, CodeStore, Id, Link, Row, Session, last};
use crate::store::{DesktopTab, ThreadStatus};
use crate::tasks::DependencyError;
use crate::trf;
use crate::ui::{
    Line, StatusLook, bar, bar_title, caption, column, empty, heading, icon_btn, icon_tile,
    line_fold, line_row, nav_item, notice, open_btn, quiet_btn, search_row, section, section_with,
    status_glyph, terminal_colors, terminal_screen, thread_look, tr, waiting_count, when_at,
};

/// Between two tries to open a terminal that is there.
const RETRY: Duration = Duration::from_secs(1);

/// The least width of a project's name in the filter, in points, and the space between two.
const CHIP: f32 = 100.0;
const CHIP_GAP: f32 = 4.0;
/// A name starts where the names of the rows around it start.
const CHIP_CLASS: &str = "justify-start px-2";
/// How many lines of them there are.
const CHIP_LINES: usize = 3;

/// Whether the sessions of this computer can be shown: that takes `hc` alone.
pub fn sessions_ready(code: CodeStore) -> bool {
    code.read(|s| s.link == Link::Ready)
}

/// Whether tasks can be used: that takes GitHub too, as the Host found it.
pub fn tasks_ready(code: CodeStore) -> bool {
    sessions_ready(code) && code.lacks().is_none()
}

/// Boki or Code, over either sidebar.
pub fn mode_switch(nav: Nav, code: CodeStore) -> impl IntoElement {
    let shown = computed(move || {
        if nav.store.read(|s| s.desktop_tab) == DesktopTab::Code {
            "code"
        } else {
            "boki"
        }
    });
    let waiting = waiting(nav, code);
    nav.tasks.track_approvals(code);
    nav.tasks.track_waits(code);
    view().app_class("px-2 pb-1").child(
        tabs()
            .value(move || TabsValue::Controlled(Some(shown.get().into())))
            .on_value_change(move |mode: &SharedString| {
                code.switch(nav.store, mode.as_ref() == "code");
            })
            .child(
                tabs_list()
                    .app_class("w-full")
                    .accessibility_label(move || Some(tr("code.modes")))
                    .child(
                        tabs_trigger()
                            .test_id("mode-boki")
                            .value("boki")
                            .child(text(move || tr("code.boki"))),
                    )
                    .child(
                        tabs_trigger()
                            .test_id("mode-code")
                            .value("code")
                            .child(text(move || tr("code.code")))
                            .child(waiting_count(waiting)),
                    ),
            ),
    )
}

/// How many sessions and tasks wait for the user, see [`CodeStore::waiting`]. Where none can run,
/// none waits. While tasks are unknown the sessions count alone, but without one nobody can tell.
fn waiting(nav: Nav, code: CodeStore) -> Memo<Option<usize>> {
    let hc = use_context::<HcStore>();
    computed(move || {
        if tasks_ready(code) {
            return code.waiting().map(|n| n + nav.tasks.waiting());
        }
        if hc.is_some_and(|hc| hc.read(HcState::missing)) && !sessions_ready(code) {
            return Some(0);
        }
        code.waiting().filter(|sessions| *sessions > 0)
    })
}

fn status_word(status: Option<ThreadStatus>) -> SharedString {
    status.map_or_else(|| tr("code.unknown"), |status| thread_look(status).word())
}

/// The way to the Inbox, the projects to choose from, and the sessions.
pub fn sidebar(nav: Nav, code: CodeStore) -> impl IntoElement {
    when(
        move || sessions_ready(code),
        move || available_sidebar(nav, code),
    )
}

fn available_sidebar(nav: Nav, code: CodeStore) -> impl IntoElement {
    view()
        .flex_1()
        .child(
            sidebar_header()
                .child(
                    sidebar_menu()
                        .child(search_row("code-search", move || nav.searching.set(true)))
                        .child(nav_item(
                            "code-inbox",
                            "inbox",
                            move || tr("code.inbox"),
                            computed(move || code.selected().is_none() && !nav.tasks.open.get()),
                            waiting(nav, code),
                            move || {
                                nav.tasks.open.set(false);
                                code.to_inbox()
                            },
                        ))
                        .child(nav_item(
                            "code-board",
                            "square-kanban",
                            move || tr("code.board"),
                            computed(move || nav.tasks.open.get()),
                            computed(move || tasks_ready(code).then(|| nav.tasks.waiting())),
                            move || nav.tasks.show(code),
                        )),
                )
                .child(project_filter(nav, code)),
        )
        .child(session_list(code))
}

/// The name of a project with what its [`mark`] says, for search and for screen readers.
fn spoken(name: String, waits: bool) -> SharedString {
    if waits {
        trf!("code.waitsIn", project = name)
    } else {
        name.into()
    }
}

/// Stands by the name of a project whose sessions are out of sight while one waits for the user.
fn mark(waits: Memo<bool>) -> impl IntoElement {
    when(
        move || waits.get(),
        || status_glyph(|| StatusLook::ATTENTION),
    )
}

/// All projects or one of them, as many as there is room for; search finds the rest.
fn project_filter(nav: Nav, code: CodeStore) -> impl IntoElement {
    const ALL: &str = "all";
    // What a sidebar of the usual width leaves, until the layout tells.
    let width = signal(240.0_f32);
    let in_line =
        computed(move || (((width.get() + CHIP_GAP) / (CHIP + CHIP_GAP)) as usize).max(1));
    let chip = move || {
        let n = in_line.get() as f32;
        px(((width.get() - (n - 1.0) * CHIP_GAP) / n).floor())
    };
    let every = computed(move || {
        let mut every = code.read(CodeState::projects);
        // The one at hand stays, also without a session.
        if let Some(only) = code.project()
            && !every.contains(&only)
        {
            every.push(only);
        }
        every
    });
    let shown = computed(move || {
        let mut shown = every.get();
        let room = in_line.get() * CHIP_LINES - 1;
        if shown.len() > room {
            let rest = shown.split_off(room - 1);
            if let Some(only) = code.project()
                && rest.contains(&only)
            {
                shown.pop();
                shown.push(only);
            }
        }
        shown
    });
    let hidden = computed(move || {
        let mut rest = every.get();
        shown.with(|shown| rest.retain(|p| !shown.contains(p)));
        rest
    });
    let hidden_waits =
        computed(move || code.read(|s| hidden.with(|rest| rest.iter().any(|p| s.waits_in(p)))));
    let name = |words: Memo<SharedString>| {
        text(words).app_class("min-w-0 shrink text-xs font-medium text-foreground line-clamp-1")
    };
    when(
        move || every.with(|every| every.len() > 1) || code.project().is_some(),
        move || {
            toggle_group()
                .test_id("code-projects")
                .accessibility_label(move || Some(tr("code.projects")))
                .size(ToggleSize::Sm)
                .app_class("flex-wrap")
                .value(move || {
                    ToggleGroupValue::Controlled(vec![
                        code.project().map_or_else(|| ALL.into(), Into::into),
                    ])
                })
                // A second press on a project lets go of it.
                .on_value_change(move |chosen: &Vec<SharedString>| {
                    code.narrow(
                        chosen
                            .first()
                            .filter(|path| path.as_str() != ALL)
                            .map(ToString::to_string),
                    );
                })
                .on_layout(move |at: &nsh_core::geometry::Bounds<Points>| {
                    if at.size.width.0 > 0.0 {
                        width.set(at.size.width.0);
                    }
                })
                .child(
                    toggle()
                        .test_id("code-project-all")
                        .value(SharedString::from(ALL))
                        .app_class(CHIP_CLASS)
                        .w(chip)
                        .child(name(computed(|| tr("code.all")))),
                )
                .child(each(shown, String::clone, move |project, _| {
                    let path = project.get_untracked();
                    let (at, value) = (path.clone(), path.clone());
                    let waits = computed(move || code.read(|s| s.waits_in(&at)));
                    let called =
                        computed(move || SharedString::from(code.read(|s| s.project_name(&path))));
                    toggle()
                        .test_id("code-project")
                        .value(SharedString::from(value))
                        .app_class(CHIP_CLASS)
                        .accessibility_label(move || {
                            Some(spoken(called.get().to_string(), waits.get()))
                        })
                        .w(chip)
                        .child(name(called))
                        .child(mark(waits))
                }))
                .child(when(
                    move || hidden.with(|rest| !rest.is_empty()),
                    move || {
                        button()
                            .test_id("code-projects-more")
                            .variant(ButtonVariant::Ghost)
                            .size(ButtonSize::Sm)
                            .app_class(CHIP_CLASS)
                            .accessibility_label(move || {
                                let more = trf!("code.more", count = hidden.with(Vec::len));
                                Some(spoken(more.to_string(), hidden_waits.get()))
                            })
                            .w(chip)
                            .on_press(move |_: &()| nav.searching.set(true))
                            .child(name(computed(move || {
                                format!("+{}", hidden.with(Vec::len)).into()
                            })))
                            .child(mark(hidden_waits))
                    },
                ))
        },
    )
}

/// The sessions that wait for the user, and then the others by project.
fn session_list(code: CodeStore) -> impl IntoElement {
    let waiting = computed(move || {
        let mut waiting = code.of_class(Class::NeedsYou);
        waiting.extend(code.of_class(Class::Failed));
        waiting
    });
    let groups = computed(move || code.groups());
    sidebar_content()
        .test_id("code-sessions")
        .child(when(
            move || waiting.with(|w| !w.is_empty()),
            move || {
                sidebar_group()
                    .child(sidebar_group_label().text(move || Some(tr("status.needsYou"))))
                    .child(view().app_class("gap-0.5").child(each(
                        waiting,
                        |s: &Session| s.id.clone(),
                        move |session, _| {
                            session_row(code, computed(move || session.get()), move |s| {
                                Some(code.read(|all| all.project_name(&s.place.project)))
                            })
                        },
                    )))
            },
        ))
        .child(each(groups, String::clone, move |project, _| {
            project_group(code, project.get_untracked())
        }))
}

/// Puts `path` in the list, or takes it out.
fn flip(list: Signal<Vec<String>>, path: &str) {
    list.update(|list| {
        if let Some(at) = list.iter().position(|there| there == path) {
            list.remove(at);
        } else {
            list.push(path.to_owned());
        }
    });
}

/// The sessions of the project at `path` that do not wait, under its name, which folds them away.
fn project_group(code: CodeStore, path: String) -> impl IntoElement {
    let at = path.clone();
    let open = computed(move || code.folded.with(|folded| !folded.contains(&at)));
    let at = path.clone();
    let waits = computed(move || !open.get() && code.read(|s| s.waits_in(&at)));
    let at = path.clone();
    let name = computed(move || code.read(|s| s.project_name(&at)));
    let at = path.clone();
    let rows = computed(move || code.read(|s| s.rows(&at)));
    sidebar_group().child(
        collapsible()
            .open(move || CollapsibleOpen::Controlled(open.get()))
            .trigger(
                view().app_class("h-8 justify-center px-1").child(
                    collapsible_trigger()
                        .test_id("code-group")
                        .look(CollapsibleTriggerLook::Heading)
                        .accessibility_label(move || Some(spoken(name.get(), waits.get())))
                        .open(move || CollapsibleOpen::Controlled(open.get()))
                        .on_open_change(move |_: &bool| flip(code.folded, &path))
                        .app_class("max-w-full")
                        .child(text(move || SharedString::from(name.get())).app_class(
                            "min-w-0 shrink text-xs font-medium text-muted-foreground line-clamp-1",
                        ))
                        .child(mark(waits)),
                ),
            )
            .child(
                view()
                    .app_class("gap-0.5")
                    .child(each(rows, Row::key, move |row, _| {
                        let sessions = computed(move || row.with(|row| row.sessions.clone()));
                        match row.with_untracked(|row| row.copy.clone()) {
                            Some(copy) => copy_row(code, copy, sessions).into_element(),
                            None => {
                                let session = computed(move || sessions.with(|all| all[0].clone()));
                                session_row(code, session, |s| {
                                    s.place.copy.as_ref().map(|copy| last(copy, 1))
                                })
                                .into_element()
                            }
                        }
                    })),
            ),
    )
}

/// How a session shows in a list. `more` ends its second line.
fn session_line(
    code: CodeStore,
    session: Memo<Session>,
    more: impl Fn(&Session) -> Option<String> + 'static,
) -> Line {
    let status = computed(move || session.with(|s| code.status(s)));
    Line {
        title: computed(move || session.with(|s| s.name().to_owned().into())),
        detail: computed(move || {
            let word = status_word(status.get());
            session.with(|s| {
                let more = more(s).map_or_else(String::new, |more| format!(" · {more}"));
                format!("{} · {word}{more}", s.agent).into()
            })
        }),
        look: computed(move || thread_look(status.get().unwrap_or(ThreadStatus::Idle))),
        unread: computed(move || status.get() == Some(ThreadStatus::ReadyForReview)),
        selected: computed(move || session.with(|s| code.is_selected(s))),
    }
}

/// One session; `place` says where it works, unless what stands around it does.
fn session_row(
    code: CodeStore,
    session: Memo<Session>,
    place: impl Fn(&Session) -> Option<String> + 'static,
) -> impl IntoElement {
    let line = session_line(code, session, place);
    line_row("code-session", line, false, view(), view(), move || {
        code.choose(session.with_untracked(|s| s.id.clone()));
    })
}

/// The sessions that share the worktree at `path`, one row until it is opened.
fn copy_row(code: CodeStore, path: String, inside: Memo<Vec<Session>>) -> impl IntoElement {
    let status = computed(move || inside.with(|all| code.status_of_all(all)));
    let name = SharedString::from(last(&path, 1));
    let at = path.clone();
    let open = computed(move || code.open.with(|open| open.contains(&at)));
    let line = Line {
        title: computed(move || name.clone()),
        detail: computed(move || {
            let count = trf!("code.agents", count = inside.with(Vec::len));
            format!("{count} · {}", status_word(status.get())).into()
        }),
        look: computed(move || thread_look(status.get().unwrap_or(ThreadStatus::Idle))),
        unread: computed(move || status.get() == Some(ThreadStatus::ReadyForReview)),
        // While it is closed it stands for the one at hand.
        selected: computed(move || {
            !open.get() && inside.with(|all| all.iter().any(|s| code.is_selected(s)))
        }),
    };
    collapsible()
        .open(move || CollapsibleOpen::Controlled(open.get()))
        .trigger(line_fold("code-copy", line, open, view(), move || {
            flip(code.open, &path);
        }))
        .child(view().app_class("gap-0.5 pt-0.5 pl-4").child(each(
            inside,
            |s: &Session| s.id.clone(),
            move |session, _| session_row(code, computed(move || session.get()), |_| None),
        )))
}

/// The line of the Inbox that the user comes back to.
#[derive(Clone)]
struct CameFrom {
    id: Option<Id>,
    line: ElementRef,
}

/// What needs the user, then what they can look at, then what goes on without them. Opening a
/// terminal gives it the size of this window, so this shows until the user picks one.
fn inbox(nav: Nav, code: CodeStore) -> impl IntoElement {
    let [asks, failed, unknown, results, working] = [
        Class::NeedsYou,
        Class::Failed,
        Class::Unknown,
        Class::Result,
        Class::Working,
    ]
    .map(|class| computed(move || code.of_class(class)));
    let tasks = computed(move || tasks_ready(code));
    let elsewhere = computed(move || {
        let tasks = if tasks.get() {
            nav.tasks.waiting_elsewhere(code.project())
        } else {
            0
        };
        code.waiting_elsewhere() + tasks
    });
    let task_waits = computed(move || tasks.get() && nav.tasks.waiting_in_filter(code.project()));
    let task_problems = computed(move || tasks.get() && nav.tasks.has_problems(code.project()));
    let going_on = move || trf!("code.progress", count = working.with(Vec::len));
    let from = CameFrom {
        id: code.back_from(),
        line: element_ref(),
    };
    let line = from.line;
    // The line is not on screen before this frame ends. The search keeps the keyboard when a
    // connection returns under it.
    request_animation_frame(move |_| {
        if !nav.searching.get_untracked() {
            line.focus();
        }
    });
    let page = element_ref();
    let shown = stored(code.project());
    effect(move || {
        let project = code.project();
        if shown.replace(project.clone()) != project {
            page.scroll_to(Point::default(), false);
        }
    });
    scroll()
        .element_ref(&page)
        .test_id("code-inbox-page")
        .content_offset(code.scrolled.get())
        .on_scroll(move |at: &ScrollEvent| {
            code.scrolled.replace(at.offset);
        })
        .app_class("flex-1")
        .child(
            column("gap-8 py-8")
                .child(when(
                    move || {
                        [asks, failed, unknown]
                            .iter()
                            .all(|s| s.with(Vec::is_empty))
                            && !task_waits.get()
                            && !task_problems.get()
                    },
                    move || {
                        view()
                            .test_id("code-clear")
                            .app_class("gap-1")
                            .child(heading(move || {
                                match (project_at_hand(code), tasks.get()) {
                                    (Some(project), true) => {
                                        trf!("code.clearIn", project = project)
                                    }
                                    (Some(project), false) => {
                                        trf!("code.clearSessionsIn", project = project)
                                    }
                                    (None, true) => tr("code.clear"),
                                    (None, false) => tr("code.clearSessions"),
                                }
                            }))
                            .child(caption(going_on))
                    },
                ))
                .child(when(
                    move || task_waits.get() || asks.with(|all| !all.is_empty()),
                    {
                        let from = from.clone();
                        move || {
                            section(
                                "status.needsYou",
                                view()
                                    .app_class("gap-0.5")
                                    .child(when(
                                        move || task_waits.get(),
                                        move || {
                                            view()
                                                .app_class("-mx-2")
                                                .child(nav.tasks.inbox_rows(code))
                                        },
                                    ))
                                    .child(when(move || asks.with(|all| !all.is_empty()), {
                                        let from = from.clone();
                                        move || inbox_rows(code, asks, from.clone())
                                    })),
                            )
                        }
                    },
                ))
                .child(when(
                    move || task_problems.get(),
                    move || nav.tasks.problem_rows(code),
                ))
                .child(inbox_section(code, "status.failed", failed, &from))
                .child(when(move || unknown.with(|all| !all.is_empty()), {
                    let from = from.clone();
                    move || {
                        let count = caption(move || {
                            trf!("code.unknownCount", count = unknown.with(Vec::len))
                        });
                        section_with(
                            "code.unknown",
                            count,
                            inbox_rows(code, unknown, from.clone()),
                        )
                    }
                }))
                .child(when(
                    move || elsewhere.get() > 0,
                    move || {
                        notice(
                            "code-elsewhere",
                            "inbox",
                            false,
                            move || trf!("code.elsewhere", count = elsewhere.get()),
                            quiet_btn(
                                "code-show-all",
                                move || tr("code.showAll"),
                                false,
                                move || code.narrow(None),
                            ),
                        )
                    },
                ))
                .child(inbox_section(code, "code.results", results, &from))
                .child(when(
                    move || working.with(|all| !all.is_empty()),
                    move || {
                        collapsible()
                            .open(move || CollapsibleOpen::Controlled(code.progress.get()))
                            .trigger(view().app_class("-ml-2.5 pb-2").child(open_btn(
                                "code-progress",
                                going_on,
                                going_on,
                                computed(move || code.progress.get()),
                                move |open| code.progress.set(open),
                            )))
                            .child(inbox_rows(code, working, from.clone()))
                    },
                )),
        )
}

/// The name of the project that the lists are narrowed to.
fn project_at_hand(code: CodeStore) -> Option<String> {
    let project = code.project()?;
    Some(code.read(|s| s.project_name(&project)))
}

fn inbox_section(
    code: CodeStore,
    title: &'static str,
    sessions: Memo<Vec<Session>>,
    from: &CameFrom,
) -> impl IntoElement {
    let from = from.clone();
    when(
        move || sessions.with(|all| !all.is_empty()),
        move || section(title, inbox_rows(code, sessions, from.clone())),
    )
}

/// One line for each session. To list one is not to look at it.
fn inbox_rows(code: CodeStore, sessions: Memo<Vec<Session>>, from: CameFrom) -> impl IntoElement {
    view().app_class("-mx-2 gap-0.5").child(each(
        sessions,
        |s: &Session| s.id.clone(),
        move |session, _| {
            let id = session.with_untracked(|s| s.id.clone());
            let session = computed(move || session.get());
            let line = session_line(code, session, move |s| {
                let project = code.read(|all| all.project_name(&s.place.project));
                Some(if s.since == 0 {
                    project
                } else {
                    format!(
                        "{project} · {}",
                        trf!("code.since", time = when_at(s.since))
                    )
                })
            });
            let came_from = from.id.as_ref() == Some(&id);
            let row = line_row(
                "code-inbox-row",
                line,
                false,
                icon_tile("square-terminal"),
                view(),
                move || code.choose(id.clone()),
            );
            if came_from {
                row.element_ref(&from.line)
            } else {
                row
            }
        },
    ))
}

/// The Inbox, the projects and the sessions as search lists them.
pub fn search_items(code: CodeStore) -> Vec<CommandItem> {
    if !sessions_ready(code) {
        return vec![];
    }
    code.read(|s| {
        let mut items = vec![CommandItem::new("inbox/", tr("code.inbox")).group(tr("code.code"))];
        items.push(CommandItem::new("tasks/", tr("code.board")).group(tr("code.code")));
        items.extend(s.projects().into_iter().map(|path| {
            let label = spoken(s.project_name(&path), s.waits_in(&path));
            CommandItem::new(format!("project/{path}"), label).group(tr("code.projects"))
        }));
        items.extend(s.sessions.iter().map(|session| {
            let project = s.project_name(&session.place.project);
            CommandItem::new(
                format!("session/{}", session.id.address),
                format!("{} · {project}", session.name()),
            )
            .group(tr("code.sessions"))
            .keywords([session.agent.clone()])
        }));
        items
    })
}

/// Opens what search found under `kind`, when it is one of [`search_items`].
pub fn open_found(nav: Nav, code: CodeStore, kind: &str, id: &str) -> bool {
    if !sessions_ready(code) {
        return false;
    }
    match kind {
        "task" => {
            nav.tasks.open_found_task(code, id.to_owned());
            return true;
        }
        "tasks" => nav.tasks.show(code),
        "inbox" => code.to_inbox(),
        "project" => code.to_project(id.to_owned()),
        "session" => {
            let found = code.read(|s| {
                let mut all = s.sessions.iter();
                all.find(|s| s.id.address == id).map(|s| s.id.clone())
            });
            if let Some(id) = found {
                code.choose(id);
            }
        }
        _ => return false,
    }
    if kind != "tasks" {
        nav.tasks.open.set(false);
    }
    nav.store.set_desktop_tab(DesktopTab::Code);
    true
}

#[derive(Clone, PartialEq)]
enum Shown {
    /// No agent runs.
    Nothing,
    Inbox,
    Ended,
    Terminal(Id),
}

/// What stands between the user and the page.
#[derive(Clone, Copy, PartialEq)]
enum Gate {
    Checking,
    /// No core can be used, as [`Link`] says.
    Core(Link),
    /// GitHub is not ready.
    Lacks(DependencyError),
    Open,
}

pub fn code_page(nav: Nav, code: CodeStore) -> impl IntoElement {
    use DependencyError::{Checking, CoreMissing, CoreOutdated, CoreUnavailable};
    let gate = computed(move || {
        let board = nav.tasks.open.get();
        let gate = match code.read(|s| s.link) {
            Link::Connecting => Gate::Checking,
            Link::Ready if !board => Gate::Open,
            Link::Ready => match code.lacks() {
                None => Gate::Open,
                // The list has hc already, and the Host looks again.
                Some(Checking | CoreMissing | CoreUnavailable | CoreOutdated) => Gate::Checking,
                Some(error) => Gate::Lacks(error),
            },
            link => Gate::Core(link),
        };
        (gate, board)
    });
    let back = move || {
        nav.tasks.open.set(false);
        code.to_inbox();
    };
    dynamic(move || {
        let (gate, board) = gate.get();
        untracked(move || {
            let content = match gate {
                Gate::Open if board => {
                    nav.tasks.arrive();
                    return super::tasks::page(nav, code).into_element();
                }
                Gate::Open => return sessions_page(nav, code).into_element(),
                Gate::Checking => terminals::working().into_element(),
                Gate::Core(link) => terminals::unusable(code, link).into_element(),
                Gate::Lacks(error) => {
                    terminals::blocked(tr(error.key()), None, terminals::retry(code)).into_element()
                }
            };
            nav.tasks.recover_active(code);
            view()
                .test_id("code-unavailable")
                .flex_1()
                .child(
                    bar()
                        .child(sidebar_btn(nav))
                        .child(when(
                            move || board || code.selected().is_some(),
                            move || icon_btn("code-back", "arrow-left", "code.back", false, back),
                        ))
                        .child(bar_title(move || {
                            tr(if board { "code.board" } else { "code.code" })
                        })),
                )
                .child(
                    view()
                        .app_class("flex-1 items-center justify-center px-8 gap-4")
                        .child(content)
                        .child(last_confirmed(code))
                        .child(nav.tasks.safe_stop())
                        .child(nav.tasks.safe_review_stop())
                        .child(nav.tasks.safe_pause()),
                )
                .into_element()
        })
    })
}

pub(super) fn last_confirmed(code: CodeStore) -> impl IntoElement {
    when(
        move || code.last_confirmed().is_some(),
        move || {
            caption(move || {
                code.last_confirmed()
                    .map_or_else(SharedString::default, |ms| {
                        trf!("code.lastConfirmed", time = when_at(ms))
                    })
            })
        },
    )
}

fn sessions_page(nav: Nav, code: CodeStore) -> impl IntoElement {
    let session = computed(move || {
        let id = code.selected()?;
        code.read(|s| s.session(&id).cloned())
    });
    let shown = computed(move || match code.selected() {
        Some(id) if session.with(Option::is_some) => Shown::Terminal(id),
        Some(_) => Shown::Ended,
        None if code.read(|s| !s.sessions.is_empty())
            || (tasks_ready(code) && nav.tasks.waiting() > 0) =>
        {
            Shown::Inbox
        }
        None => Shown::Nothing,
    });
    let middle = |content: AnyElement| {
        view()
            .app_class("flex-1 items-center justify-center p-4")
            .child(content)
            .into_element()
    };
    let back = move || code.to_inbox();
    view()
        .test_id("code-page")
        .flex_1()
        .child(
            bar()
                .child(sidebar_btn(nav))
                .child(when(
                    move || code.selected().is_some(),
                    move || icon_btn("code-back", "arrow-left", "code.back", false, back),
                ))
                .child(bar_title(move || {
                    if code.selected().is_none() {
                        let inbox = tr("code.inbox");
                        return project_at_hand(code)
                            .map_or(inbox.clone(), |p| format!("{inbox} · {p}").into());
                    }
                    session.with(|s| {
                        s.as_ref()
                            .map_or_else(|| tr("code.code"), |s| s.name().to_owned().into())
                    })
                }))
                .child(when(
                    move || session.with(Option::is_some) && tasks_ready(code),
                    move || {
                        icon_btn(
                            "task-from-session",
                            "list-checks",
                            "code.fromSession",
                            false,
                            move || {
                                if let Some(s) = session.get_untracked() {
                                    nav.tasks.compose(
                                        code,
                                        s.name().to_owned(),
                                        String::new(),
                                        None,
                                    );
                                }
                            },
                        )
                    },
                ))
                .child(when(
                    move || session.with(Option::is_some),
                    move || {
                        caption(move || {
                            session.with(|s| {
                                s.as_ref().map_or_else(SharedString::default, |s| {
                                    format!("{} · {}", s.agent, status_word(code.status(s))).into()
                                })
                            })
                        })
                    },
                )),
        )
        .child(dynamic(move || {
            let shown = shown.get();
            untracked(move || match shown {
                Shown::Nothing => {
                    middle(empty("square-terminal", "code.nothing", view()).into_element())
                }
                Shown::Inbox => inbox(nav, code).into_element(),
                Shown::Ended => {
                    let back = quiet_btn("code-to-inbox", move || tr("code.back"), false, back);
                    middle(empty("square-terminal", "code.ended", back).into_element())
                }
                Shown::Terminal(id) => session_terminal(code, session, id).into_element(),
            })
        }))
}

/// The terminal of `id`, open for as long as it shows.
fn session_terminal(code: CodeStore, session: Memo<Option<Session>>, id: Id) -> impl IntoElement {
    let screen = component_ref::<Terminal>();
    let input = stored(None::<mpsc::UnboundedSender<Input>>);
    let send = move |next: Input| {
        input.with(|to| {
            // What is typed while the connection is away goes nowhere, and the page says so.
            if let Some(to) = to {
                let _ = to.send(next);
            }
        });
    };
    let lost = signal(false);
    let (tell_size, mut size) = watch::channel(None::<(u16, u16)>);
    let (tell_result, mut result) = watch::channel(None);
    effect({
        let id = id.clone();
        move || {
            let wanted = session
                .get()
                .filter(|s| s.id == id && Class::of(s.status) == Class::Result)
                .map(|s| s.since);
            tell_result.send_if_modified(|before| {
                let changed = *before != wanted;
                *before = wanted;
                changed
            });
        }
    });

    spawn(async move {
        let mut again = false;
        loop {
            // The first layout gives the size. Any other would resize a terminal that the user may
            // have open elsewhere.
            let Ok(cells) = size.wait_for(Option::is_some).await.map(|size| *size) else {
                return;
            };
            let (cols, rows) = cells.expect("waited for");
            let Some((socket, core)) = code.running(&id).await else {
                return;
            };
            let [foreground, background] = untracked(terminal_colors);
            let viewer = Viewer {
                cols,
                rows,
                foreground,
                background,
                again,
            };
            let mut asked_for = *result.borrow_and_update();
            let opened =
                background_attach(socket.clone(), core.clone(), id.clone(), viewer.clone()).await;
            if let (Some(mut stream), Some(api)) = (opened, screen.api::<TerminalApi>()) {
                api.reset();
                if !again {
                    api.focus();
                }
                let now = *size.borrow_and_update();
                if let Some((cols, rows)) = now.filter(|now| *now != (cols, rows)) {
                    let _ = stream.input.send(Input::Size(cols, rows));
                }
                let mut first_paint = true;
                input.replace(Some(stream.input.clone()));
                lost.set(false);
                loop {
                    tokio::select! {
                        changed = result.changed() => {
                            if changed.is_err() {
                                return;
                            }
                            let Some(version) = *result.borrow_and_update() else {
                                continue;
                            };
                            if asked_for.is_some_and(|asked| asked >= version)
                                || stream.result_at_attach.is_some_and(|shown| shown >= version)
                                || !code.still_viewing(&id, &core)
                            {
                                continue;
                            }
                            asked_for = Some(version);

                            // The live stream has no version on its DATA frames. Request a
                            // fresh screen of the selected terminal, without taking its size.
                            let (cols, rows) = (*size.borrow_and_update()).unwrap_or((cols, rows));
                            let resumed = Viewer { cols, rows, again: true, ..viewer.clone() };
                            let refreshed = background_attach(
                                socket.clone(), core.clone(), id.clone(), resumed,
                            ).await;
                            if let Some(next) = refreshed.filter(|next| {
                                next.result_at_attach == Some(version)
                                    && *result.borrow() == Some(version)
                                    && code.still_viewing(&id, &core)
                            }) {
                                api.reset();
                                first_paint = true;
                                input.replace(Some(next.input.clone()));
                                if let Some((cols, rows)) = (*size.borrow_and_update())
                                    .filter(|now| *now != (cols, rows))
                                {
                                    let _ = next.input.send(Input::Size(cols, rows));
                                }
                                stream = next;
                            }
                        }
                        received = stream.output.recv() => {
                            let Some(mut bytes) = received else {
                                break;
                            };
                            // hc sends the attach paint as the first DATA frame on this
                            // channel. Keep it separate even when live bytes are queued.
                            let paint = std::mem::take(&mut first_paint);
                            if !paint {
                                while let Ok(more) = stream.output.try_recv() {
                                    bytes.extend(more);
                                }
                            }
                            api.write_bytes(&bytes);
                            let count = u32::try_from(bytes.len()).expect("no more than the credit");
                            let _ = stream.input.send(Input::Drawn(count));

                            if paint
                                && let Some(version) = stream.result_at_attach
                                && !api.text().trim().is_empty()
                            {
                                let (id, core) = (id.clone(), core.clone());
                                let (rendered, drawing) = tokio::sync::oneshot::channel();
                                after_answer(move || {
                                    if screen.api::<TerminalApi>()
                                        .is_some_and(|api| !api.text().trim().is_empty())
                                    {
                                        code.saw_result(&id, &core, version);
                                    }
                                    let _ = rendered.send(());
                                });
                                // Live bytes must not replace this paint before the view renders it.
                                let _ = drawing.await;
                            }
                        }
                    }
                }
                input.replace(None);
                again = true;
            }
            lost.set(true);
            tokio::time::sleep(RETRY).await;
        }
    });

    view()
        .app_class("min-h-0 flex-1 gap-3 px-3 pb-3")
        .child(when(
            move || lost.get(),
            || {
                notice(
                    "code-lost",
                    "loader-circle",
                    false,
                    || tr("code.lost"),
                    view(),
                )
            },
        ))
        .child(terminal_screen(
            &screen,
            move || {
                session.with(|s| {
                    s.as_ref()
                        .map(|s| s.name().to_owned())
                        .unwrap_or_default()
                        .into()
                })
            },
            move |typed| send(Input::Typed(typed.as_bytes().to_vec())),
            move |answer| send(Input::Automatic(answer)),
            move |cols, rows| {
                tell_size.send_replace(Some((cols, rows)));
                send(Input::Size(cols, rows));
            },
        ))
}

async fn background_attach(
    socket: std::path::PathBuf,
    core: String,
    id: Id,
    viewer: Viewer,
) -> Option<hc::Stream> {
    background(async move { hc::attach(&socket, &core, &id, &viewer).await.ok() })
        .await
        .ok()
        .flatten()
}
