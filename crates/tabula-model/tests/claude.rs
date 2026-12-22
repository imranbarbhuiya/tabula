//! The Claude adapter against a stand-in for the API that listens on a free
//! local port and speaks just enough HTTP/1.1 to answer its requests.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tabula_model::claude::{CacheLifetime, Effort, PromptCache};
use tabula_model::{
    Block, ClaudeModel, Message, Model, ModelError, Opaque, Request, ResponseStream, Role,
    StopReason, StreamItem, ToolCall, ToolSpec, Usage,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio::time::{sleep, timeout};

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
        let received = read_request(&mut socket).await.unwrap();
        respond(socket).await;
        received
    });
    let model = ClaudeModel::new(KEY)
        .unwrap()
        .with_base_url(base_url)
        .unwrap();
    (model, server)
}

/// What a server that keeps answering has seen so far.
#[derive(Clone, Default)]
struct Seen {
    connections: Arc<AtomicUsize>,
    requests: Arc<Mutex<Vec<Received>>>,
}

impl Seen {
    /// The `messages` of each request body, oldest first.
    fn histories(&self) -> Vec<Value> {
        let requests = self.requests.lock().unwrap();
        requests
            .iter()
            .map(|received| {
                serde_json::from_slice::<Value>(&received.body).unwrap()["messages"].take()
            })
            .collect()
    }
}

/// Starts a server that answers the nth request it gets, on whichever
/// connection, with the events of the nth reply, and leaves each connection
/// open for the next request. As on a real network, the end of a body
/// arrives a moment after its last event.
async fn serve_replies(replies: Vec<String>) -> (ClaudeModel, Seen) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base_url = format!("http://{}", listener.local_addr().unwrap());
    let seen = Seen::default();
    let replies = Arc::new(replies);
    let server = seen.clone();
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            server.connections.fetch_add(1, Ordering::SeqCst);
            let (server, replies) = (server.clone(), Arc::clone(&replies));
            tokio::spawn(async move {
                while let Some(received) = read_request(&mut socket).await {
                    let turn = {
                        let mut requests = server.requests.lock().unwrap();
                        requests.push(received);
                        requests.len() - 1
                    };
                    start_events(&mut socket).await;
                    send_events(&mut socket, &replies[turn]).await;
                    sleep(Duration::from_millis(50)).await;
                    end_events(&mut socket).await;
                }
            });
        }
    });
    let model = ClaudeModel::new(KEY)
        .unwrap()
        .with_base_url(base_url)
        .unwrap();
    (model, seen)
}

