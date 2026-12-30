//! Where a version goes: accepting it, merging it into its local branch, and what came of that.
//! What a press would do is said by the Host alone, see [`Preview`].

use std::path::PathBuf;

use nsh_core::prelude::*;

use super::{Desk, controls};
use crate::delivery::{
    Blocked, BranchNow, Delivery, FolderNow, Keep, Outcome, Place, Preview, Unclear,
    Verdict as Merges,
};
use crate::managed::{Handover, Leftover, Merge, Work, WorkAction};
use crate::tasks::{Lapse, Missing, Stage, Step};
use crate::trf;
use crate::ui::{
    StatusLook, caption, confirm, copy_btn, primary_btn, quiet_btn, row, row_state, rows, tr,
    when_at,
};

/// None: it is not about the target.
pub(super) fn missing(missing: &Missing) -> Option<SharedString> {
    Some(match missing {
        Missing::OtherRepository => tr("work.missingOtherRepository"),
        Missing::OtherTarget => tr("work.missingOtherTarget"),
        Missing::TargetUnknown => tr("work.missingTargetUnknown"),
        Missing::TargetMoved { to } => {
            trf!("work.missingTargetMoved", commit = super::rebase::short(to))
        }
        _ => return None,
    })
}

/// In place of the word for the stage. A merge isn't all done while its folder is behind.
pub(super) fn stage(work: &Work) -> Option<&'static str> {
    let handover = work.handover.as_ref()?;
    let last = handover.last.as_ref();
    if work.verdict.stage == Stage::ToDeliver {
        let is_open = last.is_some_and(|it| !it.outcome.is_settled());
        return if handover.merging {
            Some("deliver.stageMerging")
        } else {
            (handover.unreadable || is_open).then_some("deliver.stageUnknown")
        };
    }
    let last = last?;
    let behind = matches!(last.outcome, Outcome::Delivered { folder, .. } if !is_right(folder));
    (work.verdict.stage == Stage::Finished && behind).then_some("deliver.checkFolder")
}

fn is_right(folder: FolderNow) -> bool {
    matches!(folder, FolderNow::Candidate | FolderNow::NotCheckedOut)
}

/// Whether to go on looking.
pub(super) fn is_busy(work: &Work) -> bool {
    let handover = work.handover.as_ref();
    handover.is_some_and(|it| it.merging || it.leftover == Some(Leftover::Checking))
}

pub(super) fn copy_is_gone(work: &Work) -> bool {
    let handover = work.handover.as_ref();
    handover.is_some_and(|it| it.leftover == Some(Leftover::Removed))
}

pub(super) fn branch(work: &Work) -> String {
    work.basis.task.brief.delivery.clone().unwrap_or_default()
}

/// What nothing is in the way of. None: there is no merge now.
fn open(work: &Work) -> Option<&Preview> {
    let handover = work.handover.as_ref()?;
    let preview = handover.preview.as_ref()?;
    let may = !handover.merging && !handover.unreadable && handover.waits_for.is_none();
    (may && matches!(preview.verdict, Merges::Ready | Merges::UpToDate)).then_some(preview)
}

fn merge(preview: &Preview) -> Option<Merge> {
    Some(Merge {
        request: super::new_id("merge").ok()?,
        expected: preview.now.clone()?,
        place: preview.place.clone(),
    })
}

fn accept(d: Desk, work: &Work, with: Option<Preview>) -> impl Fn() + 'static {
    let (work, with) = (work.clone(), with);
    move || {
        let (Some(version), Ok(request)) = (&work.verdict.candidate, super::new_id("accept"))
        else {
            return;
        };
        let action = WorkAction::Accept {
            request,
            candidate: version.id.clone(),
            shown: work.shown(),
            merge: with.as_ref().and_then(merge),
        };
        d.act(&work.basis.task, action);
    }
}

