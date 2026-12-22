use std::borrow::Cow;

use serde_json::json;
use tabula_scene::{Content, Op, Patch, Placement, Region, Revision, Scene, Surface, SurfaceId};
use tabula_shell::{Caption, ClientMessage, ServerMessage, Speaker};

fn id(name: &str) -> SurfaceId {
    SurfaceId::new(name).unwrap()
}

fn timer() -> Surface {
    Surface {
        id: id("timer"),
        title: "Timer".to_owned(),
        content: Content::Web {
            html: "<h1>05:00</h1>".to_owned(),
        },
        placement: Placement::Region(Region::new(0.6, 0.0, 0.4, 1.0).unwrap()),
    }
}

fn assert_pinned(message: &ServerMessage<'_>, pinned: &str) {
    assert_eq!(serde_json::to_string_pretty(message).unwrap(), pinned);
    assert_eq!(
        &serde_json::from_str::<ServerMessage<'_>>(pinned).unwrap(),
        message
    );
}

fn error_of<T: serde::de::DeserializeOwned + std::fmt::Debug>(value: serde_json::Value) -> String {
    serde_json::from_value::<T>(value).unwrap_err().to_string()
}

#[test]
fn hello_round_trips_through_its_pinned_json_form() {
    assert_pinned(
        &ServerMessage::Hello { text_mode: true },
        r#"{
  "type": "hello",
  "text_mode": true
}"#,
    );
}

#[test]
fn a_scene_message_round_trips_through_its_pinned_json_form() {
    let mut scene = Scene::default();
    scene
        .apply(&Patch {
            base: Revision(0),
            ops: vec![
                Op::Open { surface: timer() },
                Op::Focus {
                    id: Some(id("timer")),
                },
            ],
        })
        .unwrap();

    assert_pinned(
        &ServerMessage::Scene {
            scene: Cow::Owned(scene),
        },
        r#"{
  "type": "scene",
  "scene": {
    "revision": 1,
    "surfaces": [
      {
        "id": "timer",
        "title": "Timer",
        "content": {
          "kind": "web",
          "html": "<h1>05:00</h1>"
        },
        "placement": {
          "kind": "region",
          "x": 0.6,
          "y": 0.0,
          "w": 0.4,
          "h": 1.0
        }
      }
    ],
    "focus": "timer"
  }
}"#,
    );
}

#[test]
fn an_ops_message_round_trips_through_its_pinned_json_form() {
    assert_pinned(
        &ServerMessage::Ops {
            revision: Revision(7),
            ops: Cow::Owned(vec![
                Op::AppendHtml {
                    id: id("timer"),
                    chunk: "<p>steep".to_owned(),
                },
                Op::Raise { id: id("timer") },
            ]),
        },
        r#"{
  "type": "ops",
  "revision": 7,
  "ops": [
    {
      "op": "append_html",
      "id": "timer",
      "chunk": "<p>steep"
    },
    {
      "op": "raise",
      "id": "timer"
    }
  ]
}"#,
    );
}

#[test]
fn a_caption_round_trips_through_its_pinned_json_form() {
    assert_pinned(
        &ServerMessage::Caption(Caption {
            speaker: Speaker::Model,
            text: "Here is your timer.".to_owned(),
            is_final: false,
        }),
        r#"{
  "type": "caption",
  "speaker": "model",
  "text": "Here is your timer.",
  "is_final": false
}"#,
    );
}

#[test]
fn a_text_line_round_trips_through_its_pinned_json_form() {
    const PINNED: &str = r#"{
  "type": "text",
  "line": "set a timer for five minutes"
}"#;
    let message = ClientMessage::Text {
        line: "set a timer for five minutes".to_owned(),
    };

    assert_eq!(serde_json::to_string_pretty(&message).unwrap(), PINNED);
    assert_eq!(
        serde_json::from_str::<ClientMessage>(PINNED).unwrap(),
        message
    );
}

#[test]
fn messages_reject_unknown_tags_and_fields() {
    assert!(error_of::<ServerMessage<'_>>(json!({"type": "reload"})).contains("unknown variant"));
    assert!(
        error_of::<ServerMessage<'_>>(json!({"type": "hello", "text_mode": true, "voice": true}))
            .contains("unknown field")
    );
    assert!(
        error_of::<ServerMessage<'_>>(json!({"type": "ops", "ops": []})).contains("missing field")
    );
    assert!(
        error_of::<ServerMessage<'_>>(json!({
            "type": "caption",
            "speaker": "narrator",
            "text": "",
            "is_final": true
        }))
        .contains("unknown variant")
    );
    assert!(
        error_of::<ServerMessage<'_>>(json!({
            "type": "caption",
            "speaker": "user",
            "text": "",
            "is_final": true,
            "confidence": 0.5
        }))
        .contains("unknown field")
    );

    assert!(
        error_of::<ClientMessage>(json!({"type": "click", "x": 1})).contains("unknown variant")
    );
    assert!(
        error_of::<ClientMessage>(json!({"type": "text", "line": "hi", "final": true}))
            .contains("unknown field")
    );
    assert!(error_of::<ClientMessage>(json!({"type": "text"})).contains("missing field"));
}
