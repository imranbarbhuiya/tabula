use std::borrow::Cow;

use serde_json::json;
use tabula_scene::{Content, Op, Patch, Placement, Region, Revision, Scene, Surface, SurfaceId};
use tabula_shell::{
    Alike, Caption, ClientMessage, Color, Element, ElementKind, Point, ServerMessage, Speaker,
    StageSize,
};

fn id(name: &str) -> SurfaceId {
    SurfaceId::new(name).unwrap()
}

fn timer() -> Surface {
    Surface {
        id: id("timer"),
        title: "Timer".to_owned(),
        content: Content::Web {
            html: "<h1>05:00</h1>".to_owned(),
            streaming: false,
        },
        placement: Placement::Region(Region::new(0.6, 0.0, 0.4, 1.0).unwrap()),
    }
}

fn guide() -> Surface {
    Surface {
        id: id("guide"),
        title: "Guide".to_owned(),
        content: Content::Web {
            html: "<h1>Tea</h1><p>Boil".to_owned(),
            streaming: true,
        },
        placement: Placement::Fullscreen,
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
        &ServerMessage::Hello {
            text_mode: true,
            max_message_bytes: 65536,
            max_stage_side: 32768,
        },
        r#"{
  "type": "hello",
  "text_mode": true,
  "max_message_bytes": 65536,
  "max_stage_side": 32768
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
                Op::Open { surface: guide() },
                Op::Focus {
                    id: Some(id("timer")),
                },
            ],
        })
        .unwrap();

    assert_pinned(
        &ServerMessage::Scene {
            epoch: Cow::Borrowed("5f0c2a9e41d7b386-0"),
            scene: Cow::Owned(scene),
        },
        r#"{
  "type": "scene",
  "epoch": "5f0c2a9e41d7b386-0",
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
      },
      {
        "id": "guide",
        "title": "Guide",
        "content": {
          "kind": "web",
          "html": "<h1>Tea</h1><p>Boil",
          "streaming": true
        },
        "placement": {
          "kind": "fullscreen"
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
                Op::Open { surface: guide() },
                Op::AppendHtml {
                    id: id("guide"),
                    chunk: " the water.</p>".to_owned(),
                },
                Op::FinishHtml { id: id("guide") },
                Op::Raise { id: id("guide") },
            ]),
        },
        r#"{
  "type": "ops",
  "revision": 7,
  "ops": [
    {
      "op": "open",
      "surface": {
        "id": "guide",
        "title": "Guide",
        "content": {
          "kind": "web",
          "html": "<h1>Tea</h1><p>Boil",
          "streaming": true
        },
        "placement": {
          "kind": "fullscreen"
        }
      }
    },
    {
      "op": "append_html",
      "id": "guide",
      "chunk": " the water.</p>"
    },
    {
      "op": "finish_html",
      "id": "guide"
    },
    {
      "op": "raise",
      "id": "guide"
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
fn a_standing_message_round_trips_through_its_pinned_json_form() {
    assert_pinned(
        &ServerMessage::Standing {
            text: Some("I can't answer until I am started again.".to_owned()),
        },
        r#"{
  "type": "standing",
  "text": "I can't answer until I am started again."
}"#,
    );
    assert_pinned(
        &ServerMessage::Standing { text: None },
        r#"{
  "type": "standing",
  "text": null
}"#,
    );
}

#[test]
fn the_end_of_text_mode_round_trips_through_its_pinned_json_form() {
    assert_pinned(
        &ServerMessage::TextModeEnded {},
        r#"{
  "type": "text_mode_ended"
}"#,
    );
}

#[test]
fn a_stage_size_round_trips_through_its_pinned_json_form() {
    const PINNED: &str = r#"{
  "type": "stage",
  "width": 1280,
  "height": 633
}"#;
    let message = ClientMessage::Stage(StageSize {
        width: 1280,
        height: 633,
    });

    assert_eq!(serde_json::to_string_pretty(&message).unwrap(), PINNED);
    assert_eq!(
        serde_json::from_str::<ClientMessage>(PINNED).unwrap(),
        message
    );
    let ClientMessage::Stage(size) = message else {
        unreachable!()
    };
    assert!((size.aspect() - 1280.0 / 633.0).abs() < 1e-12);
}

