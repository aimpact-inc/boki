//! Reviewers of a version. Each is an identity of Boki that made nothing, and gets text alone: the
//! input is made and kept before anybody is asked, and the same for all who are asked together.
//!
//! At most two read in parallel. None is told what another one said.

mod answer;
mod call;
mod input;

use std::os::unix::fs::DirBuilderExt as _;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use byok_platform::directory::Directory;
use byok_store::runs::{Place, RunStore as _, write_rows};
use futures_util::future::join_all;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;

use self::call::Reply;
use self::input::Input;
use super::controller::{Controller, blocking, error};
use super::judge::now;
use super::{REVIEWER, ReviewHandle, ReviewRecovery, Reviewing, UnkeptReview, checkout};
use crate::board::sha256_hex;
use crate::bridge::{PersonalHostBridge, write_private_atomic};
use crate::rows::{json_change, keys};
use crate::tasks::{
    Agent, By, Evidence, Fact, HostStep, Missing, Opinion, RECORD_FULL, Record, Seat, Stage, Step,
    TaskError, Verdict, Worth, decide,
};

pub(crate) use self::call::Model;

const AREA: &str = "boki.review_run";
const OPEN: &str = "open";
const FORMAT: u32 = 1;
const INPUTS: &str = "review-input";
const ANSWERS: &str = "review-answer";
const WORK: &str = "review-work";
const NOT_KEPT: &str = "Boki could not keep this answer.";
const END_WITHIN: Duration = Duration::from_secs(40);

/// Stored before anybody is asked, so that a crash can't lose it or ask twice.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Asked {
    format: u32,
    /// Its seat in the round, and the request that reports what came of it.
    seat: String,
    task: String,
    candidate: String,
    reviewer: String,
    covers: String,
    limits: Vec<String>,
    at: u64,
    /// The name of the file with what it reads.
    input: String,
    /// From here on the model may have got it.
    begun: bool,
    unkept: Option<Unkept>,
    #[serde(skip)]
    version: Option<u64>,
}

/// It came to an end, and the record did not take that.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Unkept {
    why: String,
    limits: Vec<String>,
}

pub(super) struct Reviews {
    now: Arc<Mutex<Option<Now>>>,
    closed: AtomicBool,
}

struct Now {
    task: String,
    batch: uuid::Uuid,
    /// All that this process will bring to an end.
    seats: Vec<String>,
    working: Option<Reviewing>,
    stop: Arc<watch::Sender<bool>>,
}

/// The one place for reviewers.
struct Turn(Arc<Mutex<Option<Now>>>);

impl Drop for Turn {
    fn drop(&mut self) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }
}

impl Reviews {
    pub fn new() -> Self {
        Self {
            now: Arc::default(),
            closed: AtomicBool::new(false),
        }
    }

    fn with<T>(&self, read: impl FnOnce(&mut Option<Now>) -> T) -> T {
        read(&mut self.now.lock().unwrap_or_else(PoisonError::into_inner))
    }

    fn enter(&self, task: &str) -> Option<(Turn, watch::Receiver<bool>)> {
        self.with(|now| {
            if now.is_some() || self.closed.load(Ordering::SeqCst) {
                return None;
            }
            let (stop, stopped) = watch::channel(false);
            *now = Some(Now {
                task: task.to_owned(),
                batch: uuid::Uuid::new_v4(),
                seats: vec![],
                working: None,
                stop: Arc::new(stop),
            });
            Some((Turn(self.now.clone()), stopped))
        })
    }

    /// A Stop from an offline window must compare and cancel under the same lock.
    fn recovery(&self, action: ReviewRecovery) -> Result<Option<ReviewHandle>, TaskError> {
        self.with(|now| {
            let Some(now) = now.as_ref().filter(|now| !*now.stop.borrow()) else {
                return Ok(None);
            };
            let current = ReviewHandle {
                task: now.task.clone(),
                batch: now.batch,
            };
            match action {
                ReviewRecovery::Current => Ok(Some(current)),
                ReviewRecovery::Stop(seen) if seen == current => {
                    now.stop.send_replace(true);
                    Ok(None)
                }
                ReviewRecovery::Stop(_) => Err(TaskError::Stale),
            }
        })
    }

