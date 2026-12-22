use serde::Deserialize;
use serde_json::{Value, json};

use super::{CacheLifetime, Effort, PROVIDER, PromptCache};
use crate::{Block, Message, ModelError, Request, Role, ToolSpec};

/// What the model is told about a call that got no result.
const NOT_RUN: &str = "This call was not run.";

/// The API reports a reasoning block that fails its check against the
/// conversation as a plain invalid request with no error code. Its
/// documentation names this sentence of the message as the one thing to
/// recognise it by.
const STALE_REASONING: &str = "The block is bound to a different conversation";

/// What a `ClaudeModel` adds to every request.
#[derive(Debug, Clone)]
pub(super) struct Settings {
    pub model: String,
    pub effort: Option<Effort>,
    pub cache: PromptCache,
    pub cache_lifetime: CacheLifetime,
}

impl Settings {
    fn cache_marker(&self) -> Value {
        match self.cache_lifetime {
            CacheLifetime::FiveMinutes => json!({ "type": "ephemeral" }),
            CacheLifetime::OneHour => json!({ "type": "ephemeral", "ttl": "1h" }),
        }
    }
}

/// The body of a streaming Messages API request.
pub(super) fn body(settings: &Settings, request: &Request) -> Value {
    let mut body = json!({
        "model": settings.model,
        "max_tokens": request.max_output_tokens,
        "stream": true,
        "messages": messages(&request.messages),
    });
    let mut system =
        (!request.system.is_empty()).then(|| json!({ "type": "text", "text": request.system }));
    let mut tools: Vec<Value> = request.tools.iter().map(tool).collect();

    if settings.cache != PromptCache::Off {
        // The API reads the tools before the system prompt, so a marker on
        // the later of the two covers both.
        if let Some(last) = system.as_mut().or(tools.last_mut()) {
            last["cache_control"] = settings.cache_marker();
        }
    }
    if settings.cache == PromptCache::Conversation {
        // At the top level, the API places the marker on the last block of
        // the conversation itself and moves it along as the history grows.
        body["cache_control"] = settings.cache_marker();
    }
    if let Some(system) = system {
        body["system"] = json!([system]);
    }
    if !tools.is_empty() {
        body["tools"] = Value::Array(tools);
    }
    if let Some(effort) = settings.effort {
        let effort = match effort {
            Effort::Low => "low",
            Effort::Medium => "medium",
            Effort::High => "high",
            Effort::XHigh => "xhigh",
            Effort::Max => "max",
        };
        body["output_config"] = json!({ "effort": effort });
    }
    body
}

/// A run of messages with one role, which the API takes as one message.
struct Turn<'a> {
    role: Role,
    blocks: Vec<&'a Block>,
}

/// The conversation in the shape the API accepts. Nothing here looks at the
/// messages after the one being shaped, so whatever precedes a reply is sent
/// the same way on every later request.
fn messages(history: &[Message]) -> Vec<Value> {
    let mut turns: Vec<Turn> = Vec::new();
    for message in history {
        let blocks = message.content.iter().filter(|block| is_sent(block));
        match turns.last_mut() {
            Some(turn) if turn.role == message.role => turn.blocks.extend(blocks),
            _ => {
                let blocks: Vec<_> = blocks.collect();
                // The API rejects a message with no content.
                if !blocks.is_empty() {
                    turns.push(Turn {
                        role: message.role,
                        blocks,
                    });
                }
            }
        }
    }

    let mut open_calls = Vec::new();
    turns
        .iter()
        .filter_map(|turn| match turn.role {
            Role::User => {
                let content = user_content(&turn.blocks, &open_calls);
                open_calls.clear();
                (!content.is_empty()).then(|| json!({ "role": "user", "content": content }))
            }
            Role::Assistant => {
                open_calls = turn
                    .blocks
                    .iter()
                    .filter_map(|block| match block {
                        Block::ToolCall(call) => Some(call.id.as_str()),
                        _ => None,
                    })
                    .collect();
                let content: Vec<Value> = turn.blocks.iter().copied().map(content_block).collect();
                Some(json!({ "role": "assistant", "content": content }))
            }
        })
        .collect()
}

