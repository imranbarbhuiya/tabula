use std::fmt;

use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::{Event, Input, LiveError, Provider, Session, SessionConfig};

const CHANNEL_CAPACITY: usize = 64;

/// Steps play strictly in order: every input the consumer sends must satisfy
/// the next `expect` step. The session closes cleanly after the last step.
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
}

/// Keeps an explicit `null` as `Some(Value::Null)`, where the derived
/// behaviour would read it as an absent field.
fn present<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<Value>, D::Error> {
    Value::deserialize(deserializer).map(Some)
}

impl Matcher {
    pub fn matches(&self, input: &Input) -> bool {
        match (self, input) {
            (Self::Text(expected), Input::Text(text)) => expected == text,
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
        }
    }
}

/// Plays a [`Script`] with no network and no clock. Each connection gets its
/// own run of the script from the first step.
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
    async fn connect(&self, _config: SessionConfig) -> Result<Session, LiveError> {
        let (session, _task) = spawn(self.script.clone());
        Ok(session)
    }
}

fn spawn(script: Script) -> (Session, JoinHandle<()>) {
    let (inputs, received) = mpsc::channel(CHANNEL_CAPACITY);
    let (emitted, events) = mpsc::channel(CHANNEL_CAPACITY);
    let task = tokio::spawn(play(script, received, emitted));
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
    // Same ordering as above, for the clean end.
    drop(inputs);
}

#[cfg(test)]
mod tests {
    use super::*;

    const PANICKED: &str = "the provider task should end without panicking";

    #[tokio::test]
    async fn task_ends_when_the_session_is_dropped_while_input_is_expected() {
        let (session, task) = spawn(Script {
            steps: vec![Step::Expect(Matcher::Audio)],
        });

        drop(session);

        task.await.expect(PANICKED);
    }

    #[tokio::test]
    async fn task_ends_when_only_the_event_side_is_dropped() {
        let (session, task) = spawn(Script {
            steps: vec![Step::Expect(Matcher::Audio)],
        });
        let Session { inputs, events } = session;

        drop(events);

        task.await.expect(PANICKED);
        assert!(inputs.is_closed());
    }

    #[tokio::test]
    async fn task_ends_when_the_session_is_dropped_while_events_are_backed_up() {
        let steps = vec![Step::Emit(Event::SpeechStarted); CHANNEL_CAPACITY * 2];
        let (mut session, task) = spawn(Script { steps });
        // One received event proves the task is running; it cannot finish
        // because the rest do not fit in the channel.
        assert!(matches!(
            session.next_event().await,
            Some(Ok(Event::SpeechStarted))
        ));
        assert!(!task.is_finished());

        drop(session);

        task.await.expect(PANICKED);
    }
}
