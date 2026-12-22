use std::pin::pin;
use std::task::{Context, Poll, Waker};

use serde_json::json;
use tabula_live::{
    AudioFrame, Event, Input, LiveError, Matcher, PixelFormat, Provider, Script, ScriptedProvider,
    Session, SessionConfig, Speaker, Step, VideoFrame,
};
use tokio::runtime::TryCurrentError;

async fn connect(steps: Vec<Step>) -> Session {
    ScriptedProvider::new(Script { steps })
        .connect(SessionConfig::default())
        .await
        .expect("the scripted provider always connects")
}

fn model_says(text: &str) -> Event {
    Event::Transcript {
        speaker: Speaker::Model,
        text: text.to_owned(),
        is_final: true,
    }
}

fn text(line: &str) -> Input {
    Input::Text(line.to_owned())
}

async fn next(session: &mut Session) -> Event {
    session
        .next_event()
        .await
        .expect("the session should still be open")
        .expect("the session should not have failed")
}

/// Lets the provider run for as long as it has anything to do.
async fn settle() {
    for _ in 0..1_000 {
        tokio::task::yield_now().await;
    }
}

fn unexpected(result: Option<Result<Event, LiveError>>) -> Input {
    match result {
        Some(Err(LiveError::ScriptUnexpectedInput { received })) => *received,
        other => panic!("expected an unexpected-input failure, got {other:?}"),
    }
}

#[tokio::test]
async fn text_mode_exchange_with_a_tool_call() {
    let tool_call = Event::ToolCall {
        call_id: "call_1".to_owned(),
        name: "run_task".to_owned(),
        arguments: json!({ "task": "list today's events" }),
    };
    let mut session = connect(vec![
        Step::Expect(Matcher::Text("what is on my calendar today?".to_owned())),
        Step::Emit(model_says("Let me check.")),
        Step::Emit(tool_call.clone()),
        Step::Expect(Matcher::ToolResult {
            call_id: "call_1".to_owned(),
            output: Some(json!({ "events": ["standup", "review"] })),
        }),
        Step::Emit(model_says("You have a standup and a review.")),
    ])
    .await;

    session
        .send(text("what is on my calendar today?"))
        .await
        .unwrap();
    assert_eq!(next(&mut session).await, model_says("Let me check."));
    assert_eq!(next(&mut session).await, tool_call);

    session
        .send(Input::ToolResult {
            call_id: "call_1".to_owned(),
            output: json!({ "events": ["standup", "review"] }),
        })
        .await
        .unwrap();
    assert_eq!(
        next(&mut session).await,
        model_says("You have a standup and a review.")
    );
    assert!(session.next_event().await.is_none());
}

#[tokio::test]
async fn one_task_sends_while_another_receives() {
    // More rounds than either channel buffers, so this only completes if
    // sending and receiving really overlap.
    const ROUNDS: usize = 500;
    let steps = (0..ROUNDS)
        .flat_map(|round| {
            [
                Step::Expect(Matcher::Text(format!("line {round}"))),
                Step::Emit(model_says(&format!("reply {round}"))),
            ]
        })
        .collect();
    let Session { inputs, mut events } = connect(steps).await;

    let receiver = tokio::spawn(async move {
        let mut replies = Vec::new();
        while let Some(event) = events.recv().await {
            replies.push(event.expect("the session should not have failed"));
        }
        replies
    });
    let sender = tokio::spawn(async move {
        for round in 0..ROUNDS {
            inputs.send(text(&format!("line {round}"))).await.unwrap();
        }
    });

    sender.await.unwrap();
    let replies = receiver.await.unwrap();
    let expected: Vec<Event> = (0..ROUNDS)
        .map(|round| model_says(&format!("reply {round}")))
        .collect();
    assert_eq!(replies, expected);
}

