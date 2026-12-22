use serde_json::json;

use super::*;

const TEXT: &str = r#"event: message_start
data: {"type": "message_start", "message": {"id": "msg_1nZdL29xx5MUA1yADyHTEsnR8uuvGzszyY", "type": "message", "role": "assistant", "content": [], "model": "claude-opus-5-6", "stop_reason": null, "stop_sequence": null, "usage": {"input_tokens": 25, "output_tokens": 1}}}

event: content_block_start
data: {"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}}

event: ping
data: {"type": "ping"}

event: content_block_delta
data: {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "Hello"}}

event: content_block_delta
data: {"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": "!"}}

event: content_block_stop
data: {"type": "content_block_stop", "index": 0}

event: message_delta
data: {"type": "message_delta", "delta": {"stop_reason": "end_turn", "stop_sequence":null}, "usage": {"output_tokens": 15}}

event: message_stop
data: {"type": "message_stop"}

"#;

const TOOL_CALL: &str = r#"event: message_start
data: {"type":"message_start","message":{"id":"msg_014p7gG3wDgGV9EUtLvnow3U","type":"message","role":"assistant","model":"claude-opus-5-6","stop_sequence":null,"usage":{"input_tokens":472,"output_tokens":2},"content":[],"stop_reason":null}}

event: content_block_start
data: {"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}

event: ping
data: {"type": "ping"}

event: content_block_delta
data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Okay"}}

event: content_block_delta
data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":", let's check: is it 72°F?"}}

event: content_block_stop
data: {"type":"content_block_stop","index":0}

event: content_block_start
data: {"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"toolu_01T1x1fJ34qAmk2tNTrN7Up6","name":"get_weather","input":{}}}

event: content_block_delta
data: {"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":""}}

event: content_block_delta
data: {"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"location\":"}}

event: content_block_delta
data: {"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":" \"San"}}

event: content_block_delta
data: {"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":" Francisc"}}

event: content_block_delta
data: {"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"o,"}}

event: content_block_delta
data: {"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":" CA\"}"}}

event: content_block_stop
data: {"type":"content_block_stop","index":1}

event: message_delta
data: {"type":"message_delta","delta":{"stop_reason":"tool_use","stop_sequence":null},"usage":{"output_tokens":89}}

event: message_stop
data: {"type":"message_stop"}

"#;

const THINKING: &str = r#"event: message_start
data: {"type": "message_start", "message": {"id": "msg_01...", "type": "message", "role": "assistant", "content": [], "model": "claude-opus-5-6", "stop_reason": null, "stop_sequence": null}}

event: content_block_start
data: {"type": "content_block_start", "index": 0, "content_block": {"type": "thinking", "thinking": "", "signature": ""}}

event: content_block_delta
data: {"type": "content_block_delta", "index": 0, "delta": {"type": "thinking_delta", "thinking": ""}}

event: content_block_delta
data: {"type": "content_block_delta", "index": 0, "delta": {"type": "thinking_delta", "thinking": "Checking the "}}

event: content_block_delta
data: {"type": "content_block_delta", "index": 0, "delta": {"type": "thinking_delta", "thinking": "calendar."}}

event: content_block_delta
data: {"type": "content_block_delta", "index": 0, "delta": {"type": "signature_delta", "signature": "EqQBCgIYAhIM1gbcDa9GJwZA2b3h"}}

event: content_block_stop
data: {"type": "content_block_stop", "index": 0}

event: content_block_start
data: {"type": "content_block_start", "index": 1, "content_block": {"type": "redacted_thinking", "data": "EmwKAhgBEgy3va3pzix"}}

event: content_block_stop
data: {"type": "content_block_stop", "index": 1}

event: content_block_start
data: {"type": "content_block_start", "index": 2, "content_block": {"type": "text", "text": ""}}

event: content_block_delta
data: {"type": "content_block_delta", "index": 2, "delta": {"type": "text_delta", "text": "You are free today."}}

event: content_block_stop
data: {"type": "content_block_stop", "index": 2}

event: message_delta
data: {"type": "message_delta", "delta": {"stop_reason": "end_turn", "stop_sequence": null}}

event: message_stop
data: {"type": "message_stop"}

"#;

