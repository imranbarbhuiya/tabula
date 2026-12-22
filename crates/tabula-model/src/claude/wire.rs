use serde::Deserialize;
use serde_json::{Value, json};

use super::PROVIDER;
use crate::{Block, Message, ModelError, Request, Role, ToolSpec};

/// The body of a streaming Messages API request.
pub(super) fn body(model: &str, request: &Request) -> Value {
    let mut body = json!({
        "model": model,
        "max_tokens": request.max_output_tokens,
        "stream": true,
        "messages": request.messages.iter().map(message).collect::<Vec<_>>(),
    });
    if !request.system.is_empty() {
        body["system"] = json!(request.system);
    }
    if !request.tools.is_empty() {
        body["tools"] = request.tools.iter().map(tool).collect();
    }
    body
}

fn message(message: &Message) -> Value {
    let role = match message.role {
        Role::User => "user",
        Role::Assistant => "assistant",
    };
    json!({
        "role": role,
        "content": message.content.iter().filter_map(block).collect::<Vec<_>>(),
    })
}

fn block(block: &Block) -> Option<Value> {
    match block {
        // The API rejects empty text blocks.
        Block::Text(text) if text.is_empty() => None,
        Block::Text(text) => Some(json!({ "type": "text", "text": text })),
        Block::ToolCall(call) => Some(json!({
            "type": "tool_use",
            "id": call.id,
            "name": call.name,
            "input": call.arguments,
        })),
        Block::ToolResult {
            call_id,
            content,
            is_error,
        } => {
            let mut result = json!({
                "type": "tool_result",
                "tool_use_id": call_id,
                "content": content,
            });
            if *is_error {
                result["is_error"] = json!(true);
            }
            Some(result)
        }
        Block::Opaque(opaque) => (opaque.provider == PROVIDER).then(|| opaque.data.clone()),
    }
}

fn tool(tool: &ToolSpec) -> Value {
    json!({
        "name": tool.name,
        "description": tool.description,
        "input_schema": tool.parameters,
    })
}

/// An error as the API reports it, in a response body or in a stream.
#[derive(Debug, Deserialize)]
pub(super) struct ApiError {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub message: String,
}

impl ApiError {
    /// The error for one reported after the response had started.
    pub fn in_stream(self) -> ModelError {
        let Self { kind, message } = self;
        match kind.as_str() {
            "authentication_error" => ModelError::Authentication { message },
            "rate_limit_error" => ModelError::RateLimited {
                message,
                retry_after: None,
            },
            "overloaded_error" => ModelError::Overloaded { message },
            _ => ModelError::Provider {
                retryable: matches!(kind.as_str(), "api_error" | "timeout_error"),
                kind,
                message,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Opaque, ToolCall};

    fn request() -> Request {
        Request {
            system: "You are the voice of the system.".to_owned(),
            messages: vec![
                Message::user("What is the weather in Paris?"),
                Message {
                    role: Role::Assistant,
                    content: vec![
                        Block::Opaque(Opaque {
                            provider: PROVIDER.to_owned(),
                            data: json!({ "type": "thinking", "thinking": "", "signature": "EqQB" }),
                        }),
                        Block::Opaque(Opaque {
                            provider: "elsewhere".to_owned(),
                            data: json!({ "state": 1 }),
                        }),
                        Block::Text("Let me check the weather.".to_owned()),
                        Block::Text(String::new()),
                        Block::ToolCall(ToolCall {
                            id: "toolu_abc123".to_owned(),
                            name: "get_weather".to_owned(),
                            arguments: json!({ "location": "Paris" }),
                        }),
                    ],
                },
                Message {
                    role: Role::User,
                    content: vec![
                        Block::ToolResult {
                            call_id: "toolu_abc123".to_owned(),
                            content: "72°F and sunny".to_owned(),
                            is_error: false,
                        },
                        Block::ToolResult {
                            call_id: "toolu_def456".to_owned(),
                            content: "no such city".to_owned(),
                            is_error: true,
                        },
                    ],
                },
            ],
            tools: vec![ToolSpec {
                name: "get_weather".to_owned(),
                description: "Get current weather for a location".to_owned(),
                parameters: json!({
                    "type": "object",
                    "properties": { "location": { "type": "string" } },
                    "required": ["location"],
                }),
            }],
            max_output_tokens: 16000,
        }
    }

    #[test]
    fn a_request_becomes_a_streaming_messages_body() {
        let expected = json!({
            "model": "claude-opus-5-6",
            "max_tokens": 16000,
            "stream": true,
            "system": "You are the voice of the system.",
            "tools": [{
                "name": "get_weather",
                "description": "Get current weather for a location",
                "input_schema": {
                    "type": "object",
                    "properties": { "location": { "type": "string" } },
                    "required": ["location"]
                }
            }],
            "messages": [
                { "role": "user", "content": [
                    { "type": "text", "text": "What is the weather in Paris?" }
                ] },
                { "role": "assistant", "content": [
                    { "type": "thinking", "thinking": "", "signature": "EqQB" },
                    { "type": "text", "text": "Let me check the weather." },
                    { "type": "tool_use", "id": "toolu_abc123", "name": "get_weather", "input": { "location": "Paris" } }
                ] },
                { "role": "user", "content": [
                    { "type": "tool_result", "tool_use_id": "toolu_abc123", "content": "72°F and sunny" },
                    { "type": "tool_result", "tool_use_id": "toolu_def456", "content": "no such city", "is_error": true }
                ] }
            ]
        });

        assert_eq!(body("claude-opus-5-6", &request()), expected);
    }

    #[test]
    fn an_empty_system_prompt_and_tool_list_are_left_out() {
        let request = Request {
            system: String::new(),
            messages: vec![Message::user("Hello")],
            tools: Vec::new(),
            max_output_tokens: 256,
        };

        assert_eq!(
            body("claude-haiku-5-5", &request),
            json!({
                "model": "claude-haiku-5-5",
                "max_tokens": 256,
                "stream": true,
                "messages": [{ "role": "user", "content": [{ "type": "text", "text": "Hello" }] }]
            })
        );
    }
}