#[tokio::test]
async fn media_and_interrupt_inputs_match_their_steps() {
    let mut session = connect(vec![
        Step::Expect(Matcher::Audio),
        Step::Expect(Matcher::Video),
        Step::Emit(Event::SpeechStarted),
        Step::Expect(Matcher::Interrupt),
        Step::Emit(Event::SpeechStopped { interrupted: true }),
    ])
    .await;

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
    assert_eq!(next(&mut session).await, Event::SpeechStarted);

    session.send(Input::Interrupt).await.unwrap();
    assert_eq!(
        next(&mut session).await,
        Event::SpeechStopped { interrupted: true }
    );
    assert!(session.next_event().await.is_none());
}

#[tokio::test]
async fn a_notice_matches_its_step_by_its_text() {
    let mut session = connect(vec![
        Step::Expect(Matcher::Notice("the guide is finished".to_owned())),
        Step::Emit(model_says("There it is.")),
    ])
    .await;

    session
        .send(Input::Notice("the guide is finished".to_owned()))
        .await
        .unwrap();

    assert_eq!(next(&mut session).await, model_says("There it is."));
    assert!(session.next_event().await.is_none());
}

#[tokio::test]
async fn a_notice_and_a_typed_line_with_the_same_text_are_not_each_other() {
    for (expected, sent, message) in [
        (
            Matcher::Notice("lights off".to_owned()),
            text("lights off"),
            r#"script step 0: expected a notice "lights off", received text "lights off""#,
        ),
        (
            Matcher::Text("lights off".to_owned()),
            Input::Notice("lights off".to_owned()),
            r#"script step 0: expected text "lights off", received a notice "lights off""#,
        ),
    ] {
        let mut session = connect(vec![Step::Expect(expected)]).await;

        session.send(sent).await.unwrap();

        let error = session
            .next_event()
            .await
            .expect("a mismatch must not close the session silently")
            .expect_err("a mismatch must fail the session");
        assert_eq!(error.to_string(), message);
    }
}

#[tokio::test]
async fn an_unexpected_input_fails_the_session_with_both_sides_named() {
    let mut session = connect(vec![
        Step::Emit(model_says("Hello.")),
        Step::Expect(Matcher::Text("hello".to_owned())),
        Step::Emit(model_says("never reached")),
    ])
    .await;
    assert_eq!(next(&mut session).await, model_says("Hello."));

    session.send(text("goodbye")).await.unwrap();

    let error = session
        .next_event()
        .await
        .expect("a mismatch must not close the session silently")
        .expect_err("a mismatch must fail the session");
    assert_eq!(
        error.to_string(),
        r#"script step 1: expected text "hello", received text "goodbye""#
    );
    let LiveError::ScriptMismatch {
        step,
        expected,
        received,
    } = error
    else {
        panic!("expected a script mismatch, got {error:?}");
    };
    assert_eq!(step, 1);
    assert_eq!(expected, Matcher::Text("hello".to_owned()));
    assert_eq!(*received, text("goodbye"));

    assert!(session.next_event().await.is_none());
    assert!(matches!(
        session.send(text("hello")).await,
        Err(LiveError::Closed)
    ));
}

#[tokio::test]
async fn a_tool_result_for_another_call_or_with_another_output_is_a_mismatch() {
    let steps = vec![Step::Expect(Matcher::ToolResult {
        call_id: "call_1".to_owned(),
        output: Some(json!("done")),
    })];

    let mut wrong_call = connect(steps.clone()).await;
    wrong_call
        .send(Input::ToolResult {
            call_id: "call_2".to_owned(),
            output: json!("done"),
        })
        .await
        .unwrap();
    let error = wrong_call.next_event().await.unwrap().unwrap_err();
    assert_eq!(
        error.to_string(),
        r#"script step 0: expected a tool result for call "call_1" with output "done", received a tool result for call "call_2" with output "done""#
    );

    let mut wrong_output = connect(steps).await;
    wrong_output
        .send(Input::ToolResult {
            call_id: "call_1".to_owned(),
            output: json!("failed"),
        })
        .await
        .unwrap();
    assert!(matches!(
        wrong_output.next_event().await,
        Some(Err(LiveError::ScriptMismatch { step: 0, .. }))
    ));
}

