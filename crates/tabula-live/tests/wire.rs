use serde_json::{Value, json};
use tabula_live::{
    AudioFrame, Event, Input, Matcher, Media, PixelFormat, Script, SessionConfig, Speaker, Step,
    ToolSpec, VideoFrame,
};

const SCRIPT: &str = r#"{
  "steps": [
    { "expect": { "text": "what is on my calendar today?" } },
    { "emit": "speech_started" },
    { "emit": { "audio": { "sample_rate": 24000, "channels": 1, "samples": "AAD/fwCA" } } },
    { "emit": { "transcript": { "speaker": "model", "text": "Let me check.", "is_final": true } } },
    { "emit": { "speech_stopped": { "interrupted": false } } },
    { "emit": { "tool_call": { "call_id": "call_1", "name": "run_task", "arguments": { "task": "list today's events" } } } },
    { "expect": { "tool_result": { "call_id": "call_1" } } },
    { "expect": "audio" },
    { "expect": "video" },
    { "expect": "interrupt" },
    { "expect": { "tool_result": { "call_id": "call_2", "output": null } } },
    { "emit": { "transcript": { "speaker": "user", "text": "thanks", "is_final": false } } }
  ]
}"#;

fn script() -> Script {
    Script {
        steps: vec![
            Step::Expect(Matcher::Text("what is on my calendar today?".to_owned())),
            Step::Emit(Event::SpeechStarted),
            Step::Emit(Event::Audio(
                AudioFrame::new(24_000, 1, vec![0, i16::MAX, i16::MIN]).unwrap(),
            )),
            Step::Emit(Event::Transcript {
                speaker: Speaker::Model,
                text: "Let me check.".to_owned(),
                is_final: true,
            }),
            Step::Emit(Event::SpeechStopped { interrupted: false }),
            Step::Emit(Event::ToolCall {
                call_id: "call_1".to_owned(),
                name: "run_task".to_owned(),
                arguments: json!({ "task": "list today's events" }),
            }),
            Step::Expect(Matcher::ToolResult {
                call_id: "call_1".to_owned(),
                output: None,
            }),
            Step::Expect(Matcher::Audio),
            Step::Expect(Matcher::Video),
            Step::Expect(Matcher::Interrupt),
            Step::Expect(Matcher::ToolResult {
                call_id: "call_2".to_owned(),
                output: Some(Value::Null),
            }),
            Step::Emit(Event::Transcript {
                speaker: Speaker::User,
                text: "thanks".to_owned(),
                is_final: false,
            }),
        ],
        streams: Vec::new(),
    }
}

#[test]
fn a_script_loads_from_json() {
    assert_eq!(Script::from_json(SCRIPT).unwrap(), script());
}

#[test]
fn a_script_serialises_to_the_same_json() {
    let pinned: Value = serde_json::from_str(SCRIPT).unwrap();

    assert_eq!(serde_json::to_value(script()).unwrap(), pinned);
}

#[test]
fn inputs_round_trip_through_their_json_shape() {
    let inputs = vec![
        Input::Audio(AudioFrame::new(16_000, 2, vec![1, -2]).unwrap()),
        Input::Video(
            VideoFrame::new(2, 1, PixelFormat::Rgb8, vec![255, 0, 0, 0, 255, 0], 33_333).unwrap(),
        ),
        Input::Text("hello".to_owned()),
        Input::ToolResult {
            call_id: "call_1".to_owned(),
            output: json!({ "ok": true }),
        },
        Input::Interrupt,
    ];
    let pinned = json!([
        { "audio": { "sample_rate": 16000, "channels": 2, "samples": "AQD+/w==" } },
        { "video": {
            "width": 2,
            "height": 1,
            "format": "rgb8",
            "data": "/wAAAP8A",
            "timestamp_micros": 33333
        } },
        { "text": "hello" },
        { "tool_result": { "call_id": "call_1", "output": { "ok": true } } },
        "interrupt"
    ]);

    assert_eq!(serde_json::to_value(&inputs).unwrap(), pinned);
    assert_eq!(
        serde_json::from_value::<Vec<Input>>(pinned).unwrap(),
        inputs
    );
}

