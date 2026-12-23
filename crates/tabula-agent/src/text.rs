use std::fmt;
use std::mem;
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;
use tabula_live::{
    Event, Input, LiveError, Provider, ProviderFuture, Session, SessionConfig, Speaker,
};
use tabula_model::{
    Block, Message, Model, ModelError, Request, Role, StopReason, StreamItem, ToolCall, ToolSpec,
};
use tokio::runtime::Handle;
use tokio::sync::mpsc;

use crate::pointing;
use crate::release;
use crate::retry::RetryPolicy;

/// How many sent inputs may wait for the conversation to take them.
const INPUT_CAPACITY: usize = 64;

/// How many events may wait for the consumer to read them before the conversation holds back.
const EVENT_CAPACITY: usize = 256;

/// Thinking counts towards it, so it is far above what a spoken reply needs.
const DEFAULT_MAX_OUTPUT_TOKENS: u32 = 16_000;

/// The person waits on this model for every word, and without it there is no session. So a
/// request that keeps failing is sent again for about a minute, 1, 2, 4, 8, 16 and 30 seconds
/// apart, before the session is given up.
const DEFAULT_RETRY: RetryPolicy = RetryPolicy {
    retries: 6,
    first_delay: Duration::from_secs(1),
    longest_delay: Duration::from_secs(30),
};

/// What is said when the model declines to answer, since a refused turn leaves nothing to say.
const REFUSED: &str = "I can't help with that.";

/// What is said when a request has failed twice and is about to be sent a third time, so that
/// the person is not left looking at silence.
const RETRYING: &str = "One moment, I'm having trouble reaching the model I think with.";

/// How many turns the model may end in calls one after another, with no turn between them that
/// ended any other way and no typed line. A request takes one or two: one to change the screen,
/// and now and then one more to put a call right. A model that goes on past this is going
/// round in circles, and every round can start documents that are costly to write.
pub(crate) const MAX_TOOL_TURNS_IN_A_ROW: u32 = 8;

/// How many turns the model may end in calls between two lines the person types. A turn that
/// ends in a reply starts the count in a row again, so a model that answers every notice with
/// a call and a word could go on for as long as its own calls bring notices. This is what stops
/// it, and it leaves room for every surface of a full screen to be written and put right a
/// few times while the person only watches.
pub(crate) const MAX_TOOL_TURNS_SINCE_A_LINE: u32 = 32;

