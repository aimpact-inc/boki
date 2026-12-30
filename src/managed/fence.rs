//! Words of others inside of what Boki says to a model.

use super::controller::error;
use crate::tasks::TaskError;

/// Marks that nobody who wrote those words can know, so that nothing in them can look like the end.
pub(super) struct Fence {
    pub mark: String,
}

impl Fence {
    pub fn new() -> Result<Self, TaskError> {
        let mut token = [0u8; 16];
        getrandom::fill(&mut token).map_err(error)?;
        let mark = format!("DATA-{:032x}", u128::from_le_bytes(token));
        Ok(Self { mark })
    }

    pub fn around(&self, words: &str) -> String {
        let mark = &self.mark;
        format!("<<<{mark}\n{}\n{mark}>>>", words.trim_end())
    }
}
