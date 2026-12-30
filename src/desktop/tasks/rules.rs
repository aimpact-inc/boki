//! What a project asks of every change, set by the user at this computer.

use nsh_core::prelude::*;

use super::{Desk, Screen, ask, automatic, controls, field};
use crate::tasks::{
    Check, Project, ReviewProfile, Reviews, Rules, StoredRules, Task, TaskAction, TaskError,
};
use crate::trf;
use crate::ui::{
    caption, choice_input, form_field, icon_btn, notice, panel, primary_btn, quiet_btn, say,
    section, section_with, text_area, text_input, toggle, tr,
};

const MINUTE_S: u64 = 60;
const DAY_MS: u64 = 24 * 60 * 60 * 1000;
const NONE: &str = "none";

#[derive(Clone, Copy)]
pub(super) struct Form {
    /// None: they are still being read.
    pub revision: Signal<Option<u64>>,
    checks: Signal<Vec<Line>>,
    /// How many, [`NONE`], or nothing chosen yet.
    reviews: Signal<SharedString>,
    other_model: Signal<bool>,
    carry: Signal<bool>,
    profiles: [Signal<SharedString>; 5],
    saved: Signal<Vec<ReviewProfile>>,
    local_delivery: Signal<SharedString>,
    pull_requests: Signal<SharedString>,
    high_risk_paths: Signal<SharedString>,
    incremental_review: Signal<bool>,
    ground: Signal<SharedString>,
    /// Days, or [`NONE`].
    valid: Signal<SharedString>,
    /// The task to go back to.
    pub from: Signal<Option<Task>>,
}

/// One check as it is typed.
#[derive(Clone, Copy, PartialEq)]
struct Line {
    name: Signal<SharedString>,
    command: Signal<SharedString>,
    minutes: Signal<SharedString>,
}

impl Line {
    fn new(check: &Check) -> Self {
        let minutes = check.limit_s.div_ceil(MINUTE_S).to_string();
        Self {
            name: signal(check.name.clone().into()),
            command: signal(check.command.clone().into()),
            minutes: signal(minutes.into()),
        }
    }

    /// None: it can't be saved like this.
    fn read(self) -> Option<Check> {
        let minutes: u64 = self.minutes.with(|it| it.trim().parse().ok())?;
        let check = Check {
            name: self.name.get().trim().to_owned(),
            command: self.command.get().trim().to_owned(),
            limit_s: minutes.checked_mul(MINUTE_S)?,
        };
        (minutes > 0 && !check.name.is_empty() && !check.command.is_empty()).then_some(check)
    }
}

impl Form {
    pub fn new() -> Self {
        Self {
            revision: signal(None),
            checks: signal(vec![]),
            reviews: field(),
            other_model: signal(false),
            carry: signal(false),
            profiles: std::array::from_fn(|_| field()),
            saved: signal(vec![]),
            local_delivery: field(),
            pull_requests: field(),
            high_risk_paths: field(),
            incremental_review: signal(false),
            ground: field(),
            valid: signal(NONE.into()),
            from: signal(None),
        }
    }

    fn seat_count(self) -> usize {
        let count = self.reviews.get().parse::<usize>().unwrap_or_default();
        if self.high_risk_paths.get().trim().is_empty() {
            count
        } else {
            count.max(2)
        }
    }

    fn show(self, stored: StoredRules) {
        let revision = stored.revision();
        let rules = stored.get().cloned().unwrap_or_default();
        self.checks
            .set(rules.checks.iter().map(Line::new).collect());
        let (reviews, other_model, ground) = match &rules.reviews {
            None => (String::new(), false, ""),
            Some(Reviews::Waived { ground }) => (NONE.to_owned(), false, ground.as_str()),
            Some(Reviews::Needed { count, other_model }) => (count.to_string(), *other_model, ""),
        };
        self.reviews.set(reviews.into());
        self.other_model.set(other_model);
        self.carry.set(rules.carry_reviews);
        self.saved.set(rules.review_profiles.clone());
        for (index, field) in self.profiles.iter().enumerate() {
            field.set(
                rules
                    .review_profiles
                    .get(index)
                    .map(|profile| profile.hash.clone())
                    .unwrap_or_default()
                    .into(),
            );
        }
        self.local_delivery
            .set(rules.local_delivery.join("\n").into());
        self.pull_requests
            .set(rules.pull_requests.join("\n").into());
        self.high_risk_paths
            .set(rules.high_risk_paths.join("\n").into());
        self.incremental_review.set(rules.incremental_review);
        self.ground.set(ground.to_owned().into());
        let days = rules.valid_ms.map(|ms| ms.div_ceil(DAY_MS).to_string());
        self.valid.set(days.unwrap_or_else(|| NONE.into()).into());
        self.revision.set(Some(revision));
    }

