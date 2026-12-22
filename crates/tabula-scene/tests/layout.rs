use serde_json::json;
use tabula_scene::{
    AppId, Content, Layout, LayoutContent, LayoutError, LayoutSurface, Op, Patch, Placement,
    Region, Scene, Surface, SurfaceId,
};

fn id(name: &str) -> SurfaceId {
    SurfaceId::new(name).unwrap()
}

fn left() -> Placement {
    Placement::Region(Region::new(0.0, 0.0, 0.5, 1.0).unwrap())
}

fn apply(scene: &mut Scene, ops: Vec<Op>) {
    let base = scene.revision();
    scene.apply(&Patch { base, ops }).unwrap();
}

/// A timer page at the back, a terminal in the left half on top of it, the terminal focused.
fn scene() -> Scene {
    let mut scene = Scene::default();
    apply(
        &mut scene,
        vec![
            Op::Open {
                surface: Surface {
                    id: id("timer"),
                    title: "Timer".to_owned(),
                    content: Content::Web {
                        html: "<h1>05:00</h1>".to_owned(),
                        streaming: false,
                    },
                    placement: Placement::Fullscreen,
                },
            },
            Op::Open {
                surface: Surface {
                    id: id("terminal"),
                    title: "Terminal".to_owned(),
                    content: Content::Client {
                        app_id: AppId::new("org.example.Terminal").unwrap(),
                    },
                    placement: left(),
                },
            },
            Op::Focus {
                id: Some(id("terminal")),
            },
        ],
    );
    scene
}

fn layout() -> Layout {
    Layout::new(
        vec![
            LayoutSurface {
                id: id("timer"),
                content: LayoutContent::Web,
                placement: Placement::Fullscreen,
            },
            LayoutSurface {
                id: id("terminal"),
                content: LayoutContent::Client {
                    app_id: AppId::new("org.example.Terminal").unwrap(),
                },
                placement: left(),
            },
        ],
        Some(id("terminal")),
    )
    .unwrap()
}

fn error_of(value: serde_json::Value) -> String {
    serde_json::from_value::<Layout>(value)
        .unwrap_err()
        .to_string()
}

#[test]
fn a_scene_gives_its_surfaces_in_order_with_kind_placement_and_focus() {
    let derived = scene().layout();
    assert_eq!(derived, layout());
    assert_eq!(derived.focus(), Some(&id("terminal")));
    assert_eq!(
        derived.surface(&id("timer")).unwrap().content,
        LayoutContent::Web
    );
    assert_eq!(derived.surface(&id("photos")), None);

    assert_eq!(Scene::default().layout(), Layout::default());
    assert!(Layout::default().surfaces().is_empty());
    assert_eq!(Layout::default().focus(), None);
}

#[test]
fn a_layout_round_trips_through_its_pinned_json_form() {
    const LAYOUT_JSON: &str = r#"{
  "surfaces": [
    {
      "id": "timer",
      "content": {
        "kind": "web"
      },
      "placement": {
        "kind": "fullscreen"
      }
    },
    {
      "id": "terminal",
      "content": {
        "kind": "client",
        "app_id": "org.example.Terminal"
      },
      "placement": {
        "kind": "region",
        "x": 0.0,
        "y": 0.0,
        "w": 0.5,
        "h": 1.0
      }
    }
  ],
  "focus": "terminal"
}"#;

    let parsed: Layout = serde_json::from_str(LAYOUT_JSON).unwrap();
    assert_eq!(parsed, layout());
    assert_eq!(
        serde_json::to_string_pretty(&layout()).unwrap(),
        LAYOUT_JSON
    );

    assert_eq!(
        serde_json::to_value(Layout::default()).unwrap(),
        json!({"surfaces": [], "focus": null})
    );
}

#[test]
fn what_a_surface_shows_does_not_change_the_layout() {
    let mut scene = scene();
    let before = scene.layout();

    apply(
        &mut scene,
        vec![
            Op::SetContent {
                id: id("timer"),
                content: Content::Web {
                    html: "<h1>04:59</h1>".to_owned(),
                    streaming: true,
                },
            },
            Op::AppendHtml {
                id: id("timer"),
                chunk: "<p>tea</p>".to_owned(),
            },
            Op::FinishHtml { id: id("timer") },
            Op::SetContent {
                id: id("timer"),
                content: Content::Web {
                    html: "<h1>04:58</h1>".to_owned(),
                    streaming: false,
                },
            },
            Op::SetTitle {
                id: id("terminal"),
                title: "Shell".to_owned(),
            },
        ],
    );

    assert_eq!(scene.layout(), before);
}

