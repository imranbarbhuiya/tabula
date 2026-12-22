use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Everything a model needs to produce one turn.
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

    /// Adds what `item` contributes to the turn being received. Feeding every
    /// item of a response to one assistant message, in order, rebuilds the
    /// turn as the model produced it. Consecutive text deltas extend a single
    /// text block, and [`StreamItem::Finish`] adds nothing.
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
    /// A call the model made. Only valid in an assistant message.
    ToolCall(ToolCall),
    /// The outcome of the call with id `call_id`. Only valid in a user
    /// message, and every call needs one before the model can continue.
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
    /// reason the turn is unfinished and its calls must not run.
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
}
