use std::pin::pin;
use std::sync::Arc;
use std::task::{Context, Poll, Waker};

use serde_json::json;
use tabula_live::{
    AudioFrame, Event, Input, LiveError, Matcher, Media, PixelFormat, Provider, Script,
    ScriptedProvider, Session, SessionConfig, Speaker, Step, VideoFrame,
};
use tokio::runtime::TryCurrentError;

async fn connect(steps: Vec<Step>) -> Session {
    connect_streaming(&[], steps).await
}

async fn connect_streaming(streams: &[Media], steps: Vec<Step>) -> Session {
    ScriptedProvider::new(Script {
        steps,
        streams: streams.to_vec(),
    })
    .connect(SessionConfig::default())
    .await
    .expect("the scripted provider always connects")
}

fn audio() -> Input {
    Input::Audio(AudioFrame::new(16_000, 1, vec![0; 320]).unwrap())
}

fn video() -> Input {
    Input::Video(VideoFrame::new(1, 1, PixelFormat::Rgba8, vec![0, 0, 0, 255], 0).unwrap())
}

fn call(call_id: &str) -> Step {
    Step::Emit(Event::ToolCall {
        call_id: call_id.to_owned(),
        name: "run_task".to_owned(),
        arguments: json!({}),
    })
}

fn cancel(call_id: &str) -> Step {
    Step::Emit(Event::ToolCallCancelled {
        call_id: call_id.to_owned(),
    })
}

fn result_expected(call_id: &str) -> Step {
    Step::Expect(Matcher::ToolResult {
        call_id: call_id.to_owned(),
        output: None,
    })
}

fn result(call_id: &str) -> Input {
    Input::ToolResult {
        call_id: call_id.to_owned(),
        output: json!("done"),
    }
}

