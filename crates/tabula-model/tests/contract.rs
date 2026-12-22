use serde_json::{Value, json};
use tabula_model::{
    Block, Message, Opaque, Request, Role, StopReason, StreamItem, ToolCall, ToolSpec, Usage,
};

const REQUEST: &str = r#"{
  "system": "Be brief.",
  "messages": [
    { "role": "user", "content": [{ "text": "what is on my calendar today?" }] },
    { "role": "assistant", "content": [
      { "opaque": { "provider": "claude", "data": { "type": "thinking", "thinking": "", "signature": "EqQB" } } },
      { "text": "Let me check." },
      { "tool_call": { "id": "call_1", "name": "run_task", "arguments": { "task": "list today's events" } } }
    ] },
    { "role": "user", "content": [
      { "tool_result": { "call_id": "call_1", "content": "standup, review", "is_error": false } }
    ] }
  ],
  "tools": [
    { "name": "run_task", "description": "Run a task in the background.", "parameters": { "type": "object" } }
  ],
  "max_output_tokens": 1024
}"#;

const RESPONSE: &str = r#"[
  { "opaque": { "provider": "claude", "data": { "type": "thinking", "thinking": "", "signature": "EqQB" } } },
  { "text_delta": "Let me " },
  { "text_delta": "check." },
  { "tool_call": { "id": "call_1", "name": "run_task", "arguments": { "task": "list today's events" } } },
  { "finish": { "stop_reason": "tool_use", "usage": { "input_tokens": 12, "output_tokens": 34 } } }
]"#;

fn reasoning() -> Opaque {
    Opaque {
        provider: "claude".to_owned(),
        data: json!({ "type": "thinking", "thinking": "", "signature": "EqQB" }),
    }
}

fn call() -> ToolCall {
    ToolCall {
        id: "call_1".to_owned(),
        name: "run_task".to_owned(),
        arguments: json!({ "task": "list today's events" }),
    }
}

fn assistant_turn() -> Message {
    Message {
        role: Role::Assistant,
        content: vec![
            Block::Opaque(reasoning()),
            Block::Text("Let me check.".to_owned()),
            Block::ToolCall(call()),
        ],
    }
}

fn request() -> Request {
    Request {
        system: "Be brief.".to_owned(),
        messages: vec![
            Message::user("what is on my calendar today?"),
            assistant_turn(),
            Message {
                role: Role::User,
                content: vec![Block::ToolResult {
                    call_id: "call_1".to_owned(),
                    content: "standup, review".to_owned(),
                    is_error: false,
                }],
            },
        ],
        tools: vec![ToolSpec {
            name: "run_task".to_owned(),
            description: "Run a task in the background.".to_owned(),
            parameters: json!({ "type": "object" }),
        }],
        max_output_tokens: 1024,
    }
}

fn response() -> Vec<StreamItem> {
    vec![
        StreamItem::Opaque(reasoning()),
        StreamItem::TextDelta("Let me ".to_owned()),
        StreamItem::TextDelta("check.".to_owned()),
        StreamItem::ToolCall(call()),
        StreamItem::Finish {
            stop_reason: StopReason::ToolUse,
            usage: Usage {
                input_tokens: 12,
                output_tokens: 34,
                ..Usage::default()
            },
        },
    ]
}

#[test]
fn a_request_has_a_pinned_wire_shape() {
    assert_eq!(serde_json::from_str::<Request>(REQUEST).unwrap(), request());
    assert_eq!(
        serde_json::to_value(request()).unwrap(),
        serde_json::from_str::<Value>(REQUEST).unwrap()
    );
}

#[test]
fn a_response_has_a_pinned_wire_shape() {
    assert_eq!(
        serde_json::from_str::<Vec<StreamItem>>(RESPONSE).unwrap(),
        response()
    );
    assert_eq!(
        serde_json::to_value(response()).unwrap(),
        serde_json::from_str::<Value>(RESPONSE).unwrap()
    );
}

#[test]
fn stop_reasons_have_a_pinned_wire_shape() {
    let reasons = [
        StopReason::EndTurn,
        StopReason::ToolUse,
        StopReason::MaxTokens,
        StopReason::Refusal,
        StopReason::Other("pause_turn".to_owned()),
    ];

    assert_eq!(
        serde_json::to_value(&reasons).unwrap(),
        json!(["end_turn", "tool_use", "max_tokens", "refusal", { "other": "pause_turn" }])
    );
}

#[test]
fn unknown_fields_are_rejected() {
    let with_extra = REQUEST.replacen("\"system\"", "\"temperature\": 1, \"system\"", 1);
    assert_ne!(with_extra, REQUEST);

    assert!(serde_json::from_str::<Request>(&with_extra).is_err());
    assert!(serde_json::from_str::<StreamItem>(r#"{ "audio": "AAD/fwCA" }"#).is_err());
    assert!(
        serde_json::from_str::<Block>(
            r#"{ "tool_result": { "call_id": "call_1", "content": "", "is_error": false, "status": "ok" } }"#
        )
        .is_err()
    );
}

#[test]
fn cached_token_counts_are_written_only_when_there_are_any() {
    let usage = Usage {
        input_tokens: 4312,
        output_tokens: 7,
        cache_read_tokens: 4000,
        cache_write_tokens: 300,
    };
    let shape = json!({
        "input_tokens": 4312,
        "output_tokens": 7,
        "cache_read_tokens": 4000,
        "cache_write_tokens": 300
    });

    assert_eq!(serde_json::to_value(usage).unwrap(), shape);
    assert_eq!(serde_json::from_value::<Usage>(shape).unwrap(), usage);
}

#[test]
fn absorbing_a_response_rebuilds_the_turn_in_order() {
    let mut turn = Message::assistant();

    for item in response() {
        turn.absorb(&item);
    }

    assert_eq!(turn, assistant_turn());
}

#[test]
fn text_on_either_side_of_another_block_stays_separate() {
    let mut turn = Message {
        role: Role::Assistant,
        content: Vec::new(),
    };

    for item in [
        StreamItem::TextDelta("One".to_owned()),
        StreamItem::ToolCall(call()),
        StreamItem::TextDelta("Two".to_owned()),
    ] {
        turn.absorb(&item);
    }

    assert_eq!(
        turn.content,
        [
            Block::Text("One".to_owned()),
            Block::ToolCall(call()),
            Block::Text("Two".to_owned()),
        ]
    );
}

#[test]
fn a_turn_keeps_its_calls_whatever_the_stop_reason() {
    for stop_reason in [StopReason::MaxTokens, StopReason::Refusal] {
        let mut turn = Message::assistant();
        let mut items = response();
        items.pop();
        items.push(StreamItem::Finish {
            stop_reason,
            usage: Usage::default(),
        });

        for item in &items {
            turn.absorb(item);
        }

        assert_eq!(turn, assistant_turn());
    }
}

#[test]
fn stripping_opaque_blocks_keeps_everything_else_in_place() {
    let mut stripped = request();
    stripped.messages.push(Message {
        role: Role::Assistant,
        content: vec![Block::Opaque(reasoning())],
    });

    stripped.strip_opaque();

    let mut expected = request();
    expected.messages[1].content.remove(0);
    expected.messages.push(Message::assistant());
    assert_eq!(stripped, expected);
}