fn is_sent(block: &Block) -> bool {
    match block {
        // The API rejects empty text blocks.
        Block::Text(text) => !text.is_empty(),
        Block::Opaque(opaque) => opaque.provider == PROVIDER,
        Block::ToolCall(_) | Block::ToolResult { .. } => true,
    }
}

/// The API wants exactly one result for every call of the turn before, ahead of anything
/// else in the message, and refuses a result for any other call. A result that answers no
/// call of that turn, or answers one a second time, is not sent.
fn user_content(blocks: &[&Block], open_calls: &[&str]) -> Vec<Value> {
    let (results, rest): (Vec<_>, Vec<_>) = blocks
        .iter()
        .copied()
        .partition(|block| matches!(block, Block::ToolResult { .. }));
    let result_of = |id: &str| {
        results
            .iter()
            .copied()
            .find(|block| matches!(block, Block::ToolResult { call_id, .. } if call_id == id))
    };
    open_calls
        .iter()
        .map(|id| match result_of(id) {
            Some(result) => content_block(result),
            None => tool_result(id, NOT_RUN, true),
        })
        .chain(rest.into_iter().map(content_block))
        .collect()
}

fn content_block(block: &Block) -> Value {
    match block {
        Block::Text(text) => json!({ "type": "text", "text": text }),
        Block::ToolCall(call) => json!({
            "type": "tool_use",
            "id": call.id,
            "name": call.name,
            "input": call.arguments,
        }),
        Block::ToolResult {
            call_id,
            content,
            is_error,
        } => tool_result(call_id, content, *is_error),
        Block::Opaque(opaque) => opaque.data.clone(),
    }
}

fn tool_result(call_id: &str, content: &str, is_error: bool) -> Value {
    let mut result = json!({
        "type": "tool_result",
        "tool_use_id": call_id,
        "content": content,
    });
    if is_error {
        result["is_error"] = json!(true);
    }
    result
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
    #[serde(default)]
    details: Value,
}

impl ApiError {
    /// A spend cap is reported as a rate limit, and only this code tells
    /// the two apart.
    pub fn is_spend_limit(&self) -> bool {
        let code = self.details.get("error_code").and_then(Value::as_str);
        self.kind == "rate_limit_error"
            && matches!(
                code,
                Some("enforced_spend_limit_reached" | "contract_spend_limit_reached")
            )
    }

    pub fn is_stale_reasoning(&self) -> bool {
        self.kind == "invalid_request_error" && self.message.contains(STALE_REASONING)
    }

    /// The error for one reported after the response had started.
    pub fn in_stream(self) -> ModelError {
        let spend_limit = self.is_spend_limit();
        let Self { kind, message, .. } = self;
        match kind.as_str() {
            "authentication_error" => ModelError::Authentication { message },
            "rate_limit_error" if spend_limit => ModelError::SpendLimit { message },
            "rate_limit_error" => ModelError::RateLimited {
                message,
                retry_after: None,
            },
            "overloaded_error" => ModelError::Overloaded {
                message,
                retry_after: None,
            },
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

    fn settings(cache: PromptCache) -> Settings {
        Settings {
            model: "claude-opus-5-6".to_owned(),
            effort: None,
            cache,
            cache_lifetime: CacheLifetime::FiveMinutes,
        }
    }

    fn uncached(request: &Request) -> Value {
        body(&settings(PromptCache::Off), request)
    }

    fn call(id: &str) -> Block {
        Block::ToolCall(ToolCall {
            id: id.to_owned(),
            name: "get_weather".to_owned(),
            arguments: json!({ "location": "Paris" }),
        })
    }

    fn result(call_id: &str, content: &str, is_error: bool) -> Block {
        Block::ToolResult {
            call_id: call_id.to_owned(),
            content: content.to_owned(),
            is_error,
        }
    }

    fn reasoning() -> Block {
        Block::Opaque(Opaque {
            provider: PROVIDER.to_owned(),
            data: json!({ "type": "thinking", "thinking": "", "signature": "EqQB" }),
        })
    }

    fn text(text: &str) -> Block {
        Block::Text(text.to_owned())
    }

    fn assistant(content: Vec<Block>) -> Message {
        Message {
            role: Role::Assistant,
            content,
        }
    }

    fn user(content: Vec<Block>) -> Message {
        Message {
            role: Role::User,
            content,
        }
    }

    fn weather_tool() -> ToolSpec {
        ToolSpec {
            name: "get_weather".to_owned(),
            description: "Get current weather for a location".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": { "location": { "type": "string" } },
                "required": ["location"],
            }),
        }
    }

