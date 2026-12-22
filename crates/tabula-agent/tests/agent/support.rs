//! What the tests of the provider and of the runtime share: canned stream items, a model whose
//! responses a test writes while they are being read, and ways to wait without guessing times.

use std::collections::{HashMap, VecDeque};
use std::future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use serde_json::Value;
use tabula_agent::RetryPolicy;
use tabula_model::{
    Block, Message, Model, ModelError, ModelFuture, Opaque, Request, ResponseStream, Role,
    StopReason, StreamItem, ToolCall, Usage,
};
use tokio::sync::mpsc;
use tokio::time::{sleep, timeout};

/// How long any single wait may take. Generous, so that only a real failure runs into it.
pub const PATIENCE: Duration = Duration::from_secs(20);

/// Retries at once, so that no test waits on a clock.
pub const NO_DELAY: RetryPolicy = RetryPolicy {
    retries: 2,
    first_delay: Duration::ZERO,
    longest_delay: Duration::ZERO,
};

pub fn text(delta: &str) -> StreamItem {
    StreamItem::TextDelta(delta.to_owned())
}

pub fn call(id: &str, name: &str, arguments: Value) -> StreamItem {
    StreamItem::ToolCall(ToolCall {
        id: id.to_owned(),
        name: name.to_owned(),
        arguments,
    })
}

pub fn reasoning(signature: &str) -> Opaque {
    Opaque {
        provider: "claude".to_owned(),
        data: serde_json::json!({ "type": "thinking", "thinking": "", "signature": signature }),
    }
}

pub fn finish(stop_reason: StopReason) -> StreamItem {
    StreamItem::Finish {
        stop_reason,
        usage: Usage::default(),
    }
}

pub fn overloaded() -> ModelError {
    ModelError::Overloaded {
        message: "busy".to_owned(),
        retry_after: None,
    }
}

pub fn bad_key() -> ModelError {
    ModelError::Authentication {
        message: "invalid x-api-key".to_owned(),
    }
}

pub fn user(content: Vec<Block>) -> Message {
    Message {
        role: Role::User,
        content,
    }
}

pub fn assistant(content: Vec<Block>) -> Message {
    Message {
        role: Role::Assistant,
        content,
    }
}

pub fn said(text: &str) -> Block {
    Block::Text(text.to_owned())
}

/// All the text of a message, its tool results included, for a test that looks for a phrase.
pub fn text_of(message: &Message) -> String {
    message
        .content
        .iter()
        .filter_map(|block| match block {
            Block::Text(text) => Some(text.as_str()),
            Block::ToolResult { content, .. } => Some(content.as_str()),
            Block::ToolCall(_) | Block::Opaque(_) => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Waits until `met` holds, looking again every few milliseconds.
pub async fn eventually(what: &str, mut met: impl FnMut() -> bool) {
    let looking = async {
        while !met() {
            sleep(Duration::from_millis(5)).await;
        }
    };
    timeout(PATIENCE, looking)
        .await
        .unwrap_or_else(|_| panic!("waited too long for {what}"));
}

/// Lets every task run for as long as it has anything to do, for asserting that something did
/// not happen.
pub async fn settle() {
    for _ in 0..1_000 {
        tokio::task::yield_now().await;
    }
}

/// A model whose responses a test writes item by item while they are being read, so that the
/// test decides what has arrived when. Clones share one queue and one record of requests.
#[derive(Debug, Clone, Default)]
pub struct Paced {
    state: Arc<Mutex<State>>,
}

#[derive(Debug, Default)]
struct State {
    requests: Vec<Request>,
    responses: VecDeque<mpsc::Receiver<Result<StreamItem, ModelError>>>,
    /// Whether a request that no response was prepared for is given one all the same.
    answers_every_request: bool,
    /// The pens of the responses that were given so, by the number of their request.
    unclaimed: HashMap<usize, Pen>,
}

impl Paced {
    /// A model that also answers a request no response was prepared for. The pen of such a
    /// response is had from [`Paced::pen_of`] once the request has been made.
    ///
    /// It is for a turn whose number of requests is up to the scheduler: a task that is started
    /// and called off before whoever started it next waits makes its request only if it
    /// happened to be run in between.
    pub fn answering_every_request() -> Self {
        let model = Self::default();
        model.state().answers_every_request = true;
        model
    }

    /// Prepares the response to the next request that has none yet, and gives the pen that
    /// writes it.
    pub fn response(&self) -> Pen {
        let (items, response) = mpsc::channel(64);
        self.state().responses.push_back(response);
        Pen { items }
    }

    /// The pen that writes the response to the request with this number, counted from
    /// nought, which no response had been prepared for.
    pub fn pen_of(&self, request: usize) -> Pen {
        self.state()
            .unclaimed
            .remove(&request)
            .unwrap_or_else(|| panic!("request {request} has no pen left to take"))
    }

    pub fn requests(&self) -> Vec<Request> {
        self.state().requests.clone()
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Model for Paced {
    fn stream(&self, request: Request) -> ModelFuture<'_> {
        let mut state = self.state();
        let number = state.requests.len();
        state.requests.push(request);
        let prepared = state.responses.pop_front().or_else(|| {
            state.answers_every_request.then(|| {
                let (items, response) = mpsc::channel(64);
                state.unclaimed.insert(number, Pen { items });
                response
            })
        });
        let response = prepared
            .map(|items| ResponseStream { items })
            .ok_or(ModelError::ScriptExhausted);
        Box::pin(future::ready(response))
    }
}

/// Writes one response of a [`Paced`] model.
#[derive(Debug)]
pub struct Pen {
    items: mpsc::Sender<Result<StreamItem, ModelError>>,
}

impl Pen {
    pub async fn write(&self, delta: &str) {
        self.item(text(delta)).await;
    }

    pub async fn item(&self, item: StreamItem) {
        self.items
            .send(Ok(item))
            .await
            .expect("the response should still be read");
    }

    /// Completes the response.
    pub async fn finish(self, stop_reason: StopReason) {
        self.item(finish(stop_reason)).await;
    }

    /// Ends the response with a failure.
    pub async fn fail(self, error: ModelError) {
        self.items
            .send(Err(error))
            .await
            .expect("the response should still be read");
    }

    /// Waits until the reader has dropped the response, which is how a request is cancelled.
    pub async fn dropped(&self) {
        timeout(PATIENCE, self.items.closed())
            .await
            .expect("the response should be dropped");
    }
}

/// A model whose every request panics, as a bug in a model's adapter would.
#[derive(Debug)]
pub struct Broken;

impl Model for Broken {
    fn stream(&self, _request: Request) -> ModelFuture<'_> {
        Box::pin(broken())
    }
}

async fn broken() -> Result<ResponseStream, ModelError> {
    panic!("this model is broken on purpose")
}
