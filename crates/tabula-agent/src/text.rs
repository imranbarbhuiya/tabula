use std::fmt;
use std::mem;
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;
use tabula_live::{Event, Input, LiveError, Provider, Session, SessionConfig, Speaker};
use tabula_model::{
    Block, Message, Model, ModelError, Request, Role, StopReason, StreamItem, ToolCall, ToolSpec,
};
use tokio::runtime::Handle;
use tokio::sync::mpsc;

use crate::release;
use crate::retry::RetryPolicy;

/// How many sent inputs may wait for the conversation to take them.
const INPUT_CAPACITY: usize = 64;

/// How many events may wait for the consumer to read them before the conversation holds back.
const EVENT_CAPACITY: usize = 256;

/// Thinking counts towards it, so it is far above what a spoken reply needs.
const DEFAULT_MAX_OUTPUT_TOKENS: u32 = 16_000;

/// What is said when the model declines to answer, since a refused turn leaves nothing to say.
const REFUSED: &str = "I can't help with that.";

/// Added to the instructions of every session, because how a notice reaches the model is this
/// provider's doing.
const NOTICE_FRAMING: &str = "A passage wrapped in <notice> tags is the system telling you \
    something. The person did not say it and cannot see it.";

/// Text mode: a live session played by a text model, where typed lines stand in for speech.
///
/// What goes in:
///
/// - [`Input::Text`] is what the person said. It comes back as a final user transcript, and the
///   model answers it. A line typed while the model is still answering cuts that answer off, as
///   speaking over it would. A blank line is ignored, and so is a blank notice.
/// - [`Input::Notice`] reaches the model wrapped in `<notice>` tags, in the same message as
///   whatever else is waiting, and the model answers it too. It never cuts an answer off: it is
///   taken up when the answer ends.
/// - [`Input::ToolResult`] answers a call. The model carries on once every call of its turn has
///   a result. An output that is a JSON object with an `error` member is given to the model as
///   a failed call, a JSON string as its text, and anything else as JSON. A result for a call
///   that is not waiting for one is dropped.
/// - [`Input::Interrupt`] cuts the current answer off. While calls wait for results, it keeps
///   the model from carrying on by itself: the results are still taken, and go to the model
///   with the next line or notice.
/// - [`Input::Audio`] and [`Input::Video`] are ignored. There is nothing here to hear or see
///   them with, and a runtime that has a microphone need not know which provider it talks to.
///
/// What comes out:
///
/// - The model's text, as [`Event::Transcript`] fragments between [`Event::SpeechStarted`] and
///   [`Event::SpeechStopped`]. An utterance ends with a final fragment that is empty.
/// - [`Event::ToolCall`] for each call of a turn, once the turn has ended asking for them.
/// - No [`Event::Audio`].
///
/// A request that fails in a way that allows it is sent again as [`RetryPolicy`] says. Speech
/// that was already under way is stopped as interrupted and starts over. Any other failure
/// ends the session with [`LiveError::Provider`], whose source is the [`ModelError`].
///
/// A reply the model refuses to give is spoken as a short fixed sentence, and nothing of that
/// turn is kept.
#[derive(Clone)]
pub struct TextProvider {
    model: Arc<dyn Model>,
    max_output_tokens: u32,
    retry: RetryPolicy,
}

impl TextProvider {
    pub fn new(model: impl Model + 'static) -> Self {
        Self {
            model: Arc::new(model),
            max_output_tokens: DEFAULT_MAX_OUTPUT_TOKENS,
            retry: RetryPolicy::default(),
        }
    }

    /// The most tokens the model may generate for one reply, thinking included.
    pub fn with_max_output_tokens(mut self, max_output_tokens: u32) -> Self {
        self.max_output_tokens = max_output_tokens;
        self
    }

    pub fn with_retry(mut self, retry: RetryPolicy) -> Self {
        self.retry = retry;
        self
    }
}