#[test]
fn a_notice_has_a_json_shape_of_its_own_as_an_input_and_as_a_step() {
    let notice = Input::Notice("The document for surface `guide` is finished.".to_owned());
    let pinned = json!({ "notice": "The document for surface `guide` is finished." });
    assert_eq!(serde_json::to_value(&notice).unwrap(), pinned);
    assert_eq!(serde_json::from_value::<Input>(pinned).unwrap(), notice);

    let step = Step::Expect(Matcher::Notice("a keyboard was connected".to_owned()));
    let pinned = json!({ "expect": { "notice": "a keyboard was connected" } });
    assert_eq!(serde_json::to_value(&step).unwrap(), pinned);
    assert_eq!(serde_json::from_value::<Step>(pinned).unwrap(), step);
}

#[test]
fn a_cancelled_call_has_a_json_shape_of_its_own_as_an_event_and_as_a_step() {
    let cancelled = Event::ToolCallCancelled {
        call_id: "call_1".to_owned(),
    };
    let pinned = json!({ "tool_call_cancelled": { "call_id": "call_1" } });
    assert_eq!(serde_json::to_value(&cancelled).unwrap(), pinned);
    assert_eq!(serde_json::from_value::<Event>(pinned).unwrap(), cancelled);

    let step = Step::Emit(cancelled);
    let pinned = json!({ "emit": { "tool_call_cancelled": { "call_id": "call_1" } } });
    assert_eq!(serde_json::to_value(&step).unwrap(), pinned);
    assert_eq!(serde_json::from_value::<Step>(pinned).unwrap(), step);
}

#[test]
fn a_script_names_the_media_that_stream() {
    let script = Script {
        steps: vec![Step::Expect(Matcher::Interrupt)],
        streams: vec![Media::Audio, Media::Video],
    };
    let pinned = json!({
        "steps": [{ "expect": "interrupt" }],
        "streams": ["audio", "video"]
    });

    assert_eq!(serde_json::to_value(&script).unwrap(), pinned);
    assert_eq!(serde_json::from_value::<Script>(pinned).unwrap(), script);
}

#[test]
fn a_session_config_round_trips_through_its_json_shape() {
    let config = SessionConfig {
        instructions: "Be brief.".to_owned(),
        tools: vec![ToolSpec {
            name: "run_task".to_owned(),
            description: "Run a task in the background.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": { "task": { "type": "string" } },
                "required": ["task"]
            }),
        }],
        voice: None,
    };
    let pinned = json!({
        "instructions": "Be brief.",
        "tools": [{
            "name": "run_task",
            "description": "Run a task in the background.",
            "parameters": {
                "type": "object",
                "properties": { "task": { "type": "string" } },
                "required": ["task"]
            }
        }],
        "voice": null
    });

    assert_eq!(serde_json::to_value(&config).unwrap(), pinned);
    assert_eq!(
        serde_json::from_value::<SessionConfig>(pinned).unwrap(),
        config
    );
}

#[test]
fn a_misspelt_step_or_field_is_rejected() {
    for json in [
        r#"{ "steps": [{ "expects": "audio" }] }"#,
        r#"{ "steps": [{ "expect": { "tool_result": { "call_id": "call_1", "ouput": 1 } } }] }"#,
        r#"{ "steps": [], "name": "greeting" }"#,
        r#"{ "steps": [], "streams": ["text"] }"#,
        r#"{ "steps": [{ "emit": { "tool_call_cancelled": { "call_id": "call_1", "why": "" } } }] }"#,
    ] {
        assert!(Script::from_json(json).is_err(), "accepted {json}");
    }
}

#[test]
fn a_malformed_frame_payload_is_rejected() {
    let odd_length = json!({ "sample_rate": 16000, "channels": 1, "samples": "AAAA" });
    let error = serde_json::from_value::<AudioFrame>(odd_length).unwrap_err();
    assert_eq!(
        error.to_string(),
        "16-bit PCM needs an even number of bytes, got 3"
    );

    let not_base64 = json!({ "sample_rate": 16000, "channels": 1, "samples": "not base64!" });
    assert!(serde_json::from_value::<AudioFrame>(not_base64).is_err());
}
