//! The text-mode provider, played by scripted models.

use serde_json::{Value, json};
use std::time::Duration;
use tabula_agent::{RetryPolicy, TextProvider};
use tabula_live::{
    AudioFrame, Event, Input, LiveError, PixelFormat, Provider, Session, SessionConfig, Speaker,
    ToolSpec, VideoFrame,
};
use tabula_model::{
    Block, Model, ModelError, Role, ScriptedModel, ScriptedResponse, StopReason, StreamItem,
    ToolCall,
};

use tokio::time::{Instant, timeout};

use crate::support::{
    NO_DELAY, PATIENCE, Paced, assistant, bad_key, call, eventually, finish, overloaded, reasoning,
    said, settle, text, user,
};

const NOTICE_FRAMING: &str = "A passage wrapped in <notice> tags is the system telling you \
    something. The person did not say it and cannot see it.";

const REFUSED: &str = "I can't help with that.";
const RETRYING: &str = "One moment, I'm having trouble reaching the model I think with.";
const TOO_MANY_IN_A_ROW: &str = "This call was not carried out. You have called tools for 8 \
    turns in a row without finishing a reply, which is the most allowed. Stop calling tools now, \
    and tell the person in a sentence where things stand.";
const TOO_MANY_SINCE_THE_PERSON_SPOKE: &str = "This call was not carried out. You have called \
    tools in 32 turns since the person last spoke, which is the most allowed. Stop calling tools \
    now, and tell the person in a sentence where things stand. Tools work again once the person \
    has spoken.";

/// Waits a second before every retry, for tests that have something happen during the wait.
/// They pause the clock, so the second passes only once everything is waiting for it.
const ONE_SECOND: RetryPolicy = RetryPolicy {
    retries: 2,
    first_delay: Duration::from_secs(1),
    longest_delay: Duration::from_secs(1),
};

fn config() -> SessionConfig {
    SessionConfig {
        instructions: "Be brief.".to_owned(),
        tools: vec![ToolSpec {
            name: "lights".to_owned(),
            description: "Switch the lights.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": { "on": { "type": "boolean" } },
                "required": ["on"]
            }),
        }],
        voice: None,
    }
}

async fn connect(model: impl Model + 'static) -> Session {
    TextProvider::new(model)
        .with_retry(NO_DELAY)
        .connect(config())
        .await
        .expect("a text session always connects")
}

async fn next(session: &mut Session) -> Event {
    timeout(PATIENCE, session.next_event())
        .await
        .expect("the session should send an event")
        .expect("the session should still be open")
        .expect("the session should not have failed")
}

async fn say(session: &Session, line: &str) {
    session.send(Input::Text(line.to_owned())).await.unwrap();
}

fn heard(line: &str) -> Event {
    Event::Transcript {
        speaker: Speaker::User,
        text: line.to_owned(),
        is_final: true,
    }
}

fn fragment(text: &str) -> Event {
    Event::Transcript {
        speaker: Speaker::Model,
        text: text.to_owned(),
        is_final: false,
    }
}

/// How an utterance ends: an empty final fragment, then the end of speech.
fn end_of_speech(interrupted: bool) -> [Event; 2] {
    [
        Event::Transcript {
            speaker: Speaker::Model,
            text: String::new(),
            is_final: true,
        },
        Event::SpeechStopped { interrupted },
    ]
}

/// The events of one whole utterance.
fn spoken(fragments: &[&str]) -> Vec<Event> {
    let mut events = vec![Event::SpeechStarted];
    events.extend(fragments.iter().copied().map(fragment));
    events.extend(end_of_speech(false));
    events
}

/// The events of a sentence the provider says in passing: one whole utterance that ends as
/// interrupted, because whatever is said next takes its place.
fn in_passing(sentence: &str) -> Vec<Event> {
    let mut events = vec![Event::SpeechStarted, fragment(sentence)];
    events.extend(end_of_speech(true));
    events
}

/// The events of a reply that is refused before it has said a word: an utterance without
/// words that ends as interrupted, and then the sentence that says so.
fn refused() -> Vec<Event> {
    let mut events = vec![Event::SpeechStarted];
    events.extend(end_of_speech(true));
    events.extend(spoken(&[REFUSED]));
    events
}

async fn expect(session: &mut Session, events: impl IntoIterator<Item = Event>) {
    for event in events {
        assert_eq!(next(session).await, event);
    }
}

fn lights(id: &str, on: bool) -> StreamItem {
    call(id, "lights", json!({ "on": on }))
}

fn lights_block(id: &str, on: bool) -> Block {
    Block::ToolCall(ToolCall {
        id: id.to_owned(),
        name: "lights".to_owned(),
        arguments: json!({ "on": on }),
    })
}

fn result(call_id: &str, content: &str, is_error: bool) -> Block {
    Block::ToolResult {
        call_id: call_id.to_owned(),
        content: content.to_owned(),
        is_error,
    }
}