    fn conversation(messages: Vec<Message>) -> Request {
        Request {
            system: String::new(),
            messages,
            tools: Vec::new(),
            max_output_tokens: 256,
        }
    }

    fn request() -> Request {
        Request {
            system: "You are the voice of the system.".to_owned(),
            messages: vec![
                Message::user("What is the weather in Paris?"),
                assistant(vec![
                    reasoning(),
                    Block::Opaque(Opaque {
                        provider: "elsewhere".to_owned(),
                        data: json!({ "state": 1 }),
                    }),
                    text("Let me check the weather."),
                    text(""),
                    call("toolu_abc123"),
                    call("toolu_def456"),
                ]),
                user(vec![
                    result("toolu_abc123", "72°F and sunny", false),
                    result("toolu_def456", "no such city", true),
                ]),
            ],
            tools: vec![weather_tool()],
            max_output_tokens: 16000,
        }
    }

    #[test]
    fn a_request_becomes_a_streaming_messages_body() {
        let expected = json!({
            "model": "claude-opus-5-6",
            "max_tokens": 16000,
            "stream": true,
            "system": [{ "type": "text", "text": "You are the voice of the system." }],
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
                    { "type": "tool_use", "id": "toolu_abc123", "name": "get_weather", "input": { "location": "Paris" } },
                    { "type": "tool_use", "id": "toolu_def456", "name": "get_weather", "input": { "location": "Paris" } }
                ] },
                { "role": "user", "content": [
                    { "type": "tool_result", "tool_use_id": "toolu_abc123", "content": "72°F and sunny" },
                    { "type": "tool_result", "tool_use_id": "toolu_def456", "content": "no such city", "is_error": true }
                ] }
            ]
        });

        assert_eq!(uncached(&request()), expected);
    }

    #[test]
    fn an_empty_system_prompt_and_tool_list_are_left_out() {
        let request = conversation(vec![Message::user("Hello")]);

        assert_eq!(
            body(
                &Settings {
                    model: "claude-haiku-5-5".to_owned(),
                    ..settings(PromptCache::Off)
                },
                &request
            ),
            json!({
                "model": "claude-haiku-5-5",
                "max_tokens": 256,
                "stream": true,
                "messages": [{ "role": "user", "content": [{ "type": "text", "text": "Hello" }] }]
            })
        );
    }

    #[test]
    fn a_message_with_nothing_to_send_is_left_out_and_its_neighbours_become_one() {
        let request = conversation(vec![
            Message::user("Hello"),
            assistant(Vec::new()),
            Message::user("Are you there?"),
            assistant(vec![text("")]),
            user(Vec::new()),
            assistant(vec![reasoning()]),
            Message::user("Hello?"),
        ]);

        assert_eq!(
            uncached(&request)["messages"],
            json!([
                { "role": "user", "content": [
                    { "type": "text", "text": "Hello" },
                    { "type": "text", "text": "Are you there?" }
                ] },
                { "role": "assistant", "content": [
                    { "type": "thinking", "thinking": "", "signature": "EqQB" }
                ] },
                { "role": "user", "content": [{ "type": "text", "text": "Hello?" }] }
            ])
        );
    }

    #[test]
    fn a_call_without_a_result_is_answered_as_not_run() {
        let request = conversation(vec![
            Message::user("Weather in Paris and Rome?"),
            assistant(vec![
                call("toolu_1"),
                reasoning(),
                call("toolu_2"),
                call("toolu_3"),
            ]),
            user(vec![text("Never mind."), result("toolu_2", "sunny", false)]),
            assistant(vec![text("All right.")]),
            Message::user("Thanks."),
        ]);

        assert_eq!(
            uncached(&request)["messages"],
            json!([
                { "role": "user", "content": [
                    { "type": "text", "text": "Weather in Paris and Rome?" }
                ] },
                { "role": "assistant", "content": [
                    { "type": "tool_use", "id": "toolu_1", "name": "get_weather", "input": { "location": "Paris" } },
                    { "type": "thinking", "thinking": "", "signature": "EqQB" },
                    { "type": "tool_use", "id": "toolu_2", "name": "get_weather", "input": { "location": "Paris" } },
                    { "type": "tool_use", "id": "toolu_3", "name": "get_weather", "input": { "location": "Paris" } }
                ] },
                { "role": "user", "content": [
                    { "type": "tool_result", "tool_use_id": "toolu_1", "content": "This call was not run.", "is_error": true },
                    { "type": "tool_result", "tool_use_id": "toolu_2", "content": "sunny" },
                    { "type": "tool_result", "tool_use_id": "toolu_3", "content": "This call was not run.", "is_error": true },
                    { "type": "text", "text": "Never mind." }
                ] },
                { "role": "assistant", "content": [{ "type": "text", "text": "All right." }] },
                { "role": "user", "content": [{ "type": "text", "text": "Thanks." }] }
            ])
        );
    }

    #[test]
    fn a_result_that_answers_no_call_of_the_turn_before_is_not_sent() {
        let request = conversation(vec![
            Message::user("Weather in Paris?"),
            assistant(vec![call("toolu_1")]),
            user(vec![text("Never mind.")]),
            assistant(vec![text("All right.")]),
            user(vec![result("toolu_1", "sunny", false)]),
            assistant(vec![call("toolu_2")]),
            user(vec![
                result("toolu_2", "rain", false),
                result("toolu_2", "rain again", false),
                result("toolu_9", "stray", false),
            ]),
        ]);

        assert_eq!(
            uncached(&request)["messages"],
            json!([
                { "role": "user", "content": [{ "type": "text", "text": "Weather in Paris?" }] },
                { "role": "assistant", "content": [
                    { "type": "tool_use", "id": "toolu_1", "name": "get_weather", "input": { "location": "Paris" } }
                ] },
                { "role": "user", "content": [
                    { "type": "tool_result", "tool_use_id": "toolu_1", "content": NOT_RUN, "is_error": true },
                    { "type": "text", "text": "Never mind." }
                ] },
                { "role": "assistant", "content": [{ "type": "text", "text": "All right." }] },
                { "role": "assistant", "content": [
                    { "type": "tool_use", "id": "toolu_2", "name": "get_weather", "input": { "location": "Paris" } }
                ] },
                { "role": "user", "content": [
                    { "type": "tool_result", "tool_use_id": "toolu_2", "content": "rain" }
                ] }
            ])
        );
    }

    #[test]
    fn tool_results_go_ahead_of_the_other_blocks_of_their_message() {
        let request = conversation(vec![
            Message::user("Weather in Paris and Rome?"),
            assistant(vec![call("toolu_1"), call("toolu_2")]),
            user(vec![
                text("It is 09:14."),
                result("toolu_1", "sunny", false),
                text("The user opened the calendar."),
                result("toolu_2", "rain", false),
            ]),
        ]);

        assert_eq!(
            uncached(&request)["messages"][2]["content"],
            json!([
                { "type": "tool_result", "tool_use_id": "toolu_1", "content": "sunny" },
                { "type": "tool_result", "tool_use_id": "toolu_2", "content": "rain" },
                { "type": "text", "text": "It is 09:14." },
                { "type": "text", "text": "The user opened the calendar." }
            ])
        );
    }

    #[test]
    fn a_growing_history_is_sent_the_same_way_each_time() {
        let history = request().messages;
        let mut longer = history.clone();
        longer.push(assistant(vec![reasoning(), call("toolu_9")]));
        longer.push(Message::user("Stop."));

        let before = uncached(&conversation(history));
        let after = uncached(&conversation(longer));

        let before = before["messages"].as_array().unwrap();
        assert_eq!(
            after["messages"].as_array().unwrap()[..before.len()],
            before[..]
        );
    }

    #[test]
    fn the_stable_start_of_a_request_and_its_conversation_are_cached() {
        let cached = |cache| body(&settings(cache), &request());
        let marker = json!({ "type": "ephemeral" });

        let conversation = cached(PromptCache::Conversation);
        let prefix = cached(PromptCache::Prefix);
        let off = cached(PromptCache::Off);

        assert_eq!(conversation["cache_control"], marker);
        assert_eq!(conversation["system"][0]["cache_control"], marker);
        assert_eq!(prefix.get("cache_control"), None);
        assert_eq!(prefix["system"][0]["cache_control"], marker);
        assert_eq!(off.get("cache_control"), None);
        assert_eq!(off["system"][0].get("cache_control"), None);
        for body in [&conversation, &prefix, &off] {
            assert_eq!(body["tools"][0].get("cache_control"), None);
            assert_eq!(body["messages"], off["messages"]);
        }
    }

    #[test]
    fn without_a_system_prompt_the_last_tool_carries_the_cache_marker() {
        let request = Request {
            system: String::new(),
            tools: vec![weather_tool(), weather_tool()],
            ..request()
        };

        let body = body(&settings(PromptCache::Prefix), &request);

        assert_eq!(body.get("system"), None);
        assert_eq!(body["tools"][0].get("cache_control"), None);
        assert_eq!(
            body["tools"][1]["cache_control"],
            json!({ "type": "ephemeral" })
        );
    }

    #[test]
    fn an_hour_long_cache_is_asked_for_on_every_marker() {
        let settings = Settings {
            cache_lifetime: CacheLifetime::OneHour,
            ..settings(PromptCache::Conversation)
        };
        let marker = json!({ "type": "ephemeral", "ttl": "1h" });

        let body = body(&settings, &request());

        assert_eq!(body["cache_control"], marker);
        assert_eq!(body["system"][0]["cache_control"], marker);
    }

    #[test]
    fn effort_is_sent_only_when_it_is_set() {
        let with = |effort| {
            let settings = Settings {
                effort: Some(effort),
                ..settings(PromptCache::Off)
            };
            body(&settings, &request())["output_config"].clone()
        };

        assert_eq!(uncached(&request()).get("output_config"), None);
        assert_eq!(with(Effort::Low), json!({ "effort": "low" }));
        assert_eq!(with(Effort::Medium), json!({ "effort": "medium" }));
        assert_eq!(with(Effort::High), json!({ "effort": "high" }));
        assert_eq!(with(Effort::XHigh), json!({ "effort": "xhigh" }));
        assert_eq!(with(Effort::Max), json!({ "effort": "max" }));
    }

    #[test]
    fn a_spend_cap_is_told_from_a_rate_limit_by_its_code() {
        let error = |details: Value| {
            serde_json::from_value::<ApiError>(json!({
                "type": "rate_limit_error",
                "message": "You have reached your API usage limits",
                "details": details,
            }))
            .unwrap()
        };

        for code in [
            "enforced_spend_limit_reached",
            "contract_spend_limit_reached",
        ] {
            let capped = error(json!({ "error_code": code }));
            assert!(capped.is_spend_limit());
            let in_stream = capped.in_stream();
            assert!(
                matches!(in_stream, ModelError::SpendLimit { .. }),
                "got {in_stream:?}"
            );
            assert!(!in_stream.is_retryable());
        }
        for details in [
            json!({ "error_code": "ramp_limit_exceeded" }),
            json!({ "error_code": "schema_compilation_rate_limit_exceeded" }),
            json!({}),
            Value::Null,
            json!("enforced_spend_limit_reached"),
        ] {
            let limited = error(details).in_stream();
            assert!(
                matches!(limited, ModelError::RateLimited { .. }),
                "got {limited:?}"
            );
            assert!(limited.is_retryable());
        }
    }
}
