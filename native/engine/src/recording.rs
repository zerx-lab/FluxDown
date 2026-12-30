//! Recording job orchestration: verified track storage and publication receipts.

pub(crate) use crate::recording_state::{Control, Seal};

#[cfg(test)]
pub(crate) mod fixtures;
pub(crate) mod journal;
#[cfg(test)]
mod restart;
pub(crate) mod store;