struct Decoded {
    items: Vec<StreamItem>,
    outcome: Result<bool, ModelError>,
}

/// Feeds the stream in pieces of `size` bytes, stopping where a real
/// response would stop being read.
fn decode_in_pieces(stream: &str, size: usize) -> Decoded {
    let mut decoder = Decoder::default();
    let mut items = Vec::new();
    for chunk in stream.as_bytes().chunks(size) {
        match decoder.feed(chunk, &mut items) {
            Ok(false) => {}
            outcome => return Decoded { items, outcome },
        }
    }
    Decoded {
        items,
        outcome: Ok(false),
    }
}

fn decode(stream: &str) -> Decoded {
    decode_in_pieces(stream, usize::MAX)
}

fn complete(stream: &str) -> Vec<StreamItem> {
    let decoded = decode(stream);
    assert!(
        matches!(decoded.outcome, Ok(true)),
        "the response should be complete, got {:?}",
        decoded.outcome
    );
    decoded.items
}

fn text(delta: &str) -> StreamItem {
    StreamItem::TextDelta(delta.to_owned())
}

fn finish(stop_reason: StopReason, input_tokens: u64, output_tokens: u64) -> StreamItem {
    StreamItem::Finish {
        stop_reason,
        usage: Usage {
            input_tokens,
            output_tokens,
            ..Usage::default()
        },
    }
}

/// A whole response whose content block events are `blocks`.
fn message(blocks: &str, stop_reason: &str) -> String {
    format!(
        r#"event: message_start
data: {{"type":"message_start","message":{{"id":"msg_01","type":"message","role":"assistant","model":"claude-opus-5-6","content":[],"stop_reason":null,"stop_sequence":null,"usage":{{"input_tokens":10,"output_tokens":1}}}}}}

{blocks}event: message_delta
data: {{"type":"message_delta","delta":{{"stop_reason":"{stop_reason}","stop_sequence":null}},"usage":{{"output_tokens":7}}}}

event: message_stop
data: {{"type":"message_stop"}}

"#
    )
}

