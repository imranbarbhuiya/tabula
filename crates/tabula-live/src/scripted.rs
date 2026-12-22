use std::fmt;

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use tokio::runtime::Handle;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::{Event, Input, LiveError, Provider, Session, SessionConfig};

/// How many sent inputs may wait for the script to reach their steps.
const INPUT_CAPACITY: usize = 64;

/// Steps play strictly in order, and inputs are held against the `expect`
/// steps in the order they were sent. [`ScriptedProvider`] says what happens
/// to an input that no step expects.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Script {
    pub steps: Vec<Step>,
}

impl Script {
    pub fn from_json(json: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(json)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Step {
    /// Wait for the next input and fail the session unless it matches.
    Expect(Matcher),
    Emit(Event),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Matcher {
    /// A typed line with exactly this text.
    Text(String),
    /// A tool result for this call. When `output` is present, even as
    /// `null`, the result's output must equal it.
    ToolResult {
        call_id: String,
        #[serde(
            default,
            deserialize_with = "present",
            skip_serializing_if = "Option::is_none"
        )]
        output: Option<Value>,
    },
    /// Any audio frame.
    Audio,
    /// Any video frame.
    Video,
    Interrupt,
    /// A notice with exactly this text.
    Notice(String),
}

/// Keeps an explicit `null` as `Some(Value::Null)`, where the derived
/// behaviour would read it as an absent field.
fn present<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(deserializer).map(Some)
}

impl Matcher {
    pub fn matches(&self, input: &Input) -> bool {
        match (self, input) {
            (Self::Text(expected), Input::Text(text))
            | (Self::Notice(expected), Input::Notice(text)) => expected == text,
            (
                Self::ToolResult {
                    call_id: expected_id,
                    output: expected_output,
                },
                Input::ToolResult { call_id, output },
            ) => {
                expected_id == call_id
                    && expected_output
                        .as_ref()
                        .is_none_or(|expected| expected == output)
            }
            (Self::Audio, Input::Audio(_))
            | (Self::Video, Input::Video(_))
            | (Self::Interrupt, Input::Interrupt) => true,
            _ => false,
        }
    }
}

impl fmt::Display for Matcher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Text(text) => write!(f, "text {text:?}"),
            Self::ToolResult {
                call_id,
                output: None,
            } => write!(f, "a tool result for call {call_id:?}"),
            Self::ToolResult {
                call_id,
                output: Some(output),
            } => write!(f, "a tool result for call {call_id:?} with output {output}"),
            Self::Audio => f.write_str("an audio frame"),
            Self::Video => f.write_str("a video frame"),
            Self::Interrupt => f.write_str("an interrupt"),
            Self::Notice(text) => write!(f, "a notice {text:?}"),
        }
    }
}

/// Plays a [`Script`] with no network and no clock. Each connection gets its
/// own run of the script from the first step.
///
/// The events of a session depend only on the script and on the inputs the
/// session accepted, never on timing:
///
/// - Accepted inputs are checked in the order they were sent, one for each
///   `expect` step. An input may be sent before the script reaches its step,
///   and then waits for it.
/// - The first input that does not match its step ends the session with
///   [`LiveError::ScriptMismatch`].
/// - An accepted input that no remaining `expect` step can take ends the
///   session with [`LiveError::ScriptUnexpectedInput`], after every remaining
///   event has been emitted.
/// - Otherwise the stream ends cleanly after the last step.
///
/// An input is accepted when sending it succeeds and refused when sending it
/// fails with [`LiveError::Closed`]. No accepted input goes unchecked, so an
/// input the script does not expect is either refused or fails the session,
/// and never passes silently. A session that has not failed accepts input
/// until the script has played to its end and the consumer has received
/// every event, so when the input was sent decides which:
///
/// - Sent before the consumer has received the last event of the script, it
///   is always accepted.
/// - Sent after the consumer has seen the stream end, it is always refused.
/// - Sent in between, it is one or the other, depending on scheduling. The
///   script cannot tell a consumer that is about to send from one that is
///   done, so ending a script with an `emit` step is what keeps an input
///   from being refused before that event is read.
///
/// Events never wait for the consumer to read them, so one task may send
/// every input before it reads any event. Nothing times out: a consumer that
/// awaits an event while the script awaits an input waits forever.
#[derive(Debug, Clone)]
pub struct ScriptedProvider {
    script: Script,
}