    pub fn reviewing(&self, task: &str) -> Option<Reviewing> {
        self.with(|now| now.as_ref().filter(|it| it.task == task)?.working.clone())
    }

    pub fn held(&self, task: &str) -> Vec<String> {
        self.with(|now| {
            let now = now.as_ref().filter(|it| it.task == task);
            now.map_or(vec![], |it| it.seats.clone())
        })
    }

    fn works_on(&self, seat: &str) -> bool {
        self.with(|now| {
            now.as_ref()
                .is_some_and(|it| it.seats.iter().any(|s| s == seat))
        })
    }

    /// Whether there was any of this task. None: of any.
    fn stop(&self, task: Option<&str>) -> bool {
        self.with(|now| {
            let now = now.as_ref();
            let now = now.filter(|now| task.is_none_or(|task| now.task == task));
            now.map(|now| now.stop.send_replace(true)).is_some()
        })
    }
}

/// So many as are still missing. One who ended without an answer can be asked again.
fn reviewers(record: &Record, verdict: &Verdict) -> Vec<(usize, String)> {
    let mut busy: Vec<&str> = vec![];
    let mut wanted = 0;
    for missing in &verdict.missing {
        match missing {
            Missing::OpenReview(seat) => busy.push(&seat.reviewer),
            Missing::Reviews { needed, .. } => wanted = usize::from(*needed),
            _ => {}
        }
    }
    let judged = record.evidence().zip(&verdict.evidence);
    busy.extend(judged.filter_map(
        |((_, evidence), judged)| match (&evidence.by, judged.worth) {
            (By::Agent(agent), Worth::Counts)
                if Some(&evidence.candidate) == verdict.candidate.as_ref().map(|it| &it.id) =>
            {
                Some(agent.id.as_str())
            }
            _ => None,
        },
    ));
    let free = (1..)
        .map(|number| format!("{REVIEWER}{number}"))
        .enumerate();
    let free = free.filter(|(_, id)| !busy.contains(&id.as_str()));
    free.take(wanted.saturating_sub(busy.len())).collect()
}

impl Controller {
    pub(crate) fn review_recovery(
        &self,
        action: ReviewRecovery,
    ) -> Result<Option<ReviewHandle>, TaskError> {
        self.reviews.recovery(action)
    }

