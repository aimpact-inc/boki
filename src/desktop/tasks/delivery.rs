//! Where a version goes. Accepting and delivering it will have their place here too.

use nsh_core::prelude::*;

use crate::tasks::Missing;
use crate::trf;
use crate::ui::tr;

/// None: it is not about the target.
pub(super) fn missing(missing: &Missing) -> Option<SharedString> {
    Some(match missing {
        Missing::OtherRepository => tr("work.missingOtherRepository"),
        Missing::OtherTarget => tr("work.missingOtherTarget"),
        Missing::TargetUnknown => tr("work.missingTargetUnknown"),
        Missing::TargetMoved { to } => {
            let to: String = to.chars().take(10).collect();
            trf!("work.missingTargetMoved", commit = to)
        }
        _ => return None,
    })
}
