use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Everything a model needs to produce one turn.
///
/// A provider may tie the [`Opaque`] blocks of a turn to everything that
/// came before them, and refuse them once any of it differs. So within one
/// conversation:
///
/// - `system` and `tools` are built once and sent unchanged on every request.
/// - `messages` only grows at its end. A message that was sent is never
///   edited, reordered or removed, and nothing is inserted before it.
/// - Context that changes between turns, such as the time or what is on
///   screen, goes in a text block of the user message being added, and stays
///   in that message on every later request.
/// - `max_output_tokens` may change freely.
///
/// A request that breaks these rules can fail with
/// [`ModelError::StaleOpaque`](crate::ModelError::StaleOpaque), which says
/// how to recover. The last message has to be a user message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    /// The system prompt. Empty means none.
    pub system: String,
    /// The conversation so far, oldest first.
    pub messages: Vec<Message>,
    pub tools: Vec<ToolSpec>,
    /// The most tokens the model may generate in this turn.
    pub max_output_tokens: u32,
}

impl Request {
    /// Removes every [`Opaque`] block from the conversation.
    pub fn strip_opaque(&mut self) {
        self.messages.iter_mut().for_each(Message::strip_opaque);
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Message {
    pub role: Role,
    pub content: Vec<Block>,
}

impl Message {
    pub fn user(text: impl Into<String>) -> Self {
        Self {
            role: Role::User,
            content: vec![Block::Text(text.into())],
        }
    }

    /// An empty assistant turn, ready to [`absorb`](Self::absorb) a response.
    pub fn assistant() -> Self {
        Self {
            role: Role::Assistant,
            content: Vec::new(),
        }
    }

    /// Adds what `item` contributes to the turn being received. Feeding every
    /// item of a response to one assistant message, in order, rebuilds the
    /// turn as the model produced it. Consecutive text deltas extend a single
    /// text block, and [`StreamItem::Finish`] adds nothing.
    ///
    /// The turn goes into the history as it was absorbed, whatever the stop
    /// reason: its calls stay even when they must not run, because taking a
    /// block out changes what the [`Opaque`] blocks after it were produced
    /// from. A turn that absorbed nothing is not sent.
    pub fn absorb(&mut self, item: &StreamItem) {
        match item {
            StreamItem::TextDelta(delta) => match self.content.last_mut() {
                Some(Block::Text(text)) => text.push_str(delta),
                _ => self.content.push(Block::Text(delta.clone())),
            },
            StreamItem::ToolCall(call) => self.content.push(Block::ToolCall(call.clone())),
            StreamItem::Opaque(opaque) => self.content.push(Block::Opaque(opaque.clone())),
            StreamItem::Finish { .. } => {}
        }
    }

    /// Removes every [`Opaque`] block. This is the way out of
    /// [`ModelError::StaleOpaque`](crate::ModelError::StaleOpaque): apply it
    /// to each message of the stored history, and do not put the blocks back.
    pub fn strip_opaque(&mut self) {
        self.content
            .retain(|block| !matches!(block, Block::Opaque(_)));
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    User,
    Assistant,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Block {
    Text(String),
    /// A call the model made. Only valid in an assistant message. A call
    /// that has no result in the user message after it is presented to the
    /// model as one that was not run.
    ToolCall(ToolCall),
    /// The outcome of the call with id `call_id`. Only valid in the user
    /// message that follows the turn with the call. The results of one turn
    /// go in one message, in any position: the model is shown them before
    /// the message's other blocks.
    ToolResult {
        call_id: String,
        content: String,
        is_error: bool,
    },
    Opaque(Opaque),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolCall {
    /// Chosen by the model, and unique within the conversation.
    pub id: String,
    pub name: String,
    /// A JSON object. It is not checked against the tool's schema.
    pub arguments: Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    /// JSON Schema of the arguments object.
    pub parameters: Value,
}

/// Part of a model's turn that only its provider understands, such as hidden
/// reasoning. It has to go back unchanged and in the position it arrived in.
/// A provider leaves out the ones that are not its own.
///
/// A block can be bound to the system prompt, the tools and every message
/// before it, as they were when the model produced it. [`Request`] lists
/// what therefore has to stay the same between turns. The blocks of a
/// conversation may be left out all together with [`Request::strip_opaque`],
/// at the price of the reasoning they carry, but never one from between
/// others.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Opaque {
    pub provider: String,
    pub data: Value,
}

/// One item of a model's reply, in the order the model produced it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum StreamItem {
    /// The next piece of the reply's text. Never empty.
    TextDelta(String),
    /// A call whose arguments are complete. Run it only once the response
    /// has finished with [`StopReason::ToolUse`]; after any other stop
    /// reason the turn is unfinished and its calls must not run. They stay
    /// in the turn and need no result.
    ToolCall(ToolCall),
    Opaque(Opaque),
    /// Always the last item of a complete response.
    Finish {
        stop_reason: StopReason,
        usage: Usage,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    /// The model finished its reply.
    EndTurn,
    /// The model is waiting for the results of the calls in this response.
    ToolUse,
    /// The reply was cut off at the request's `max_output_tokens`.
    MaxTokens,
    /// The model declined to answer.
    Refusal,
    /// A reason this contract has no name for, in the provider's own word.
    Other(String),
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Usage {
    /// The whole prompt, including any part served from a provider cache.
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// The part of `input_tokens` that was read from a provider cache.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub cache_read_tokens: u64,
    /// The part of `input_tokens` that was written to a provider cache.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub cache_write_tokens: u64,
}

fn is_zero(count: &u64) -> bool {
    *count == 0
}