/// The buttons of the page for this version. The first one is the only solid one.
pub(super) fn actions(d: Desk, work: &Work) -> Option<impl IntoElement> {
    let steps = &work.verdict.steps;
    let all = controls();
    if work
        .handover
        .as_ref()
        .is_some_and(|it| it.target_unverified)
    {
        return None;
    }
    let preview = open(work).cloned();
    if steps.contains(&Step::Accept) {
        let Some(preview) = preview.filter(|_| work.handover.is_some()) else {
            let word = move || tr("deliver.accept");
            let accept = accept(d, work, None);
            return Some(all.child(primary_btn("task-accept", word, d.pending, accept)));
        };
        if preview.verdict == Merges::UpToDate {
            // Nothing is written, so there is nothing more to say on the button.
            let word = move || tr("deliver.accept");
            let accept = accept(d, work, Some(preview));
            return Some(all.child(primary_btn("task-accept", word, d.pending, accept)));
        }
        let name = preview.branch.clone();
        let both = accept(d, work, Some(preview));
        return Some(
            all.child(primary_btn(
                "task-accept-merge",
                move || trf!("deliver.acceptMerge", branch = name),
                d.pending,
                both,
            ))
            .child(quiet_btn(
                "task-accept",
                move || tr("deliver.acceptOnly"),
                d.pending,
                accept(d, work, None),
            )),
        );
    }
    let holds = work.verdict.accepted.as_ref();
    let holds = holds.is_some_and(|it| it.lapsed.is_none());
    if work.verdict.stage != Stage::ToDeliver || !holds || !work.verdict.missing.is_empty() {
        return None;
    }
    let preview = preview?;
    let name = preview.branch.clone();
    let is_there = preview.verdict == Merges::UpToDate;
    if !is_there && !steps.contains(&Step::Deliver) {
        return None;
    }
    let work = work.clone();
    Some(all.child(primary_btn(
        "task-merge",
        move || {
            if is_there {
                tr("deliver.note")
            } else {
                trf!("deliver.merge", branch = name)
            }
        },
        d.pending,
        move || {
            if let (Some(version), Some(merge)) = (&work.verdict.candidate, merge(&preview)) {
                let action = WorkAction::Merge {
                    candidate: version.id.clone(),
                    shown: work.shown(),
                    merge,
                };
                d.act(&work.basis.task, action);
            }
        },
    )))
}

pub(super) fn line(
    look: StatusLook,
    title: impl Into<SharedString>,
    detail: impl Into<SharedString>,
) -> View {
    row().child(row_state(title.into(), move || look, detail.into()))
}

/// What a merge would do or did, and what is left of it.
pub(super) fn facts(d: Desk, work: &Work) -> Option<impl IntoElement> {
    let mut lines = vec![];
    if work.verdict.stage != Stage::Finished
        && work.verdict.candidate.is_some()
        && let Some(why) = work.verdict.accepted.as_ref().and_then(|it| it.lapsed)
    {
        let why = tr(match why {
            Lapse::OtherCandidate => "deliver.lapsedCandidate",
            Lapse::OtherBrief => "deliver.lapsedBrief",
            Lapse::OtherBase => "deliver.lapsedBase",
            Lapse::OtherPolicy => "deliver.lapsedPolicy",
        });
        lines.push(line(StatusLook::ATTENTION, tr("deliver.lapsed"), why).into_element());
    }
    if let Some(handover) = &work.handover {
        lines.extend(handed(d, work, handover));
    }
    (!lines.is_empty()).then(|| {
        view()
            .test_id("task-merge-facts")
            .child(rows().children(lines))
    })
}

