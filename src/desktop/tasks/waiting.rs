//! The tasks in the Inbox of Code whose state nobody knows or that have failed. Those that the same
//! limit of a service has stopped share a row.

use std::time::Duration;

use nsh_core::prelude::*;
use nsh_core::time::unix_ms;
use nsh_design::{CollapsibleOpen, collapsible};

use super::{Desk, ask};
use crate::board::CodeWait;
use crate::code::CodeStore;
use crate::desktop::code::tasks_ready;
use crate::managed::{Limit, Waiting};
use crate::trf;
use crate::ui::{Line, StatusLook, icon_tile, line_fold, line_row, section, tr, when_at};

const LOOK_EVERY: Duration = Duration::from_secs(30);

impl Desk {
    /// Looks every now and then, and at once when the user comes back from the tasks.
    pub(in crate::desktop) fn track_waits(self, code: CodeStore) {
        let ready = computed(move || tasks_ready(code).then(|| code.identity()));
        effect(move || {
            let identity = ready.get();
            self.open.get();
            self.board.with(|_| ());
            // What another account or core has says nothing here.
            if self.waits.with_untracked(|it| it.0) != identity {
                self.waits.set((identity, vec![]));
            }
            if identity.is_none() {
                return;
            }
            spawn(async move {
                loop {
                    self.looked_at.set(unix_ms() as u64);
                    // What it knew stays while nobody can tell.
                    if let Ok(now) = ask(|answer| self.store.waiting_code_tasks(answer)).await {
                        self.waits.set((identity, now));
                    }
                    tokio::time::sleep(LOOK_EVERY).await;
                }
            });
        });
    }

    /// Those that the same limit has stopped are one, whatever projects they are of.
    fn problems(self) -> Vec<Vec<Waiting>> {
        // A run that has begun again since the last look asks here already.
        let asks = self.waiting_tasks();
        let mut all: Vec<Vec<Waiting>> = vec![];
        self.waits.with(|(_, waits)| {
            for it in waits.iter().filter(|it| !asks.contains_key(&it.task.id)) {
                let same = all
                    .iter_mut()
                    .find(|those| it.limit.is_some() && those[0].limit == it.limit);
                match same {
                    Some(those) => those.push(it.clone()),
                    None => all.push(vec![it.clone()]),
                }
            }
        });
        all
    }

    fn problems_in(self, project: Option<&str>) -> Vec<Vec<Waiting>> {
        let mut all = self.problems();
        for those in &mut all {
            those.retain(|it| project.is_none_or(|only| it.root == only));
        }
        all.retain(|those| !those.is_empty());
        all
    }

    pub(super) fn problem_count(self, project: Option<&str>) -> usize {
        self.problems_in(project).len()
    }

    /// Without those that are in this project too.
    pub(super) fn problems_elsewhere(self, project: Option<&str>) -> usize {
        self.problems().len() - self.problem_count(project)
    }

    /// Nothing when there are none.
    pub(in crate::desktop) fn problem_rows(self, code: CodeStore) -> impl IntoElement {
        let problems = computed(move || self.problems_in(code.project().as_deref()));
        dynamic(move || {
            let all = problems.get();
            if all.is_empty() {
                return view().into_element();
            }
            let rows =
                all.into_iter()
                    .map(|mut those| match (those.len(), those[0].limit.clone()) {
                        (2.., Some(limit)) => self.limit_row(code, limit, those).into_element(),
                        _ => self
                            .problem_row(code, those.remove(0), false)
                            .into_element(),
                    });
            section(
                "code.taskProblems",
                view()
                    .app_class("-mx-2 gap-0.5")
                    .children(rows.collect::<Vec<_>>()),
            )
            .into_element()
        })
    }

    /// The tasks that one limit has stopped, one row until it is opened.
    fn limit_row(self, code: CodeStore, limit: Limit, those: Vec<Waiting>) -> impl IntoElement {
        let title = trf!("code.limitOf", service = limit.service.name.clone());
        let (count, resets_at) = (those.len(), limit.resets_at);
        let tasks: Vec<_> = those.iter().map(|it| it.task.id.clone()).collect();
        let of_this = tasks.clone();
        let open = computed(move || {
            self.unfolded
                .with(|all| of_this.iter().any(|it| all.contains(it)))
        });
        let line = Line {
            title: computed(move || title.clone()),
            detail: computed(move || {
                let count = trf!("code.limitTasks", count = count);
                format!("{count} · {}", self.resets(resets_at)).into()
            }),
            look: computed(|| StatusLook::ATTENTION),
            unread: computed(|| false),
            selected: computed(|| false),
        };
        let rows = those
            .into_iter()
            .map(|it| self.problem_row(code, it, true))
            .collect::<Vec<_>>();
        collapsible()
            .open(move || CollapsibleOpen::Controlled(open.get()))
            .trigger(line_fold(
                "code-task-limit",
                line,
                open,
                icon_tile("gauge"),
                move || {
                    let is_open = open.get_untracked();
                    self.unfolded.update(|all| {
                        for task in &tasks {
                            if is_open {
                                all.remove(task);
                            } else {
                                all.insert(task.clone());
                            }
                        }
                    });
                },
            ))
            .child(view().app_class("gap-0.5 pt-0.5 pl-4").children(rows))
    }

    fn resets(self, at: u64) -> SharedString {
        if at <= self.looked_at.get() {
            trf!("quota.hasReset", time = when_at(at))
        } else {
            trf!("quota.resets", time = when_at(at))
        }
    }

    /// `is_told`: what stands around it says why.
    fn problem_row(self, code: CodeStore, it: Waiting, is_told: bool) -> impl IntoElement {
        let project = SharedString::from(code.read(|s| s.project_name(&it.root)));
        let (why, limit) = (it.why, it.limit.filter(|_| !is_told));
        let detail = computed(move || match (&limit, why) {
            _ if is_told => project.clone(),
            (Some(limit), _) => {
                let resets = self.resets(limit.resets_at);
                format!("{} · {resets} · {project}", tr("quota.usedUp")).into()
            }
            (None, CodeWait::StateUnknown) => format!("{} · {project}", tr("code.unknown")).into(),
            (None, _) => format!("{} · {project}", tr("code.taskFailed")).into(),
        });
        let (title, task) = (SharedString::from(it.task.brief.title.clone()), it.task);
        let line = Line {
            title: computed(move || title.clone()),
            detail,
            look: computed(|| StatusLook::ATTENTION),
            unread: computed(|| false),
            selected: computed(|| false),
        };
        line_row(
            "code-task-problem",
            line,
            false,
            icon_tile("square-kanban"),
            view(),
            move || {
                if self.can_open_task(code) {
                    code.to_inbox();
                    self.open.set(true);
                    self.look_at(task.clone());
                }
            },
        )
    }
}