impl ScriptedProvider {
    pub fn new(script: Script) -> Self {
        Self { script }
    }
}

impl Provider for ScriptedProvider {
    /// The script is the whole behaviour, so `config` is not consulted.
    ///
    /// The session is played by a task on the tokio runtime that polls this
    /// future. Polled outside a runtime, it fails with
    /// [`LiveError::Connect`].
    async fn connect(&self, _config: SessionConfig) -> Result<Session, LiveError> {
        let runtime = Handle::try_current().map_err(|error| LiveError::Connect(Box::new(error)))?;
        let (session, _task) = spawn(self.script.clone(), &runtime);
        Ok(session)
    }
}

fn spawn(script: Script, runtime: &Handle) -> (Session, JoinHandle<()>) {
    let (inputs, received) = mpsc::channel(INPUT_CAPACITY);
    // Room for every event the script holds and the error that may end it,
    // so emitting never waits for the consumer to read.
    let emits = script
        .steps
        .iter()
        .filter(|step| matches!(step, Step::Emit(_)))
        .count();
    let (emitted, events) = mpsc::channel(emits + 1);
    let task = runtime.spawn(play(script, received, emitted));
    (Session { inputs, events }, task)
}

async fn play(
    script: Script,
    mut inputs: mpsc::Receiver<Input>,
    events: mpsc::Sender<Result<Event, LiveError>>,
) {
    for (step, action) in script.steps.into_iter().enumerate() {
        match action {
            Step::Emit(event) => {
                if events.send(Ok(event)).await.is_err() {
                    return;
                }
            }
            Step::Expect(expected) => {
                let received = tokio::select! {
                    biased;
                    () = events.closed() => return,
                    received = inputs.recv() => received,
                };
                let error = match received {
                    Some(input) if expected.matches(&input) => continue,
                    Some(input) => LiveError::ScriptMismatch {
                        step,
                        expected,
                        received: Box::new(input),
                    },
                    None => LiveError::ScriptInputClosed { step, expected },
                };
                // Refusing input before the consumer can see the stream end
                // makes every later send fail, whatever the scheduling.
                drop(inputs);
                let _ = events.send(Err(error)).await;
                return;
            }
        }
    }
    let surplus = tokio::select! {
        biased;
        received = inputs.recv() => received,
        // Every permit is free only once the consumer has received every
        // event, and until then an input is still accepted and reported.
        delivered = events.reserve_many(events.max_capacity()) => {
            if delivered.is_err() {
                return;
            }
            // Closing before the last look leaves no moment at which a send
            // succeeds unseen: one that got in first is still received here.
            inputs.close();
            inputs.recv().await
        }
    };
    // Same ordering as for the errors above.
    drop(inputs);
    if let Some(input) = surplus {
        let error = LiveError::ScriptUnexpectedInput {
            received: Box::new(input),
        };
        let _ = events.send(Err(error)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PANICKED: &str = "the provider task should end without panicking";

    #[tokio::test]
    async fn task_ends_when_the_session_is_dropped_while_input_is_expected() {
        let (session, task) = spawn(
            Script {
                steps: vec![Step::Expect(Matcher::Audio)],
            },
            &Handle::current(),
        );

        drop(session);

        task.await.expect(PANICKED);
    }

    #[tokio::test]
    async fn task_ends_when_only_the_event_side_is_dropped() {
        let (session, task) = spawn(
            Script {
                steps: vec![Step::Expect(Matcher::Audio)],
            },
            &Handle::current(),
        );
        let Session { inputs, events } = session;

        drop(events);

        task.await.expect(PANICKED);
        assert!(inputs.is_closed());
    }

    #[tokio::test]
    async fn task_ends_when_the_session_is_dropped_before_its_events_are_received() {
        let steps = vec![Step::Emit(Event::SpeechStarted); 2];
        let (mut session, task) = spawn(Script { steps }, &Handle::current());
        // One received event proves the task is running; it has not finished
        // because the consumer has not received the other.
        assert!(matches!(
            session.next_event().await,
            Some(Ok(Event::SpeechStarted))
        ));
        assert!(!task.is_finished());

        drop(session);

        task.await.expect(PANICKED);
    }
}
