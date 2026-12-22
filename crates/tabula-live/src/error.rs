use std::error::Error;

use crate::{Input, Matcher};

#[derive(Debug, thiserror::Error)]
pub enum LiveError {
    #[error("failed to connect to the live model")]
    Connect(#[source] Box<dyn Error + Send + Sync>),

    #[error("the live session failed")]
    Provider(#[source] Box<dyn Error + Send + Sync>),

    /// The provider is gone, so the input was not delivered.
    #[error("the live session is closed")]
    Closed,

    /// `step` is the zero-based index into [`Script::steps`](crate::Script::steps).
    #[error("script step {step}: expected {expected}, received {received}")]
    ScriptMismatch {
        step: usize,
        expected: Matcher,
        received: Box<Input>,
    },

    #[error("script step {step}: expected {expected}, but the input side was closed")]
    ScriptInputClosed { step: usize, expected: Matcher },
}