#[test]
fn a_highlight_round_trips_through_its_pinned_json_form() {
    assert_pinned(
        &ServerMessage::Highlight {
            by: Speaker::Model,
            surface: id("guide"),
            bounds: Region::new(0.1, 0.25, 0.4, 0.05).unwrap(),
        },
        r#"{
  "type": "highlight",
  "by": "model",
  "surface": "guide",
  "bounds": {
    "x": 0.1,
    "y": 0.25,
    "w": 0.4,
    "h": 0.05
  }
}"#,
    );
}

#[test]
fn a_report_of_elements_round_trips_through_its_pinned_json_form() {
    const PINNED: &str = r#"{
  "type": "elements",
  "epoch": "5f0c2a9e41d7b386-0",
  "revision": 12,
  "surface": "guide",
  "elements": [
    {
      "id": 1,
      "kind": "heading",
      "label": "A pot of tea",
      "bounds": {
        "x": 0.05,
        "y": 0.1,
        "w": 0.4,
        "h": 0.1
      }
    },
    {
      "id": 4,
      "kind": "list_item",
      "label": "1 · Boil fresh water.",
      "color": "green",
      "alike": {
        "nth": 2,
        "of": 5
      },
      "bounds": {
        "x": 0.05,
        "y": 0.25,
        "w": 0.5,
        "h": 0.05
      }
    }
  ]
}"#;
    let message = ClientMessage::Elements {
        epoch: "5f0c2a9e41d7b386-0".to_owned(),
        revision: Revision(12),
        surface: id("guide"),
        elements: vec![
            Element {
                id: 1,
                kind: ElementKind::Heading,
                label: "A pot of tea".to_owned(),
                color: None,
                alike: None,
                bounds: Region::new(0.05, 0.1, 0.4, 0.1).unwrap(),
            },
            Element {
                id: 4,
                kind: ElementKind::ListItem,
                label: "1 · Boil fresh water.".to_owned(),
                color: Some(Color::Green),
                alike: Some(Alike { nth: 2, of: 5 }),
                bounds: Region::new(0.05, 0.25, 0.5, 0.05).unwrap(),
            },
        ],
    };

    assert_eq!(serde_json::to_string_pretty(&message).unwrap(), PINNED);
    assert_eq!(
        serde_json::from_str::<ClientMessage>(PINNED).unwrap(),
        message
    );
}

#[test]
fn a_point_round_trips_through_its_pinned_json_form() {
    const PINNED: &str = r#"{
  "type": "point",
  "x": 0.25,
  "y": 0.5
}"#;
    let message = ClientMessage::Point(Point { x: 0.25, y: 0.5 });

    assert_eq!(serde_json::to_string_pretty(&message).unwrap(), PINNED);
    assert_eq!(
        serde_json::from_str::<ClientMessage>(PINNED).unwrap(),
        message
    );
}

/// Every string between `start` and the `end` that follows it.
fn words(source: &str, start: &str, end: &str) -> Vec<String> {
    let (_, from) = source.split_once(start).unwrap();
    let (list, _) = from.split_once(end).unwrap();
    let words = list.split('"').skip(1).step_by(2);
    words.map(str::to_owned).collect()
}

