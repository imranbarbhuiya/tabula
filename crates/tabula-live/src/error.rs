use std::error::Error;

use crate::{Input, Matcher};

#[derive(Debug, thiserror::Error)]
pub enum LiveError {
    #[error("failed to connect to the live model")]
    Connect(#[source] Box<dyn Error + Send + Sync>),

    #[error("the live session failed")]
    Provider(#[source] Box<dyn Error + Send + Sync>),

    /// The session lasted as long as its provider lets one last. Nothing went
    /// wrong, and a new session can be connected.
    #[error("the live session reached the longest it may last")]
    Expired,

    /// The provider accepts no more input, so this one was not delivered.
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

    /// An input was accepted that no remaining `expect` step could take.
    #[error("the script expects no further input, received {received}")]
    ScriptUnexpectedInput { received: Box<Input> },
}
