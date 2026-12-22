//! The contract between the system and a text chat model that can call
//! tools: a [`Request`] goes in, and the reply comes back as a
//! [`ResponseStream`] of text deltas, complete tool calls and a final item
//! with the stop reason and token usage.
//!
//! [`Model::stream`] starts one turn. [`ScriptedModel`] replays canned
//! responses and needs no network. [`ClaudeModel`] talks to the Claude
//! Messages API.
//!
//! A conversation is replayed in full on every request. To keep the model's
//! own turns intact, fold each received item into a [`Message`] with
//! [`Message::absorb`] and append that message to the history.
//!
//! Every data type serialises to JSON, with enums externally tagged in
//! `snake_case`.

mod claude;
mod error;
mod model;
mod scripted;
mod types;

pub use claude::ClaudeModel;
pub use error::ModelError;
pub use model::{Model, ResponseStream};
pub use scripted::ScriptedModel;
pub use types::{
    Block, Message, Opaque, Request, Role, StopReason, StreamItem, ToolCall, ToolSpec, Usage,
};