    /// Asks everybody who is missing. Returns once that is on record.
    pub(super) async fn ask_reviews(
        self: &Arc<Self>,
        host: &PersonalHostBridge,
        task: &str,
        candidate: &str,
    ) -> Result<(), TaskError> {
        self.tasks.verified_task(task).await?;
        let Some((turn, stop)) = self.reviews.enter(task) else {
            return Err(TaskError::Refused("Another review is still running."));
        };
        // This process works on none, so what is open is from before.
        self.recover_reviews(Some(task)).await?;
        let not_now = TaskError::Refused("This can’t be done with this task now.");
        let basis = self.tasks.basis(task).await?;
        let verdict = decide(&basis.record, &self.verified_facts(&basis).await?);
        let version = verdict.candidate.clone().filter(|it| it.id == candidate);
        let version = version.ok_or(TaskError::Stale)?;
        if verdict.missing.contains(&Missing::ReviewerModelUnknown) {
            return Err(TaskError::Refused(
                "Select an available provider profile for each reviewer.",
            ));
        }
        if !verdict.allows(Step::AskReview) {
            return Err(not_now);
        }
        let wanted = reviewers(&basis.record, &verdict);
        let profiles = basis
            .rules
            .as_ref()
            .ok_or(TaskError::Stale)?
            .review_profiles
            .as_slice();
        let mut models = Vec::with_capacity(wanted.len());
        if profiles.is_empty() {
            models.resize(wanted.len(), host.code_model(None).await?);
        } else {
            for (index, _) in &wanted {
                let profile = profiles.get(*index).ok_or(TaskError::Refused(
                    "Select an available provider profile for each reviewer.",
                ))?;
                models.push(host.code_model(Some(profile)).await?);
            }
        }
        let seen = basis.checks()?;
        let input = {
            let (tools, basis) = (self.tools(), basis.clone());
            let verdict = verdict.clone();
            blocking(move || {
                let git = checkout::git(&tools, &basis.project, None)?;
                Input::make(&git, &basis, &verdict, &version)
            })
            .await?
        };
        if models.iter().any(|model| !model.has_room_for(&input)) {
            return Err(TaskError::Refused(
                "This change is too large to be reviewed at once. Split the task into smaller ones.",
            ));
        }

        let guard = self.gate.lock().await;
        let basis = self.tasks.basis(task).await?;
        // The input is of what was there before.
        if basis.checks()? != seen {
            return Err(TaskError::Stale);
        }
        let kept = serde_json::to_vec(&input).map_err(error)?;
        let fingerprint = sha256_hex(&kept);
        let mut all = vec![];
        for (_, reviewer) in wanted {
            let mut token = [0u8; 16];
            getrandom::fill(&mut token).map_err(error)?;
            all.push(Asked {
                format: FORMAT,
                seat: format!("review-{:032x}", u128::from_le_bytes(token)),
                task: task.to_owned(),
                candidate: candidate.to_owned(),
                reviewer,
                covers: input.covers.clone(),
                limits: input.limits.clone(),
                at: now(),
                input: fingerprint.clone(),
                begun: false,
                unkept: None,
                version: None,
            });
        }
        self.reviews.with(|now| {
            if let Some(now) = now {
                now.seats = all.iter().map(|asked| asked.seat.clone()).collect();
            }
        });
        // Before the file, so that one that nobody was asked with is found again.
        self.save_reviews(&mut all, true).await?;
        let seats = all.iter().map(|asked| Seat {
            id: asked.seat.clone(),
            reviewer: asked.reviewer.clone(),
            // Which one really answers is not known.
            model: None,
            input: fingerprint.clone(),
        });
        let ask = HostStep::Ask {
            candidate: candidate.to_owned(),
            since: input.since.clone(),
            seats: seats.collect(),
        };
        let request = format!("ask-{}", all.first().ok_or(TaskError::Stale)?.seat);
        let asked = async {
            let name = format!("{fingerprint}.json");
            self.keep(INPUTS, &name, kept).await?;
            let facts = self.facts(&basis).await?;
            self.tasks.evidence().host(&request, ask, &facts).await
        };
        let asked = asked.await;
        drop(guard);
        if let Err(why) = asked {
            for asked in &mut all {
                self.settle(asked, "It was not asked.").await?;
            }
            return Err(why);
        }

        let this = self.clone();
        tokio::spawn(async move {
            let _turn = turn;
            for (pair, models) in all.chunks_mut(2).zip(models.chunks(2)) {
                // Recheck the next pair after both replies are durable. Never abandon a live
                // sibling if the other answer cannot be recorded.
                if this.review_pair(pair, models, &input, &stop).await.is_err() {
                    return;
                }
            }
        });
        Ok(())
    }

    async fn review_pair(
        &self,
        pair: &mut [Asked],
        models: &[Model],
        input: &Input,
        stop: &watch::Receiver<bool>,
    ) -> Result<(), TaskError> {
        // The seats share one immutable round, candidate, policy and input fingerprint.
        let wanted = self.is_wanted(&pair[0]).await;
        let reason = if *stop.borrow() {
            Some("It was stopped before this reviewer was asked.")
        } else {
            wanted.err()
        };
        if let Some(why) = reason {
            for asked in pair {
                self.file(asked, Reply::none(why)).await?;
            }
            return Ok(());
        }
        for asked in &mut *pair {
            asked.begun = true;
        }
        self.save_reviews(pair, true).await?;
        self.reviews.with(|now| {
            if let Some(active) = now {
                let since = super::judge::now();
                active.working = Some(Reviewing {
                    candidate: pair[0].candidate.clone(),
                    reading: pair.iter().map(|it| (it.seat.clone(), since)).collect(),
                });
            }
        });
        let calls = pair
            .iter_mut()
            .zip(models)
            .map(|(asked, model)| async move {
                let folder = self.root.join(WORK).join(&asked.seat);
                let reply = model.ask(input, &folder, stop.clone()).await;
                self.reviews.with(|now| {
                    if let Some(active) = now
                        && let Some(working) = &mut active.working
                    {
                        working.reading.remove(&asked.seat);
                        if working.reading.is_empty() {
                            active.working = None;
                        }
                    }
                });
                self.file(asked, reply).await
            });
        join_all(calls).await.into_iter().collect()
    }

