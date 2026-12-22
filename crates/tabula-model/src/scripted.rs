use std::collections::VecDeque;
use std::future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tokio::sync::mpsc;

use crate::{Model, ModelError, ModelFuture, Request, ResponseStream, StreamItem};

/// Answers each request with the next canned response, with no network and
/// no clock. Clones share one queue and one record of requests, so a test
/// can keep a handle to the model it gave away.
#[derive(Debug, Clone, Default)]
pub struct ScriptedModel {
    state: Arc<Mutex<State>>,
}

#[derive(Debug, Default)]
struct State {
    responses: VecDeque<ScriptedResponse>,
    requests: Vec<Request>,
}

/// One canned answer of a [`ScriptedModel`]. A `Vec<StreamItem>` converts
/// into the response that streams those items and then ends.
#[derive(Debug)]
pub struct ScriptedResponse(Outcome);

#[derive(Debug)]
enum Outcome {
    Rejected(ModelError),
    Stream(Vec<Result<StreamItem, ModelError>>),
}

impl ScriptedResponse {
    /// A response that streams `items` and then fails with `error`, like a
    /// connection lost part of the way.
    pub fn failing_after(items: impl IntoIterator<Item = StreamItem>, error: ModelError) -> Self {
        let mut stream: Vec<_> = items.into_iter().map(Ok).collect();
        stream.push(Err(error));
        Self(Outcome::Stream(stream))
    }

    /// A request that fails with `error` before any response begins, like a
    /// rate limit.
    pub fn rejected(error: ModelError) -> Self {
        Self(Outcome::Rejected(error))
    }
}

impl From<Vec<StreamItem>> for ScriptedResponse {
    fn from(items: Vec<StreamItem>) -> Self {
        Self(Outcome::Stream(items.into_iter().map(Ok).collect()))
    }
}

impl ScriptedModel {
    /// Each response answers one request, in order.
    pub fn new<R: Into<ScriptedResponse>>(responses: impl IntoIterator<Item = R>) -> Self {
        Self {
            state: Arc::new(Mutex::new(State {
                responses: responses.into_iter().map(Into::into).collect(),
                requests: Vec::new(),
            })),
        }
    }

    /// Every request received so far, oldest first, including the ones that
    /// were answered with an error.
    pub fn requests(&self) -> Vec<Request> {
        self.state().requests.clone()
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn respond(&self, request: Request) -> Result<ResponseStream, ModelError> {
        let response = {
            let mut state = self.state();
            state.requests.push(request);
            state.responses.pop_front()
        };
        let stream = match response {
            Some(ScriptedResponse(Outcome::Stream(stream))) => stream,
            Some(ScriptedResponse(Outcome::Rejected(error))) => return Err(error),
            None => return Err(ModelError::ScriptExhausted),
        };

        let (sender, items) = mpsc::channel(stream.len().max(1));
        for item in stream {
            // The channel has room for the whole response and its receiver
            // is still in scope, so this cannot fail.
            let _ = sender.try_send(item);
        }
        Ok(ResponseStream { items })
    }
}

impl Model for ScriptedModel {
    /// The request is recorded and its response taken when this is called,
    /// not when the future is polled, so the order of calls is the order of
    /// the script.
    fn stream(&self, request: Request) -> ModelFuture<'_> {
        Box::pin(future::ready(self.respond(request)))
    }
}