#[test]
fn every_change_a_compositor_acts_on_changes_the_layout() {
    let changes = [
        Op::Place {
            id: id("terminal"),
            placement: Placement::Fullscreen,
        },
        Op::Raise { id: id("timer") },
        Op::Focus { id: None },
        Op::Focus {
            id: Some(id("timer")),
        },
        Op::Close { id: id("timer") },
        Op::Open {
            surface: Surface {
                id: id("photos"),
                title: String::new(),
                content: Content::Web {
                    html: String::new(),
                    streaming: false,
                },
                placement: Placement::Fullscreen,
            },
        },
        Op::SetContent {
            id: id("terminal"),
            content: Content::Client {
                app_id: AppId::new("org.example.Editor").unwrap(),
            },
        },
        Op::SetContent {
            id: id("terminal"),
            content: Content::Web {
                html: String::new(),
                streaming: true,
            },
        },
    ];

    for op in changes {
        let mut scene = scene();
        let before = scene.layout();
        apply(&mut scene, vec![op.clone()]);
        assert_ne!(scene.layout(), before, "{op:?}");
    }
}

#[test]
fn layout_constructor_validates() {
    let surface = LayoutSurface {
        id: id("timer"),
        content: LayoutContent::Web,
        placement: Placement::Fullscreen,
    };

    assert_eq!(
        Layout::new(vec![surface.clone(), surface.clone()], None),
        Err(LayoutError::DuplicateSurface(id("timer")))
    );
    assert_eq!(
        Layout::new(vec![surface], Some(id("photos"))),
        Err(LayoutError::UnknownFocus(id("photos")))
    );
}

#[test]
fn the_first_surface_to_repeat_an_id_is_the_one_reported() {
    let named = |name: &str| LayoutSurface {
        id: id(name),
        content: LayoutContent::Web,
        placement: Placement::Fullscreen,
    };
    let names = ["a", "b", "c", "b", "a", "c"];

    assert_eq!(
        Layout::new(names.into_iter().map(named).collect(), None),
        Err(LayoutError::DuplicateSurface(id("b")))
    );

    let many: Vec<LayoutSurface> = (0..20_000)
        .map(|index| named(&format!("s{index}")))
        .collect();
    let layout = Layout::new(many, Some(id("s19999"))).unwrap();
    assert_eq!(layout.surfaces().len(), 20_000);
}

#[test]
fn a_layout_is_validated_on_deserialisation() {
    let surface = json!({
        "id": "timer",
        "content": {"kind": "web"},
        "placement": {"kind": "fullscreen"}
    });

    assert_eq!(
        error_of(json!({"surfaces": [surface, surface], "focus": null})),
        "layout has more than one surface with id `timer`"
    );
    assert_eq!(
        error_of(json!({"surfaces": [surface], "focus": "photos"})),
        "layout focus names `photos`, which is not one of its surfaces"
    );
    assert!(
        error_of(json!({"surfaces": [surface], "focus": null, "revision": 3}))
            .contains("unknown field")
    );
}

#[test]
fn layout_surfaces_reject_fields_that_do_not_belong() {
    let with_content = |content: serde_json::Value| {
        json!({
            "surfaces": [{
                "id": "timer",
                "content": content,
                "placement": {"kind": "fullscreen"}
            }],
            "focus": null
        })
    };

    assert!(error_of(with_content(json!({"kind": "web", "html": ""}))).contains("unknown field"));
    assert!(
        error_of(with_content(
            json!({"kind": "client", "app_id": "x", "html": ""})
        ))
        .contains("unknown field")
    );
    assert!(error_of(with_content(json!({"kind": "client"}))).contains("missing field"));
    assert!(
        error_of(with_content(json!({"kind": "client", "app_id": ""})))
            .contains("app id must not be empty")
    );
    assert!(error_of(with_content(json!({"kind": "image"}))).contains("unknown variant"));
    assert!(
        error_of(json!({
            "surfaces": [{
                "id": "timer",
                "title": "Timer",
                "content": {"kind": "web"},
                "placement": {"kind": "fullscreen"}
            }],
            "focus": null
        }))
        .contains("unknown field")
    );
}
