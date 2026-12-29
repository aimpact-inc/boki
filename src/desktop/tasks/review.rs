//! What reviews say about a version. Asking for them will have its place here too.

use nsh_core::prelude::*;

use crate::tasks::{By, Evidence, Missing, Opinion, Worth};
use crate::trf;
use crate::ui::tr;

/// None: it is not about a review.
pub(super) fn missing(missing: &Missing) -> Option<SharedString> {
    Some(match missing {
        Missing::OpenReview(seat) => trf!("work.missingOpenReview", reviewer = seat.reviewer),
        Missing::ImplementerModelUnknown => tr("work.missingImplementerModel"),
        Missing::Blocking(fix) => trf!(
            "work.missingBlocking",
            problem = fix.finding.problem,
            advice = fix.finding.advice
        ),
        Missing::Reviews { needed, have, .. } => {
            trf!("work.missingReviews", have = have, needed = needed)
        }
        _ => return None,
    })
}

pub(super) fn worth(worth: Worth) -> &'static str {
    match worth {
        Worth::NotIndependent => "work.worthNotIndependent",
        Worth::NotOtherModel => "work.worthNotOtherModel",
        Worth::SameReviewer => "work.worthSameReviewer",
        _ => "work.worthNoAnswer",
    }
}

/// Who answered, and what.
pub(super) fn answer(evidence: &Evidence, opinion: &Opinion) -> (SharedString, SharedString) {
    let who = match &evidence.by {
        By::Agent(agent) => agent.id.clone().into(),
        By::User => tr("work.you"),
        By::Boki => tr("code.boki"),
    };
    let result = match opinion {
        Opinion::Passes { .. } => "work.passed",
        Opinion::Blocks { .. } => "work.blocks",
        Opinion::Ended => "work.worthNoAnswer",
    };
    (trf!("work.reviewBy", reviewer = who), tr(result))
}
