use tokio::sync::mpsc;

use crate::{Event, Input, LiveError, SessionConfig};

/// One live conversation with a model.
///
/// The two halves are independent, so one task can send while another
/// awaits events: clone `inputs`, or destructure the session to move each
/// half where it is needed.
///
/// `events` yields `Ok` for as long as the session is live. A clean close
/// ends the stream with `None`. A failure arrives as a single `Err`, which is
/// always the last item before the stream ends.
#[derive(Debug)]
pub struct Session {
    pub inputs: mpsc::Sender<Input>,
    pub events: mpsc::Receiver<Result<Event, LiveError>>,
}

impl Session {
    /// Waits for room while the provider has not caught up with earlier
    /// inputs, and fails with [`LiveError::Closed`] once it accepts no more.
    pub async fn send(&self, input: Input) -> Result<(), LiveError> {
        self.inputs.send(input).await.map_err(|_| LiveError::Closed)
    }

    pub async fn next_event(&mut self) -> Option<Result<Event, LiveError>> {
        self.events.recv().await
    }
}

pub trait Provider {
    fn connect(
        &self,
        config: SessionConfig,
    ) -> impl Future<Output = Result<Session, LiveError>> + Send;
}
