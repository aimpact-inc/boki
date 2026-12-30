//! The tasks in the Inbox of Code whose state nobody knows or that have failed.

use std::time::Duration;

use nsh_core::prelude::*;

use super::{Desk, ask};
use crate::board::CodeWait;
use crate::code::CodeStore;
use crate::desktop::code::tasks_ready;
use crate::managed::Waiting;
use crate::store::DesktopTab;
use crate::ui::{Line, StatusLook, icon_tile, line_row, section, tr};

const LOOK_EVERY: Duration = Duration::from_secs(30);
impl Desk {
    /// Looks for as long as the Inbox is there, and once when tasks can be read.
    pub(in crate::desktop) fn track_waits(self, code: CodeStore) {
        let ready = computed(move || tasks_ready(code));
        let shown = computed(move || {
            self.store.read(|s| s.desktop_tab) == DesktopTab::Code
                && !self.open.get()
                && code.selected().is_none()
        });
        let looks = stored(0u64);
        effect(move || {
            let (ready, shown) = (ready.get(), shown.get());
            let look = looks.get() + 1;
            looks.replace(look);
            if !ready {
                self.waits.set(vec![]);
                return;
            }
            self.owner.run(|| {
                spawn(async move {
                    loop {
                        let now = ask(|answer| self.store.waiting_code_tasks(answer)).await;
                        if looks.get() != look {
                            return;
                        }
                        // What it knew stays while nobody can tell.
                        if let Ok(now) = now {
                            self.waits.set(now);
                        }
                        if !shown {
                            return;
                        }
                        tokio::time::sleep(LOOK_EVERY).await;
                        if looks.get() != look {
                            return;
                        }
                    }
                })
            });
        });
    }

    fn problems_in(self, project: Option<&str>) -> Vec<Waiting> {
        let is_there = |it: &&Waiting| project.is_none_or(|only| it.root == only);
        self.waits
            .with(|all| all.iter().filter(is_there).cloned().collect())
    }

    pub(super) fn problem_count(self, project: Option<&str>) -> usize {
        self.problems_in(project).len()
    }

    /// Nothing when there are none.
    pub(in crate::desktop) fn problem_rows(self, code: CodeStore) -> impl IntoElement {
        let problems = computed(move || self.problems_in(code.project().as_deref()));
        dynamic(move || {
            let all = problems.get();
            if all.is_empty() {
                return view().into_element();
            }
            let rows = all.into_iter().map(|it| self.problem_row(code, it));
            section(
                "code.taskProblems",
                view()
                    .app_class("-mx-2 gap-0.5")
                    .children(rows.collect::<Vec<_>>()),
            )
            .into_element()
        })
    }

    fn problem_row(self, code: CodeStore, it: Waiting) -> impl IntoElement {
        let why = tr(match it.why {
            CodeWait::StateUnknown => "code.unknown",
            _ => "code.taskFailed",
        });
        let project = code.read(|s| s.project_name(&it.root));
        let detail = SharedString::from(format!("{why} · {project}"));
        let (title, task) = (SharedString::from(it.task.brief.title.clone()), it.task);
        let line = Line {
            title: computed(move || title.clone()),
            detail: computed(move || detail.clone()),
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
