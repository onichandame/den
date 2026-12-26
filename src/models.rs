//! Identity of the single encoder shipped with this build.
mod manifest;
pub use manifest::*;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelRef {
    pub model: String,
    pub revision: String,
}

impl ModelRef {
    pub fn embedded() -> Self {
        Self {
            model: BEKKO.into(),
            revision: DEFAULT_REVISION.into(),
        }
    }
}