/// The page sends these words and a document is believed only in these, so the two lists have
/// to be the same one.
#[test]
fn every_kind_and_colour_goes_by_the_word_the_page_has_for_it() {
    let page = include_str!("../page/surface.js");
    let set = |name: &str| words(page, &format!("const {name} = new Set(["), "]");
    let kinds = [
        ElementKind::Heading,
        ElementKind::Text,
        ElementKind::ListItem,
        ElementKind::TableRow,
        ElementKind::TableCell,
        ElementKind::Image,
        ElementKind::Drawing,
        ElementKind::Shape,
        ElementKind::Card,
    ];
    let colors = [
        Color::Red,
        Color::Orange,
        Color::Yellow,
        Color::Green,
        Color::Teal,
        Color::Blue,
        Color::Purple,
        Color::Pink,
        Color::Brown,
        Color::Black,
        Color::Grey,
        Color::White,
    ];

    assert_eq!(json!(set("KINDS")), json!(kinds));
    assert_eq!(json!(set("COLORS")), json!(colors));
    for (word, kind) in set("KINDS").iter().zip(kinds) {
        assert_eq!(word.replace('_', " "), kind.to_string());
    }
    for (word, color) in set("COLORS").iter().zip(colors) {
        assert_eq!(*word, color.to_string());
    }

    // What looks through a document inside its frame ranks every kind and names every colour,
    // each in an order of its own.
    let frame = include_str!("../page/surface.html");
    let sorted = |mut words: Vec<String>| {
        words.sort();
        words.dedup();
        words
    };
    let ranked = words(frame, "const WORTH = [", "]");
    assert_eq!(sorted(ranked), sorted(set("KINDS")));
    let named = words(frame, "const named = (color) => {", "};");
    assert_eq!(sorted(named), sorted(set("COLORS")));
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
        error_of::<ServerMessage<'_>>(json!({
            "type": "hello",
            "text_mode": true,
            "max_message_bytes": 65536,
            "max_stage_side": 32768,
            "voice": true
        }))
        .contains("unknown field")
    );
    assert!(
        error_of::<ServerMessage<'_>>(json!({"type": "hello", "text_mode": true}))
            .contains("missing field")
    );
    assert!(
        error_of::<ServerMessage<'_>>(json!({
            "type": "scene",
            "scene": {"revision": 0, "surfaces": [], "focus": null}
        }))
        .contains("missing field")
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

    let element = |change: fn(&mut serde_json::Value)| {
        let mut element = json!({
            "id": 1,
            "kind": "heading",
            "label": "Tea",
            "bounds": {"x": 0, "y": 0, "w": 1, "h": 0.1}
        });
        change(&mut element);
        json!({
            "type": "elements",
            "epoch": "5f0c2a9e41d7b386-0",
            "revision": 1,
            "surface": "guide",
            "elements": [element]
        })
    };
    assert!(serde_json::from_value::<ClientMessage>(element(|_| {})).is_ok());
    let refused = |change| error_of::<ClientMessage>(element(change));
    assert!(refused(|element| element["bounds"]["w"] = json!(0)).contains("greater than zero"));
    assert!(refused(|element| element["bounds"]["x"] = json!(-3)).contains("within the screen"));
    assert!(refused(|element| element["bounds"]["x"] = json!(null)).contains("invalid type"));
    assert!(refused(|element| element["kind"] = json!("button")).contains("unknown variant"));
    assert!(refused(|element| element["color"] = json!("#f00")).contains("unknown variant"));
    assert!(refused(|element| element["surface"] = json!("timer")).contains("unknown field"));
    assert!(error_of::<ClientMessage>(json!({"type": "point", "x": 1})).contains("missing field"));
    assert!(
        error_of::<ServerMessage<'_>>(json!({
            "type": "highlight",
            "surface": "guide",
            "bounds": {"x": 0, "y": 0, "w": 1, "h": 1}
        }))
        .contains("missing field")
    );

    assert!(error_of::<ServerMessage<'_>>(json!({"type": "standing"})).contains("missing field"));
    assert!(
        error_of::<ServerMessage<'_>>(json!({"type": "standing", "text": null, "level": "error"}))
            .contains("unknown field")
    );
    // The message says that text mode ended and nothing else: it cannot be made to say that
    // text mode is on.
    assert!(
        error_of::<ServerMessage<'_>>(json!({"type": "text_mode_ended", "on": true}))
            .contains("unknown field")
    );
    assert!(
        error_of::<ServerMessage<'_>>(json!({"type": "text_mode", "on": false}))
            .contains("unknown variant")
    );
    assert!(
        error_of::<ClientMessage>(json!({"type": "stage", "width": 1280}))
            .contains("missing field")
    );
    assert!(
        error_of::<ClientMessage>(json!({"type": "stage", "width": 1280, "height": 632.5}))
            .contains("invalid type")
    );
    assert!(
        error_of::<ClientMessage>(json!({"type": "stage", "width": -1, "height": 720}))
            .contains("invalid value")
    );
    assert!(
        error_of::<ClientMessage>(
            json!({"type": "stage", "width": 1280, "height": 720, "scale": 2})
        )
        .contains("unknown field")
    );
}
