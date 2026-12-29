//! Code mode: the coding agents that run in the user's terminals, by project, and the terminal of
//! the one at hand.

use nsh_base::{Terminal, TerminalApi};
use nsh_core::prelude::*;
use nsh_design::{
    ButtonVariant, CollapsibleOpen, TabsValue, collapsible, sidebar_content, sidebar_group,
    sidebar_group_label, spinner, tabs, tabs_list, tabs_trigger,
};
use std::time::Duration;
use tokio::sync::{mpsc, watch};

use super::nav::{Nav, sidebar_btn};
use crate::code::hc::{self, Input, Viewer};
use crate::code::{CodeStore, Link, Row, Session, last};
use crate::store::{DesktopTab, ThreadStatus};
use crate::trf;
use crate::ui::{
    Line, bar, bar_title, btn, caption, empty, line_fold, line_row, notice, terminal_colors,
    terminal_screen, thread_look, tr, waiting_count,
};

/// Between two tries to open a terminal that is there.
const RETRY: Duration = Duration::from_secs(1);

/// Boki or Code, over either sidebar.
pub fn mode_switch(nav: Nav, code: CodeStore) -> impl IntoElement {
    let shown = computed(move || {
        if nav.store.read(|s| s.desktop_tab) == DesktopTab::Code {
            "code"
        } else {
            "boki"
        }
    });
    let waiting = computed(move || code.waiting());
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

fn status_word(status: Option<ThreadStatus>) -> SharedString {
    status.map_or_else(|| tr("code.unknown"), |status| thread_look(status).word())
}

/// The sessions that wait for the user, and then the others by project.
pub fn session_list(code: CodeStore) -> impl IntoElement {
    let waiting = computed(move || code.read(|s| s.waiting()));
    let projects = computed(move || code.read(|s| s.projects()));
    sidebar_content()
        .test_id("code-sessions")
        .child(when(
            move || waiting.with(|w| !w.is_empty()),
            move || {
                let rows = each(
                    waiting,
                    |s: &Session| s.address.clone(),
                    move |session, _| {
                        session_row(code, computed(move || session.get()), move |s| {
                            Some(code.read(|all| all.project_name(&s.place.project)))
                        })
                    },
                );
                group(move || tr("status.needsYou"), rows)
            },
        ))
        .child(each(projects, String::clone, move |project, _| {
            let path = project.get_untracked();
            let named = path.clone();
            let rows = computed(move || code.read(|s| s.rows(&path)));
            group(
                move || code.read(|s| s.project_name(&named)).into(),
                each(rows, Row::key, move |row, _| {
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
                }),
            )
        }))
}

fn group(name: impl Fn() -> SharedString + 'static, rows: impl IntoElement) -> impl IntoElement {
    sidebar_group()
        .child(sidebar_group_label().text(move || Some(name())))
        .child(view().app_class("gap-0.5").child(rows))
}

/// One session; `place` says where it works, unless what stands around it does.
fn session_row(
    code: CodeStore,
    session: Memo<Session>,
    place: impl Fn(&Session) -> Option<String> + 'static,
) -> impl IntoElement {
    let status = computed(move || session.with(|s| code.status(s)));
    let line = Line {
        title: computed(move || session.with(|s| s.name().to_owned().into())),
        detail: computed(move || {
            let word = status_word(status.get());
            session.with(|s| {
                let place = place(s).map_or_else(String::new, |place| format!(" · {place}"));
                format!("{} · {word}{place}", s.agent).into()
            })
        }),
        look: computed(move || thread_look(status.get().unwrap_or(ThreadStatus::Idle))),
        unread: computed(move || status.get() == Some(ThreadStatus::ReadyForReview)),
        selected: computed(move || {
            session.with(|s| code.selected.with(|at| at.as_ref() == Some(&s.address)))
        }),
    };
    line_row("code-session", line, false, view(), view(), move || {
        code.selected
            .set(Some(session.with_untracked(|s| s.address.clone())));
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
            !open.get()
                && code.selected.with(|at| {
                    inside.with(|all| all.iter().any(|s| at.as_ref() == Some(&s.address)))
                })
        }),
    };
    collapsible()
        .open(move || CollapsibleOpen::Controlled(open.get()))
        .trigger(line_fold("code-copy", line, open, move || {
            code.open.update(|open| {
                if let Some(at) = open.iter().position(|open| *open == path) {
                    open.remove(at);
                } else {
                    open.push(path.clone());
                }
            });
        }))
        .child(view().app_class("gap-0.5 pt-0.5 pl-4").child(each(
            inside,
            |s: &Session| s.address.clone(),
            move |session, _| session_row(code, computed(move || session.get()), |_| None),
        )))
}