fn handed(d: Desk, work: &Work, handover: &Handover) -> Vec<AnyElement> {
    let name = branch(work);
    let mut lines = vec![];
    if handover.merging {
        let last = handover.last.as_ref();
        let last = last.filter(|it| !it.outcome.is_settled());
        let into = last.map_or(&*name, |it| it.aim.branch());
        let title = trf!("deliver.merging", branch = into);
        // The row has a glyph only with a second line.
        let folder = handover.last.as_ref().and_then(|it| it.place.as_ref());
        let folder = folder.map_or_else(|| tr("status.working"), |it| it.folder.clone().into());
        lines.push(line(StatusLook::BUSY, title, folder).into_element());
        return lines;
    }
    if handover.unreadable {
        let title = trf!("deliver.unknown", branch = name);
        lines.push(line(StatusLook::ATTENTION, title, tr("deliver.unreadable")).into_element());
        return lines;
    }
    let now = handover.preview.as_ref();
    if let Some(last) = &handover.last
        // The page says already what is in the way.
        && !matches!(last.outcome, Outcome::Refused { why }
            if now.is_some_and(|it| it.verdict == Merges::Blocked(why)))
    {
        lines.push(came_of(d, work, last));
    }
    if let Some(other) = handover.waits_for.clone() {
        let title = trf!("deliver.waits", branch = name);
        let line = line(StatusLook::ATTENTION, title, other.brief.title.clone());
        let line = line.child(quiet_btn(
            "task-merge-other",
            move || tr("action.open"),
            d.pending,
            move || d.look_at((*other).clone()),
        ));
        lines.push(line.into_element());
    }
    if handover.target_not_allowed {
        let title = trf!("deliver.cant", branch = name);
        lines.push(line(StatusLook::ATTENTION, title, tr("deliver.notAllowed")).into_element());
    }
    if handover.target_unverified {
        let title = trf!("deliver.cant", branch = name);
        lines.push(line(StatusLook::ATTENTION, title, tr("deliver.unverified")).into_element());
    }
    if handover.unseen {
        let title = trf!("deliver.cant", branch = name);
        let why = trf!("deliver.unseen", branch = name);
        lines.push(line(StatusLook::ATTENTION, title, why).into_element());
    }
    // To commit or stash what is staged would undo the way out that the page has just named.
    let is_staged = handover.last.as_ref().is_some_and(|it| {
        let staged = Outcome::NotDelivered {
            branch: BranchNow::Expected,
            folder: FolderNow::Candidate,
        };
        it.outcome == staged
    });
    if let Some(preview) = now.filter(|it| match it.verdict {
        Merges::Ready => handover.waits_for.is_none(),
        Merges::Blocked(Blocked::Dirty) => !is_staged,
        _ => true,
    }) {
        lines.extend(would(work, preview));
    }
    if let Some(leftover) = &handover.leftover {
        lines.push(copy(d, work, leftover));
    }
    lines
}

/// What a press would do now, or what is in its way.
fn would(work: &Work, preview: &Preview) -> Vec<AnyElement> {
    let name = &preview.branch;
    let mut lines = vec![];
    match preview.verdict {
        Merges::UpToDate => {
            let changed = work.handover.as_ref().is_some_and(|it| it.changed_later);
            let hint = if changed {
                "deliver.hasPartHint"
            } else {
                "deliver.hasItHint"
            };
            let title = trf!("deliver.hasIt", branch = name);
            lines.push(line(StatusLook::GOOD, title, tr(hint)).into_element());
        }
        Merges::Blocked(why) => {
            let why = match why {
                Blocked::Filter if preview.files.is_empty() => tr("deliver.whyOwnFilter"),
                why => tr(blocked(why)),
            };
            let title = trf!("deliver.cant", branch = name);
            let mut line = line(StatusLook::ATTENTION, title, why);
            if let Merges::Blocked(Blocked::Hook | Blocked::Filter | Blocked::Submodule) =
                preview.verdict
                && let Some(place) = &preview.place
            {
                line = line.child(command(work, place));
            }
            if !preview.files.is_empty() {
                line = line.child(caption(named(&preview.files, preview.file_count)));
            }
            lines.push(line.into_element());
        }
        Merges::Ready => {
            if let Some(change) = preview.change {
                let change = trf!(
                    "deliver.change",
                    commits = change.commits,
                    files = change.files,
                    added = change.added_lines,
                    removed = change.removed_lines
                );
                let title = trf!("deliver.what", branch = name);
                lines.push(line(StatusLook::QUIET, title, change).into_element());
            }
            let (look, mut words) = match &preview.place {
                Some(place) => (
                    StatusLook::ATTENTION,
                    trf!("deliver.changesFiles", folder = place.folder, branch = name),
                ),
                None => (
                    StatusLook::QUIET,
                    trf!("deliver.changesNoFiles", branch = name),
                ),
            };
            if preview.skips_hook {
                words = format!("{words}\n{}", tr("deliver.skipsHook")).into();
            }
            lines.push(line(look, tr("deliver.where"), words).into_element());
        }
    }
    lines
}