/// How every call of a turn past one of the two limits ends its answer.
const STOP_AND_SPEAK: &str =
    "Stop calling tools now, and tell the person in a sentence where things stand.";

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
///   speaking over it would: what was said by then stays in the conversation, and thinking
///   that had led to nothing more does not. A blank line is ignored, and so is a blank notice.
///   A line may open with a passage about what the person pointed at, wrapped in `<pointing>`
///   tags and ended by a line break. The model gets it with the line, as one message, and the
///   transcript leaves it out, since nobody said it.
/// - [`Input::Notice`] reaches the model wrapped in `<notice>` tags, in the same message as
///   whatever else is waiting, and the model answers it too. It never cuts an answer off: it is
///   taken up when the answer ends.
/// - [`Input::ToolResult`] answers a call. The model carries on once every call of its turn has
///   a result. An output that is a JSON object with an `error` member is given to the model as
///   a failed call, a JSON string as its text, and anything else as JSON. A result for a call
///   that is not waiting for one is dropped.
/// - [`Input::Interrupt`] cuts the current answer off, and calls a retry off that was being
///   waited for. While calls wait for results, it keeps the model from carrying on by itself:
///   the results are still taken, and go to the model with the next line or notice.
/// - [`Input::Audio`] and [`Input::Video`] are ignored. There is nothing here to hear or see
///   them with, and a runtime that has a microphone need not know which provider it talks to.
///
/// What comes out:
///
/// - The model's text, as [`Event::Transcript`] fragments between [`Event::SpeechStarted`] and
///   [`Event::SpeechStopped`]. An utterance ends with a final fragment that is empty. It ends
///   when the reply does, or when the model speaks again after a call, and not at the call:
///   until then a failure or a refusal can still take it back.
/// - [`Event::ToolCall`] for each call of a turn, once the turn has ended asking for them.
/// - No [`Event::Audio`].
/// - No [`Event::ToolCallCancelled`]. A call is passed on only once its turn has ended, and the
///   conversation then needs its result whatever is typed or interrupted meanwhile.
///
/// A request that fails in a way that allows it is sent again as the [`RetryPolicy`] says,
/// which by default is six times over about a minute. Speech that was already under way is
/// stopped as interrupted and starts over, and from the second retry on the person is told
/// once, in a fixed sentence, that there is trouble. That sentence is no part of any reply, so
/// its utterance ends as interrupted too: whatever is said next takes its place rather than
/// reading on from it. Any other failure, and one that outlasts the retries, ends the session
/// with [`LiveError::Provider`], whose source is the [`ModelError`].
///
/// A reply the model refuses to give is spoken as a short fixed sentence. What it had said of
/// that reply is stopped as interrupted first, and a reply that had said nothing ends the same
/// way, as an utterance without words: the sentence never reads on from what was said before
/// it, in that turn or an earlier one. Nothing of the turn is kept. Everything it
/// refused to answer is forgotten with it, so that it does not stand in the way of every later
/// request: each line and notice at the end of the conversation, back to the last reply that
/// was kept. A message that holds the results of calls is where the forgetting stops, since
/// the conversation needs those. The results are all that is kept of it: a line or a notice
/// that shares the message with them was refused like the rest.
///
/// Two limits keep a model from calling tools without end, and both count turns that ended in
/// calls. At most eight may follow one another with no turn between them that ended in a
/// reply, and at most thirty-two may come between two lines the person types, however many
/// replies lie between them. The calls of a turn past either limit are not passed on: each is
/// answered here with an error that says which limit it was and tells the model to stop and
/// speak. If it calls tools again all the same, those calls are answered likewise and the
/// model is not asked again until a line or a notice arrives. A turn that stops for calls and
/// made none is a turn that is over.
///
/// The conversation is kept whole and sent in full with every request. Nothing shortens it,
/// so a session that goes on long enough ends when the model no longer takes its length.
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
            retry: DEFAULT_RETRY,
        }
    }

    /// The most tokens the model may generate for one reply, thinking included.
    pub fn with_max_output_tokens(mut self, max_output_tokens: u32) -> Self {
        self.max_output_tokens = max_output_tokens;
        self
    }

    /// When a request that failed is sent again. Without this, six times over about a minute.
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
    fn connect(&self, config: SessionConfig) -> ProviderFuture<'_> {
        Box::pin(async move {
            let runtime =
                Handle::try_current().map_err(|error| LiveError::Connect(Box::new(error)))?;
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
                    tool_turns_in_a_row: 0,
                    tool_turns_since_a_line: 0,
                    told_to_stop: false,
                    inputs: received,
                    events: emitted,
                }
                .run(),
            );
            Ok(Session { inputs, events })
        })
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
    /// Everything sent and received so far. It changes only at its end: it grows there, and
    /// the messages of a request that was refused are taken off again.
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
    /// How many turns have ended in calls one after another.
    tool_turns_in_a_row: u32,
    /// How many turns have ended in calls since the person last typed a line.
    tool_turns_since_a_line: u32,
    /// The calls of the last turn were answered with a limit, and the model was asked for its
    /// sentence. Until it has ended a turn without calls, it is not asked like that again.
    told_to_stop: bool,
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
            if retries == 2 {
                self.say(RETRYING, true).await?;
            }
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
        // A call arrived since the model last spoke. The utterance before it is left open, so
        // that a reply which then fails or is refused still takes it back.
        let mut called = false;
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
                        self.keep_cut_short(turn);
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
                    if mem::take(&mut called) {
                        self.stop_speaking(&mut speaking, false).await?;
                    }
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
                    called = true;
                    calls.push(call);
                }
                StreamItem::Opaque(_) => {}
                StreamItem::Finish { stop_reason, .. } => {
                    // What was said of a reply that ends refused is taken back. One that said
                    // nothing is taken back all the same, as an utterance without words, so
                    // that the sentence about it never reads on from an earlier turn.
                    let refused = stop_reason == StopReason::Refusal;
                    if refused && !speaking {
                        speaking = true;
                        self.emit(Event::SpeechStarted).await?;
                    }
                    self.stop_speaking(&mut speaking, refused).await?;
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
                // The refused turn produced no opaque block that is kept, so nothing is bound
                // to the messages it answered. The adapter sends messages of one role that
                // follow each other as one, so all of them were refused together, and one
                // left behind would be refused again with every later request. Results of
                // calls stay: the turn before needs them.
                while self
                    .history
                    .pop_if(|last| last.role == Role::User && !holds_results(last))
                    .is_some()
                {}
                // What shares a message with results was refused as well. The adapter sends a
                // message's results ahead of its other blocks, so this takes off only the end
                // of what was sent.
                if let Some(last) = self.history.last_mut()
                    && last.role == Role::User
                {
                    last.content
                        .retain(|block| matches!(block, Block::ToolResult { .. }));
                }
                self.tool_turns_in_a_row = 0;
                self.told_to_stop = false;
                self.say(REFUSED, false).await
            }
            StopReason::ToolUse if !calls.is_empty() => {
                self.keep(turn);
                self.tool_turns_in_a_row = self.tool_turns_in_a_row.saturating_add(1);
                self.tool_turns_since_a_line = self.tool_turns_since_a_line.saturating_add(1);
                let limit = if self.tool_turns_in_a_row > MAX_TOOL_TURNS_IN_A_ROW {
                    Some(too_many_in_a_row())
                } else if self.tool_turns_since_a_line > MAX_TOOL_TURNS_SINCE_A_LINE {
                    Some(too_many_since_a_line())
                } else {
                    None
                };
                if let Some(limit) = limit {
                    self.pending
                        .extend(calls.into_iter().map(|call| Block::ToolResult {
                            call_id: call.id,
                            content: limit.clone(),
                            is_error: true,
                        }));
                    // Told for the first time, the model is asked for its sentence. Told before
                    // and calling again, it is left until something new arrives to answer.
                    if !mem::replace(&mut self.told_to_stop, true) {
                        self.unanswered = true;
                    }
                    return Ok(());
                }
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
            // The turn is unfinished or simply over. Its calls, if it made any, do not run. A
            // turn that stopped for calls and made none is over as well: asking the model to
            // carry on would send it a conversation that ends in its own words.
            StopReason::ToolUse
            | StopReason::EndTurn
            | StopReason::MaxTokens
            | StopReason::Other(_) => {
                self.keep(turn);
                self.tool_turns_in_a_row = 0;
                self.told_to_stop = false;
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
                    text: pointing::said(&line).to_owned(),
                    is_final: true,
                })
                .await?;
                self.pending.push(Block::Text(line));
                self.unanswered = true;
                self.tool_turns_in_a_row = 0;
                self.tool_turns_since_a_line = 0;
                self.told_to_stop = false;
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

    /// Adds a turn that was cut off while it was arriving. Opaque blocks at its end are left
    /// out first: nothing came after them that they could be needed for, and a provider need
    /// not take a turn that ends in one.
    fn keep_cut_short(&mut self, mut turn: Message) {
        let kept = turn
            .content
            .iter()
            .rposition(|block| !matches!(block, Block::Opaque(_)))
            .map_or(0, |last| last + 1);
        turn.content.truncate(kept);
        self.keep(turn);
    }

    /// Speaks a fixed sentence of the provider's own, as one whole utterance. It is no part of
    /// the conversation. One said `in_passing` ends as interrupted, which tells whoever shows
    /// or speaks it that what the model says next does not read on from it.
    async fn say(&self, sentence: &str, in_passing: bool) -> Result<(), Gone> {
        self.emit(Event::SpeechStarted).await?;
        self.emit(Event::Transcript {
            speaker: Speaker::Model,
            text: sentence.to_owned(),
            is_final: false,
        })
        .await?;
        self.stop_speaking(&mut true, in_passing).await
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

fn holds_results(message: &Message) -> bool {
    message
        .content
        .iter()
        .any(|block| matches!(block, Block::ToolResult { .. }))
}

/// What every call of a turn past [`MAX_TOOL_TURNS_IN_A_ROW`] is answered with.
fn too_many_in_a_row() -> String {
    format!(
        "This call was not carried out. You have called tools for {MAX_TOOL_TURNS_IN_A_ROW} \
         turns in a row without finishing a reply, which is the most allowed. {STOP_AND_SPEAK}"
    )
}

/// What every call of a turn past [`MAX_TOOL_TURNS_SINCE_A_LINE`] is answered with.
fn too_many_since_a_line() -> String {
    format!(
        "This call was not carried out. You have called tools in \
         {MAX_TOOL_TURNS_SINCE_A_LINE} turns since the person last spoke, which is the most \
         allowed. {STOP_AND_SPEAK} Tools work again once the person has spoken."
    )
}