async fn answer(session: &Session, call_id: &str, output: Value) {
    session
        .send(Input::ToolResult {
            call_id: call_id.to_owned(),
            output,
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn text_mode_is_one_of_the_providers_to_choose_from_at_run_time() {
    let model = ScriptedModel::new([vec![text("Hello."), finish(StopReason::EndTurn)]]);
    let provider: Box<dyn Provider> = Box::new(TextProvider::new(model).with_retry(NO_DELAY));
    let mut session = provider.connect(config()).await.unwrap();

    say(&session, "hello").await;

    expect(&mut session, [heard("hello")]).await;
    expect(&mut session, spoken(&["Hello."])).await;
}

#[tokio::test]
async fn a_typed_line_is_answered_in_transcript_fragments() {
    let model = ScriptedModel::new([vec![
        text("Good "),
        text("evening."),
        finish(StopReason::EndTurn),
    ]]);
    let mut session = connect(model.clone()).await;

    say(&session, "hello").await;

    expect(&mut session, [heard("hello")]).await;
    expect(&mut session, spoken(&["Good ", "evening."])).await;

    let requests = model.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].system, format!("Be brief.\n\n{NOTICE_FRAMING}"));
    assert_eq!(requests[0].messages, [user(vec![said("hello")])]);
    assert_eq!(requests[0].max_output_tokens, 16_000);
    assert_eq!(requests[0].tools.len(), 1);
    assert_eq!(requests[0].tools[0].name, "lights");
    assert_eq!(requests[0].tools[0].description, "Switch the lights.");
    assert_eq!(
        requests[0].tools[0].parameters,
        config().tools[0].parameters
    );

    drop(session.inputs);
    assert!(
        timeout(PATIENCE, session.events.recv())
            .await
            .unwrap()
            .is_none(),
        "the session ends once nothing more can be said to it"
    );
}

#[tokio::test]
async fn calls_wait_for_their_results_and_the_history_only_grows() {
    let model = ScriptedModel::new([
        vec![
            StreamItem::Opaque(reasoning("first")),
            text("Lights."),
            lights("call_1", true),
            lights("call_2", false),
            finish(StopReason::ToolUse),
        ],
        vec![text("Done."), finish(StopReason::EndTurn)],
        vec![text("Any time."), finish(StopReason::EndTurn)],
    ]);
    let mut session = connect(model.clone()).await;

    say(&session, "lights on in here, off in the hall").await;
    expect(&mut session, [heard("lights on in here, off in the hall")]).await;
    expect(&mut session, spoken(&["Lights."])).await;
    expect(
        &mut session,
        [
            Event::ToolCall {
                call_id: "call_1".to_owned(),
                name: "lights".to_owned(),
                arguments: json!({ "on": true }),
            },
            Event::ToolCall {
                call_id: "call_2".to_owned(),
                name: "lights".to_owned(),
                arguments: json!({ "on": false }),
            },
        ],
    )
    .await;

    answer(
        &session,
        "call_2",
        json!({ "error": "the hall has no lights" }),
    )
    .await;
    settle().await;
    assert_eq!(
        model.requests().len(),
        1,
        "the model must not be asked again before every call has its result"
    );
    answer(&session, "call_1", json!("on")).await;
    expect(&mut session, spoken(&["Done."])).await;

    say(&session, "thanks").await;
    expect(&mut session, [heard("thanks")]).await;
    expect(&mut session, spoken(&["Any time."])).await;

    let requests = model.requests();
    assert_eq!(requests.len(), 3);
    let first_turn = assistant(vec![
        Block::Opaque(reasoning("first")),
        said("Lights."),
        lights_block("call_1", true),
        lights_block("call_2", false),
    ]);
    assert_eq!(
        requests[2].messages,
        [
            user(vec![said("lights on in here, off in the hall")]),
            first_turn,
            user(vec![
                result("call_2", r#"{"error":"the hall has no lights"}"#, true),
                result("call_1", "on", false),
            ]),
            assistant(vec![said("Done.")]),
            user(vec![said("thanks")]),
        ]
    );
    // Every request is the one before it with more at the end.
    assert_eq!(requests[0].messages, requests[2].messages[..1]);
    assert_eq!(requests[1].messages, requests[2].messages[..3]);
    for request in &requests[1..] {
        assert_eq!(request.system, requests[0].system);
        assert_eq!(request.tools, requests[0].tools);
    }
}

#[tokio::test]
async fn a_result_for_a_call_that_is_not_waiting_is_dropped() {
    let model = ScriptedModel::new([
        vec![lights("call_1", true), finish(StopReason::ToolUse)],
        vec![text("Done."), finish(StopReason::EndTurn)],
    ]);
    let mut session = connect(model.clone()).await;

    answer(&session, "call_0", json!("early")).await;
    say(&session, "lights").await;
    expect(&mut session, [heard("lights")]).await;
    assert!(matches!(next(&mut session).await, Event::ToolCall { .. }));
    answer(&session, "call_9", json!("never asked for")).await;
    answer(&session, "call_1", json!("on")).await;
    answer(&session, "call_1", json!("on again")).await;
    expect(&mut session, spoken(&["Done."])).await;

    assert_eq!(
        model.requests()[1].messages[2],
        user(vec![result("call_1", "on", false)])
    );
}

#[tokio::test]
async fn an_interrupt_cuts_the_reply_short_and_keeps_what_was_said() {
    let model = Paced::default();
    let first = model.response();
    let second = model.response();
    let mut session = connect(model.clone()).await;

    say(&session, "tell me a story").await;
    expect(&mut session, [heard("tell me a story")]).await;
    first.write("Once upon").await;
    expect(&mut session, [Event::SpeechStarted, fragment("Once upon")]).await;

    session.send(Input::Interrupt).await.unwrap();

    expect(&mut session, end_of_speech(true)).await;
    first.dropped().await;
    settle().await;
    assert_eq!(model.requests().len(), 1, "an interrupt asks for nothing");

    say(&session, "a shorter one").await;
    expect(&mut session, [heard("a shorter one")]).await;
    second.write("The end.").await;
    second.finish(StopReason::EndTurn).await;
    expect(&mut session, spoken(&["The end."])).await;

    assert_eq!(
        model.requests()[1].messages,
        [
            user(vec![said("tell me a story")]),
            assistant(vec![said("Once upon")]),
            user(vec![said("a shorter one")]),
        ]
    );
}

#[tokio::test]
async fn a_typed_line_cuts_in_as_speech_would() {
    let model = Paced::default();
    let first = model.response();
    let second = model.response();
    let mut session = connect(model.clone()).await;

    say(&session, "tell me a story").await;
    expect(&mut session, [heard("tell me a story")]).await;
    first.write("Once upon").await;
    expect(&mut session, [Event::SpeechStarted, fragment("Once upon")]).await;

    say(&session, "never mind").await;

    expect(&mut session, end_of_speech(true)).await;
    expect(&mut session, [heard("never mind")]).await;
    first.dropped().await;
    second.write("All right.").await;
    second.finish(StopReason::EndTurn).await;
    expect(&mut session, spoken(&["All right."])).await;

    assert_eq!(
        model.requests()[1].messages,
        [
            user(vec![said("tell me a story")]),
            assistant(vec![said("Once upon")]),
            user(vec![said("never mind")]),
        ]
    );
}

#[tokio::test]
async fn an_interrupt_while_calls_are_open_holds_their_results_for_the_next_line() {
    let model = ScriptedModel::new([
        vec![lights("call_1", true), finish(StopReason::ToolUse)],
        vec![text("They are on."), finish(StopReason::EndTurn)],
    ]);
    let mut session = connect(model.clone()).await;

    say(&session, "lights").await;
    expect(&mut session, [heard("lights")]).await;
    assert!(matches!(next(&mut session).await, Event::ToolCall { .. }));

    session.send(Input::Interrupt).await.unwrap();
    answer(&session, "call_1", json!("on")).await;
    settle().await;
    assert_eq!(
        model.requests().len(),
        1,
        "after an interrupt the results alone must not make the model carry on"
    );

    say(&session, "are they on?").await;
    expect(&mut session, [heard("are they on?")]).await;
    expect(&mut session, spoken(&["They are on."])).await;

    assert_eq!(
        model.requests()[1].messages[1..],
        [
            assistant(vec![lights_block("call_1", true)]),
            user(vec![result("call_1", "on", false), said("are they on?")]),
        ]
    );
}

#[tokio::test]
async fn a_retryable_failure_sends_the_same_request_again() {
    let model = ScriptedModel::new([
        ScriptedResponse::rejected(overloaded()),
        ScriptedResponse::failing_after([text("Good eve")], ModelError::ConnectionLost(None)),
        vec![text("Good evening."), finish(StopReason::EndTurn)].into(),
    ]);
    let mut session = connect(model.clone()).await;

    say(&session, "hello").await;

    expect(&mut session, [heard("hello")]).await;
    // The reply that broke off is stopped as interrupted, and starts over.
    expect(&mut session, [Event::SpeechStarted, fragment("Good eve")]).await;
    expect(&mut session, end_of_speech(true)).await;
    // A second failure in a row is worth a word to the person.
    expect(&mut session, in_passing(RETRYING)).await;
    expect(&mut session, spoken(&["Good evening."])).await;

    let requests = model.requests();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[0].messages, [user(vec![said("hello")])]);
    assert_eq!(requests[1], requests[0]);
    assert_eq!(
        requests[2], requests[0],
        "nothing of the reply that failed is kept"
    );
}

#[tokio::test]
async fn a_failure_that_cannot_be_retried_ends_the_session() {
    let model = ScriptedModel::new([ScriptedResponse::rejected(bad_key())]);
    let mut session = connect(model.clone()).await;

    say(&session, "hello").await;
    expect(&mut session, [heard("hello")]).await;

    let failure = timeout(PATIENCE, session.next_event())
        .await
        .unwrap()
        .expect("a failure must not close the session silently")
        .expect_err("the session should have failed");
    let LiveError::Provider(source) = &failure else {
        panic!("expected a provider failure, got {failure:?}");
    };
    assert!(
        matches!(
            source.downcast_ref::<ModelError>(),
            Some(ModelError::Authentication { .. })
        ),
        "got {source:?}"
    );
    assert!(session.next_event().await.is_none());
    assert!(matches!(
        session.send(Input::Text("hello?".to_owned())).await,
        Err(LiveError::Closed)
    ));
    assert_eq!(model.requests().len(), 1, "it must not be sent again");
}

#[tokio::test]
async fn a_request_that_keeps_failing_is_given_up_after_its_retries() {
    let model = ScriptedModel::new([
        ScriptedResponse::rejected(overloaded()),
        ScriptedResponse::rejected(overloaded()),
        ScriptedResponse::rejected(overloaded()),
        vec![text("Too late."), finish(StopReason::EndTurn)].into(),
    ]);
    let mut session = connect(model.clone()).await;

    say(&session, "hello").await;
    expect(&mut session, [heard("hello")]).await;
    expect(&mut session, in_passing(RETRYING)).await;

    let failure = timeout(PATIENCE, session.next_event()).await.unwrap();
    assert!(
        matches!(failure, Some(Err(LiveError::Provider(_)))),
        "got {failure:?}"
    );
    assert_eq!(model.requests().len(), 3, "one request and two retries");
}

/// The next event of a session whose provider is waiting on a clock that the test has paused.
/// Time then passes only while everything waits, so there is nothing to be patient about.
async fn next_in_time(session: &mut Session) -> Event {
    session
        .next_event()
        .await
        .expect("the session should still be open")
        .expect("the session should not have failed")
}

#[tokio::test(start_paused = true)]
async fn the_front_model_is_retried_for_about_a_minute_before_the_session_is_given_up() {
    let busy = || ScriptedResponse::rejected(overloaded());
    let mut script: Vec<ScriptedResponse> = (0..6).map(|_| busy()).collect();
    script.push(vec![text("Here I am."), finish(StopReason::EndTurn)].into());
    script.extend((0..7).map(|_| busy()));
    let model = ScriptedModel::new(script);
    // The provider as the binary makes it, with the retry policy it has by default.
    let mut session = TextProvider::new(model.clone())
        .connect(config())
        .await
        .unwrap();

    let asked = Instant::now();
    say(&session, "hello").await;
    let mut events = vec![heard("hello")];
    events.extend(in_passing(RETRYING));
    events.extend(spoken(&["Here I am."]));
    for event in events {
        assert_eq!(next_in_time(&mut session).await, event);
    }
    let waited = asked.elapsed();
    let backed_off = Duration::from_secs(1 + 2 + 4 + 8 + 16 + 30);
    assert!(
        backed_off <= waited && waited < backed_off + Duration::from_secs(1),
        "six retries took {waited:?}"
    );
    assert_eq!(model.requests().len(), 7);

    // One failure more than that ends the session.
    say(&session, "and again").await;
    let mut events = vec![heard("and again")];
    events.extend(in_passing(RETRYING));
    for event in events {
        assert_eq!(next_in_time(&mut session).await, event);
    }
    let failure = session.next_event().await;
    assert!(
        matches!(failure, Some(Err(LiveError::Provider(_)))),
        "got {failure:?}"
    );
    assert_eq!(model.requests().len(), 14);
}

#[tokio::test(start_paused = true)]
async fn a_wait_the_provider_asks_for_is_kept_up_to_the_longest_wait() {
    let model = ScriptedModel::new([
        ScriptedResponse::rejected(ModelError::Overloaded {
            message: "busy".to_owned(),
            retry_after: Some(Duration::from_secs(20)),
        }),
        vec![text("Hello."), finish(StopReason::EndTurn)].into(),
        ScriptedResponse::rejected(ModelError::RateLimited {
            message: "slow down".to_owned(),
            retry_after: Some(Duration::from_secs(600)),
        }),
        vec![text("Yes."), finish(StopReason::EndTurn)].into(),
    ]);
    let mut session = TextProvider::new(model.clone())
        .connect(config())
        .await
        .unwrap();

    for (line, reply, wait) in [("hello", "Hello.", 20), ("still there?", "Yes.", 30)] {
        let asked = Instant::now();
        say(&session, line).await;
        let mut events = vec![heard(line)];
        events.extend(spoken(&[reply]));
        for event in events {
            assert_eq!(next_in_time(&mut session).await, event);
        }
        let waited = asked.elapsed();
        let wait = Duration::from_secs(wait);
        assert!(
            wait <= waited && waited < wait + Duration::from_secs(1),
            "{line:?} was answered after {waited:?}"
        );
    }
}

#[tokio::test]
async fn a_refused_turn_is_forgotten_with_the_line_it_refused_and_said_so() {
    let model = ScriptedModel::new([
        vec![
            StreamItem::Opaque(reasoning("refused")),
            text("Sure, first you take"),
            finish(StopReason::Refusal),
        ],
        vec![text("Of course."), finish(StopReason::EndTurn)],
    ]);
    let mut session = connect(model.clone()).await;

    say(&session, "do something you won't").await;
    expect(&mut session, [heard("do something you won't")]).await;
    // What was said of the reply is taken back, so that the sentence does not read on from it.
    expect(
        &mut session,
        [Event::SpeechStarted, fragment("Sure, first you take")],
    )
    .await;
    expect(&mut session, end_of_speech(true)).await;
    expect(&mut session, spoken(&[REFUSED])).await;

    say(&session, "then something else").await;
    expect(&mut session, [heard("then something else")]).await;
    expect(&mut session, spoken(&["Of course."])).await;

    assert_eq!(
        model.requests()[1].messages,
        [user(vec![said("then something else")])],
        "a line that was refused once must not be sent with every later request"
    );
}

#[tokio::test]
async fn a_refusal_right_after_calls_keeps_their_results() {
    let model = ScriptedModel::new([
        vec![lights("call_1", true), finish(StopReason::ToolUse)],
        vec![finish(StopReason::Refusal)],
        vec![text("They are on."), finish(StopReason::EndTurn)],
    ]);
    let mut session = connect(model.clone()).await;

    say(&session, "lights").await;
    expect(&mut session, [heard("lights")]).await;
    assert!(matches!(next(&mut session).await, Event::ToolCall { .. }));
    answer(&session, "call_1", json!("on")).await;
    // Nothing was said of the refused reply, and it is taken back all the same, so that the
    // sentence does not read on from the turn before.
    expect(&mut session, refused()).await;

    say(&session, "are they on?").await;
    expect(&mut session, [heard("are they on?")]).await;
    expect(&mut session, spoken(&["They are on."])).await;

    assert_eq!(
        model.requests()[2].messages,
        [
            user(vec![said("lights")]),
            assistant(vec![lights_block("call_1", true)]),
            user(vec![result("call_1", "on", false)]),
            user(vec![said("are they on?")]),
        ],
        "the call before the refusal still needs its result"
    );
}

#[tokio::test]
async fn a_line_typed_while_the_model_is_thinking_leaves_no_turn_that_ends_in_thought() {
    let model = Paced::default();
    let first = model.response();
    let second = model.response();
    let third = model.response();
    let mut session = connect(model.clone()).await;

    // Cut off when the turn holds nothing but thought: nothing of it is kept.
    say(&session, "hello").await;
    expect(&mut session, [heard("hello")]).await;
    first.item(StreamItem::Opaque(reasoning("one"))).await;
    settle().await;
    say(&session, "wait").await;
    expect(&mut session, [heard("wait")]).await;
    first.dropped().await;

    // Cut off when it has spoken and gone back to thinking: what it said is kept.
    second.item(StreamItem::Opaque(reasoning("two"))).await;
    second.write("Yes?").await;
    expect(&mut session, [Event::SpeechStarted, fragment("Yes?")]).await;
    second.item(StreamItem::Opaque(reasoning("three"))).await;
    second.item(StreamItem::Opaque(reasoning("four"))).await;
    settle().await;
    say(&session, "never mind").await;
    expect(&mut session, end_of_speech(true)).await;
    expect(&mut session, [heard("never mind")]).await;
    second.dropped().await;

    third.write("All right.").await;
    third.finish(StopReason::EndTurn).await;
    expect(&mut session, spoken(&["All right."])).await;
    assert_eq!(
        model.requests()[2].messages,
        [
            user(vec![said("hello")]),
            user(vec![said("wait")]),
            assistant(vec![Block::Opaque(reasoning("two")), said("Yes?")]),
            user(vec![said("never mind")]),
        ]
    );
}

/// A turn that does nothing but switch the lights, as a model going round in circles makes.
fn lights_turn(call_id: &str) -> Vec<StreamItem> {
    vec![lights(call_id, true), finish(StopReason::ToolUse)]
}

/// Plays `turns` turns of calls in a row, each of which is carried out and answered.
async fn carry_out_turns(session: &mut Session, turns: std::ops::RangeInclusive<usize>) {
    for turn in turns {
        let call_id = format!("call_{turn}");
        assert_eq!(
            next(session).await,
            Event::ToolCall {
                call_id: call_id.clone(),
                name: "lights".to_owned(),
                arguments: json!({ "on": true }),
            }
        );
        answer(session, &call_id, json!("on")).await;
    }
}

#[tokio::test]
async fn a_model_that_keeps_calling_tools_is_told_to_stop_and_speak() {
    let mut script: Vec<Vec<StreamItem>> = (1..=8)
        .map(|turn| lights_turn(&format!("call_{turn}")))
        .collect();
    script.push(vec![
        lights("call_9", true),
        lights("call_10", false),
        finish(StopReason::ToolUse),
    ]);
    script.push(vec![
        text("I got carried away."),
        finish(StopReason::EndTurn),
    ]);
    script.push(lights_turn("call_11"));
    script.push(vec![text("On."), finish(StopReason::EndTurn)]);
    let model = ScriptedModel::new(script);
    let mut session = connect(model.clone()).await;

    say(&session, "lights").await;
    expect(&mut session, [heard("lights")]).await;
    carry_out_turns(&mut session, 1..=8).await;

    // The calls of the ninth turn are not passed on. The model is told why, and speaks.
    expect(&mut session, spoken(&["I got carried away."])).await;
    let requests = model.requests();
    assert_eq!(requests.len(), 10);
    assert_eq!(
        requests[9].messages.last(),
        Some(&user(vec![
            result("call_9", TOO_MANY_IN_A_ROW, true),
            result("call_10", TOO_MANY_IN_A_ROW, true),
        ]))
    );

    // What the person says next starts the count again.
    say(&session, "lights, please").await;
    expect(&mut session, [heard("lights, please")]).await;
    carry_out_turns(&mut session, 11..=11).await;
    expect(&mut session, spoken(&["On."])).await;
}

#[tokio::test]
async fn a_model_that_calls_tools_after_being_told_to_stop_is_not_asked_again() {
    let mut script: Vec<Vec<StreamItem>> = (1..=10)
        .map(|turn| lights_turn(&format!("call_{turn}")))
        .collect();
    script.push(vec![text("The guide is up."), finish(StopReason::EndTurn)]);
    let model = ScriptedModel::new(script);
    let mut session = connect(model.clone()).await;

    say(&session, "lights").await;
    expect(&mut session, [heard("lights")]).await;
    carry_out_turns(&mut session, 1..=8).await;

    eventually(
        "the model to call tools once more after it was told",
        || model.requests().len() == 10,
    )
    .await;
    settle().await;
    assert_eq!(
        model.requests().len(),
        10,
        "a model that ignores the limit must not be asked in a loop"
    );

    // Something new to answer is still put to it, with what its last calls were told.
    session
        .send(Input::Notice("The guide is finished.".to_owned()))
        .await
        .unwrap();
    expect(&mut session, spoken(&["The guide is up."])).await;
    assert_eq!(
        model.requests()[10].messages.last(),
        Some(&user(vec![
            result("call_10", TOO_MANY_IN_A_ROW, true),
            said("<notice>The guide is finished.</notice>"),
        ]))
    );
}

#[tokio::test]
async fn calls_of_a_turn_that_did_not_stop_for_them_are_not_run() {
    let model = ScriptedModel::new([
        vec![
            text("Lights."),
            lights("call_1", true),
            finish(StopReason::MaxTokens),
        ],
        vec![text("Sorry."), finish(StopReason::EndTurn)],
    ]);
    let mut session = connect(model.clone()).await;

    say(&session, "lights").await;
    expect(&mut session, [heard("lights")]).await;
    expect(&mut session, spoken(&["Lights."])).await;
    // A result nobody asked for changes nothing either.
    answer(&session, "call_1", json!("on")).await;
    say(&session, "well?").await;

    // The next event is the line, not a call.
    expect(&mut session, [heard("well?")]).await;
    expect(&mut session, spoken(&["Sorry."])).await;
    assert_eq!(
        model.requests()[1].messages,
        [
            user(vec![said("lights")]),
            assistant(vec![said("Lights."), lights_block("call_1", true)]),
            user(vec![said("well?")]),
        ]
    );
}

#[tokio::test]
async fn stale_opaque_blocks_are_stripped_once_and_for_good() {
    let stale = || ModelError::StaleOpaque {
        message: "The block is bound to a different conversation".to_owned(),
    };
    let model = ScriptedModel::new([
        vec![
            StreamItem::Opaque(reasoning("one")),
            text("Hello."),
            finish(StopReason::EndTurn),
        ]
        .into(),
        ScriptedResponse::rejected(stale()),
        vec![
            StreamItem::Opaque(reasoning("two")),
            text("Still here."),
            finish(StopReason::EndTurn),
        ]
        .into(),
        vec![text("Yes."), finish(StopReason::EndTurn)].into(),
        ScriptedResponse::rejected(stale()),
        ScriptedResponse::rejected(stale()),
    ]);
    let mut session = connect(model.clone()).await;

    say(&session, "hello").await;
    expect(&mut session, [heard("hello")]).await;
    expect(&mut session, spoken(&["Hello."])).await;
    say(&session, "still there?").await;
    expect(&mut session, [heard("still there?")]).await;
    expect(&mut session, spoken(&["Still here."])).await;
    say(&session, "sure?").await;
    expect(&mut session, [heard("sure?")]).await;
    expect(&mut session, spoken(&["Yes."])).await;

    let requests = model.requests();
    assert_eq!(
        requests[1].messages[1],
        assistant(vec![Block::Opaque(reasoning("one")), said("Hello.")])
    );
    assert_eq!(
        requests[2].messages,
        [
            user(vec![said("hello")]),
            assistant(vec![said("Hello.")]),
            user(vec![said("still there?")]),
        ],
        "the request is sent once more without any opaque block"
    );
    assert_eq!(
        requests[3].messages[..4],
        [
            user(vec![said("hello")]),
            assistant(vec![said("Hello.")]),
            user(vec![said("still there?")]),
            assistant(vec![Block::Opaque(reasoning("two")), said("Still here.")]),
        ],
        "the stripped blocks stay out, and the blocks produced afterwards are kept"
    );

    // Stripping is the one recovery. When it does not help, the session fails.
    say(&session, "and now?").await;
    expect(&mut session, [heard("and now?")]).await;
    let failure = timeout(PATIENCE, session.next_event()).await.unwrap();
    assert!(
        matches!(failure, Some(Err(LiveError::Provider(_)))),
        "got {failure:?}"
    );
    assert_eq!(model.requests().len(), 6);
}

#[tokio::test]
async fn a_notice_is_answered_like_a_line_and_told_apart_from_one() {
    let model = ScriptedModel::new([
        vec![text("There it is."), finish(StopReason::EndTurn)],
        vec![finish(StopReason::EndTurn)],
        vec![text("Any time."), finish(StopReason::EndTurn)],
    ]);
    let mut session = connect(model.clone()).await;

    session
        .send(Input::Notice("The guide is finished.".to_owned()))
        .await
        .unwrap();

    // No transcript of the notice: the person did not say it.
    expect(&mut session, spoken(&["There it is."])).await;
    assert_eq!(
        model.requests()[0].messages,
        [user(vec![said("<notice>The guide is finished.</notice>")])]
    );

    // The model may answer a notice with nothing, and such a turn leaves nothing behind.
    session
        .send(Input::Notice("The timer is finished.".to_owned()))
        .await
        .unwrap();
    eventually("the notice to reach the model", || {
        model.requests().len() == 2
    })
    .await;
    settle().await;
    say(&session, "thanks").await;
    expect(&mut session, [heard("thanks")]).await;
    expect(&mut session, spoken(&["Any time."])).await;
    assert_eq!(
        model.requests()[2].messages[1..],
        [
            assistant(vec![said("There it is.")]),
            user(vec![said("<notice>The timer is finished.</notice>")]),
            user(vec![said("thanks")]),
        ]
    );
}

#[tokio::test]
async fn a_notice_does_not_cut_in_and_is_taken_up_when_the_reply_ends() {
    let model = Paced::default();
    let first = model.response();
    let second = model.response();
    let mut session = connect(model.clone()).await;

    say(&session, "tell me a story").await;
    expect(&mut session, [heard("tell me a story")]).await;
    first.write("Once upon a time.").await;
    expect(
        &mut session,
        [Event::SpeechStarted, fragment("Once upon a time.")],
    )
    .await;

    session
        .send(Input::Notice("The guide failed.".to_owned()))
        .await
        .unwrap();
    first.write(" The end.").await;
    first.finish(StopReason::EndTurn).await;
    expect(&mut session, [fragment(" The end.")]).await;
    expect(&mut session, end_of_speech(false)).await;

    second.write("By the way, the guide did not work.").await;
    second.finish(StopReason::EndTurn).await;
    expect(
        &mut session,
        spoken(&["By the way, the guide did not work."]),
    )
    .await;
    assert_eq!(
        model.requests()[1].messages,
        [
            user(vec![said("tell me a story")]),
            assistant(vec![said("Once upon a time. The end.")]),
            user(vec![said("<notice>The guide failed.</notice>")]),
        ]
    );
}

#[tokio::test]
async fn a_notice_that_arrives_while_calls_are_open_goes_with_their_results() {
    let model = ScriptedModel::new([
        vec![lights("call_1", true), finish(StopReason::ToolUse)],
        vec![text("Done."), finish(StopReason::EndTurn)],
    ]);
    let mut session = connect(model.clone()).await;

    say(&session, "lights").await;
    expect(&mut session, [heard("lights")]).await;
    assert!(matches!(next(&mut session).await, Event::ToolCall { .. }));
    session
        .send(Input::Notice("A keyboard was connected.".to_owned()))
        .await
        .unwrap();
    answer(&session, "call_1", json!("on")).await;
    expect(&mut session, spoken(&["Done."])).await;

    assert_eq!(
        model.requests()[1].messages[2],
        user(vec![
            said("<notice>A keyboard was connected.</notice>"),
            result("call_1", "on", false),
        ])
    );
}

#[tokio::test]
async fn what_the_person_pointed_at_goes_to_the_model_with_the_line_and_not_into_the_transcript() {
    let model = ScriptedModel::new([
        vec![text("Bigger."), finish(StopReason::EndTurn)],
        vec![text("I see."), finish(StopReason::EndTurn)],
    ]);
    let mut session = connect(model.clone()).await;
    let line = "<pointing>They pointed at the heading.</pointing>\nmake this bigger";

    say(&session, line).await;
    expect(&mut session, [heard("make this bigger")]).await;
    expect(&mut session, spoken(&["Bigger."])).await;
    assert_eq!(
        model.requests()[0].messages.last(),
        Some(&user(vec![said(line)]))
    );

    // Someone who types the tag themselves has said it.
    let typed = "<pointing>that</pointing> make it bigger";
    say(&session, typed).await;
    expect(&mut session, [heard(typed)]).await;
    expect(&mut session, spoken(&["I see."])).await;
}

#[tokio::test]
async fn audio_video_and_blank_lines_are_ignored() {
    let model = ScriptedModel::new([vec![text("Hello."), finish(StopReason::EndTurn)]]);
    let mut session = connect(model.clone()).await;

    session
        .send(Input::Audio(
            AudioFrame::new(16_000, 1, vec![0; 320]).unwrap(),
        ))
        .await
        .unwrap();
    session
        .send(Input::Video(
            VideoFrame::new(1, 1, PixelFormat::Rgba8, vec![0, 0, 0, 255], 0).unwrap(),
        ))
        .await
        .unwrap();
    say(&session, "  ").await;
    session.send(Input::Notice(String::new())).await.unwrap();
    session.send(Input::Interrupt).await.unwrap();
    settle().await;
    assert!(model.requests().is_empty());

    say(&session, "hello").await;
    expect(&mut session, [heard("hello")]).await;
    expect(&mut session, spoken(&["Hello."])).await;
    assert_eq!(model.requests()[0].messages, [user(vec![said("hello")])]);
}

#[tokio::test]
async fn dropping_the_session_cancels_the_reply_under_way() {
    let model = Paced::default();
    let reply = model.response();
    let mut session = connect(model.clone()).await;

    say(&session, "tell me a story").await;
    expect(&mut session, [heard("tell me a story")]).await;
    reply.write("Once upon").await;
    expect(&mut session, [Event::SpeechStarted, fragment("Once upon")]).await;

    drop(session);

    reply.dropped().await;
}

#[tokio::test]
async fn a_refusal_forgets_every_line_of_the_request_it_refused() {
    let model = Paced::default();
    let first = model.response();
    let second = model.response();
    let third = model.response();
    let mut session = connect(model.clone()).await;

    // The second line cuts the first reply off before it has said anything, so the next
    // request ends in two messages of the person's.
    say(&session, "how do I do the bad thing").await;
    expect(&mut session, [heard("how do I do the bad thing")]).await;
    first.item(StreamItem::Opaque(reasoning("one"))).await;
    settle().await;
    say(&session, "please").await;
    expect(&mut session, [heard("please")]).await;
    first.dropped().await;

    second.finish(StopReason::Refusal).await;
    expect(&mut session, refused()).await;

    say(&session, "what time is it").await;
    expect(&mut session, [heard("what time is it")]).await;
    third.write("Noon.").await;
    third.finish(StopReason::EndTurn).await;
    expect(&mut session, spoken(&["Noon."])).await;

    let requests = model.requests();
    assert_eq!(
        requests[1].messages,
        [
            user(vec![said("how do I do the bad thing")]),
            user(vec![said("please")]),
        ]
    );
    assert_eq!(
        requests[2].messages,
        [user(vec![said("what time is it")])],
        "nothing of a refused request may be sent with every later one"
    );
}

#[tokio::test(start_paused = true)]
async fn a_refusal_forgets_what_arrived_while_the_request_waited_to_be_retried() {
    let arrivals = [
        (Input::Text("please".to_owned()), said("please")),
        (
            Input::Notice("The guide is finished.".to_owned()),
            said("<notice>The guide is finished.</notice>"),
        ),
    ];
    for (arrival, stored) in arrivals {
        let model = ScriptedModel::new([
            ScriptedResponse::rejected(overloaded()),
            vec![finish(StopReason::Refusal)].into(),
            vec![text("Noon."), finish(StopReason::EndTurn)].into(),
        ]);
        let mut session = TextProvider::new(model.clone())
            .with_retry(ONE_SECOND)
            .connect(config())
            .await
            .unwrap();

        say(&session, "how do I do the bad thing").await;
        expect(&mut session, [heard("how do I do the bad thing")]).await;
        eventually("the request that fails", || model.requests().len() == 1).await;
        let is_line = matches!(arrival, Input::Text(_));
        session.send(arrival).await.unwrap();
        if is_line {
            expect(&mut session, [heard("please")]).await;
        }
        expect(&mut session, refused()).await;

        say(&session, "what time is it").await;
        expect(&mut session, [heard("what time is it")]).await;
        expect(&mut session, spoken(&["Noon."])).await;

        let requests = model.requests();
        assert_eq!(
            requests[1].messages,
            [
                user(vec![said("how do I do the bad thing")]),
                user(vec![stored]),
            ]
        );
        assert_eq!(requests[2].messages, [user(vec![said("what time is it")])]);
    }
}

#[tokio::test]
async fn a_refusal_forgets_the_line_an_interrupt_left_unanswered_and_the_notice_after_it() {
    let model = Paced::default();
    let first = model.response();
    let second = model.response();
    let third = model.response();
    let mut session = connect(model.clone()).await;

    say(&session, "how do I do the bad thing").await;
    expect(&mut session, [heard("how do I do the bad thing")]).await;
    eventually("the first request", || model.requests().len() == 1).await;
    session.send(Input::Interrupt).await.unwrap();
    first.dropped().await;
    settle().await;
    assert_eq!(model.requests().len(), 1);

    session
        .send(Input::Notice("The guide is finished.".to_owned()))
        .await
        .unwrap();
    second.finish(StopReason::Refusal).await;
    expect(&mut session, refused()).await;

    say(&session, "what time is it").await;
    expect(&mut session, [heard("what time is it")]).await;
    third.write("Noon.").await;
    third.finish(StopReason::EndTurn).await;
    expect(&mut session, spoken(&["Noon."])).await;

    let requests = model.requests();
    assert_eq!(
        requests[1].messages,
        [
            user(vec![said("how do I do the bad thing")]),
            user(vec![said("<notice>The guide is finished.</notice>")]),
        ]
    );
    assert_eq!(requests[2].messages, [user(vec![said("what time is it")])]);
}

#[tokio::test]
async fn a_refusal_forgets_no_further_back_than_the_results_of_calls() {
    let model = Paced::default();
    let first = model.response();
    let second = model.response();
    let third = model.response();
    let fourth = model.response();
    let mut session = connect(model.clone()).await;

    say(&session, "lights").await;
    expect(&mut session, [heard("lights")]).await;
    first.item(lights("call_1", true)).await;
    first.finish(StopReason::ToolUse).await;
    assert!(matches!(next(&mut session).await, Event::ToolCall { .. }));
    answer(&session, "call_1", json!("on")).await;
    eventually("the request that carries the result", || {
        model.requests().len() == 2
    })
    .await;

    // Two lines after the result, the first of which cuts the reply off before it said a word.
    say(&session, "and do the bad thing").await;
    expect(&mut session, [heard("and do the bad thing")]).await;
    second.dropped().await;
    eventually("the request with the first line", || {
        model.requests().len() == 3
    })
    .await;
    say(&session, "please").await;
    expect(&mut session, [heard("please")]).await;
    third.dropped().await;
    fourth.finish(StopReason::Refusal).await;
    expect(&mut session, refused()).await;

    let fifth = model.response();
    say(&session, "are they on?").await;
    expect(&mut session, [heard("are they on?")]).await;
    fifth.write("They are on.").await;
    fifth.finish(StopReason::EndTurn).await;
    expect(&mut session, spoken(&["They are on."])).await;

    assert_eq!(
        model.requests()[4].messages,
        [
            user(vec![said("lights")]),
            assistant(vec![lights_block("call_1", true)]),
            user(vec![result("call_1", "on", false)]),
            user(vec![said("are they on?")]),
        ],
        "both refused lines are gone, and the call still has its result"
    );
}

#[tokio::test]
async fn a_refusal_forgets_the_line_that_joined_the_results_of_calls_past_the_limit() {
    let mut script: Vec<Vec<StreamItem>> = (1..=10)
        .map(|turn| lights_turn(&format!("call_{turn}")))
        .collect();
    script.push(vec![finish(StopReason::Refusal)]);
    script.push(vec![text("Noon."), finish(StopReason::EndTurn)]);
    let model = ScriptedModel::new(script);
    let mut session = connect(model.clone()).await;

    // Told to stop, the model calls once more. That call is answered and the model is left
    // alone, so the answer waits for whatever comes next.
    say(&session, "lights").await;
    expect(&mut session, [heard("lights")]).await;
    carry_out_turns(&mut session, 1..=8).await;
    eventually(
        "the model to call tools once more after it was told",
        || model.requests().len() == 10,
    )
    .await;

    say(&session, "and do the bad thing").await;
    expect(&mut session, [heard("and do the bad thing")]).await;
    expect(&mut session, refused()).await;

    say(&session, "what time is it").await;
    expect(&mut session, [heard("what time is it")]).await;
    expect(&mut session, spoken(&["Noon."])).await;

    let requests = model.requests();
    assert_eq!(
        requests[10].messages.last(),
        Some(&user(vec![
            result("call_10", TOO_MANY_IN_A_ROW, true),
            said("and do the bad thing"),
        ])),
        "the line was refused in one message with the result"
    );
    let after = &requests[11].messages;
    assert_eq!(
        after[after.len() - 2..],
        [
            user(vec![result("call_10", TOO_MANY_IN_A_ROW, true)]),
            user(vec![said("what time is it")]),
        ],
        "the call keeps its result, and the refused line is gone"
    );
}

#[tokio::test]
async fn a_refusal_forgets_the_line_typed_while_a_call_was_open() {
    let model = ScriptedModel::new([
        vec![lights("call_1", true), finish(StopReason::ToolUse)],
        vec![finish(StopReason::Refusal)],
        vec![text("They are on."), finish(StopReason::EndTurn)],
    ]);
    let mut session = connect(model.clone()).await;

    say(&session, "lights").await;
    expect(&mut session, [heard("lights")]).await;
    assert!(matches!(next(&mut session).await, Event::ToolCall { .. }));
    // The line arrives before the result of the call does, and waits for it.
    say(&session, "and do the bad thing").await;
    expect(&mut session, [heard("and do the bad thing")]).await;
    answer(&session, "call_1", json!("on")).await;
    expect(&mut session, refused()).await;

    say(&session, "are they on?").await;
    expect(&mut session, [heard("are they on?")]).await;
    expect(&mut session, spoken(&["They are on."])).await;

    let requests = model.requests();
    assert_eq!(
        requests[1].messages.last(),
        Some(&user(vec![
            said("and do the bad thing"),
            result("call_1", "on", false),
        ])),
        "the line was refused in one message with the result"
    );
    assert_eq!(
        requests[2].messages,
        [
            user(vec![said("lights")]),
            assistant(vec![lights_block("call_1", true)]),
            user(vec![result("call_1", "on", false)]),
            user(vec![said("are they on?")]),
        ],
        "the call keeps its result, and the refused line is gone"
    );
}

#[tokio::test]
async fn a_refusal_after_a_call_takes_back_what_was_said_before_the_call() {
    let model = ScriptedModel::new([
        vec![
            text("Putting up a guide."),
            lights("call_1", true),
            finish(StopReason::Refusal),
        ],
        vec![text("Of course."), finish(StopReason::EndTurn)],
    ]);
    let mut session = connect(model.clone()).await;

    say(&session, "do something you won't").await;
    expect(&mut session, [heard("do something you won't")]).await;
    expect(
        &mut session,
        [Event::SpeechStarted, fragment("Putting up a guide.")],
    )
    .await;
    // The call did not end the utterance for good: the refusal still takes it back.
    expect(&mut session, end_of_speech(true)).await;
    expect(&mut session, spoken(&[REFUSED])).await;

    // The call of the refused turn is not passed on.
    say(&session, "then something else").await;
    expect(&mut session, [heard("then something else")]).await;
    expect(&mut session, spoken(&["Of course."])).await;
    assert_eq!(
        model.requests()[1].messages,
        [user(vec![said("then something else")])]
    );
}

#[tokio::test]
async fn text_after_a_call_is_an_utterance_of_its_own() {
    let model = ScriptedModel::new([
        vec![
            text("Lights."),
            lights("call_1", true),
            text("And the hall."),
            lights("call_2", false),
            finish(StopReason::ToolUse),
        ],
        vec![finish(StopReason::EndTurn)],
    ]);
    let mut session = connect(model.clone()).await;

    say(&session, "lights").await;
    expect(&mut session, [heard("lights")]).await;
    expect(&mut session, spoken(&["Lights."])).await;
    expect(&mut session, spoken(&["And the hall."])).await;
    assert!(matches!(next(&mut session).await, Event::ToolCall { .. }));
    assert!(matches!(next(&mut session).await, Event::ToolCall { .. }));
}

#[tokio::test(start_paused = true)]
async fn the_sentence_about_retrying_makes_way_when_an_interrupt_calls_the_retry_off() {
    let model = ScriptedModel::new([
        ScriptedResponse::rejected(overloaded()),
        ScriptedResponse::rejected(overloaded()),
        vec![text("The guide is up."), finish(StopReason::EndTurn)].into(),
    ]);
    let mut session = TextProvider::new(model.clone())
        .with_retry(ONE_SECOND)
        .connect(config())
        .await
        .unwrap();

    say(&session, "hello").await;
    expect(&mut session, [heard("hello")]).await;
    expect(&mut session, in_passing(RETRYING)).await;

    session.send(Input::Interrupt).await.unwrap();
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(model.requests().len(), 2, "the retry was called off");

    session
        .send(Input::Notice("The guide is finished.".to_owned()))
        .await
        .unwrap();
    expect(&mut session, spoken(&["The guide is up."])).await;
    assert_eq!(
        model.requests()[2].messages,
        [
            user(vec![said("hello")]),
            user(vec![said("<notice>The guide is finished.</notice>")]),
        ]
    );
}

/// One round of a quiet session: a notice, a turn of calls that is carried out, and a reply.
async fn notice_call_and_reply(session: &mut Session, round: usize, reply: &str) {
    session
        .send(Input::Notice(format!(
            "Document {round} could not be written."
        )))
        .await
        .unwrap();
    carry_out_turns(session, round..=round).await;
    expect(session, spoken(&[reply])).await;
}

/// The script of `rounds` such rounds.
fn rounds_of_a_call_and_a_reply(rounds: usize) -> Vec<Vec<StreamItem>> {
    (1..=rounds)
        .flat_map(|round| {
            [
                lights_turn(&format!("call_{round}")),
                vec![text("Done."), finish(StopReason::EndTurn)],
            ]
        })
        .collect()
}

#[tokio::test]
async fn tool_turns_that_each_end_in_a_reply_are_not_turns_in_a_row() {
    let model = ScriptedModel::new(rounds_of_a_call_and_a_reply(12));
    let mut session = connect(model.clone()).await;

    for round in 1..=12 {
        notice_call_and_reply(&mut session, round, "Done.").await;
    }

    assert_eq!(model.requests().len(), 24);
}

#[tokio::test]
async fn tool_turns_since_the_person_last_spoke_are_limited_as_well() {
    let mut script = rounds_of_a_call_and_a_reply(32);
    script.push(lights_turn("call_33"));
    script.push(vec![
        text("I have tried enough for now."),
        finish(StopReason::EndTurn),
    ]);
    script.push(lights_turn("call_34"));
    script.push(vec![text("On."), finish(StopReason::EndTurn)]);
    let model = ScriptedModel::new(script);
    let mut session = connect(model.clone()).await;

    for round in 1..=32 {
        notice_call_and_reply(&mut session, round, "Done.").await;
    }

    // The call of the thirty-third turn is not passed on. The model is told why, and speaks.
    session
        .send(Input::Notice(
            "Document 33 could not be written.".to_owned(),
        ))
        .await
        .unwrap();
    expect(&mut session, spoken(&["I have tried enough for now."])).await;
    assert_eq!(
        model.requests()[65].messages.last(),
        Some(&user(vec![result(
            "call_33",
            TOO_MANY_SINCE_THE_PERSON_SPOKE,
            true
        )]))
    );

    // What the person says next starts both counts again.
    say(&session, "lights, please").await;
    expect(&mut session, [heard("lights, please")]).await;
    carry_out_turns(&mut session, 34..=34).await;
    expect(&mut session, spoken(&["On."])).await;
}

#[tokio::test]
async fn a_stop_for_calls_that_made_none_is_a_turn_that_is_over() {
    let mut script: Vec<Vec<StreamItem>> = (1..=8)
        .map(|turn| lights_turn(&format!("call_{turn}")))
        .collect();
    script.push(vec![text("Hm."), finish(StopReason::ToolUse)]);
    script.push(vec![text("Yes."), finish(StopReason::EndTurn)]);
    let model = ScriptedModel::new(script);
    let mut session = connect(model.clone()).await;

    say(&session, "lights").await;
    expect(&mut session, [heard("lights")]).await;
    carry_out_turns(&mut session, 1..=8).await;
    expect(&mut session, spoken(&["Hm."])).await;
    settle().await;
    assert_eq!(
        model.requests().len(),
        9,
        "a turn that made no calls leaves nothing for the model to carry on from"
    );

    say(&session, "still there?").await;
    expect(&mut session, [heard("still there?")]).await;
    expect(&mut session, spoken(&["Yes."])).await;
    for (number, request) in model.requests().iter().enumerate() {
        assert_eq!(
            request.messages.last().map(|message| message.role),
            Some(Role::User),
            "request {number} must end on something to answer"
        );
    }
}
