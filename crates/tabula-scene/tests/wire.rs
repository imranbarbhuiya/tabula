use serde_json::json;
use tabula_scene::{
    AppId, Content, EmptyAppId, EmptySurfaceId, Op, Patch, Placement, Region, RegionError,
    Revision, Scene, Surface, SurfaceId,
};

fn id(name: &str) -> SurfaceId {
    SurfaceId::new(name).unwrap()
}

fn error_of<T: serde::de::DeserializeOwned + std::fmt::Debug>(value: serde_json::Value) -> String {
    serde_json::from_value::<T>(value).unwrap_err().to_string()
}

const PATCH_JSON: &str = r#"{
  "base": 0,
  "ops": [
    {
      "op": "open",
      "surface": {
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
    },
    {
      "op": "open",
      "surface": {
        "id": "terminal",
        "title": "Terminal",
        "content": {
          "kind": "client",
          "app_id": "org.example.Terminal"
        },
        "placement": {
          "kind": "fullscreen"
        }
      }
    },
    {
      "op": "set_content",
      "id": "timer",
      "content": {
        "kind": "web",
        "html": "<h1>",
        "streaming": true
      }
    },
    {
      "op": "append_html",
      "id": "timer",
      "chunk": "04:59</h1>"
    },
    {
      "op": "finish_html",
      "id": "timer"
    },
    {
      "op": "set_title",
      "id": "timer",
      "title": "Tea timer"
    },
    {
      "op": "place",
      "id": "terminal",
      "placement": {
        "kind": "region",
        "x": 0.0,
        "y": 0.0,
        "w": 0.6,
        "h": 1.0
      }
    },
    {
      "op": "raise",
      "id": "terminal"
    },
    {
      "op": "focus",
      "id": "timer"
    },
    {
      "op": "focus",
      "id": null
    },
    {
      "op": "close",
      "id": "terminal"
    }
  ]
}"#;

fn pinned_patch() -> Patch {
    Patch {
        base: Revision(0),
        ops: vec![
            Op::Open {
                surface: Surface {
                    id: id("timer"),
                    title: "Timer".to_owned(),
                    content: Content::Web {
                        html: "<h1>05:00</h1>".to_owned(),
                        streaming: false,
                    },
                    placement: Placement::Region(Region::new(0.6, 0.0, 0.4, 1.0).unwrap()),
                },
            },
            Op::Open {
                surface: Surface {
                    id: id("terminal"),
                    title: "Terminal".to_owned(),
                    content: Content::Client {
                        app_id: AppId::new("org.example.Terminal").unwrap(),
                    },
                    placement: Placement::Fullscreen,
                },
            },
            Op::SetContent {
                id: id("timer"),
                content: Content::Web {
                    html: "<h1>".to_owned(),
                    streaming: true,
                },
            },
            Op::AppendHtml {
                id: id("timer"),
                chunk: "04:59</h1>".to_owned(),
            },
            Op::FinishHtml { id: id("timer") },
            Op::SetTitle {
                id: id("timer"),
                title: "Tea timer".to_owned(),
            },
            Op::Place {
                id: id("terminal"),
                placement: Placement::Region(Region::new(0.0, 0.0, 0.6, 1.0).unwrap()),
            },
            Op::Raise { id: id("terminal") },
            Op::Focus {
                id: Some(id("timer")),
            },
            Op::Focus { id: None },
            Op::Close { id: id("terminal") },
        ],
    }
}

#[test]
fn a_patch_round_trips_through_its_pinned_json_form() {
    let patch: Patch = serde_json::from_str(PATCH_JSON).unwrap();
    assert_eq!(patch, pinned_patch());
    assert_eq!(serde_json::to_string_pretty(&patch).unwrap(), PATCH_JSON);

    let mut scene = Scene::default();
    assert_eq!(scene.apply(&patch), Ok(Revision(1)));
}