impl fmt::Debug for TextProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TextProvider")
            .field("max_output_tokens", &self.max_output_tokens)
            .field("retry", &self.retry)
            .finish_non_exhaustive()
    }
}

impl Provider for TextProvider {
    /// Nothing is sent to the model until the first input arrives. `config.voice` is not
    /// consulted, as there is no voice.
    ///
    /// The session is played by a task on the tokio runtime that polls this future. Polled
    /// outside a runtime, it fails with [`LiveError::Connect`].
    async fn connect(&self, config: SessionConfig) -> Result<Session, LiveError> {
        let runtime = Handle::try_current().map_err(|error| LiveError::Connect(Box::new(error)))?;
        let (inputs, received) = mpsc::channel(INPUT_CAPACITY);
        let (emitted, events) = mpsc::channel(EVENT_CAPACITY);

        let system = if config.instructions.is_empty() {
            NOTICE_FRAMING.to_owned()
        } else {
            format!("{}\n\n{NOTICE_FRAMING}", config.instructions)
        };
        let tools = config
            .tools
            .into_iter()
            .map(|tool| ToolSpec {
                name: tool.name,
                description: tool.description,
                parameters: tool.parameters,
            })
            .collect();
        runtime.spawn(
            Conversation {
                model: Arc::clone(&self.model),
                system,
                tools,
                max_output_tokens: self.max_output_tokens,
                retry: self.retry,
                history: Vec::new(),
                pending: Vec::new(),
                unanswered: false,
                open_calls: Vec::new(),
                halted: false,
                inputs: received,
                events: emitted,
            }
            .run(),
        );
        Ok(Session { inputs, events })
    }
}

/// The consumer dropped its side of the session, so there is no one left to play it for.
struct Gone;

enum End {
    Gone,
    Failed(ModelError),
}

impl From<Gone> for End {
    fn from(_: Gone) -> Self {
        Self::Gone
    }
}

enum Reply {
    /// The reply ran to its end or was cut off. Either way the conversation goes on.
    Ended,
    /// Nothing of the reply was kept.
    Failed(ModelError),
}

struct Conversation {
    model: Arc<dyn Model>,
    system: String,
    tools: Vec<ToolSpec>,
    max_output_tokens: u32,
    retry: RetryPolicy,
    /// Everything sent and received so far. It only ever grows at its end.
    history: Vec<Message>,
    /// The content of the user message that the next request adds to the history.
    pending: Vec<Block>,
    /// Whether `pending` holds something the model has yet to answer.
    unanswered: bool,
    /// The calls of the last turn that still wait for their results.
    open_calls: Vec<String>,
    /// An interrupt arrived while calls were open, so their results alone do not make the
    /// model carry on.
    halted: bool,
    inputs: mpsc::Receiver<Input>,
    events: mpsc::Sender<Result<Event, LiveError>>,
}

impl Conversation {
    async fn run(mut self) {
        loop {
            if self.unanswered && self.open_calls.is_empty() {
                match self.answer().await {
                    Ok(()) => continue,
                    Err(End::Gone) => return,
                    Err(End::Failed(error)) => {
                        // Refusing input before the consumer can see the failure makes every
                        // later send fail, whatever the scheduling.
                        self.inputs.close();
                        let failure = LiveError::Provider(Box::new(error));
                        let _ = self.events.send(Err(failure)).await;
                        return;
                    }
                }
            }
            let input = tokio::select! {
                biased;
                () = self.events.closed() => return,
                input = self.inputs.recv() => input,
            };
            let Some(input) = input else { return };
            if self.hear(input).await.is_err() {
                return;
            }
        }
    }

