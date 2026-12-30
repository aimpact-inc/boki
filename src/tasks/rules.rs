//! What a project asks of every change. Only the user at this computer sets it, with
//! [`super::TaskAction::Rules`]: a file of the repository could be written by an agent.

use std::collections::BTreeSet;

use byok_store::runs::RowCheck;
use serde::{Deserialize, Serialize};

use super::evidence::{Record, Repository, digest};
use super::verdict::{CheckRule, Delivered, Facts, Policy, Reviews};
use super::{Project, Task, TaskError, names_a_check, text};

pub(super) const RULES: &str = "boki.project_policy";
pub(super) const PROJECTS: &str = "boki.project";

pub(super) const NO_RULES: &str = "Set the rules of this project first.";

const CHECKS_MAX: usize = 20;
const COMMAND_MAX: usize = 4_000;
const REVIEWS_MAX: u8 = 5;
/// A day.
const LIMIT_MAX: u64 = 24 * 60 * 60;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rules {
    pub checks: Vec<Check>,
    /// None: the user hasn't said, so nothing can be accepted.
    pub reviews: Option<Reviews>,
    /// See [`Policy::carry_reviews`].
    pub carry_reviews: bool,
    /// How long a pass is good for. None: for as long as nothing else changes.
    pub valid_ms: Option<u64>,
    /// What a change of them has to name. 0: there are none yet.
    #[serde(skip)]
    pub revision: u64,
}

/// What is stored of the rules of a project.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StoredRules {
    /// The user hasn't set any.
    None,
    Rules(Rules),
    /// This Boki can't read them. The user can set new ones in their place, and has to name the
    /// revision.
    Older {
        revision: u64,
    },
    /// They stay as they are.
    Newer,
}

impl StoredRules {
    pub fn get(&self) -> Option<&Rules> {
        match self {
            Self::Rules(rules) => Some(rules),
            _ => None,
        }
    }

    /// 0: there is nothing that a change could name.
    pub fn revision(&self) -> u64 {
        match self {
            Self::Rules(rules) => rules.revision,
            Self::Older { revision } => *revision,
            Self::None | Self::Newer => 0,
        }
    }
}

/// A command that says with its exit code whether a version is good.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Check {
    pub name: String,
    /// For `bash -e`, in the main folder of a fresh copy: the first command that fails ends it.
    pub command: String,
    pub limit_s: u64,
}

impl Check {
    /// Kept for good with each result, so it is spelled out. The first word tells how it is run.
    pub fn definition(&self) -> String {
        digest(&("bash-e-in-fresh-copy-1", &self.command, self.limit_s))
    }
}

impl Rules {
    pub(super) fn checked(mut self) -> Result<Self, TaskError> {
        let refused = |why| Err(TaskError::Refused(why));
        let mut names = BTreeSet::new();
        for check in &mut self.checks {
            check.name = check.name.trim().to_owned();
            check.command = check.command.trim().to_owned();
            if check.name.is_empty() || check.command.is_empty() {
                return refused("Give each check a name and a command.");
            }
            if !names_a_check(&check.name) {
                return refused("Make the name of the check shorter.");
            }
            if check.command.chars().count() > COMMAND_MAX || check.command.contains('\0') {
                return refused("Make the command shorter.");
            }
            if !(1..=LIMIT_MAX).contains(&check.limit_s) {
                return refused("Give the check a time limit of up to one day.");
            }
            if !names.insert(check.name.to_lowercase()) {
                return refused("Two checks have the same name.");
            }
        }
        if self.checks.len() > CHECKS_MAX {
            return refused("Set fewer checks.");
        }
        match &mut self.reviews {
            Some(Reviews::Needed { count, .. }) if !(1..=REVIEWS_MAX).contains(count) => {
                return refused("Choose from one to five reviews, or give a reason for none.");
            }
            Some(Reviews::Waived { ground }) => {
                *ground = text(ground)?;
                if ground.is_empty() {
                    return refused("Write why this project needs no review.");
                }
            }
            _ => {}
        }
        if self.valid_ms == Some(0) {
            return refused("Choose how long a result counts.");
        }
        Ok(self)
    }

    pub fn policy(&self) -> Policy {
        let rule = |check: &Check| CheckRule {
            check: check.name.clone(),
            definition: check.definition(),
        };
        Policy {
            checks: self.checks.iter().map(rule).collect(),
            reviews: self.reviews.clone(),
            carry_reviews: self.carry_reviews,
            valid_ms: self.valid_ms,
            unclear: vec![],
        }
    }
}

/// All stored rows that a verdict about a task comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Basis {
    pub task: Task,
    pub project: Project,
    pub rules: StoredRules,
    pub record: Record,
}

impl Basis {
    /// `tip` is where the delivery branch is now, see [`Facts::tip`].
    pub fn facts(&self, tip: Option<String>, now: u64) -> Result<Facts, TaskError> {
        let binding = self.project.binding.as_ref();
        let binding = binding.ok_or(TaskError::BindingChanged)?;
        Ok(Facts {
            task: self.task.clone(),
            policy: self.rules.get().map(Rules::policy),
            repository: Repository {
                host: binding.host.clone(),
                id: binding.repository_id,
            },
            tip,
            delivered: Delivered::No,
            now,
        })
    }

    /// For the commit of whoever acts on the verdict, such as a delivery. It fails when the record,
    /// the task, the rules or the project have changed since. The record must not be empty.
    pub fn checks(&self) -> Result<Vec<RowCheck>, TaskError> {
        let rules = match &self.rules {
            StoredRules::Rules(rules) => rules,
            StoredRules::Newer => return Err(TaskError::NeedsNewerBoki),
            StoredRules::None | StoredRules::Older { .. } => {
                return Err(TaskError::Refused(NO_RULES));
            }
        };
        let mut checks = Vec::from(self.record.checks(&self.task));
        for (area, revision) in [(RULES, rules.revision), (PROJECTS, self.project.revision)] {
            checks.push(RowCheck {
                area: area.into(),
                key: self.project.id.clone(),
                revision,
            });
        }
        Ok(checks)
    }
}