/// A response holding one call of the tool `draw`, with these argument
/// fragments.
fn tool_call(fragments: &[&str], closed: bool, stop_reason: &str) -> String {
    let mut blocks = String::from(
        r#"event: content_block_start
data: {"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"toolu_01","name":"draw","input":{}}}

"#,
    );
    for fragment in fragments {
        let delta = json!({
            "type": "content_block_delta",
            "index": 0,
            "delta": { "type": "input_json_delta", "partial_json": fragment },
        });
        blocks.push_str(&format!("event: content_block_delta\ndata: {delta}\n\n"));
    }
    if closed {
        blocks.push_str(
            "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
        );
    }
    message(&blocks, stop_reason)
}

#[test]
fn text_arrives_as_one_delta_per_event() {
    assert_eq!(
        complete(TEXT),
        [
            text("Hello"),
            text("!"),
            finish(StopReason::EndTurn, 25, 15)
        ]
    );
}

#[test]
fn a_tool_call_is_assembled_from_its_argument_fragments() {
    assert_eq!(
        complete(TOOL_CALL),
        [
            text("Okay"),
            text(", let's check: is it 72°F?"),
            StreamItem::ToolCall(ToolCall {
                id: "toolu_01T1x1fJ34qAmk2tNTrN7Up6".to_owned(),
                name: "get_weather".to_owned(),
                arguments: json!({ "location": "San Francisco, CA" }),
            }),
            finish(StopReason::ToolUse, 472, 89),
        ]
    );
}

#[test]
fn the_result_does_not_depend_on_how_the_bytes_are_split() {
    for stream in [TEXT, TOOL_CALL, THINKING] {
        let whole = complete(stream);
        for size in [1, 2, 3, 7, 64] {
            let decoded = decode_in_pieces(stream, size);
            assert!(matches!(decoded.outcome, Ok(true)));
            assert_eq!(decoded.items, whole, "in pieces of {size} bytes");
        }
    }
}

#[test]
fn a_tool_call_without_fragments_keeps_the_input_it_started_with() {
    let stream = tool_call(&[""], true, "tool_use");

    assert_eq!(
        complete(&stream)[0],
        StreamItem::ToolCall(ToolCall {
            id: "toolu_01".to_owned(),
            name: "draw".to_owned(),
            arguments: json!({}),
        })
    );
}

#[test]
fn each_stop_reason_is_reported() {
    let cases = [
        ("end_turn", StopReason::EndTurn),
        ("tool_use", StopReason::ToolUse),
        ("max_tokens", StopReason::MaxTokens),
        ("refusal", StopReason::Refusal),
        ("pause_turn", StopReason::Other("pause_turn".to_owned())),
        (
            "model_context_window_exceeded",
            StopReason::Other("model_context_window_exceeded".to_owned()),
        ),
    ];
    for (wire, expected) in cases {
        assert_eq!(complete(&message("", wire)), [finish(expected, 10, 7)]);
    }
}

#[test]
fn keep_alive_and_unknown_events_are_ignored() {
    let stream = TEXT.replace(
        "event: content_block_stop\n",
        ": keep-alive\n\nevent: ping\ndata: {\"type\": \"ping\"}\n\nevent: heartbeat\ndata: {\"type\": \"heartbeat\", \"beats\": [1, 2]}\n\nevent: content_block_stop\n",
    );
    assert_ne!(stream, TEXT);

    assert_eq!(complete(&stream), complete(TEXT));
}

#[test]
fn unknown_block_and_delta_types_are_ignored() {
    let stream = TEXT.replace(
        "event: content_block_stop\n",
        r#"event: content_block_delta
data: {"type": "content_block_delta", "index": 0, "delta": {"type": "citations_delta", "citation": {"type": "char_location"}}}

event: content_block_start
data: {"type": "content_block_start", "index": 1, "content_block": {"type": "server_tool_use", "id": "srvtoolu_01", "name": "web_search", "input": {}}}

event: content_block_delta
data: {"type": "content_block_delta", "index": 1, "delta": {"type": "input_json_delta", "partial_json": "{\"query\": 1}"}}

event: content_block_stop
data: {"type": "content_block_stop", "index": 1}

event: content_block_stop
"#,
    );
    assert_ne!(stream, TEXT);

    assert_eq!(complete(&stream), complete(TEXT));
}

#[test]
fn reasoning_blocks_come_back_whole_for_replay() {
    let reasoning = |data| {
        StreamItem::Opaque(Opaque {
            provider: "claude".to_owned(),
            data,
        })
    };

    assert_eq!(
        complete(THINKING),
        [
            reasoning(json!({
                "type": "thinking",
                "thinking": "Checking the calendar.",
                "signature": "EqQBCgIYAhIM1gbcDa9GJwZA2b3h",
            })),
            reasoning(json!({ "type": "redacted_thinking", "data": "EmwKAhgBEgy3va3pzix" })),
            text("You are free today."),
            finish(StopReason::EndTurn, 0, 0),
        ]
    );
}

#[test]
fn token_counts_are_cumulative_and_include_cached_input() {
    let stream = r#"event: message_start
data: {"type":"message_start","message":{"id":"msg_01G","type":"message","role":"assistant","model":"claude-opus-5-6","content":[],"stop_reason":null,"stop_sequence":null,"usage":{"input_tokens":2679,"cache_creation_input_tokens":100,"cache_read_input_tokens":0,"output_tokens":3}}}

event: message_delta
data: {"type":"message_delta","delta":{"stop_reason":null,"stop_sequence":null},"usage":{"output_tokens":200}}

event: message_delta
data: {"type":"message_delta","delta":{"stop_reason":"end_turn","stop_sequence":null},"usage":{"input_tokens":10682,"cache_creation_input_tokens":0,"cache_read_input_tokens":4000,"output_tokens":510,"server_tool_use":{"web_search_requests":1}}}

event: message_stop
data: {"type":"message_stop"}

"#;

    assert_eq!(
        complete(stream),
        [StreamItem::Finish {
            stop_reason: StopReason::EndTurn,
            usage: Usage {
                input_tokens: 14682,
                output_tokens: 510,
                cache_read_tokens: 4000,
                cache_write_tokens: 0,
            },
        }]
    );
}

#[test]
fn an_error_event_ends_the_stream_after_the_items_before_it() {
    let (before, _) = TEXT.split_once("event: content_block_delta").unwrap();
    let stream = format!(
        r#"{before}event: content_block_delta
data: {{"type": "content_block_delta", "index": 0, "delta": {{"type": "text_delta", "text": "Hel"}}}}

event: error
data: {{"type": "error", "error": {{"type": "overloaded_error", "message": "Overloaded"}}}}

event: content_block_delta
data: {{"type": "content_block_delta", "index": 0, "delta": {{"type": "text_delta", "text": "lo"}}}}

"#
    );

    let decoded = decode(&stream);

    assert_eq!(decoded.items, [text("Hel")]);
    let error = decoded.outcome.unwrap_err();
    assert!(
        matches!(&error, ModelError::Overloaded { message, .. } if message == "Overloaded"),
        "got {error:?}"
    );
    assert!(error.is_retryable());
}

#[test]
fn error_events_keep_their_kind() {
    let error_of = |kind: &str| {
        let stream = format!(
            "event: error\ndata: {{\"type\": \"error\", \"error\": {{\"type\": \"{kind}\", \"message\": \"no\"}}}}\n\n"
        );
        decode(&stream).outcome.unwrap_err()
    };

    assert!(matches!(
        error_of("rate_limit_error"),
        ModelError::RateLimited {
            retry_after: None,
            ..
        }
    ));
    assert!(matches!(
        error_of("authentication_error"),
        ModelError::Authentication { .. }
    ));
    let api = error_of("api_error");
    assert!(
        matches!(&api, ModelError::Provider { kind, message, retryable: true } if kind == "api_error" && message == "no"),
        "got {api:?}"
    );
    let invalid = error_of("invalid_request_error");
    assert!(matches!(
        invalid,
        ModelError::Provider {
            retryable: false,
            ..
        }
    ));
}

#[test]
fn a_truncated_stream_yields_what_arrived_and_is_not_complete() {
    let (truncated, _) = TOOL_CALL.split_once(" Francisc").unwrap();

    let decoded = decode(truncated);

    assert_eq!(
        decoded.items,
        [text("Okay"), text(", let's check: is it 72°F?")]
    );
    assert!(matches!(decoded.outcome, Ok(false)));
}

#[test]
fn a_tool_call_cut_off_by_the_token_limit_is_left_out() {
    let cut_inside = tool_call(&["{\"html\": \"<p>Hel"], true, "max_tokens");
    let never_closed = tool_call(&["{\"html\": \"<p>Hel"], false, "refusal");

    assert_eq!(
        complete(&cut_inside),
        [finish(StopReason::MaxTokens, 10, 7)]
    );
    assert_eq!(
        complete(&never_closed),
        [finish(StopReason::Refusal, 10, 7)]
    );
}

#[test]
fn a_broken_tool_call_in_a_turn_that_stopped_to_call_tools_is_malformed() {
    let streams = [
        tool_call(&["{\"html\": \"<p>Hel"], true, "tool_use"),
        tool_call(&["{\"html\": \"<p>Hello</p>\"}"], false, "tool_use"),
        tool_call(&["[1, 2]"], true, "tool_use"),
    ];
    for stream in streams {
        let decoded = decode(&stream);

        assert!(decoded.items.is_empty());
        let error = decoded.outcome.unwrap_err();
        assert!(
            matches!(&error, ModelError::MalformedStream(reason) if reason.contains("`draw`")),
            "got {error:?}"
        );
        assert!(!error.is_retryable());
    }
}

#[test]
fn events_that_break_the_protocol_are_malformed() {
    let streams = [
        "data: {not json\n\n",
        "data: {\"index\": 0}\n\n",
        "data: {\"type\":\"content_block_delta\",\"index\":3,\"delta\":{\"type\":\"text_delta\",\"text\":\"x\"}}\n\n",
        "data: {\"type\":\"content_block_stop\",\"index\":3}\n\n",
        "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"tool_use\",\"name\":\"draw\"}}\n\n",
        "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\"}}\n\n",
        "data: {\"type\":\"message_stop\"}\n\n",
    ];
    for stream in streams {
        let outcome = decode(stream).outcome;

        assert!(
            matches!(outcome, Err(ModelError::MalformedStream(_))),
            "{stream:?} gave {outcome:?}"
        );
    }
}