    /// None: something in it is missing.
    fn read(self, d: Desk) -> Option<Rules> {
        let checks: Option<Vec<_>> = self.checks.get().into_iter().map(Line::read).collect();
        let reviews = self.reviews.get();
        let reviews = if reviews.is_empty() {
            None
        } else if reviews == NONE {
            let ground = self.ground.get().trim().to_owned();
            Some(Reviews::Waived {
                ground: (!ground.is_empty()).then_some(ground)?,
            })
        } else {
            Some(Reviews::Needed {
                count: reviews.parse().ok()?,
                other_model: self.other_model.get(),
            })
        };
        let lines = |input: Signal<SharedString>| {
            input.with(|content| {
                content
                    .lines()
                    .filter(|line| !line.is_empty())
                    .map(str::to_owned)
                    .collect()
            })
        };
        let mut review_profiles = vec![];
        if matches!(
            reviews,
            Some(Reviews::Needed {
                other_model: true,
                ..
            })
        ) {
            for field in &self.profiles[..self.seat_count()] {
                let hash = field.get();
                let profile = d.store.read(|s| {
                    s.providers
                        .iter()
                        .find(|p| p.enabled && p.profile_hash == hash)
                        .map(|p| ReviewProfile {
                            name: p.name.to_string(),
                            hash: p.profile_hash.to_string(),
                        })
                })?;
                if review_profiles.contains(&profile) {
                    return None;
                }
                review_profiles.push(profile);
            }
        }
        Some(Rules {
            checks: checks?,
            carry_reviews: self.carry.get() && matches!(reviews, Some(Reviews::Needed { .. })),
            reviews,
            review_profiles,
            local_delivery: lines(self.local_delivery),
            pull_requests: lines(self.pull_requests),
            high_risk_paths: lines(self.high_risk_paths),
            valid_ms: self
                .valid
                .get()
                .parse::<u64>()
                .ok()
                .map(|days| days * DAY_MS),
            incremental_review: self.incremental_review.get(),
            revision: self.revision.get()?,
        })
    }
}

impl Desk {
    /// Opens the rules of a project, from the board or from a task.
    pub(super) fn rules_of(self, project: Project) {
        let from = self.screen.with_untracked(|screen| match screen {
            Screen::Detail(task) => Some((**task).clone()),
            _ => None,
        });
        let id = project.id.clone();
        self.rules.from.set(from);
        self.rules.revision.set(None);
        self.go(Screen::Rules(Box::new(project)));
        let generation = self.generation.get();
        self.owner.run(|| {
            spawn(async move {
                let rules = ask(|answer| self.store.project_rules(id, answer)).await;
                if self.generation.get() != generation {
                    return;
                }
                match rules {
                    Ok(StoredRules::Newer) => {
                        let newer = TaskError::NeedsNewerBoki.to_string();
                        self.failure.set(Some(say(&newer)));
                    }
                    Ok(rules) => self.owner.run(|| self.rules.show(rules)),
                    Err(error) => self.failure.set(Some(error)),
                }
            })
        });
    }
}