    /// Sends the conversation, with everything heard since the last request, and plays the
    /// reply. A request that failed is sent again when the failure allows it.
    async fn answer(&mut self) -> Result<(), End> {
        let mut retries = 0;
        let mut stripped = false;
        loop {
            self.unanswered = false;
            self.halted = false;
            if !self.pending.is_empty() {
                self.history.push(Message {
                    role: Role::User,
                    content: mem::take(&mut self.pending),
                });
            }

            let error = match self.reply().await? {
                Reply::Ended => return Ok(()),
                Reply::Failed(error) => error,
            };
            if matches!(error, ModelError::StaleOpaque { .. }) && !stripped {
                stripped = true;
                self.history.iter_mut().for_each(Message::strip_opaque);
                continue;
            }
            if !error.is_retryable() || retries == self.retry.retries {
                return Err(End::Failed(error));
            }
            let delay = self.retry.delay(retries, &error);
            retries += 1;
            if self.wait(delay).await? {
                return Ok(());
            }
        }
    }

    /// Waits before a retry, still listening. Returns whether an input called the retry off.
    async fn wait(&mut self, delay: Duration) -> Result<bool, Gone> {
        let sleep = tokio::time::sleep(delay);
        tokio::pin!(sleep);
        loop {
            let input = tokio::select! {
                biased;
                () = self.events.closed() => return Err(Gone),
                input = self.inputs.recv() => input.ok_or(Gone)?,
                () = &mut sleep => return Ok(false),
            };
            let cut = cuts_off(&input);
            self.hear(input).await?;
            if cut {
                return Ok(true);
            }
        }
    }

    /// Makes one request and plays its response as it arrives.
    async fn reply(&mut self) -> Result<Reply, Gone> {
        let model = Arc::clone(&self.model);
        let mut starting = model.stream(Request {
            system: self.system.clone(),
            messages: self.history.clone(),
            tools: self.tools.clone(),
            max_output_tokens: self.max_output_tokens,
        });
        let mut stream = loop {
            let input = tokio::select! {
                biased;
                () = self.events.closed() => return Err(Gone),
                input = self.inputs.recv() => input.ok_or(Gone)?,
                started = &mut starting => match started {
                    Ok(stream) => break stream,
                    Err(error) => return Ok(Reply::Failed(error)),
                },
            };
            let cut = cuts_off(&input);
            self.hear(input).await?;
            if cut {
                return Ok(Reply::Ended);
            }
        };

        let mut turn = Message::assistant();
        let mut calls = Vec::new();
        let mut speaking = false;
        loop {
            let item = tokio::select! {
                biased;
                () = self.events.closed() => return Err(Gone),
                input = self.inputs.recv() => {
                    let input = input.ok_or(Gone)?;
                    if cuts_off(&input) {
                        // Dropping the stream is what cancels the request.
                        drop(stream);
                        self.stop_speaking(&mut speaking, true).await?;
                        self.keep(turn);
                        self.hear(input).await?;
                        return Ok(Reply::Ended);
                    }
                    self.hear(input).await?;
                    continue;
                }
                item = stream.next_item() => item,
            };
            let item = match item {
                Some(Ok(item)) => item,
                Some(Err(error)) => {
                    self.stop_speaking(&mut speaking, true).await?;
                    return Ok(Reply::Failed(error));
                }
                // A complete response ends with `Finish`, so this one was cut short.
                None => {
                    self.stop_speaking(&mut speaking, true).await?;
                    return Ok(Reply::Failed(ModelError::ConnectionLost(None)));
                }
            };

            turn.absorb(&item);
            match item {
                StreamItem::TextDelta(text) => {
                    if !speaking {
                        speaking = true;
                        self.emit(Event::SpeechStarted).await?;
                    }
                    self.emit(Event::Transcript {
                        speaker: Speaker::Model,
                        text,
                        is_final: false,
                    })
                    .await?;
                }
                StreamItem::ToolCall(call) => {
                    self.stop_speaking(&mut speaking, false).await?;
                    calls.push(call);
                }
                StreamItem::Opaque(_) => {}
                StreamItem::Finish { stop_reason, .. } => {
                    self.stop_speaking(&mut speaking, false).await?;
                    release(stream);
                    self.conclude(turn, calls, stop_reason).await?;
                    return Ok(Reply::Ended);
                }
            }
        }
    }