/// The first files, and how many more there are.
pub(super) fn named(files: &[PathBuf], count: usize) -> SharedString {
    let names = files.iter().map(|it| it.to_string_lossy());
    let names = names.collect::<Vec<_>>().join(", ");
    match count.saturating_sub(files.len()) {
        0 => names.into(),
        more => trf!("deliver.files", files = names, count = more),
    }
}

/// For a terminal: what Boki doesn't do itself, or what finishes a merge that broke off.
fn command(work: &Work, place: &Place) -> impl IntoElement {
    let commit = work.verdict.candidate.as_ref().map(|it| it.commit.clone());
    let folder = place.folder.replace('\'', r"'\''");
    copy_btn("task-merge-command", "deliver.copyCommand", move || {
        let commit = commit.as_ref()?;
        Some(format!("git -C '{folder}' merge --ff-only {commit}").into())
    })
}

fn came_of(d: Desk, work: &Work, last: &Delivery) -> AnyElement {
    // The task may have another target by now.
    let name = last.aim.branch();
    let place = last.place.as_ref();
    let folder = place.map_or_else(|| last.aim.root.clone(), |it| it.folder.clone());
    let at = when_at(last.settled_at.unwrap_or(last.created_at));
    match last.outcome {
        Outcome::Delivered { folder: now, found } => {
            // Boki doesn't know what somebody else did with it.
            let (title, pushed) = if found {
                ("deliver.found", "deliver.notPushedByBoki")
            } else {
                ("deliver.merged", "deliver.notPushed")
            };
            let title = trf!(title, branch = name);
            let said = match now {
                _ if is_right(now) => {
                    let words = format!("{at} · {}", tr(pushed));
                    return line(StatusLook::GOOD, title, words).into_element();
                }
                FolderNow::Expected => trf!("deliver.folderExpected", folder = folder),
                FolderNow::Missing => trf!("deliver.folderMissing", folder = folder),
                _ => trf!("deliver.folderChanged", folder = folder),
            };
            let words = format!("{said}\n{at} · {}", tr(pushed));
            line(StatusLook::ATTENTION, title, words).into_element()
        }
        Outcome::Refused { why } => {
            let words = format!("{} · {at}", tr(blocked(why)));
            let title = trf!("deliver.notMerged", branch = name);
            line(StatusLook::ATTENTION, title, words).into_element()
        }
        Outcome::NotDelivered {
            branch: now,
            folder: files,
        } => {
            let mut words = tr(match now {
                BranchNow::Expected => "deliver.branchExpected",
                BranchNow::Elsewhere => "deliver.branchElsewhere",
                BranchNow::Missing => "deliver.branchMissing",
            })
            .to_string();
            let more = match files {
                FolderNow::NotCheckedOut | FolderNow::Expected => None,
                FolderNow::Candidate => Some("deliver.folderStaged"),
                FolderNow::Missing => Some("deliver.folderMissing"),
                FolderNow::Changed => Some("deliver.folderChanged"),
            };
            if let Some(more) = more {
                words = format!("{words} {}", trf!(more, folder = folder));
            }
            let title = trf!("deliver.notMerged", branch = name);
            let line = line(StatusLook::ATTENTION, title, words);
            match place {
                Some(place) if (now, files) == (BranchNow::Expected, FolderNow::Candidate) => {
                    line.child(command(work, place)).into_element()
                }
                _ => line.into_element(),
            }
        }
        Outcome::Unknown { why } => {
            let title = trf!("deliver.unknown", branch = name);
            let (task, stop) = (work.basis.task.clone(), work.basis.task.clone());
            let (again, close) = (last.request.clone(), last.request.clone());
            line(StatusLook::ATTENTION, title, tr(unclear(why)))
                .child(
                    controls()
                        .child(quiet_btn(
                            "task-merge-settle",
                            move || tr("deliver.again"),
                            d.pending,
                            move || {
                                let request = again.clone();
                                d.act(&task, WorkAction::Settle { request })
                            },
                        ))
                        .child(quiet_btn(
                            "task-merge-give-up",
                            move || tr("deliver.giveUp"),
                            d.pending,
                            move || {
                                let (task, request) = (stop.clone(), close.clone());
                                confirm(
                                    tr("deliver.giveUpTitle"),
                                    Some(tr("deliver.giveUpText")),
                                    tr("deliver.giveUpDo"),
                                    move || {
                                        let request = request.clone();
                                        d.act(&task, WorkAction::GiveUp { request })
                                    },
                                )
                            },
                        )),
                )
                .into_element()
        }
        Outcome::Closed { .. } => {
            line(StatusLook::QUIET, trf!("deliver.closed", branch = name), at).into_element()
        }
    }
}