#[tokio::test]
async fn closing_the_input_side_while_input_is_expected_is_an_error() {
    let Session { inputs, mut events } = connect(vec![Step::Expect(Matcher::Audio)]).await;

    drop(inputs);

    let error = events.recv().await.unwrap().unwrap_err();
    assert_eq!(
        error.to_string(),
        "script step 0: expected an audio frame, but the input side was closed"
    );
    assert!(matches!(
        error,
        LiveError::ScriptInputClosed {
            step: 0,
            expected: Matcher::Audio
        }
    ));
    assert!(events.recv().await.is_none());
}

#[tokio::test]
async fn the_end_of_the_script_closes_the_session_without_an_error() {
    let mut session = connect(vec![
        Step::Expect(Matcher::Text("hello".to_owned())),
        Step::Emit(model_says("Hello.")),
    ])
    .await;

    session.send(text("hello")).await.unwrap();

    assert_eq!(next(&mut session).await, model_says("Hello."));
    assert!(session.next_event().await.is_none());
    assert!(matches!(
        session.send(text("anyone there?")).await,
        Err(LiveError::Closed)
    ));
}

#[tokio::test]
async fn each_connection_plays_the_script_from_the_start() {
    let provider = ScriptedProvider::new(Script {
        steps: vec![Step::Emit(model_says("Hello."))],
    });

    for _ in 0..2 {
        let mut session = provider.connect(SessionConfig::default()).await.unwrap();
        assert_eq!(next(&mut session).await, model_says("Hello."));
        assert!(session.next_event().await.is_none());
    }
}

#[tokio::test]
async fn an_input_after_the_last_expected_one_fails_the_session_and_is_named() {
    let mut session = connect(vec![Step::Expect(Matcher::Text("a".to_owned()))]).await;

    session.send(text("a")).await.unwrap();
    session.send(text("b")).await.unwrap();

    let error = session
        .next_event()
        .await
        .expect("an unexpected input must not close the session silently")
        .expect_err("an unexpected input must fail the session");
    assert_eq!(
        error.to_string(),
        r#"the script expects no further input, received text "b""#
    );
    let LiveError::ScriptUnexpectedInput { received } = error else {
        panic!("expected an unexpected-input failure, got {error:?}");
    };
    assert_eq!(*received, text("b"));
    assert!(session.next_event().await.is_none());
    assert!(matches!(
        session.send(text("c")).await,
        Err(LiveError::Closed)
    ));
}

#[tokio::test]
async fn an_input_to_a_script_that_only_emits_is_reported_after_its_events() {
    let mut session = connect(vec![
        Step::Emit(model_says("one")),
        Step::Emit(model_says("two")),
    ])
    .await;

    session.send(Input::Interrupt).await.unwrap();

    assert_eq!(next(&mut session).await, model_says("one"));
    assert_eq!(next(&mut session).await, model_says("two"));
    assert_eq!(unexpected(session.next_event().await), Input::Interrupt);
    assert!(session.next_event().await.is_none());
}

#[tokio::test]
async fn an_input_sent_before_the_last_event_is_received_is_accepted_however_late() {
    let mut session = connect(vec![
        Step::Expect(Matcher::Text("a".to_owned())),
        Step::Emit(model_says("one")),
        Step::Emit(model_says("two")),
    ])
    .await;
    session.send(text("a")).await.unwrap();
    assert_eq!(next(&mut session).await, model_says("one"));
    settle().await;

    session
        .send(text("a"))
        .await
        .expect("input is accepted until the last event has been received");

    assert_eq!(next(&mut session).await, model_says("two"));
    assert_eq!(unexpected(session.next_event().await), text("a"));
    assert!(session.next_event().await.is_none());
}

