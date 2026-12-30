//! What becomes of a version whose branch has moved on: the button that puts it there, what that
//! costs, or why Boki can't. All of it is said by the Host, see [`OnNewBase`].

use nsh_core::prelude::*;

use super::Desk;
use super::delivery::{branch, line, named};
use crate::managed::{OnNewBase, Work, WorkAction};
use crate::tasks::{Missing, Origin};
use crate::trf;
use crate::ui::{StatusLook, caption, primary_btn, say, tr};

pub(super) fn short(commit: &str) -> String {
    commit.chars().take(10).collect()
}

/// The only solid button of the page while it is there.
pub(super) fn action(d: Desk, work: &Work) -> Option<impl IntoElement> {
    let OnNewBase::Fits { .. } = work.on_new_base.as_ref()? else {
        return None;
    };
    let (task, name) = (work.basis.task.clone(), branch(work));
    let candidate = work.verdict.candidate.as_ref()?.id.clone();
    Some(primary_btn(
        "task-rebase",
        move || trf!("rebase.do", branch = name),
        d.pending,
        move || {
            let candidate = candidate.clone();
            d.act(&task, WorkAction::Rebase { candidate })
        },
    ))
}

/// In place of the line which only says that the branch has moved.
pub(super) fn facts(work: &Work) -> Option<AnyElement> {
    let name = branch(work);
    let mut missing = work.verdict.missing.iter();
    let to = missing.find_map(|it| match it {
        Missing::TargetMoved { to } => Some(short(to)),
        _ => None,
    })?;
    let moved = trf!("rebase.moved", branch = name, commit = to);
    let back = trf!("rebase.back", branch = name);
    let (title, words) = match work.on_new_base.as_ref()? {
        OnNewBase::Fits { reviews, .. } => {
            let mut words = vec![tr("rebase.fits"), tr("rebase.checks")];
            let mut missing = work.verdict.missing.iter();
            // None that was given counts where the branch is now.
            let needed = missing.find_map(|it| match it {
                Missing::Reviews { needed, .. } => Some(usize::from(*needed)),
                _ => None,
            });
            if let Some(needed) = needed {
                if *reviews > 0 {
                    words.push(trf!("rebase.keepsReviews", count = reviews));
                }
                if *reviews < needed {
                    words.push(tr("rebase.reviews"));
                }
            }
            (moved, words)
        }
        OnNewBase::Conflict {
            files,
            file_count,
            program,
        } => {
            let mut words = vec![];
            if !files.is_empty() {
                let files = named(files, *file_count);
                words.push(trf!("rebase.files", files = files));
            }
            if *program {
                words.push(tr("rebase.program"));
            }
            words.extend([tr("rebase.nothing"), back]);
            (trf!("rebase.conflict", branch = name, commit = to), words)
        }
        OnNewBase::There => {
            let title = trf!("rebase.there", branch = name);
            (title, vec![trf!("rebase.thereHint", commit = to)])
        }
        OnNewBase::Cant(why) => {
            let title = trf!("rebase.cant", branch = name, commit = to);
            (title, vec![say(why), back])
        }
    };
    let mut words = words.into_iter();
    let why = words.next().unwrap_or_default();
    let mut line = line(StatusLook::ATTENTION, title, why);
    // Each on a line of its own, so that the sign stands beside the reason.
    let more: Vec<_> = words.map(caption).collect();
    if !more.is_empty() {
        line = line.child(view().app_class("w-full gap-1").children(more));
    }
    Some(line.into_element())
}

/// Below a version that Boki put on another base.
pub(super) fn origin(work: &Work) -> Option<impl IntoElement> {
    let Origin::Rebase { of, .. } = &work.verdict.candidate.as_ref()?.origin else {
        return None;
    };
    let mut known = work.basis.record.candidates();
    let of = short(&known.find(|it| it.id == *of)?.commit);
    Some(caption(move || trf!("rebase.origin", commit = of)))
}