/// The next request on the connection, or `None` when the client closed it
/// instead of sending one.
async fn read_request(socket: &mut TcpStream) -> Option<Received> {
    let mut bytes = Vec::new();
    let head_end = loop {
        if let Some(position) = bytes.windows(4).position(|window| window == b"\r\n\r\n") {
            break position + 4;
        }
        let mut buffer = [0; 4096];
        let read = socket.read(&mut buffer).await.unwrap_or(0);
        if read == 0 {
            assert!(bytes.is_empty(), "the request ended inside its head");
            return None;
        }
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
    Some(received)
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

/// A client that stopped reading has hung up, so this last write may find
/// the connection already closed.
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
                    ..Usage::default()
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
            "cache_control": { "type": "ephemeral" },
            "system": [{
                "type": "text",
                "text": "You are the voice of the system.",
                "cache_control": { "type": "ephemeral" }
            }],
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
    let mut turn = Message::assistant();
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
        matches!(&error, ModelError::Overloaded { message, .. } if message == "Overloaded"),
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
        matches!(&rejected, ModelError::Http { status: 400, body, retryable: false, .. } if *body == invalid),
        "got {rejected:?}"
    );
    assert!(
        matches!(&failed, ModelError::Http { status: 500, body, retryable: true, .. } if body.contains("api_error")),
        "got {failed:?}"
    );
    assert!(
        matches!(&gateway, ModelError::Http { status: 502, body, retryable: true, .. } if body.len() == 500 && body.starts_with("<html><html>")),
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
        matches!(&error, ModelError::Overloaded { message, .. } if message == "Overloaded"),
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
    let model = ClaudeModel::new(KEY)
        .unwrap()
        .with_base_url(base_url)
        .unwrap();

    let error = model.stream(request()).await.unwrap_err();

    assert!(matches!(error, ModelError::Connect(_)), "got {error:?}");
    assert!(error.is_retryable());
    assert!(!format!("{error} {error:?}").contains(KEY));
}

fn event(data: Value) -> String {
    format!(
        "event: {}\ndata: {data}\n\n",
        data["type"].as_str().unwrap()
    )
}

/// The events of a whole reply whose content block events are `blocks`.
fn reply(blocks: &str, stop_reason: &str) -> String {
    let start = event(json!({
        "type": "message_start",
        "message": {
            "id": "msg_014p7gG3wDgGV9EUtLvnow3U", "type": "message", "role": "assistant",
            "model": "claude-opus-5-6", "content": [], "stop_reason": null, "stop_sequence": null,
            "usage": {
                "input_tokens": 12, "cache_creation_input_tokens": 300,
                "cache_read_input_tokens": 4000, "output_tokens": 1
            }
        }
    }));
    let delta = event(json!({
        "type": "message_delta",
        "delta": { "stop_reason": stop_reason, "stop_sequence": null },
        "usage": { "output_tokens": 7 }
    }));
    let stop = event(json!({ "type": "message_stop" }));
    [start.as_str(), blocks, &delta, &stop].concat()
}

fn block(index: u64, start: Value, delta: Value, complete: bool) -> String {
    let mut events = event(json!({
        "type": "content_block_start", "index": index, "content_block": start
    }));
    events += &event(json!({ "type": "content_block_delta", "index": index, "delta": delta }));
    if complete {
        events += &event(json!({ "type": "content_block_stop", "index": index }));
    }
    events
}

fn text_block(index: u64, text: &str) -> String {
    block(
        index,
        json!({ "type": "text", "text": "" }),
        json!({ "type": "text_delta", "text": text }),
        true,
    )
}

fn reasoning_block(index: u64) -> String {
    block(
        index,
        json!({ "type": "thinking", "thinking": "", "signature": "" }),
        json!({ "type": "signature_delta", "signature": "EqQBCgIYAhIM1gbcDa9GJwZA2b3h" }),
        true,
    )
}

/// A call of `get_weather`, whole or cut off inside its arguments.
fn call_block(index: u64, id: &str, complete: bool) -> String {
    let arguments = if complete {
        r#"{"location": "Paris"}"#
    } else {
        r#"{"location": "Par"#
    };
    block(
        index,
        json!({ "type": "tool_use", "id": id, "name": "get_weather", "input": {} }),
        json!({ "type": "input_json_delta", "partial_json": arguments }),
        complete,
    )
}

/// One pass of the loop the crate documents: the whole reply is absorbed
/// into a turn, and the turn is appended whatever the stop reason.
async fn take_turn(model: &ClaudeModel, history: &mut Vec<Message>) -> StopReason {
    let request = Request {
        messages: history.clone(),
        ..request()
    };
    let (items, error) = drain(model.stream(request).await.unwrap()).await;
    assert!(error.is_none(), "got {error:?}");
    let mut turn = Message::assistant();
    for item in &items {
        turn.absorb(item);
    }
    history.push(turn);
    match items.last() {
        Some(StreamItem::Finish { stop_reason, .. }) => stop_reason.clone(),
        other => panic!("the reply should end with a finish, got {other:?}"),
    }
}

/// The rules the API holds a conversation to before it answers.
fn assert_accepted(messages: &Value) {
    let messages = messages.as_array().unwrap();
    let role = |message: &Value| message["role"].as_str().unwrap().to_owned();
    assert_eq!(role(&messages[0]), "user", "the first message");
    assert_eq!(
        role(&messages[messages.len() - 1]),
        "user",
        "the last message"
    );

    let mut open_calls: Vec<String> = Vec::new();
    for (index, message) in messages.iter().enumerate() {
        let content = message["content"].as_array().unwrap();
        assert!(!content.is_empty(), "message {index} has no content");
        if index > 0 {
            assert_ne!(role(message), role(&messages[index - 1]), "message {index}");
        }
        let kind = |block: &Value| block["type"].as_str().unwrap().to_owned();
        let id_of = |key: &str, block: &Value| block[key].as_str().unwrap().to_owned();
        for block in content {
            assert_ne!(
                block["text"],
                json!(""),
                "message {index} has an empty text"
            );
        }
        if role(message) == "assistant" {
            open_calls = content
                .iter()
                .filter(|block| kind(block) == "tool_use")
                .map(|block| id_of("id", block))
                .collect();
            continue;
        }
        let results = content
            .iter()
            .take_while(|block| kind(block) == "tool_result")
            .count();
        assert!(
            content[results..]
                .iter()
                .all(|block| kind(block) != "tool_result"),
            "message {index} has a tool result after another kind of block"
        );
        let mut answered: Vec<String> = content[..results]
            .iter()
            .map(|block| id_of("tool_use_id", block))
            .collect();
        answered.sort();
        open_calls.sort();
        assert_eq!(
            answered, open_calls,
            "the calls answered by message {index}"
        );
        open_calls.clear();
    }
}

#[tokio::test]
async fn every_history_the_documented_loop_builds_is_one_the_api_accepts() {
    let cut_off_call = [reasoning_block(0), call_block(1, "toolu_01", false)].concat();
    let whole_and_cut_off_call = [
        text_block(0, "Checking."),
        call_block(1, "toolu_02", true),
        call_block(2, "toolu_03", false),
    ]
    .concat();
    let two_calls = [
        reasoning_block(0),
        call_block(1, "toolu_04", true),
        call_block(2, "toolu_05", true),
    ]
    .concat();
    let (model, seen) = serve_replies(vec![
        reply("", "end_turn"),
        reply("", "refusal"),
        reply(&cut_off_call, "max_tokens"),
        reply(&whole_and_cut_off_call, "max_tokens"),
        reply(
            &whole_and_cut_off_call.replace("toolu_0", "toolu_1"),
            "refusal",
        ),
        reply(&two_calls, "tool_use"),
        reply(&text_block(0, "Sunny in both."), "end_turn"),
        reply(&text_block(0, "You are welcome."), "end_turn"),
    ])
    .await;
    let mut history = vec![Message::user("What is the weather in Paris?")];

    for (expected, next) in [
        (StopReason::EndTurn, "Are you there?"),
        (StopReason::Refusal, "And in Rome?"),
        (StopReason::MaxTokens, "Go on."),
        (StopReason::MaxTokens, "Go on."),
        (StopReason::Refusal, "Then both, please."),
    ] {
        assert_eq!(take_turn(&model, &mut history).await, expected);
        history.push(Message::user(next));
    }
    assert_eq!(take_turn(&model, &mut history).await, StopReason::ToolUse);
    history.push(Message {
        role: Role::User,
        content: vec![
            Block::Text("It is 09:14.".to_owned()),
            Block::ToolResult {
                call_id: "toolu_05".to_owned(),
                content: "rain".to_owned(),
                is_error: false,
            },
            Block::ToolResult {
                call_id: "toolu_04".to_owned(),
                content: "sun".to_owned(),
                is_error: false,
            },
        ],
    });
    assert_eq!(take_turn(&model, &mut history).await, StopReason::EndTurn);
    history.push(Message::user("Thanks."));
    assert_eq!(take_turn(&model, &mut history).await, StopReason::EndTurn);

    let histories = seen.histories();
    assert_eq!(histories.len(), 8);
    for messages in &histories {
        assert_accepted(messages);
    }
    let call = |id: &str| json!({ "type": "tool_use", "id": id, "name": "get_weather", "input": { "location": "Paris" } });
    let not_run = |id: &str| json!({ "type": "tool_result", "tool_use_id": id, "content": "This call was not run.", "is_error": true });
    let said = |text: &str| json!({ "type": "text", "text": text });
    let reasoning =
        json!({ "type": "thinking", "thinking": "", "signature": "EqQBCgIYAhIM1gbcDa9GJwZA2b3h" });
    assert_eq!(
        histories[7],
        json!([
            { "role": "user", "content": [
                said("What is the weather in Paris?"), said("Are you there?"), said("And in Rome?")
            ] },
            { "role": "assistant", "content": [reasoning] },
            { "role": "user", "content": [said("Go on.")] },
            { "role": "assistant", "content": [said("Checking."), call("toolu_02")] },
            { "role": "user", "content": [not_run("toolu_02"), said("Go on.")] },
            { "role": "assistant", "content": [said("Checking."), call("toolu_12")] },
            { "role": "user", "content": [not_run("toolu_12"), said("Then both, please.")] },
            { "role": "assistant", "content": [reasoning, call("toolu_04"), call("toolu_05")] },
            { "role": "user", "content": [
                { "type": "tool_result", "tool_use_id": "toolu_04", "content": "sun" },
                { "type": "tool_result", "tool_use_id": "toolu_05", "content": "rain" },
                said("It is 09:14.")
            ] },
            { "role": "assistant", "content": [said("Sunny in both.")] },
            { "role": "user", "content": [said("Thanks.")] }
        ])
    );
}

#[tokio::test]
async fn consecutive_turns_share_one_connection() {
    let turns = 5;
    let (model, seen) =
        serve_replies(vec![reply(&text_block(0, "Hello."), "end_turn"); turns]).await;

    for _ in 0..turns {
        let (items, error) = drain(model.stream(request()).await.unwrap()).await;
        assert!(error.is_none(), "got {error:?}");
        assert!(matches!(items.last(), Some(StreamItem::Finish { .. })));
    }

    assert_eq!(seen.requests.lock().unwrap().len(), turns);
    assert_eq!(seen.connections.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn cached_input_is_counted_apart_and_within_the_whole_prompt() {
    let (model, _seen) = serve_replies(vec![reply(&text_block(0, "Hello."), "end_turn")]).await;

    let (items, error) = drain(model.stream(request()).await.unwrap()).await;

    assert!(error.is_none(), "got {error:?}");
    assert_eq!(
        items.last(),
        Some(&StreamItem::Finish {
            stop_reason: StopReason::EndTurn,
            usage: Usage {
                input_tokens: 4312,
                output_tokens: 7,
                cache_read_tokens: 4000,
                cache_write_tokens: 300,
            },
        })
    );
}

#[tokio::test]
async fn effort_and_caching_are_settings_of_the_model() {
    let (model, seen) = serve_replies(vec![reply("", "end_turn"); 2]).await;
    let writer = model
        .clone()
        .with_effort(Effort::Low)
        .with_prompt_cache(PromptCache::Prefix)
        .with_cache_lifetime(CacheLifetime::OneHour);
    let plain = model.with_prompt_cache(PromptCache::Off);

    drain(writer.stream(request()).await.unwrap()).await;
    drain(plain.stream(request()).await.unwrap()).await;

    let bodies: Vec<Value> = {
        let requests = seen.requests.lock().unwrap();
        requests
            .iter()
            .map(|received| serde_json::from_slice(&received.body).unwrap())
            .collect()
    };
    let marker = json!({ "type": "ephemeral", "ttl": "1h" });
    assert_eq!(bodies[0]["output_config"], json!({ "effort": "low" }));
    assert_eq!(bodies[0]["system"][0]["cache_control"], marker);
    assert_eq!(bodies[0].get("cache_control"), None);
    assert_eq!(bodies[1].get("output_config"), None);
    assert_eq!(
        bodies[1]["system"],
        json!([{ "type": "text", "text": "You are the voice of the system." }])
    );
    assert_eq!(bodies[1].get("cache_control"), None);
}

#[tokio::test]
async fn no_part_of_the_key_survives_where_an_error_body_is_cut() {
    for shown in [1, 8, KEY.len() - 1] {
        let body = format!("{}{KEY} is not a valid key", "x".repeat(500 - shown));

        let error = rejection("502 Bad Gateway", &[], body).await;

        let text = format!("{error} {error:?}");
        assert!(matches!(error, ModelError::Http { status: 502, .. }));
        assert!(
            !text.contains(&format!("x{}", &KEY[..shown])),
            "the first {shown} characters of the key are in {text}"
        );
    }
}

#[tokio::test]
async fn a_redirect_is_not_followed() {
    let elsewhere = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let location = format!("http://{}/v1/messages", elsewhere.local_addr().unwrap());
    let reached = tokio::spawn(async move {
        let (mut socket, _) = elsewhere.accept().await.unwrap();
        let received = read_request(&mut socket).await;
        answer(&mut socket, "400 Bad Request", &[], "").await;
        received.is_some()
    });
    let (model, server) = serve(move |mut socket| async move {
        let headers = [("location", location.as_str())];
        answer(&mut socket, "307 Temporary Redirect", &headers, "").await;
    })
    .await;

    let error = model.stream(request()).await.unwrap_err();
    server.await.unwrap();

    assert!(
        matches!(
            error,
            ModelError::Http {
                status: 307,
                retryable: false,
                ..
            }
        ),
        "got {error:?}"
    );
    assert!(
        timeout(Duration::from_millis(200), reached).await.is_err(),
        "the request went on to the other server"
    );
}

#[tokio::test]
async fn a_base_url_that_is_not_one_is_a_configuration_error() {
    for base_url in ["api.anthropic.com", "localhost:8080", "ftp://example.com"] {
        let error = ClaudeModel::new(KEY)
            .unwrap()
            .with_base_url(base_url)
            .unwrap_err();

        assert!(matches!(error, ModelError::Config(_)), "got {error:?}");
        assert!(!error.is_retryable());
    }
}

fn coded_rate_limit(code: &str) -> String {
    json!({
        "type": "error",
        "error": {
            "type": "rate_limit_error",
            "message": "You have reached your API usage limits",
            "details": { "error_code": code },
        },
        "request_id": "req_018EeWyXxfu5pfWkrYcMdjWG",
    })
    .to_string()
}

#[tokio::test]
async fn a_spend_cap_is_not_a_rate_limit_to_wait_out() {
    let enforced = coded_rate_limit("enforced_spend_limit_reached");
    let contract = coded_rate_limit("contract_spend_limit_reached");
    let ramp = coded_rate_limit("ramp_limit_exceeded");

    let asked_to_retry = &[("x-should-retry", "true")];
    let capped = [
        rejection("429 Too Many Requests", &[], enforced).await,
        rejection("429 Too Many Requests", asked_to_retry, contract).await,
    ];
    let ramping = rejection("429 Too Many Requests", &[("retry-after", "30")], ramp).await;

    for error in capped {
        assert!(
            matches!(&error, ModelError::SpendLimit { message } if message.contains("usage limits")),
            "got {error:?}"
        );
        assert!(!error.is_retryable());
        assert_eq!(error.retry_after(), None);
    }
    assert!(
        matches!(ramping, ModelError::RateLimited { .. }),
        "got {ramping:?}"
    );
    assert!(ramping.is_retryable());
    assert_eq!(ramping.retry_after(), Some(Duration::from_secs(30)));
}

#[tokio::test]
async fn the_wait_the_api_asks_for_is_kept_whatever_the_status() {
    let wait = &[("retry-after", "5")];

    let overloaded = rejection("529 Overloaded", wait, String::new()).await;
    let unavailable = rejection("503 Service Unavailable", wait, String::new()).await;
    let unsaid = rejection("503 Service Unavailable", &[], String::new()).await;

    assert!(
        matches!(overloaded, ModelError::Overloaded { .. }),
        "got {overloaded:?}"
    );
    assert!(
        matches!(
            unavailable,
            ModelError::Http {
                status: 503,
                retryable: true,
                ..
            }
        ),
        "got {unavailable:?}"
    );
    assert_eq!(overloaded.retry_after(), Some(Duration::from_secs(5)));
    assert_eq!(unavailable.retry_after(), Some(Duration::from_secs(5)));
    assert_eq!(unsaid.retry_after(), None);
}

#[tokio::test]
async fn reasoning_that_no_longer_fits_the_conversation_is_its_own_error() {
    let stale = error_body(
        "invalid_request_error",
        "messages.1.content.0: Invalid `signature` in `thinking` block. The block is bound to a different conversation. Remove the block, or set `thinking.block_binding.prefix_mismatch_behavior` to \"drop_block\".",
    );
    let tampered = error_body(
        "invalid_request_error",
        "messages.1.content.0: Invalid `signature` in `thinking` block.",
    );

    let stale = rejection("400 Bad Request", &[], stale).await;
    let tampered = rejection("400 Bad Request", &[], tampered).await;

    assert!(
        matches!(&stale, ModelError::StaleOpaque { message } if message.starts_with("messages.1.content.0")),
        "got {stale:?}"
    );
    assert!(!stale.is_retryable());
    assert!(
        matches!(tampered, ModelError::Http { status: 400, .. }),
        "got {tampered:?}"
    );
}

#[tokio::test]
async fn a_history_stripped_of_its_opaque_blocks_is_sent_without_reasoning() {
    let (model, seen) = serve_replies(vec![
        reply(
            &[reasoning_block(0), text_block(1, "Hello.")].concat(),
            "end_turn",
        ),
        reply(&reasoning_block(0), "end_turn"),
        reply("", "end_turn"),
    ])
    .await;
    let mut history = vec![Message::user("Hello")];
    take_turn(&model, &mut history).await;
    history.push(Message::user("Are you there?"));
    take_turn(&model, &mut history).await;
    history.push(Message::user("Hello?"));

    history.iter_mut().for_each(Message::strip_opaque);
    take_turn(&model, &mut history).await;

    let sent = &seen.histories()[2];
    assert_accepted(sent);
    assert_eq!(
        *sent,
        json!([
            { "role": "user", "content": [{ "type": "text", "text": "Hello" }] },
            { "role": "assistant", "content": [{ "type": "text", "text": "Hello." }] },
            { "role": "user", "content": [
                { "type": "text", "text": "Are you there?" },
                { "type": "text", "text": "Hello?" }
            ] }
        ])
    );
}