    /// Whether an answer could still count. Nothing may go to the model for one that can't.
    async fn is_wanted(&self, asked: &Asked) -> Result<(), &'static str> {
        const CHANGED: &str =
            "The task, its rules or its target changed before this reviewer was asked.";
        let looked = async {
            let basis = self.tasks.basis(&asked.task).await?;
            let facts = self.verified_facts(&basis).await?;
            Ok::<_, TaskError>((decide(&basis.record, &facts), basis, facts))
        };
        let (verdict, basis, facts) = looked.await.map_err(|why| match why {
            TaskError::Dependency(_) => {
                "Your coding terminals or GitHub could not be reached, so this reviewer was not asked."
            }
            _ => CHANGED,
        })?;
        let mut rounds = basis.record.rounds();
        let round = rounds.find(|round| round.seats.iter().any(|seat| seat.id == asked.seat));
        let policy = facts.policy.as_ref().map(|policy| policy.fingerprint());
        let same = round.is_some_and(|round| {
            Some(&round.policy) == policy.as_ref()
                && round.brief == facts.brief()
                && (round.since.is_none()
                    || (round.since == verdict.since
                        && round.incremental_policy
                            == facts
                                .policy
                                .as_ref()
                                .and_then(crate::tasks::Policy::incremental_policy)))
        });
        let here = verdict.candidate.is_some_and(|it| it.id == asked.candidate);
        let moved = verdict.missing.iter().any(|missing| {
            matches!(
                missing,
                Missing::TargetMoved { .. } | Missing::OtherRepository
            )
        });
        if !same || !here || moved {
            Err(CHANGED)
        } else if verdict.stage == Stage::Blocked {
            Err("Another reviewer asked for changes in the last round, so this one was not asked.")
        } else if verdict.steps.is_empty() {
            Err(CHANGED)
        } else {
            Ok(())
        }
    }

    /// The answer first, then the record, and the row last, because only it leads back to them.
    async fn file(&self, asked: &mut Asked, mut reply: Reply) -> Result<(), TaskError> {
        if let Some(answer) = &reply.answer {
            let (name, answer) = (format!("{}.txt", asked.seat), answer.clone());
            if self
                .keep(ANSWERS, &name, answer.into_bytes())
                .await
                .is_err()
            {
                reply.answer = None;
                reply.limits.push(NOT_KEPT.to_owned());
            }
        }
        self.report(asked, reply).await
    }

    /// The row stays open with the reason when this fails. The next start and the button that stops
    /// try again.
    async fn report(&self, asked: &mut Asked, reply: Reply) -> Result<(), TaskError> {
        let limits = reply.limits.clone();
        let done = self.record(asked, reply).await;
        asked.unkept = done.as_ref().err().map(|why| Unkept {
            why: why.to_string(),
            limits,
        });
        let open = done.is_err();
        self.save_reviews(std::slice::from_mut(asked), open).await?;
        done
    }

    async fn record(&self, asked: &Asked, reply: Reply) -> Result<(), TaskError> {
        let basis = self.tasks.basis(&asked.task).await?;
        let mut rounds = basis.record.rounds();
        if !rounds.any(|round| round.seats.iter().any(|seat| seat.id == asked.seat)) {
            // Nobody was asked, and nothing else leads to what they would have read.
            return self.forget(&asked.input).await;
        }
        let mut entries = basis.record.entries.iter();
        if entries.any(|it| it.request == asked.seat) {
            return Ok(());
        }
        let mut limits = asked.limits.clone();
        limits.extend(reply.limits);
        let opinion = reply.answer.as_deref().and_then(answer::read);
        if reply.answer.is_some() && opinion.is_none() {
            limits.push(
                "The answer was not in the form that Boki asked for, so it counts for nothing."
                    .to_owned(),
            );
        }
        let at = now();
        let evidence = |opinion: Opinion, limits: &[String]| Evidence {
            candidate: asked.candidate.clone(),
            by: match opinion {
                Opinion::Ended => By::Boki,
                _ => By::Agent(Agent {
                    id: asked.reviewer.clone(),
                    run: asked.seat.clone(),
                    model: reply.model.clone(),
                }),
            },
            fact: Fact::Review {
                review: asked.seat.clone(),
                full_input: reply.full_input && opinion != Opinion::Ended,
                opinion,
            },
            covers: asked.covers.clone(),
            limits: limits.join("\n"),
            at,
            artifact: self.answer_of(&asked.seat).to_string_lossy().into_owned(),
        };
        let (store, facts) = (self.tasks.evidence(), basis.facts(None, at)?);
        let first = HostStep::Report(evidence(opinion.unwrap_or(Opinion::Ended), &limits));
        let kept = store.host(&asked.seat, first, &facts).await;
        if let Err(TaskError::Refused(why)) = kept
            && why != RECORD_FULL
        {
            limits.extend([NOT_KEPT, why].map(str::to_owned));
            let ended = HostStep::Report(evidence(Opinion::Ended, &limits));
            return store.host(&asked.seat, ended, &facts).await.map(drop);
        }
        kept.map(drop)
    }

    /// Those of the task whose answer is not on record, and why.
    pub(super) async fn unkept_reviews(&self, task: &str) -> Result<Vec<UnkeptReview>, TaskError> {
        let mut all = vec![];
        for key in keys(&*self.db, &self.tenant, AREA, OPEN, "").await? {
            // One that is gone by now is on record.
            let asked = match self.asked(&key).await {
                Err(TaskError::Stale) => continue,
                asked => asked?,
            };
            let asked = asked.filter(|it| it.task == task);
            if let Some((seat, unkept)) = asked.and_then(|it| Some((it.seat, it.unkept?))) {
                all.push(UnkeptReview {
                    seat,
                    why: unkept.why,
                });
            }
        }
        Ok(all)
    }

    /// One that nobody works on any more. What is not known is said, and nobody is asked again.
    async fn settle(&self, asked: &mut Asked, unasked: &str) -> Result<(), TaskError> {
        let (path, folder) = (
            self.answer_of(&asked.seat),
            self.root.join(WORK).join(&asked.seat),
        );
        let read = move || {
            call::remove(&folder).map_err(error)?;
            Ok(std::fs::read_to_string(path).ok())
        };
        let answer = blocking(read).await?;
        let reply = match answer {
            answer if asked.unkept.is_some() => Reply {
                answer,
                limits: asked.unkept.take().map_or(vec![], |it| it.limits),
                full_input: false,
                model: None,
            },
            Some(answer) => Reply {
                answer: Some(answer),
                limits: vec!["Boki ended while this answer was put on record.".to_owned()],
                full_input: false,
                model: None,
            },
            None if asked.begun => Reply::none(
                "Boki ended while this reviewer worked. It is not known whether the model answered.",
            ),
            None => Reply::none(unasked),
        };
        self.report(asked, reply).await
    }

    /// Settles what nobody works on any more. One review that can't be put on record holds up only
    /// its own task, `of`.
    pub(super) async fn recover_reviews(&self, of: Option<&str>) -> Result<(), TaskError> {
        for key in keys(&*self.db, &self.tenant, AREA, OPEN, "").await? {
            if self.reviews.works_on(&key) {
                continue;
            }
            // Another version of Boki can still read its own.
            let Some(mut asked) = self.asked(&key).await? else {
                continue;
            };
            let unasked = "Boki ended before this reviewer was asked.";
            match self.settle(&mut asked, unasked).await {
                Err(why) if of == Some(&asked.task) => return Err(why),
                Err(_) => log::warn!("A review that broke off could not be put on record"),
                Ok(()) => {}
            }
        }
        Ok(())
    }

    async fn asked(&self, seat: &str) -> Result<Option<Asked>, TaskError> {
        let row = self.db.load_row(&self.tenant, AREA, seat).await?;
        let row = row.ok_or(TaskError::Stale)?;
        let asked: Option<Asked> = serde_json::from_str(&row.value).ok();
        Ok(asked.filter(|it| it.format == FORMAT).map(|asked| Asked {
            version: Some(row.revision),
            ..asked
        }))
    }

    pub(super) async fn stop_reviews(&self, task: &str) -> Result<(), TaskError> {
        if self.reviews.stop(Some(task)) {
            return Ok(());
        }
        // Whoever worked on it gave up, and it would hold back the task until the next start.
        self.recover_reviews(Some(task)).await?;
        let record = self.tasks.basis(task).await?.record;
        let has_answer = |seat: &Seat| {
            let mut all = record.evidence();
            all.any(|(_, it)| matches!(&it.fact, Fact::Review { review, .. } if *review == seat.id))
        };
        let mut seats = record.rounds().flat_map(|round| &round.seats);
        if seats.all(has_answer) {
            return Ok(());
        }
        Err(TaskError::Refused(
            "Boki can’t end this review. A newer Boki asked for it, or no more fits into the record of this task.",
        ))
    }

    /// Ends the reviewer who works, and waits until that is on record.
    pub(super) async fn close_reviews(&self) {
        self.reviews.closed.store(true, Ordering::SeqCst);
        let until = Instant::now() + END_WITHIN;
        while self.reviews.stop(None) && Instant::now() < until {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// All that this reviewer said, also when it was not in the form. For the window alone.
    pub(super) async fn answer(&self, seat: &str, may_lack: bool) -> Result<String, TaskError> {
        let path = self.answer_of(seat);
        blocking(move || match std::fs::read_to_string(path) {
            Err(error) if may_lack && error.kind() == std::io::ErrorKind::NotFound => {
                Ok(String::new())
            }
            read => read.map_err(|_| TaskError::Refused("The output is no longer here.")),
        })
        .await
    }

    fn answer_of(&self, seat: &str) -> PathBuf {
        self.root.join(ANSWERS).join(format!("{seat}.txt"))
    }

    async fn forget(&self, input: &str) -> Result<(), TaskError> {
        let path = self.root.join(INPUTS).join(format!("{input}.json"));
        blocking(move || match std::fs::remove_file(path) {
            Err(why) if why.kind() != std::io::ErrorKind::NotFound => Err(error(why)),
            _ => Ok(()),
        })
        .await
    }

    /// A file for this user alone, whole or not at all.
    async fn keep(&self, folder: &str, name: &str, content: Vec<u8>) -> Result<(), TaskError> {
        let (folder, name) = (self.root.join(folder), name.to_owned());
        blocking(move || {
            let mut builder = std::fs::DirBuilder::new();
            builder
                .recursive(true)
                .mode(0o700)
                .create(&folder)
                .map_err(error)?;
            let folder = folder.canonicalize().map_err(error)?;
            let folder = Directory::open(&folder).map_err(error)?;
            write_private_atomic(&folder, &name, "review", &content).map_err(error)
        })
        .await
    }

    async fn save_reviews(&self, all: &mut [Asked], open: bool) -> Result<(), TaskError> {
        let mut changes = vec![];
        for asked in all.iter() {
            let place = Place {
                index: OPEN.into(),
                group: String::new(),
                at: asked.at,
            };
            let places = open.then_some(place).into_iter().collect();
            changes.push(json_change(
                AREA,
                asked.seat.clone(),
                asked.version,
                asked,
                places,
            )?);
        }
        write_rows(&*self.db, &self.tenant, vec![], changes).await?;
        for asked in all {
            asked.version = Some(asked.version.unwrap_or(0) + 1);
        }
        Ok(())
    }
}
