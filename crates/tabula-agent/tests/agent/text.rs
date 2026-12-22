//! The text-mode provider, played by scripted models.

use serde_json::{Value, json};
use tabula_agent::TextProvider;
use tabula_live::{
    AudioFrame, Event, Input, LiveError, PixelFormat, Provider, Session, SessionConfig, Speaker,
    ToolSpec, VideoFrame,
};
use tabula_model::{
    Block, Model, ModelError, ScriptedModel, ScriptedResponse, StopReason, StreamItem, ToolCall,
};
use tokio::time::timeout;

use crate::support::{
    NO_DELAY, PATIENCE, Paced, assistant, bad_key, call, eventually, finish, overloaded, reasoning,
    said, settle, text, user,
};

const NOTICE_FRAMING: &str = "A passage wrapped in <notice> tags is the system telling you \
    something. The person did not say it and cannot see it.";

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

    let failure = timeout(PATIENCE, session.next_event()).await.unwrap();
    assert!(
        matches!(failure, Some(Err(LiveError::Provider(_)))),
        "got {failure:?}"
    );
    assert_eq!(model.requests().len(), 3, "one request and two retries");
}

#[tokio::test]
async fn a_refused_turn_is_discarded_and_said_so() {
    let model = ScriptedModel::new([
        vec![
            StreamItem::Opaque(reasoning("refused")),
            text("I"),
            finish(StopReason::Refusal),
        ],
        vec![text("Of course."), finish(StopReason::EndTurn)],
    ]);
    let mut session = connect(model.clone()).await;

    say(&session, "do something you won't").await;
    expect(&mut session, [heard("do something you won't")]).await;
    expect(&mut session, spoken(&["I"])).await;
    expect(
        &mut session,
        [
            Event::SpeechStarted,
            Event::Transcript {
                speaker: Speaker::Model,
                text: "I can't help with that.".to_owned(),
                is_final: true,
            },
            Event::SpeechStopped { interrupted: false },
        ],
    )
    .await;

    say(&session, "then something else").await;
    expect(&mut session, [heard("then something else")]).await;
    expect(&mut session, spoken(&["Of course."])).await;

    assert_eq!(
        model.requests()[1].messages,
        [
            user(vec![said("do something you won't")]),
            user(vec![said("then something else")]),
        ]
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
