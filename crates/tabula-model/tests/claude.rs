//! The Claude adapter against a stand-in for the API that listens on a free
//! local port and speaks just enough HTTP/1.1 to answer one request.

use std::time::Duration;

use serde_json::{Value, json};
use tabula_model::{
    Block, ClaudeModel, Message, Model, ModelError, Opaque, Request, ResponseStream, Role,
    StopReason, StreamItem, ToolCall, ToolSpec, Usage,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio::time::timeout;

const KEY: &str = "sk-ant-test-0123456789";
const PATIENCE: Duration = Duration::from_secs(10);

const TURN_START: &str = r#"event: message_start
data: {"type":"message_start","message":{"id":"msg_014p7gG3wDgGV9EUtLvnow3U","type":"message","role":"assistant","model":"claude-sonnet-5-6","stop_sequence":null,"usage":{"input_tokens":472,"output_tokens":2},"content":[],"stop_reason":null}}

event: content_block_start
data: {"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":"","signature":""}}

event: content_block_delta
data: {"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":""}}

event: content_block_delta
data: {"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"EqQBCgIYAhIM1gbcDa9GJwZA2b3h"}}

event: content_block_stop
data: {"type":"content_block_stop","index":0}

event: content_block_start
data: {"type":"content_block_start","index":1,"content_block":{"type":"text","text":""}}

event: ping
data: {"type": "ping"}

event: content_block_delta
data: {"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"Let me check"}}

"#;

const TURN_END: &str = r#"event: content_block_delta
data: {"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":" the weather."}}

event: content_block_stop
data: {"type":"content_block_stop","index":1}

event: content_block_start
data: {"type":"content_block_start","index":2,"content_block":{"type":"tool_use","id":"toolu_01T1x1fJ34qAmk2tNTrN7Up6","name":"get_weather","input":{}}}

event: content_block_delta
data: {"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":""}}

event: content_block_delta
data: {"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":"{\"location\":"}}

event: content_block_delta
data: {"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":" \"Par"}}

event: content_block_delta
data: {"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":"is\"}"}}

event: content_block_stop
data: {"type":"content_block_stop","index":2}

event: message_delta
data: {"type":"message_delta","delta":{"stop_reason":"tool_use","stop_sequence":null},"usage":{"output_tokens":89}}

event: message_stop
data: {"type":"message_stop"}

"#;

struct Received {
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Received {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(header, _)| header.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

/// Starts a server that reads one request, hands its connection to
/// `respond`, and then gives the request back.
async fn serve<F, Fut>(respond: F) -> (ClaudeModel, JoinHandle<Received>)
where
    F: FnOnce(TcpStream) -> Fut + Send + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let received = read_request(&mut socket).await;
        respond(socket).await;
        received
    });
    let model = ClaudeModel::new(KEY).unwrap().with_base_url(base_url);
    (model, server)
}

async fn read_request(socket: &mut TcpStream) -> Received {
    let mut bytes = Vec::new();
    let head_end = loop {
        if let Some(position) = bytes.windows(4).position(|window| window == b"\r\n\r\n") {
            break position + 4;
        }
        let mut buffer = [0; 4096];
        let read = socket.read(&mut buffer).await.unwrap();
        assert_ne!(read, 0, "the request ended inside its head");
        bytes.extend_from_slice(&buffer[..read]);
    };

    let head = String::from_utf8(bytes[..head_end].to_vec()).unwrap();
    let mut lines = head.trim_end().split("\r\n");
    let mut request_line = lines.next().unwrap().split(' ');
    let method = request_line.next().unwrap().to_owned();
    let path = request_line.next().unwrap().to_owned();
    let headers: Vec<(String, String)> = lines
        .map(|line| {
            let (name, value) = line.split_once(':').unwrap();
            (name.to_owned(), value.trim().to_owned())
        })
        .collect();

    let mut received = Received {
        method,
        path,
        headers,
        body: bytes[head_end..].to_vec(),
    };
    let length: usize = received.header("content-length").unwrap().parse().unwrap();
    while received.body.len() < length {
        let mut buffer = [0; 4096];
        let read = socket.read(&mut buffer).await.unwrap();
        assert_ne!(read, 0, "the request ended inside its body");
        received.body.extend_from_slice(&buffer[..read]);
    }
    received
}

