use std::collections::HashMap;

use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::PROVIDER;
use super::sse::Frames;
use super::wire::ApiError;
use crate::{ModelError, Opaque, StopReason, StreamItem, ToolCall, Usage};

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Event {
    MessageStart {
        message: MessageStart,
    },
    ContentBlockStart {
        index: u64,
        content_block: Value,
    },
    ContentBlockDelta {
        index: u64,
        delta: Delta,
    },
    ContentBlockStop {
        index: u64,
    },
    MessageDelta {
        delta: MessageDelta,
        usage: Option<TokenCounts>,
    },
    MessageStop,
    Error {
        error: ApiError,
    },
    /// Keep-alive pings, and event types added to the API later.
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
struct MessageStart {
    usage: Option<TokenCounts>,
}

#[derive(Deserialize)]
struct MessageDelta {
    stop_reason: Option<String>,
}

#[derive(Deserialize)]
#[serde(tag = "type")]
enum Delta {
    #[serde(rename = "text_delta")]
    Text { text: String },
    #[serde(rename = "input_json_delta")]
    InputJson { partial_json: String },
    #[serde(rename = "thinking_delta")]
    Thinking { thinking: String },
    #[serde(rename = "signature_delta")]
    Signature { signature: String },
    #[serde(other)]
    Other,
}

/// Each count the API reports is cumulative, and not every event repeats
/// every count, so the latest value of each one is kept.
#[derive(Default, Deserialize)]
struct TokenCounts {
    input_tokens: Option<u64>,
    cache_creation_input_tokens: Option<u64>,
    cache_read_input_tokens: Option<u64>,
    output_tokens: Option<u64>,
}

impl TokenCounts {
    fn update(&mut self, newer: Option<Self>) {
        let Some(newer) = newer else { return };
        self.input_tokens = newer.input_tokens.or(self.input_tokens);
        self.cache_creation_input_tokens = newer
            .cache_creation_input_tokens
            .or(self.cache_creation_input_tokens);
        self.cache_read_input_tokens = newer
            .cache_read_input_tokens
            .or(self.cache_read_input_tokens);
        self.output_tokens = newer.output_tokens.or(self.output_tokens);
    }

    /// The API counts the cached parts of a prompt apart from the rest.
    fn usage(&self) -> Usage {
        let cache_read_tokens = self.cache_read_input_tokens.unwrap_or(0);
        let cache_write_tokens = self.cache_creation_input_tokens.unwrap_or(0);
        Usage {
            input_tokens: self.input_tokens.unwrap_or(0) + cache_read_tokens + cache_write_tokens,
            output_tokens: self.output_tokens.unwrap_or(0),
            cache_read_tokens,
            cache_write_tokens,
        }
    }
}

enum Block {
    Text,
    ToolUse {
        id: String,
        name: String,
        /// The input the block started with, used when no fragment follows.
        input: Value,
        json: String,
    },
    /// A `thinking` or `redacted_thinking` block, kept whole so that it can
    /// be sent back as it came.
    Reasoning(Map<String, Value>),
    /// A block type this adapter does not ask for.
    Skipped,
}

/// Turns the bytes of a streamed Messages API response into stream items.
#[derive(Default)]
pub(super) struct Decoder {
    frames: Frames,
    blocks: HashMap<u64, Block>,
    tokens: TokenCounts,
    stop_reason: Option<StopReason>,
    /// The name of a tool call whose arguments were not a JSON object when
    /// its block ended.
    broken_call: Option<String>,
}

impl Decoder {
    /// Decodes the next bytes of the body, split anywhere, and appends the
    /// items they complete to `items`, also when it fails part of the way.
    /// Returns `true` once the response is complete.
    pub fn feed(&mut self, chunk: &[u8], items: &mut Vec<StreamItem>) -> Result<bool, ModelError> {
        for data in self.frames.push(chunk)? {
            let Some(item) = self.event(&data)? else {
                continue;
            };
            let finished = matches!(item, StreamItem::Finish { .. });
            items.push(item);
            if finished {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn event(&mut self, data: &str) -> Result<Option<StreamItem>, ModelError> {
        let event = serde_json::from_str(data)
            .map_err(|error| malformed(format!("an event could not be read: {error}")))?;
        match event {
            Event::MessageStart { message } => {
                self.tokens.update(message.usage);
                Ok(None)
            }
            Event::ContentBlockStart {
                index,
                content_block,
            } => self.start(index, content_block),
            Event::ContentBlockDelta { index, delta } => self.delta(index, delta),
            Event::ContentBlockStop { index } => self.stop(index),
            Event::MessageDelta { delta, usage } => {
                self.tokens.update(usage);
                if let Some(reason) = delta.stop_reason {
                    self.stop_reason = Some(stop_reason(reason));
                }
                Ok(None)
            }
            Event::MessageStop => self.finish().map(Some),
            Event::Error { error } => Err(error.in_stream()),
            Event::Other => Ok(None),
        }
    }

    fn start(&mut self, index: u64, block: Value) -> Result<Option<StreamItem>, ModelError> {
        let Value::Object(mut fields) = block else {
            return Err(malformed("a content block is not an object"));
        };
        let mut item = None;
        let block = match fields.get("type").and_then(Value::as_str) {
            Some("text") => {
                item = match fields.remove("text") {
                    Some(Value::String(text)) if !text.is_empty() => {
                        Some(StreamItem::TextDelta(text))
                    }
                    _ => None,
                };
                Block::Text
            }
            Some("tool_use") => match (fields.remove("id"), fields.remove("name")) {
                (Some(Value::String(id)), Some(Value::String(name))) => Block::ToolUse {
                    id,
                    name,
                    input: fields.remove("input").unwrap_or_else(|| json!({})),
                    json: String::new(),
                },
                _ => return Err(malformed("a tool call has no id or no name")),
            },
            Some("thinking" | "redacted_thinking") => Block::Reasoning(fields),
            _ => Block::Skipped,
        };
        self.blocks.insert(index, block);
        Ok(item)
    }

    fn delta(&mut self, index: u64, delta: Delta) -> Result<Option<StreamItem>, ModelError> {
        let block = self
            .blocks
            .get_mut(&index)
            .ok_or_else(|| malformed("a delta arrived for a content block that is not open"))?;
        match (block, delta) {
            (Block::Text, Delta::Text { text }) => {
                Ok((!text.is_empty()).then_some(StreamItem::TextDelta(text)))
            }
            (Block::ToolUse { json, .. }, Delta::InputJson { partial_json }) => {
                json.push_str(&partial_json);
                Ok(None)
            }
            (Block::Reasoning(fields), Delta::Thinking { thinking }) => {
                append(fields, "thinking", &thinking);
                Ok(None)
            }
            (Block::Reasoning(fields), Delta::Signature { signature }) => {
                append(fields, "signature", &signature);
                Ok(None)
            }
            (Block::Skipped, _) | (_, Delta::Other) => Ok(None),
            _ => Err(malformed("a delta does not fit its content block")),
        }
    }

    fn stop(&mut self, index: u64) -> Result<Option<StreamItem>, ModelError> {
        let block = self
            .blocks
            .remove(&index)
            .ok_or_else(|| malformed("a content block ended that is not open"))?;
        Ok(match block {
            Block::ToolUse {
                id,
                name,
                input,
                json,
            } => {
                let arguments = if json.is_empty() {
                    Some(input)
                } else {
                    serde_json::from_str(&json).ok()
                };
                match arguments.filter(Value::is_object) {
                    Some(arguments) => Some(StreamItem::ToolCall(ToolCall {
                        id,
                        name,
                        arguments,
                    })),
                    None => {
                        self.broken_call.get_or_insert(name);
                        None
                    }
                }
            }
            Block::Reasoning(fields) => Some(StreamItem::Opaque(Opaque {
                provider: PROVIDER.to_owned(),
                data: Value::Object(fields),
            })),
            Block::Text | Block::Skipped => None,
        })
    }

    /// A response cut short by its token limit or a refusal can end inside a
    /// tool call. That call is left out and the stop reason tells the caller
    /// why. Only a response that stopped in order to call tools has to have
    /// every call whole.
    fn finish(&mut self) -> Result<StreamItem, ModelError> {
        let stop_reason = self
            .stop_reason
            .take()
            .ok_or_else(|| malformed("the message ended without a stop reason"))?;
        if stop_reason == StopReason::ToolUse {
            let unfinished = self.broken_call.take().or_else(|| {
                self.blocks.values().find_map(|block| match block {
                    Block::ToolUse { name, .. } => Some(name.clone()),
                    _ => None,
                })
            });
            if let Some(name) = unfinished {
                return Err(malformed(format!(
                    "the arguments of tool call `{name}` are not a complete JSON object"
                )));
            }
        }
        Ok(StreamItem::Finish {
            stop_reason,
            usage: self.tokens.usage(),
        })
    }
}

fn append(fields: &mut Map<String, Value>, key: &str, more: &str) {
    match fields.get_mut(key) {
        Some(Value::String(text)) => text.push_str(more),
        _ => {
            fields.insert(key.to_owned(), Value::String(more.to_owned()));
        }
    }
}

fn stop_reason(reason: String) -> StopReason {
    match reason.as_str() {
        "end_turn" => StopReason::EndTurn,
        "tool_use" => StopReason::ToolUse,
        "max_tokens" => StopReason::MaxTokens,
        "refusal" => StopReason::Refusal,
        _ => StopReason::Other(reason),
    }
}

fn malformed(reason: impl Into<String>) -> ModelError {
    ModelError::MalformedStream(reason.into())
}

#[cfg(test)]
mod tests;
