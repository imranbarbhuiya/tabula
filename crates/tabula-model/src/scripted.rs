use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tokio::sync::mpsc;

use crate::{Model, ModelError, Request, ResponseStream, StreamItem};

/// Answers each request with the next canned response, with no network and
/// no clock. Clones share one queue and one record of requests, so a test
/// can keep a handle to the model it gave away.
#[derive(Debug, Clone, Default)]
pub struct ScriptedModel {
    state: Arc<Mutex<State>>,
}

#[derive(Debug, Default)]
struct State {
    responses: VecDeque<Vec<StreamItem>>,
    requests: Vec<Request>,
}

impl ScriptedModel {
    /// Each response is the items of one stream, which ends after the last
    /// of them.
    pub fn new(responses: impl IntoIterator<Item = Vec<StreamItem>>) -> Self {
        Self {
            state: Arc::new(Mutex::new(State {
                responses: responses.into_iter().collect(),
                requests: Vec::new(),
            })),
        }
    }

    /// Every request received so far, oldest first, including one that was
    /// answered with [`ModelError::ScriptExhausted`].
    pub fn requests(&self) -> Vec<Request> {
        self.state().requests.clone()
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Model for ScriptedModel {
    async fn stream(&self, request: Request) -> Result<ResponseStream, ModelError> {
        let response = {
            let mut state = self.state();
            state.requests.push(request);
            state.responses.pop_front()
        };
        let response = response.ok_or(ModelError::ScriptExhausted)?;

        let (sender, items) = mpsc::channel(response.len().max(1));
        for item in response {
            // The channel has room for the whole response and its receiver
            // is still in scope, so this cannot fail.
            let _ = sender.try_send(Ok(item));
        }
        Ok(ResponseStream { items })
    }
}