/// Sends every input, closes the input side and then reads the session to its end: the events,
/// and the failure that ended it if one did. A script left waiting for more fails.
async fn play(session: Session, sent: Vec<Input>) -> (Vec<Event>, Option<String>) {
    let Session { inputs, mut events } = session;
    for input in sent {
        inputs.send(input).await.unwrap();
    }
    drop(inputs);
    let mut played = Vec::new();
    loop {
        match events.recv().await {
            Some(Ok(event)) => played.push(event),
            Some(Err(error)) => return (played, Some(error.to_string())),
            None => return (played, None),
        }
    }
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

    session.send(audio()).await.unwrap();
    session.send(video()).await.unwrap();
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
        ..Script::default()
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

#[tokio::test]
async fn a_provider_is_chosen_at_run_time_and_connected_on_another_task() {
    let provider: Arc<dyn Provider> = Arc::new(ScriptedProvider::new(Script {
        steps: vec![Step::Emit(model_says("Hello."))],
        ..Script::default()
    }));

    let connecting =
        tokio::spawn(async move { provider.connect(SessionConfig::default()).await.unwrap() });
    let mut session = connecting.await.unwrap();

    assert_eq!(next(&mut session).await, model_says("Hello."));
}

#[tokio::test]
async fn streaming_media_pass_wherever_no_step_expects_them() {
    let session = connect_streaming(
        &[Media::Audio, Media::Video],
        vec![
            Step::Expect(Matcher::Text("hello".to_owned())),
            Step::Emit(model_says("Hello.")),
            Step::Expect(Matcher::Interrupt),
            Step::Emit(model_says("Yes?")),
        ],
    )
    .await;

    let played = play(
        session,
        vec![
            audio(),
            video(),
            text("hello"),
            audio(),
            audio(),
            Input::Interrupt,
            video(),
            audio(),
        ],
    )
    .await;

    assert_eq!(
        played,
        (vec![model_says("Hello."), model_says("Yes?")], None)
    );
}

#[tokio::test]
async fn a_step_can_still_check_a_frame_of_media_that_stream() {
    let steps = vec![
        Step::Expect(Matcher::Video),
        Step::Emit(model_says("I see you.")),
        Step::Expect(Matcher::Text("hello".to_owned())),
    ];
    let streams = [Media::Audio, Media::Video];

    let seen = connect_streaming(&streams, steps.clone()).await;
    assert_eq!(
        play(seen, vec![audio(), video(), video(), text("hello")]).await,
        (vec![model_says("I see you.")], None)
    );

    let unseen = connect_streaming(&streams, steps).await;
    assert_eq!(
        play(unseen, vec![audio(), text("hello")]).await,
        (
            Vec::new(),
            Some(r#"script step 0: expected a video frame, received text "hello""#.to_owned())
        )
    );
}

#[tokio::test]
async fn only_the_media_a_script_names_stream() {
    let waiting = connect_streaming(
        &[Media::Audio],
        vec![Step::Expect(Matcher::Text("hello".to_owned()))],
    )
    .await;
    assert_eq!(
        play(waiting, vec![audio(), video()]).await.1.as_deref(),
        Some(r#"script step 0: expected text "hello", received a video frame (1x1 Rgba8)"#)
    );

    let over = connect_streaming(&[Media::Video], vec![Step::Emit(model_says("Hello."))]).await;
    assert_eq!(
        play(over, vec![video(), audio()]).await.1.as_deref(),
        Some(
            "the script expects no further input, received an audio frame (320 samples, 16000 Hz, 1 ch)"
        )
    );
}

#[tokio::test]
async fn any_other_input_is_still_an_error_while_media_stream() {
    for (stray, named) in [
        (text("goodbye"), r#"text "goodbye""#),
        (
            result("call_1"),
            r#"a tool result for call "call_1" with output "done""#,
        ),
        (Input::Interrupt, "an interrupt"),
        (Input::Notice("done".to_owned()), r#"a notice "done""#),
    ] {
        let streams = [Media::Audio, Media::Video];
        let expecting = vec![Step::Expect(Matcher::Text("hello".to_owned()))];

        let waiting = connect_streaming(&streams, expecting).await;
        let (_, failure) = play(waiting, vec![audio(), stray.clone(), audio()]).await;
        assert_eq!(
            failure,
            Some(format!(
                r#"script step 0: expected text "hello", received {named}"#
            ))
        );

        let over = connect_streaming(&streams, vec![Step::Emit(model_says("Hello."))]).await;
        let (_, failure) = play(over, vec![video(), stray, video()]).await;
        assert_eq!(
            failure,
            Some(format!(
                "the script expects no further input, received {named}"
            ))
        );
    }
}

#[tokio::test]
async fn a_script_ends_while_a_microphone_is_still_open() {
    let Session { inputs, mut events } = connect_streaming(
        &[Media::Audio],
        vec![
            Step::Expect(Matcher::Text("hello".to_owned())),
            Step::Emit(model_says("Hello.")),
        ],
    )
    .await;
    let speaker = inputs.clone();
    let microphone = tokio::spawn(async move { while inputs.send(audio()).await.is_ok() {} });

    speaker.send(text("hello")).await.unwrap();

    assert!(matches!(events.recv().await, Some(Ok(event)) if event == model_says("Hello.")));
    assert!(events.recv().await.is_none());
    microphone.await.unwrap();
}

#[tokio::test]
async fn the_result_of_a_cancelled_call_is_dropped_wherever_it_arrives() {
    let steps = vec![
        call("call_1"),
        cancel("call_1"),
        call("call_2"),
        result_expected("call_2"),
        Step::Expect(Matcher::Text("thanks".to_owned())),
        Step::Emit(model_says("Any time.")),
    ];

    for inputs in [
        vec![result("call_2"), text("thanks")],
        vec![result("call_1"), result("call_2"), text("thanks")],
        vec![result("call_2"), result("call_1"), text("thanks")],
        vec![result("call_2"), text("thanks"), result("call_1")],
    ] {
        let (events, failure) = play(connect(steps.clone()).await, inputs.clone()).await;
        assert_eq!(failure, None, "for {inputs:?}");
        assert_eq!(events.last(), Some(&model_says("Any time.")));
    }
}

#[tokio::test]
async fn only_the_one_result_a_cancelled_call_was_owed_is_dropped() {
    let thanks = || Step::Expect(Matcher::Text("thanks".to_owned()));
    let unexpected = Some(
        r#"expected text "thanks", received a tool result for call "call_1" with output "done""#,
    );
    for (what, steps, inputs) in [
        (
            "a second result",
            vec![call("call_1"), cancel("call_1"), thanks()],
            vec![result("call_1"), result("call_1")],
        ),
        (
            "a call answered before it was cancelled",
            vec![
                call("call_1"),
                result_expected("call_1"),
                cancel("call_1"),
                thanks(),
            ],
            vec![result("call_1"), result("call_1")],
        ),
        (
            "a result that a step took after the cancellation",
            vec![
                call("call_1"),
                cancel("call_1"),
                result_expected("call_1"),
                thanks(),
            ],
            vec![result("call_1"), result("call_1")],
        ),
        (
            "a call the script never made",
            vec![cancel("call_1"), thanks()],
            vec![result("call_1")],
        ),
        (
            "a call that is cancelled only later",
            vec![call("call_1"), thanks(), cancel("call_1")],
            vec![result("call_1")],
        ),
        (
            "a call made again under the same id",
            vec![call("call_1"), cancel("call_1"), call("call_1"), thanks()],
            vec![result("call_1")],
        ),
    ] {
        let (_, failure) = play(connect(steps).await, inputs).await;
        let failure = failure
            .as_deref()
            .and_then(|failure| failure.split_once(": "))
            .map(|(_, failure)| failure);
        assert_eq!(failure, unexpected, "for {what}");
    }
}

#[tokio::test]
async fn a_step_that_names_a_cancelled_call_checks_its_result() {
    let session = connect(vec![
        call("call_1"),
        cancel("call_1"),
        Step::Expect(Matcher::ToolResult {
            call_id: "call_1".to_owned(),
            output: Some(json!("failed")),
        }),
    ])
    .await;

    assert_eq!(
        play(session, vec![result("call_1")]).await.1.as_deref(),
        Some(
            r#"script step 2: expected a tool result for call "call_1" with output "failed", received a tool result for call "call_1" with output "done""#
        )
    );
}

#[tokio::test]
async fn the_result_of_a_cancelled_call_is_not_dropped_ahead_of_a_later_step_that_expects_it() {
    let steps = vec![
        call("call_1"),
        cancel("call_1"),
        Step::Expect(Matcher::Text("thanks".to_owned())),
        result_expected("call_1"),
    ];
    let failure = play(connect(steps).await, vec![result("call_1")]).await.1;
    assert_eq!(
        failure.as_deref(),
        Some(
            r#"script step 2: expected text "thanks", received a tool result for call "call_1" with output "done""#
        )
    );

    let made_again = vec![
        call("call_1"),
        cancel("call_1"),
        Step::Expect(Matcher::Text("thanks".to_owned())),
        call("call_1"),
        result_expected("call_1"),
    ];
    let inputs = vec![
        result("call_1"),
        Input::Text("thanks".to_owned()),
        result("call_1"),
    ];
    let failure = play(connect(made_again).await, inputs).await.1;
    assert_eq!(failure, None, "the later step expects the second call's");
}