pub(super) fn page(d: Desk, project: Project) -> impl IntoElement {
    let form = d.rules;
    let name = super::project_name(&project);
    let automatic = automatic::switch(d, project.clone());
    let starts = automatic::starts(d, project.clone());
    let chief = automatic::chief(d, project.clone());
    let id = project.id;
    let add = move || {
        let check = Check {
            name: String::new(),
            command: String::new(),
            limit_s: 10 * MINUTE_S,
        };
        d.owner
            .run(|| form.checks.update(|all| all.push(Line::new(&check))));
    };
    view()
        .app_class("gap-5")
        .child(caption(name))
        .child(when(
            move || form.revision.with(Option::is_some),
            move || {
                let id = id.clone();
                view()
                    .test_id("project-rules")
                    .app_class("gap-5")
                    .child(section_with(
                        "code.checks",
                        quiet_btn("rules-add", move || tr("rules.add"), d.pending, add),
                        view()
                            .app_class("gap-3")
                            .child(notice(
                                "rules-rights",
                                "circle-alert",
                                true,
                                move || tr("rules.rights"),
                                view(),
                            ))
                            .child(dynamic(move || {
                                let lines = form.checks.get().into_iter().enumerate();
                                let lines =
                                    lines.map(|(at, line)| check(d, at, line).into_element());
                                view()
                                    .app_class("gap-3")
                                    .children(lines.collect::<Vec<_>>())
                            })),
                    ))
                    .child(section("rules.reviews", reviews(d, form)))
                    .child(section(
                        "rules.delivery",
                        panel("rules-delivery-panel")
                            .child(form_field(
                                "rules.allowedBranches",
                                text_area(
                                    "rules-local-delivery",
                                    "rules.allowedBranches",
                                    "rules.allowedBranchesHint",
                                    form.local_delivery,
                                )
                                .auto_correct(false),
                            ))
                            .child(caption(move || tr("rules.deliveryHint"))),
                    ))
                    .child(section(
                        "rules.pulls",
                        panel("rules-pulls-panel")
                            .child(form_field(
                                "rules.pullBranches",
                                text_area(
                                    "rules-pull-requests",
                                    "rules.pullBranches",
                                    "rules.allowedBranchesHint",
                                    form.pull_requests,
                                )
                                .auto_correct(false),
                            ))
                            .child(caption(move || tr("rules.pullsHint"))),
                    ))
                    .child(section(
                        "rules.highRiskPaths",
                        panel("rules-risk-panel")
                            .child(
                                text_area(
                                    "rules-high-risk-paths",
                                    "rules.highRiskPaths",
                                    "rules.highRiskPathsHint",
                                    form.high_risk_paths,
                                )
                                .auto_correct(false),
                            )
                            .child(caption(move || tr("rules.highRiskHint"))),
                    ))
                    .child(section(
                        "rules.valid",
                        panel("rules-valid-panel").child(choice_input(
                            "rules-valid",
                            "rules.valid",
                            [
                                (NONE, "rules.validAlways"),
                                ("1", "rules.valid1"),
                                ("7", "rules.valid7"),
                                ("30", "rules.valid30"),
                            ]
                            .map(|(id, word)| (id.into(), tr(word)))
                            .into(),
                            form.valid,
                        )),
                    ))
                    .child(controls().child(primary_btn(
                        "rules-save",
                        move || tr("action.save"),
                        move || d.pending.get() || form.read(d).is_none(),
                        move || {
                            if let Some(rules) = untracked(|| form.read(d)) {
                                d.submit(TaskAction::Rules {
                                    project: id.clone(),
                                    revision: rules.revision,
                                    rules,
                                });
                            }
                        },
                    )))
            },
        ))
        .child(automatic)
        .child(starts)
        .child(chief)
}

fn check(d: Desk, at: usize, line: Line) -> impl IntoElement {
    panel("rules-check")
        .child(
            view()
                .app_class("flex-row items-end gap-3")
                .child(view().app_class("min-w-0 flex-1").child(form_field(
                    "rules.name",
                    text_input(
                        "rules-name",
                        "rules.name",
                        "rules.nameHint",
                        false,
                        line.name,
                    ),
                )))
                .child(view().app_class("w-32").child(form_field(
                    "rules.minutes",
                    text_input("rules-minutes", "rules.minutes", "", true, line.minutes),
                )))
                .child(icon_btn(
                    "rules-remove",
                    "trash-2",
                    "action.remove",
                    d.pending,
                    move || {
                        d.rules.checks.update(|all| {
                            all.remove(at);
                        });
                    },
                )),
        )
        .child(form_field(
            "rules.command",
            text_area(
                "rules-command",
                "rules.command",
                "rules.commandHint",
                line.command,
            )
            .auto_correct(false),
        ))
}