#[derive(Clone, PartialEq)]
enum Shown {
    Connecting,
    Down,
    Outdated,
    /// No agent runs.
    Nothing,
    /// Nothing is chosen. Opening a terminal gives it the size of this window, so Boki never picks
    /// one by itself.
    Choose,
    Ended,
    Terminal(String),
}

pub fn code_page(nav: Nav, code: CodeStore) -> impl IntoElement {
    let session = computed(move || {
        let address = code.selected.get()?;
        code.read(|s| s.session(&address).cloned())
    });
    effect(move || {
        if let Some(session) = session.get() {
            untracked(|| code.look_at(&session));
        }
    });
    let shown = computed(move || {
        let (link, any) = code.read(|s| (s.link, !s.sessions.is_empty()));
        match (link, code.selected.get()) {
            (Link::Connecting, _) => Shown::Connecting,
            (Link::Down, _) => Shown::Down,
            (Link::Outdated, _) => Shown::Outdated,
            (Link::Ready, Some(address)) if session.with(Option::is_some) => {
                Shown::Terminal(address)
            }
            (Link::Ready, Some(_)) => Shown::Ended,
            (Link::Ready, None) if any => Shown::Choose,
            (Link::Ready, None) => Shown::Nothing,
        }
    });
    let middle = |content: AnyElement| {
        view()
            .app_class("flex-1 items-center justify-center p-4")
            .child(content)
            .into_element()
    };
    let retry = move || {
        btn(
            "code-retry",
            move || tr("action.retry"),
            ButtonVariant::Outline,
            false,
            move || code.try_again(),
        )
    };
    view()
        .test_id("code-page")
        .flex_1()
        .child(
            bar()
                .child(sidebar_btn(nav))
                .child(bar_title(move || {
                    session.with(|s| {
                        s.as_ref()
                            .map_or_else(|| tr("code.code"), |s| s.name().to_owned().into())
                    })
                }))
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
                Shown::Connecting => middle(spinner().into_element()),
                Shown::Down => {
                    middle(empty("square-terminal", "code.down", retry()).into_element())
                }
                Shown::Outdated => {
                    middle(empty("square-terminal", "code.outdated", retry()).into_element())
                }
                Shown::Nothing => {
                    middle(empty("square-terminal", "code.nothing", view()).into_element())
                }
                Shown::Choose => {
                    middle(empty("square-terminal", "code.choose", view()).into_element())
                }
                Shown::Ended => {
                    middle(empty("square-terminal", "code.ended", view()).into_element())
                }
                Shown::Terminal(address) => session_terminal(code, session, address).into_element(),
            })
        }))
}

/// The terminal at `address`, open for as long as it shows.
fn session_terminal(
    code: CodeStore,
    session: Memo<Option<Session>>,
    address: String,
) -> impl IntoElement {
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

    spawn(async move {
        let mut again = false;
        loop {
            // The first layout gives the size. Any other would resize a terminal that the user may
            // have open elsewhere.
            let Ok(cells) = size.wait_for(Option::is_some).await.map(|size| *size) else {
                return;
            };
            let (cols, rows) = cells.expect("waited for");
            let Some(socket) = code.running(&address).await else {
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
            let at = address.clone();
            let opened = background_attach(socket, at, viewer).await;
            if let (Some(mut stream), Some(api)) = (opened, screen.api::<TerminalApi>()) {
                if again {
                    api.reset();
                } else {
                    api.focus();
                }
                let now = *size.borrow_and_update();
                if let Some((cols, rows)) = now.filter(|now| *now != (cols, rows)) {
                    let _ = stream.input.send(Input::Size(cols, rows));
                }
                input.replace(Some(stream.input.clone()));
                lost.set(false);
                while let Some(mut bytes) = stream.output.recv().await {
                    while let Ok(more) = stream.output.try_recv() {
                        bytes.extend(more);
                    }
                    api.write_bytes(&bytes);
                    let count = u32::try_from(bytes.len()).expect("no more than the credit");
                    let _ = stream.input.send(Input::Drawn(count));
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
    address: String,
    viewer: Viewer,
) -> Option<hc::Stream> {
    background(async move { hc::attach(&socket, &address, &viewer).await.ok() })
        .await
        .ok()
        .flatten()
}