async fn answer(socket: &mut TcpStream, status: &str, headers: &[(&str, &str)], body: &str) {
    let mut response = format!(
        "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\n",
        body.len()
    );
    for (name, value) in headers {
        response.push_str(&format!("{name}: {value}\r\n"));
    }
    response.push_str("\r\n");
    response.push_str(body);
    socket.write_all(response.as_bytes()).await.unwrap();
}

async fn start_events(socket: &mut TcpStream) {
    let head =
        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n";
    socket.write_all(head.as_bytes()).await.unwrap();
}

async fn send_events(socket: &mut TcpStream, events: &str) {
    let chunk = format!("{:x}\r\n{events}\r\n", events.len());
    socket.write_all(chunk.as_bytes()).await.unwrap();
    socket.flush().await.unwrap();
}

/// The client hangs up as soon as it has the whole message, so this last
/// write may find the connection already closed.
async fn end_events(socket: &mut TcpStream) {
    let _ = socket.write_all(b"0\r\n\r\n").await;
}

fn request() -> Request {
    Request {
        system: "You are the voice of the system.".to_owned(),
        messages: vec![Message::user("What is the weather in Paris?")],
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

fn text(delta: &str) -> StreamItem {
    StreamItem::TextDelta(delta.to_owned())
}

async fn next(stream: &mut ResponseStream) -> Option<Result<StreamItem, ModelError>> {
    timeout(PATIENCE, stream.next_item())
        .await
        .expect("the stream should not stall")
}

/// Everything the stream yields up to its end or its first error.
async fn drain(mut stream: ResponseStream) -> (Vec<StreamItem>, Option<ModelError>) {
    let mut items = Vec::new();
    while let Some(item) = next(&mut stream).await {
        match item {
            Ok(item) => items.push(item),
            Err(error) => {
                assert!(
                    next(&mut stream).await.is_none(),
                    "an error should be the last item"
                );
                return (items, Some(error));
            }
        }
    }
    (items, None)
}

/// The error of a request that the server answers with this status.
async fn rejection(
    status: &'static str,
    headers: &'static [(&'static str, &'static str)],
    body: String,
) -> ModelError {
    let (model, server) =
        serve(move |mut socket| async move { answer(&mut socket, status, headers, &body).await })
            .await;
    let error = model
        .stream(request())
        .await
        .expect_err("the request should be rejected");
    server.await.unwrap();
    error
}

fn error_body(kind: &str, message: &str) -> String {
    json!({
        "type": "error",
        "error": { "type": kind, "message": message },
        "request_id": "req_011CSHoEeqs5C35K2UUqR7Fy",
    })
    .to_string()
}

#[tokio::test]
async fn a_request_is_sent_and_its_streamed_reply_decoded() {
    let (model, server) = serve(|mut socket| async move {
        start_events(&mut socket).await;
        let (first, second) = TURN_START.split_at(TURN_START.len() - 9);
        let (third, fourth) = TURN_END.split_at(700);
        for events in [first, second, third, fourth] {
            send_events(&mut socket, events).await;
        }
        end_events(&mut socket).await;
    })
    .await;
    let model = model.with_model("claude-sonnet-5-6");

    let reply = tokio::spawn(async move {
        let stream = model.stream(request()).await.unwrap();
        drain(stream).await
    });
    let (items, error) = reply.await.unwrap();
    let received = server.await.unwrap();

    assert!(error.is_none(), "got {error:?}");
    assert_eq!(
        items,
        [
            StreamItem::Opaque(Opaque {
                provider: "claude".to_owned(),
                data: json!({
                    "type": "thinking",
                    "thinking": "",
                    "signature": "EqQBCgIYAhIM1gbcDa9GJwZA2b3h",
                }),
            }),
            text("Let me check"),
            text(" the weather."),
            StreamItem::ToolCall(ToolCall {
                id: "toolu_01T1x1fJ34qAmk2tNTrN7Up6".to_owned(),
                name: "get_weather".to_owned(),
                arguments: json!({ "location": "Paris" }),
            }),
            StreamItem::Finish {
                stop_reason: StopReason::ToolUse,
                usage: Usage {
                    input_tokens: 472,
                    output_tokens: 89,
                },
            },
        ]
    );

    assert_eq!(received.method, "POST");
    assert_eq!(received.path, "/v1/messages");
    assert_eq!(received.header("x-api-key"), Some(KEY));
    assert_eq!(received.header("anthropic-version"), Some("2026-10-21"));
    assert_eq!(received.header("content-type"), Some("application/json"));
    assert_eq!(received.header("authorization"), None);
    assert_eq!(
        serde_json::from_slice::<Value>(&received.body).unwrap(),
        json!({
            "model": "claude-sonnet-5-6",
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
            "messages": [{
                "role": "user",
                "content": [{ "type": "text", "text": "What is the weather in Paris?" }]
            }]
        })
    );
}

#[tokio::test]
async fn a_received_turn_is_replayed_as_it_came() {
    let (model, server) = serve(|mut socket| async move {
        start_events(&mut socket).await;
        send_events(&mut socket, TURN_START).await;
        send_events(&mut socket, TURN_END).await;
        end_events(&mut socket).await;
    })
    .await;
    let (items, error) = drain(model.stream(request()).await.unwrap()).await;
    server.await.unwrap();
    assert!(error.is_none(), "got {error:?}");
    let mut turn = Message {
        role: Role::Assistant,
        content: Vec::new(),
    };
    for item in &items {
        turn.absorb(item);
    }
    let mut follow_up = request();
    follow_up.messages.push(turn);
    follow_up.messages.push(Message {
        role: Role::User,
        content: vec![Block::ToolResult {
            call_id: "toolu_01T1x1fJ34qAmk2tNTrN7Up6".to_owned(),
            content: "72°F and sunny".to_owned(),
            is_error: false,
        }],
    });

    let (model, server) = serve(|mut socket| async move {
        answer(&mut socket, "529 Overloaded", &[], "").await;
    })
    .await;
    let _ = model.stream(follow_up).await;
    let received = server.await.unwrap();

    assert_eq!(
        serde_json::from_slice::<Value>(&received.body).unwrap()["messages"],
        json!([
            { "role": "user", "content": [
                { "type": "text", "text": "What is the weather in Paris?" }
            ] },
            { "role": "assistant", "content": [
                { "type": "thinking", "thinking": "", "signature": "EqQBCgIYAhIM1gbcDa9GJwZA2b3h" },
                { "type": "text", "text": "Let me check the weather." },
                { "type": "tool_use", "id": "toolu_01T1x1fJ34qAmk2tNTrN7Up6", "name": "get_weather", "input": { "location": "Paris" } }
            ] },
            { "role": "user", "content": [
                { "type": "tool_result", "tool_use_id": "toolu_01T1x1fJ34qAmk2tNTrN7Up6", "content": "72°F and sunny" }
            ] }
        ])
    );
}

#[tokio::test]
async fn a_rejected_key_is_an_authentication_error() {
    let body = error_body("authentication_error", "invalid x-api-key");

    let error = rejection("401 Unauthorized", &[], body).await;

    assert!(
        matches!(&error, ModelError::Authentication { message } if message == "invalid x-api-key"),
        "got {error:?}"
    );
    assert!(!error.is_retryable());
}

#[tokio::test]
async fn a_rate_limit_carries_the_wait_the_api_asked_for() {
    let body = error_body("rate_limit_error", "Too many requests");

    let error = rejection(
        "429 Too Many Requests",
        &[("retry-after", "7")],
        body.clone(),
    )
    .await;
    let without_a_wait = rejection("429 Too Many Requests", &[], body).await;

    assert!(
        matches!(
            &error,
            ModelError::RateLimited { message, retry_after: Some(wait) }
                if message == "Too many requests" && *wait == Duration::from_secs(7)
        ),
        "got {error:?}"
    );
    assert!(error.is_retryable());
    assert!(matches!(
        without_a_wait,
        ModelError::RateLimited {
            retry_after: None,
            ..
        }
    ));
}

#[tokio::test]
async fn an_overloaded_api_is_its_own_error() {
    let body = error_body("overloaded_error", "Overloaded");

    let error = rejection("529 Overloaded", &[], body).await;

    assert!(
        matches!(&error, ModelError::Overloaded { message } if message == "Overloaded"),
        "got {error:?}"
    );
    assert!(error.is_retryable());
}

#[tokio::test]
async fn other_statuses_carry_the_start_of_the_body() {
    let invalid = error_body("invalid_request_error", "max_tokens: Field required");
    let internal = error_body("api_error", "Internal server error");

    let rejected = rejection("400 Bad Request", &[], invalid.clone()).await;
    let failed = rejection("500 Internal Server Error", &[], internal).await;
    let gateway = rejection("502 Bad Gateway", &[], "<html>".repeat(1000)).await;

    assert!(
        matches!(&rejected, ModelError::Http { status: 400, body, retryable: false } if *body == invalid),
        "got {rejected:?}"
    );
    assert!(
        matches!(&failed, ModelError::Http { status: 500, body, retryable: true } if body.contains("api_error")),
        "got {failed:?}"
    );
    assert!(
        matches!(&gateway, ModelError::Http { status: 502, body, retryable: true } if body.len() == 500 && body.starts_with("<html><html>")),
        "got {gateway:?}"
    );
}

#[tokio::test]
async fn the_api_can_overrule_whether_a_status_is_worth_retrying() {
    let no = &[("x-should-retry", "false")];
    let yes = &[("x-should-retry", "true")];

    let internal = rejection("500 Internal Server Error", no, String::new()).await;
    let limited = rejection("429 Too Many Requests", no, String::new()).await;
    let overloaded = rejection("529 Overloaded", no, String::new()).await;
    let overruled = rejection("400 Bad Request", yes, String::new()).await;

    for (error, status) in [(internal, 500), (limited, 429), (overloaded, 529)] {
        assert!(
            matches!(&error, ModelError::Http { status: got, retryable: false, .. } if *got == status),
            "got {error:?}"
        );
        assert!(!error.is_retryable());
    }
    assert!(overruled.is_retryable());
}

#[tokio::test]
async fn the_key_never_appears_in_errors_or_debug_output() {
    let echoed = error_body("authentication_error", &format!("invalid x-api-key: {KEY}"));
    let rejected = rejection("401 Unauthorized", &[], echoed.clone()).await;
    let forbidden = rejection("403 Forbidden", &[], echoed).await;
    let (model, server) = serve(|mut socket| async move {
        start_events(&mut socket).await;
        let event = format!(
            "event: error\ndata: {{\"type\": \"error\", \"error\": {{\"type\": \"{KEY}\", \"message\": \"bad key {KEY}\"}}}}\n\n"
        );
        send_events(&mut socket, &event).await;
        end_events(&mut socket).await;
    })
    .await;
    let shown = format!("{model:?}");
    let (_, in_stream) = drain(model.stream(request()).await.unwrap()).await;
    server.await.unwrap();

    assert!(shown.contains("claude-opus-5-6"), "got {shown}");
    assert!(!shown.contains(KEY), "got {shown}");
    for error in [rejected, forbidden, in_stream.unwrap()] {
        let shown = format!("{error} {error:?}");
        assert!(shown.contains("[redacted]"), "got {shown}");
        assert!(!shown.contains(KEY), "got {shown}");
    }
}

#[tokio::test]
async fn an_error_event_ends_the_stream_after_the_items_before_it() {
    let (model, server) = serve(|mut socket| async move {
        start_events(&mut socket).await;
        send_events(&mut socket, TURN_START).await;
        send_events(
            &mut socket,
            "event: error\ndata: {\"type\": \"error\", \"error\": {\"type\": \"overloaded_error\", \"message\": \"Overloaded\"}}\n\n",
        )
        .await;
        end_events(&mut socket).await;
    })
    .await;

    let (items, error) = drain(model.stream(request()).await.unwrap()).await;
    server.await.unwrap();

    assert_eq!(items.last(), Some(&text("Let me check")));
    let error = error.unwrap();
    assert!(
        matches!(&error, ModelError::Overloaded { message } if message == "Overloaded"),
        "got {error:?}"
    );
    assert!(error.is_retryable());
}

#[tokio::test]
async fn a_stream_that_is_not_the_protocol_is_malformed() {
    let (model, server) = serve(|mut socket| async move {
        start_events(&mut socket).await;
        send_events(&mut socket, "event: message_start\ndata: <html>\n\n").await;
        end_events(&mut socket).await;
    })
    .await;

    let (items, error) = drain(model.stream(request()).await.unwrap()).await;
    server.await.unwrap();

    assert!(items.is_empty());
    let error = error.unwrap();
    assert!(
        matches!(error, ModelError::MalformedStream(_)),
        "got {error:?}"
    );
    assert!(!error.is_retryable());
}

#[tokio::test]
async fn a_connection_cut_inside_the_body_is_a_lost_connection() {
    let (model, server) = serve(|mut socket| async move {
        start_events(&mut socket).await;
        send_events(&mut socket, TURN_START).await;
        socket.shutdown().await.unwrap();
    })
    .await;

    let (items, error) = drain(model.stream(request()).await.unwrap()).await;
    server.await.unwrap();

    assert_eq!(items.last(), Some(&text("Let me check")));
    let error = error.unwrap();
    assert!(
        matches!(error, ModelError::ConnectionLost(Some(_))),
        "got {error:?}"
    );
    assert!(error.is_retryable());
}

#[tokio::test]
async fn a_body_that_ends_before_the_message_does_is_a_lost_connection() {
    let (model, server) = serve(|mut socket| async move {
        start_events(&mut socket).await;
        send_events(&mut socket, TURN_START).await;
        socket.write_all(b"0\r\n\r\n").await.unwrap();
    })
    .await;

    let (items, error) = drain(model.stream(request()).await.unwrap()).await;
    server.await.unwrap();

    assert_eq!(items.last(), Some(&text("Let me check")));
    let error = error.unwrap();
    assert!(
        matches!(error, ModelError::ConnectionLost(None)),
        "got {error:?}"
    );
    assert!(error.is_retryable());
}

#[tokio::test]
async fn dropping_the_stream_closes_the_request() {
    let (closed, was_closed) = oneshot::channel();
    let (model, server) = serve(|mut socket| async move {
        start_events(&mut socket).await;
        send_events(&mut socket, TURN_START).await;
        // The reply is left unfinished. The only way out of this read is the
        // client going away.
        let mut buffer = [0; 1];
        let read = socket.read(&mut buffer).await;
        let _ = closed.send(matches!(read, Ok(0) | Err(_)));
    })
    .await;
    let mut stream = model.stream(request()).await.unwrap();
    let first = next(&mut stream).await;
    assert!(matches!(first, Some(Ok(StreamItem::Opaque(_)))));

    drop(stream);

    let closed = timeout(PATIENCE, was_closed)
        .await
        .expect("the server should see the connection close");
    assert_eq!(closed, Ok(true));
    server.await.unwrap();
}

#[tokio::test]
async fn an_unreachable_api_is_a_connect_error() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    let model = ClaudeModel::new(KEY).unwrap().with_base_url(base_url);

    let error = model.stream(request()).await.unwrap_err();

    assert!(matches!(error, ModelError::Connect(_)), "got {error:?}");
    assert!(error.is_retryable());
    assert!(!format!("{error} {error:?}").contains(KEY));
}
