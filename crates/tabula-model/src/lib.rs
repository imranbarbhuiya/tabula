//! The contract between the system and a text chat model that can call
//! tools: a [`Request`] goes in, and the reply comes back as a
//! [`ResponseStream`] of text deltas, complete tool calls and a final item
//! with the stop reason and token usage.
//!
//! [`Model::stream`] starts one turn. [`ScriptedModel`] replays canned
//! responses and needs no network. [`ClaudeModel`] talks to the Claude
//! Messages API.
//!
//! # Running a conversation
//!
//! A conversation is replayed in full on every request, and a provider can
//! refuse a history that differs from what it produced. This loop keeps the
//! history valid:
//!
//! 1. Build the system prompt and the tools once, and send them unchanged
//!    on every request of the conversation. [`Request`] has the full rules.
//! 2. Start each turn with [`Message::assistant`] and feed it every item of
//!    the stream with [`Message::absorb`].
//! 3. When the stream ends, append the turn to the history as absorbed,
//!    whatever the stop reason, except [`StopReason::Refusal`]: a refused
//!    turn is discarded. A turn cut short by a failure or by dropping the
//!    stream may be kept the same way, unless the request is going to be
//!    sent again: then discard it.
//! 4. After [`StopReason::ToolUse`], and only then, run the turn's calls and
//!    append one user message holding a [`Block::ToolResult`] for each of
//!    them. After any other stop reason no call runs and none needs a
//!    result. A result belongs in the user message directly after the turn
//!    that made its call; one that arrives later is not sent, so pass late
//!    news to the model as text. A user message that holds only late results
//!    comes to nothing: never send it on its own, because the request would
//!    end with an assistant message, or be empty, and the provider rejects
//!    both.
//! 5. Act on [`StreamItem::Finish`] when it arrives: the stream's end can
//!    follow it by a moment while the connection is handed back.
//! 6. Put what the user said, and any context that changed since the last
//!    turn, in text blocks of the user message being appended. Never go back
//!    to change a message that was already sent.
//! 7. On [`ModelError::StaleOpaque`], call [`Message::strip_opaque`] on every
//!    message of the history and send the request once more.
//!
//! Every data type serialises to JSON, with enums externally tagged in
//! `snake_case`.

pub mod claude;
mod error;
mod model;
mod scripted;
mod types;

pub use claude::ClaudeModel;
pub use error::ModelError;
pub use model::{Model, ModelFuture, ResponseStream};
pub use scripted::{ScriptedModel, ScriptedResponse};
pub use types::{
    Block, Message, Opaque, Request, Role, StopReason, StreamItem, ToolCall, ToolSpec, Usage,
};