    /// Acts on how a complete response stopped.
    async fn conclude(
        &mut self,
        turn: Message,
        calls: Vec<ToolCall>,
        stop_reason: StopReason,
    ) -> Result<(), Gone> {
        match stop_reason {
            StopReason::Refusal => {
                self.emit(Event::SpeechStarted).await?;
                self.emit(Event::Transcript {
                    speaker: Speaker::Model,
                    text: REFUSED.to_owned(),
                    is_final: true,
                })
                .await?;
                self.emit(Event::SpeechStopped { interrupted: false }).await
            }
            StopReason::ToolUse => {
                self.keep(turn);
                self.open_calls = calls.iter().map(|call| call.id.clone()).collect();
                for call in calls {
                    self.emit(Event::ToolCall {
                        call_id: call.id,
                        name: call.name,
                        arguments: call.arguments,
                    })
                    .await?;
                }
                Ok(())
            }
            // The turn is unfinished or simply over. Its calls, if it made any, do not run.
            StopReason::EndTurn | StopReason::MaxTokens | StopReason::Other(_) => {
                self.keep(turn);
                Ok(())
            }
        }
    }

    /// Takes in one input, wherever the conversation stands.
    async fn hear(&mut self, input: Input) -> Result<(), Gone> {
        match input {
            Input::Text(line) => {
                if is_blank(&line) {
                    return Ok(());
                }
                self.emit(Event::Transcript {
                    speaker: Speaker::User,
                    text: line.clone(),
                    is_final: true,
                })
                .await?;
                self.pending.push(Block::Text(line));
                self.unanswered = true;
            }
            Input::Notice(text) => {
                if is_blank(&text) {
                    return Ok(());
                }
                self.pending
                    .push(Block::Text(format!("<notice>{text}</notice>")));
                self.unanswered = true;
            }
            Input::ToolResult { call_id, output } => {
                let Some(open) = self.open_calls.iter().position(|id| *id == call_id) else {
                    return Ok(());
                };
                self.open_calls.remove(open);
                let is_error = output.get("error").is_some();
                let content = match output {
                    Value::String(text) => text,
                    other => other.to_string(),
                };
                self.pending.push(Block::ToolResult {
                    call_id,
                    content,
                    is_error,
                });
                if self.open_calls.is_empty() && !self.halted {
                    self.unanswered = true;
                }
            }
            Input::Interrupt => {
                if !self.open_calls.is_empty() {
                    self.halted = true;
                }
            }
            Input::Audio(_) | Input::Video(_) => {}
        }
        Ok(())
    }

    /// Adds a turn to the history as it was received. A turn that received nothing has
    /// nothing to add.
    fn keep(&mut self, turn: Message) {
        if !turn.content.is_empty() {
            self.history.push(turn);
        }
    }

    async fn stop_speaking(&self, speaking: &mut bool, interrupted: bool) -> Result<(), Gone> {
        if !mem::take(speaking) {
            return Ok(());
        }
        self.emit(Event::Transcript {
            speaker: Speaker::Model,
            text: String::new(),
            is_final: true,
        })
        .await?;
        self.emit(Event::SpeechStopped { interrupted }).await
    }

    async fn emit(&self, event: Event) -> Result<(), Gone> {
        self.events.send(Ok(event)).await.map_err(|_| Gone)
    }
}

/// Whether an input ends the reply that is being generated when it arrives.
fn cuts_off(input: &Input) -> bool {
    match input {
        Input::Text(line) => !is_blank(line),
        Input::Interrupt => true,
        Input::Notice(_) | Input::ToolResult { .. } | Input::Audio(_) | Input::Video(_) => false,
    }
}

fn is_blank(text: &str) -> bool {
    text.trim().is_empty()
}
