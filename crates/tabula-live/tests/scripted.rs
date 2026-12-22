use serde_json::json;
use tabula_live::{
    AudioFrame, Event, Input, LiveError, Matcher, PixelFormat, Provider, Script, ScriptedProvider,
    Session, SessionConfig, Speaker, Step, VideoFrame,
};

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
        .send(Input::Audio(AudioFrame {
            sample_rate: 16_000,
            channels: 1,
            samples: vec![0; 320],
        }))
        .await
        .unwrap();
    session
        .send(Input::Video(VideoFrame {
            width: 1,
            height: 1,
            format: PixelFormat::Rgba8,
            data: vec![0, 0, 0, 255],
            timestamp_micros: 0,
        }))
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
