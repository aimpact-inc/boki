//! Who may write to a repository, or judge what came of a write: one at a time on this computer.
//!
//! It is a lock of the system on the common Git directory, which leaves nothing in there. It ends
//! with its holders, so after a crash of Boki it is free once no Git command that Boki began is
//! left. Whoever finds an unsettled delivery while holding it knows that nobody works on that.

use std::fs::{File, TryLockError};

pub(super) enum Turn {
    Held(File),
    /// Another Boki, another delivery to this repository, or a Git command that was left over.
    Taken,
    /// There is no such folder any more, or it can't be locked.
    Unusable,
}

pub(super) fn take(common_dir: &str) -> Turn {
    let Ok(folder) = File::open(common_dir) else {
        return Turn::Unusable;
    };
    match folder.try_lock() {
        Ok(()) => Turn::Held(folder),
        Err(TryLockError::WouldBlock) => Turn::Taken,
        Err(TryLockError::Error(_)) => Turn::Unusable,
    }
}