fn copy(d: Desk, work: &Work, leftover: &Leftover) -> AnyElement {
    let (folder, reasons) = match leftover {
        Leftover::Checking => {
            let words = tr("status.working");
            return line(StatusLook::BUSY, tr("deliver.copyChecking"), words).into_element();
        }
        Leftover::Removed => {
            return line(StatusLook::QUIET, tr("deliver.copyRemoved"), "").into_element();
        }
        Leftover::Kept { folder, reasons } => (folder.clone(), reasons),
    };
    let words = reasons.iter().map(|it| {
        tr(match it {
            Keep::NotChecked => "deliver.keepNotChecked",
            Keep::NotAWorktree => "deliver.keepNotAWorktree",
            Keep::InUse => "deliver.keepInUse",
            Keep::NotInCandidate => "deliver.keepNotInCandidate",
            Keep::Ignored => "deliver.keepIgnored",
            Keep::Overlooked => "deliver.keepOverlooked",
            Keep::TakenBack => "deliver.keepTakenBack",
            Keep::Locked => "deliver.keepLocked",
        })
    });
    let mut words: Vec<_> = words.map(|it| it.to_string()).collect();
    if words.is_empty() {
        words.push(tr("deliver.keepNothing").to_string());
    }
    let mut all = controls().child(copy_btn("task-copy-path", "work.copyPath", move || {
        Some(folder.clone().into())
    }));
    if !reasons.contains(&Keep::NotAWorktree) {
        let task = work.basis.task.clone();
        all = all.child(quiet_btn(
            "task-copy-clear",
            move || tr("deliver.clear"),
            d.pending,
            move || d.act(&task, WorkAction::ClearCopy),
        ));
    }
    line(StatusLook::QUIET, tr("deliver.copyKept"), words.join("\n"))
        .child(all)
        .into_element()
}

fn blocked(why: Blocked) -> &'static str {
    match why {
        Blocked::RepositoryChanged => "deliver.whyRepositoryChanged",
        Blocked::TargetMissing => "deliver.whyTargetMissing",
        Blocked::TargetIsAlias => "deliver.whyTargetIsAlias",
        Blocked::CandidateMissing => "deliver.whyCandidateMissing",
        Blocked::NotFastForward | Blocked::TargetMoved => "deliver.whyTargetMoved",
        Blocked::PlaceChanged => "deliver.whyPlaceChanged",
        Blocked::PlaceMissing => "deliver.whyPlaceMissing",
        Blocked::CheckedOutTwice => "deliver.whyCheckedOutTwice",
        Blocked::OperationInProgress => "deliver.whyOperation",
        Blocked::Locked => "deliver.whyLocked",
        Blocked::Hook => "deliver.whyHook",
        Blocked::Filter => "deliver.whyFilter",
        Blocked::Submodule => "deliver.whySubmodule",
        Blocked::Dirty => "deliver.whyDirty",
        Blocked::Overlooked => "deliver.whyOverlooked",
        Blocked::InTheWay => "deliver.whyInTheWay",
        Blocked::SameName => "deliver.whySameName",
        Blocked::Unreadable => "deliver.whyUnreadable",
        Blocked::GitRefused => "deliver.whyGitRefused",
    }
}

fn unclear(why: Unclear) -> &'static str {
    match why {
        Unclear::NotLooked => "deliver.whyNotLooked",
        Unclear::Locked => "deliver.whyLocked",
        Unclear::RepositoryChanged => "deliver.whyRepositoryChanged",
        Unclear::TargetIsAlias => "deliver.whyTargetIsAlias",
        Unclear::Unreadable => "deliver.whyUnreadable",
    }
}