fn switch(
    id: &'static str,
    word: &'static str,
    hint: &'static str,
    on: Signal<bool>,
) -> impl IntoElement {
    view()
        .app_class("gap-1.5")
        .child(
            view()
                .app_class("flex-row items-center justify-between gap-3")
                .child(crate::ui::label(move || tr(word)))
                .child(toggle(id, word, on, false, move |now| on.set(now))),
        )
        .child(caption(move || tr(hint)))
}

/// The services that can take work now, by the hash of their profile.
pub(super) fn services(d: Desk) -> Vec<(SharedString, SharedString)> {
    d.store.read(|s| {
        s.providers
            .iter()
            .filter(|p| p.enabled && p.key_state != crate::store::ProviderKeyState::Missing)
            .map(|p| {
                (
                    p.profile_hash.clone(),
                    SharedString::from(format!("{} · {}", p.name, p.model)),
                )
            })
            .collect()
    })
}

fn reviewer_profiles(d: Desk, form: Form) -> impl IntoElement {
    const IDS: [&str; 5] = [
        "review-profile-1",
        "review-profile-2",
        "review-profile-3",
        "review-profile-4",
        "review-profile-5",
    ];
    dynamic(move || {
        let choices = services(d);
        let mut panel = view().app_class("gap-2");
        for (index, id) in IDS.iter().enumerate().take(form.seat_count()) {
            let field = form.profiles[index];
            let mut options = vec![(SharedString::default(), tr("rules.chooseReviewer"))];
            options.extend(choices.iter().cloned());
            let current = field.get();
            if !current.is_empty() && !choices.iter().any(|(name, _)| *name == current) {
                let name = form.saved.with(|profiles| {
                    profiles
                        .iter()
                        .find(|p| p.hash == current.as_str())
                        .map(|p| p.name.clone())
                });
                let title = match name {
                    Some(name) => trf!("rules.missingProfile", name = name),
                    None => tr("rules.chooseReviewer"),
                };
                options.push((current, title));
            }
            let number = index + 1;
            panel = panel
                .child(crate::ui::label(move || {
                    trf!("rules.reviewSeat", number = number)
                }))
                .child(choice_input(id, "rules.reviewProfile", options, field));
        }
        panel.child(caption(move || tr("rules.reviewProfileHint")))
    })
}

fn reviews(d: Desk, form: Form) -> impl IntoElement {
    let mut choices = vec![
        (SharedString::default(), tr("rules.reviewsUnset")),
        (NONE.into(), tr("rules.reviewsNone")),
    ];
    choices.extend((1..=5).map(|count: usize| {
        let words = trf!("rules.reviewsCount", count = count);
        (count.to_string().into(), words)
    }));
    let is_needed = computed(move || form.reviews.with(|it| it.parse::<u8>().is_ok()));
    let is_waived = computed(move || form.reviews.with(|it| it == NONE));
    panel("rules-reviews-panel")
        .child(choice_input(
            "rules-reviews",
            "rules.reviews",
            choices,
            form.reviews,
        ))
        .child(when(
            move || is_needed.get(),
            move || {
                view()
                    .app_class("gap-4")
                    .child(switch(
                        "rules-other-model",
                        "rules.otherModel",
                        "rules.otherModelHint",
                        form.other_model,
                    ))
                    .child(when(
                        move || form.other_model.get(),
                        move || reviewer_profiles(d, form),
                    ))
                    .child(switch(
                        "rules-incremental-review",
                        "rules.incrementalReview",
                        "rules.incrementalReviewHint",
                        form.incremental_review,
                    ))
                    .child(switch(
                        "rules-carry",
                        "rules.carry",
                        "rules.carryHint",
                        form.carry,
                    ))
            },
        ))
        .child(when(
            move || is_waived.get(),
            move || {
                form_field(
                    "rules.ground",
                    text_area(
                        "rules-ground",
                        "rules.ground",
                        "rules.groundHint",
                        form.ground,
                    ),
                )
            },
        ))
}