#[tokio::test]
async fn an_input_sent_after_the_stream_ended_is_refused() {
    let mut session = connect(vec![
        Step::Expect(Matcher::Text("a".to_owned())),
        Step::Emit(model_says("one")),
    ])
    .await;
    session.send(text("a")).await.unwrap();
    assert_eq!(next(&mut session).await, model_says("one"));
    assert!(session.next_event().await.is_none());

    assert!(matches!(
        session.send(text("a")).await,
        Err(LiveError::Closed)
    ));
}

#[tokio::test]
async fn an_input_sent_once_the_script_may_have_ended_is_refused_or_reported() {
    let mut session = connect(vec![Step::Expect(Matcher::Text("a".to_owned()))]).await;
    session.send(text("a")).await.unwrap();
    settle().await;

    let sent = session.send(text("b")).await;
    let ended = session.next_event().await;

    match sent {
        Ok(()) => assert_eq!(unexpected(ended), text("b")),
        Err(LiveError::Closed) => assert!(ended.is_none(), "got {ended:?}"),
        Err(error) => panic!("sending fails only with `Closed`, got {error:?}"),
    }
}

#[tokio::test]
async fn an_input_accepted_while_the_session_closes_is_still_reported() {
    let Session { inputs, mut events } = connect(vec![
        Step::Expect(Matcher::Text("a".to_owned())),
        Step::Emit(model_says("one")),
    ])
    .await;
    inputs.send(text("a")).await.unwrap();
    // A reserved slot is a send that has been accepted but not yet completed.
    let slot = inputs.reserve().await.unwrap();
    assert!(matches!(events.recv().await, Some(Ok(event)) if event == model_says("one")));
    settle().await;
    assert!(inputs.is_closed());

    slot.send(text("b"));

    assert_eq!(unexpected(events.recv().await), text("b"));
    assert!(events.recv().await.is_none());
}

#[tokio::test]
async fn an_input_sent_ahead_of_an_emit_step_satisfies_the_next_expect() {
    let mut session = connect(vec![
        Step::Emit(model_says("one")),
        Step::Expect(Matcher::Text("a".to_owned())),
        Step::Emit(model_says("two")),
    ])
    .await;

    session.send(text("a")).await.unwrap();

    assert_eq!(next(&mut session).await, model_says("one"));
    assert_eq!(next(&mut session).await, model_says("two"));
    assert!(session.next_event().await.is_none());
}

#[tokio::test]
async fn one_task_can_send_every_input_before_it_reads_any_event() {
    // More than the provider holds of either, so each side would wait for the
    // other if unread events could stall the script.
    const ROUNDS: usize = 200;
    let emits = (0..ROUNDS).map(|round| Step::Emit(model_says(&format!("reply {round}"))));
    let expects = (0..ROUNDS).map(|round| Step::Expect(Matcher::Text(format!("line {round}"))));
    let mut session = connect(emits.chain(expects).collect()).await;

    let consumer = tokio::spawn(async move {
        for round in 0..ROUNDS {
            session.send(text(&format!("line {round}"))).await.unwrap();
        }
        let mut replies = Vec::new();
        while let Some(event) = session.next_event().await {
            replies.push(event.expect("the session should not have failed"));
        }
        replies
    });
    settle().await;

    assert!(
        consumer.is_finished(),
        "sending and the script are waiting for each other"
    );
    let expected: Vec<Event> = (0..ROUNDS)
        .map(|round| model_says(&format!("reply {round}")))
        .collect();
    assert_eq!(consumer.await.unwrap(), expected);
}

#[test]
fn connecting_outside_a_runtime_is_a_connect_error() {
    let provider = ScriptedProvider::new(Script::default());
    let mut connecting = pin!(provider.connect(SessionConfig::default()));

    let polled = connecting
        .as_mut()
        .poll(&mut Context::from_waker(Waker::noop()));

    let Poll::Ready(Err(LiveError::Connect(source))) = polled else {
        panic!("expected a connect error, got {polled:?}");
    };
    let missing_runtime = source
        .downcast_ref::<TryCurrentError>()
        .expect("the source should say that no runtime was found");
    assert!(missing_runtime.is_missing_context());
}