#[test]
fn a_scene_round_trips_through_its_pinned_json_form() {
    const SCENE_JSON: &str = r#"{
  "revision": 1,
  "surfaces": [
    {
      "id": "timer",
      "title": "Tea timer",
      "content": {
        "kind": "web",
        "html": "<h1>04:59</h1>"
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
  "focus": null
}"#;

    let mut applied = Scene::default();
    applied.apply(&pinned_patch()).unwrap();

    let parsed: Scene = serde_json::from_str(SCENE_JSON).unwrap();
    assert_eq!(parsed, applied);
    assert_eq!(serde_json::to_string_pretty(&applied).unwrap(), SCENE_JSON);
}

#[test]
fn a_scene_with_an_unfinished_document_round_trips_through_its_pinned_json_form() {
    const SCENE_JSON: &str = r#"{
  "revision": 2,
  "surfaces": [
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
  "focus": null
}"#;

    let mut applied = Scene::default();
    applied
        .apply(&Patch {
            base: Revision(0),
            ops: vec![Op::Open {
                surface: Surface {
                    id: id("guide"),
                    title: "Guide".to_owned(),
                    content: Content::Web {
                        html: String::new(),
                        streaming: true,
                    },
                    placement: Placement::Fullscreen,
                },
            }],
        })
        .unwrap();
    applied
        .apply(&Patch {
            base: Revision(1),
            ops: vec![Op::AppendHtml {
                id: id("guide"),
                chunk: "<h1>Tea</h1><p>Boil".to_owned(),
            }],
        })
        .unwrap();

    let parsed: Scene = serde_json::from_str(SCENE_JSON).unwrap();
    assert_eq!(parsed, applied);
    assert_eq!(serde_json::to_string_pretty(&applied).unwrap(), SCENE_JSON);
}

#[test]
fn web_content_leaves_streaming_out_of_json_unless_it_is_true() {
    let whole = Content::Web {
        html: "<h1>05:00</h1>".to_owned(),
        streaming: false,
    };
    let started = Content::Web {
        html: String::new(),
        streaming: true,
    };

    assert_eq!(
        serde_json::to_string(&whole).unwrap(),
        r#"{"kind":"web","html":"<h1>05:00</h1>"}"#
    );
    assert_eq!(
        serde_json::to_string(&started).unwrap(),
        r#"{"kind":"web","html":"","streaming":true}"#
    );

    assert_eq!(
        serde_json::from_value::<Content>(json!({"kind": "web", "html": "<h1>05:00</h1>"}))
            .unwrap(),
        whole
    );
    assert_eq!(
        serde_json::from_value::<Content>(
            json!({"kind": "web", "html": "<h1>05:00</h1>", "streaming": false})
        )
        .unwrap(),
        whole
    );
    assert_eq!(
        serde_json::from_value::<Content>(json!({"kind": "web", "html": "", "streaming": true}))
            .unwrap(),
        started
    );
    assert!(
        error_of::<Content>(json!({"kind": "web", "html": "", "streaming": "yes"}))
            .contains("invalid type")
    );
    assert!(
        error_of::<Content>(json!({"kind": "web", "streaming": true})).contains("missing field")
    );
}

#[test]
fn finish_html_round_trips_through_its_pinned_json_form() {
    let op = Op::FinishHtml { id: id("guide") };
    assert_eq!(
        serde_json::to_string(&op).unwrap(),
        r#"{"op":"finish_html","id":"guide"}"#
    );
    assert_eq!(
        serde_json::from_value::<Op>(json!({"op": "finish_html", "id": "guide"})).unwrap(),
        op
    );
    assert!(error_of::<Op>(json!({"op": "finish_html"})).contains("missing field"));
    assert!(
        error_of::<Op>(json!({"op": "finish_html", "id": "guide", "chunk": ""}))
            .contains("unknown field")
    );
}

#[test]
fn a_scene_keeps_its_focus_through_json() {
    let mut scene = Scene::default();
    scene
        .apply(&Patch {
            base: Revision(0),
            ops: vec![
                Op::Open {
                    surface: Surface {
                        id: id("timer"),
                        title: String::new(),
                        content: Content::Web {
                            html: String::new(),
                            streaming: false,
                        },
                        placement: Placement::Fullscreen,
                    },
                },
                Op::Focus {
                    id: Some(id("timer")),
                },
            ],
        })
        .unwrap();

    let json = serde_json::to_value(&scene).unwrap();
    assert_eq!(json["focus"], json!("timer"));
    assert_eq!(serde_json::from_value::<Scene>(json).unwrap(), scene);
}

#[test]
fn surface_id_must_not_be_empty() {
    assert_eq!(SurfaceId::new(""), Err(EmptySurfaceId));
    assert_eq!(SurfaceId::new("timer").unwrap().as_str(), "timer");
    assert_eq!(id("timer").to_string(), "timer");

    assert_eq!(
        serde_json::from_value::<SurfaceId>(json!("timer")).unwrap(),
        id("timer")
    );
    assert_eq!(
        error_of::<SurfaceId>(json!("")),
        "surface id must not be empty"
    );
    assert!(
        error_of::<Op>(json!({"op": "close", "id": ""})).contains("surface id must not be empty")
    );
}

#[test]
fn app_id_must_not_be_empty() {
    assert_eq!(AppId::new(""), Err(EmptyAppId));
    assert_eq!(AppId::new("foot").unwrap().as_str(), "foot");
    assert_eq!(
        AppId::new("org.example.Terminal").unwrap().to_string(),
        "org.example.Terminal"
    );

    let client = Content::Client {
        app_id: AppId::new("foot").unwrap(),
    };
    assert_eq!(
        serde_json::to_string(&client).unwrap(),
        r#"{"kind":"client","app_id":"foot"}"#
    );
    assert_eq!(
        serde_json::from_value::<Content>(json!({"kind": "client", "app_id": "foot"})).unwrap(),
        client
    );

    assert_eq!(error_of::<AppId>(json!("")), "app id must not be empty");
    assert!(
        error_of::<Content>(json!({"kind": "client", "app_id": ""}))
            .contains("app id must not be empty")
    );
    assert!(
        error_of::<Op>(json!({
            "op": "set_content",
            "id": "terminal",
            "content": {"kind": "client", "app_id": ""}
        }))
        .contains("app id must not be empty")
    );
    assert!(
        error_of::<Scene>(json!({
            "revision": 1,
            "surfaces": [{
                "id": "terminal",
                "title": "Terminal",
                "content": {"kind": "client", "app_id": ""},
                "placement": {"kind": "fullscreen"}
            }],
            "focus": null
        }))
        .contains("app id must not be empty")
    );
}

#[test]
fn region_constructor_validates() {
    let region = Region::new(0.25, 0.5, 0.75, 0.5).unwrap();
    assert_eq!(
        (region.x(), region.y(), region.w(), region.h()),
        (0.25, 0.5, 0.75, 0.5)
    );
    assert!(Region::new(0.0, 0.0, 1.0, 1.0).is_ok());

    assert_eq!(
        Region::new(f64::NAN, 0.0, 1.0, 1.0),
        Err(RegionError::NotFinite)
    );
    assert_eq!(
        Region::new(0.0, 0.0, f64::INFINITY, 1.0),
        Err(RegionError::NotFinite)
    );
    assert_eq!(Region::new(0.0, 0.0, 0.0, 1.0), Err(RegionError::Empty));
    assert_eq!(Region::new(0.0, 0.0, 1.0, -0.5), Err(RegionError::Empty));
    assert_eq!(
        Region::new(-0.1, 0.0, 0.5, 0.5),
        Err(RegionError::OutOfBounds)
    );
    assert_eq!(
        Region::new(0.0, -0.1, 0.5, 0.5),
        Err(RegionError::OutOfBounds)
    );
    assert_eq!(
        Region::new(0.6, 0.0, 0.5, 0.5),
        Err(RegionError::OutOfBounds)
    );
    assert_eq!(
        Region::new(0.0, 0.6, 0.5, 0.5),
        Err(RegionError::OutOfBounds)
    );
}

#[test]
fn region_tolerates_overshoot_within_epsilon_only() {
    let within = Region::EPSILON / 2.0;
    let beyond = Region::EPSILON * 4.0;

    assert!(Region::new(-within, 0.0, 0.5, 1.0).is_ok());
    assert!(Region::new(0.0, 0.0, 1.0 + within, 1.0).is_ok());
    assert!(Region::new(0.0, 0.5, 1.0, 0.5 + within).is_ok());

    assert_eq!(
        Region::new(-beyond, 0.0, 0.5, 1.0),
        Err(RegionError::OutOfBounds)
    );
    assert_eq!(
        Region::new(0.0, 0.0, 1.0 + beyond, 1.0),
        Err(RegionError::OutOfBounds)
    );
}

#[test]
fn region_is_validated_on_deserialisation() {
    assert_eq!(
        serde_json::from_value::<Region>(json!({"x": 0, "y": 0, "w": 1, "h": 1})).unwrap(),
        Region::new(0.0, 0.0, 1.0, 1.0).unwrap()
    );

    assert_eq!(
        error_of::<Region>(json!({"x": 0.0, "y": 0.0, "w": 0.0, "h": 1.0})),
        RegionError::Empty.to_string()
    );
    assert_eq!(
        error_of::<Region>(json!({"x": 0.0, "y": 0.0, "w": 1.0, "h": -1.0})),
        RegionError::Empty.to_string()
    );
    assert_eq!(
        error_of::<Region>(json!({"x": 0.5, "y": 0.0, "w": 0.75, "h": 1.0})),
        RegionError::OutOfBounds.to_string()
    );
    assert_eq!(
        error_of::<Region>(json!({"x": 0.0, "y": -0.5, "w": 1.0, "h": 1.0})),
        RegionError::OutOfBounds.to_string()
    );
    assert!(error_of::<Region>(json!({"x": 0.0, "y": 0.0, "w": 1.0})).contains("missing field"));
    assert!(
        error_of::<Region>(json!({"x": 0.0, "y": 0.0, "w": 1.0, "h": 1.0, "z": 1.0}))
            .contains("unknown field")
    );
}

#[test]
fn an_invalid_region_is_rejected_inside_a_patch() {
    let error = error_of::<Patch>(json!({
        "base": 0,
        "ops": [{
            "op": "place",
            "id": "timer",
            "placement": {"kind": "region", "x": 0.5, "y": 0.0, "w": 0.75, "h": 1.0}
        }]
    }));
    assert!(error.contains(&RegionError::OutOfBounds.to_string()));
}

#[test]
fn placement_rejects_fields_that_do_not_belong_to_its_kind() {
    assert_eq!(
        serde_json::from_value::<Placement>(json!({"kind": "fullscreen"})).unwrap(),
        Placement::Fullscreen
    );
    assert!(
        error_of::<Placement>(
            json!({"kind": "fullscreen", "x": 0.0, "y": 0.0, "w": 1.0, "h": 1.0})
        )
        .contains("unknown field")
    );
    assert!(
        error_of::<Placement>(
            json!({"kind": "region", "x": 0.0, "y": 0.0, "w": 1.0, "h": 1.0, "z": 1})
        )
        .contains("unknown field")
    );
    assert!(error_of::<Placement>(json!({"kind": "centered"})).contains("unknown variant"));
}

#[test]
fn content_rejects_fields_that_do_not_belong_to_its_kind() {
    assert!(
        error_of::<Content>(json!({"kind": "web", "html": "", "app_id": "x"}))
            .contains("unknown field")
    );
    assert!(error_of::<Content>(json!({"kind": "client", "html": ""})).contains("unknown field"));
    assert!(
        error_of::<Content>(json!({"kind": "client", "app_id": "x", "streaming": true}))
            .contains("unknown field")
    );
    assert!(error_of::<Content>(json!({"kind": "image", "url": ""})).contains("unknown variant"));
}

#[test]
fn ops_reject_unknown_tags_and_fields() {
    assert!(error_of::<Op>(json!({"op": "minimise", "id": "timer"})).contains("unknown variant"));
    assert!(
        error_of::<Op>(json!({"op": "raise", "id": "timer", "focus": true}))
            .contains("unknown field")
    );
    assert!(error_of::<Op>(json!({"op": "set_title", "id": "timer"})).contains("missing field"));
    assert!(
        error_of::<Patch>(json!({"base": 0, "ops": [], "reason": "tidy up"}))
            .contains("unknown field")
    );
}

#[test]
fn clearing_focus_takes_an_explicit_null() {
    assert_eq!(
        serde_json::from_value::<Op>(json!({"op": "focus", "id": null})).unwrap(),
        Op::Focus { id: None }
    );
    assert!(error_of::<Op>(json!({"op": "focus"})).contains("missing field"));
}

#[test]
fn a_scene_with_duplicate_ids_or_a_dangling_focus_is_rejected_on_deserialisation() {
    let surface = json!({
        "id": "timer",
        "title": "Timer",
        "content": {"kind": "web", "html": ""},
        "placement": {"kind": "fullscreen"}
    });

    assert_eq!(
        error_of::<Scene>(json!({
            "revision": 3,
            "surfaces": [surface, surface],
            "focus": null
        })),
        "scene has more than one surface with id `timer`"
    );
    assert_eq!(
        error_of::<Scene>(json!({
            "revision": 3,
            "surfaces": [surface],
            "focus": "photos"
        })),
        "scene focus names `photos`, which is not one of its surfaces"
    );
    assert!(
        error_of::<Scene>(json!({
            "revision": 3,
            "surfaces": [surface],
            "focus": null,
            "theme": "dark"
        }))
        .contains("unknown field")
    );
}

#[test]
fn a_region_keeps_its_decimal_values_through_a_json_value() {
    let region = Region::new(0.6, 0.0, 0.4, 1.0).unwrap();
    assert_eq!(
        serde_json::to_value(region).unwrap(),
        json!({"x": 0.6, "y": 0.0, "w": 0.4, "h": 1.0})
    );
}
