use std::{ffi::OsStr, path::Path};

use serde_json::json;
use tabula_compositor::control::{
    Event, OpenWindow, PROTOCOL_VERSION, REFUSAL, Request, WindowId, socket_path,
};
use tabula_scene::{AppId, Layout, LayoutContent, LayoutSurface, Placement, Region, SurfaceId};

fn id(name: &str) -> SurfaceId {
    SurfaceId::new(name).unwrap()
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
                    app_id: AppId::new("foot").unwrap(),
                },
                placement: Placement::Region(Region::new(0.5, 0.0, 0.5, 1.0).unwrap()),
            },
        ],
        Some(id("terminal")),
    )
    .unwrap()
}

/// Checks that `message` is written as exactly `line` and read back from it.
fn assert_pinned<T>(message: &T, line: &str)
where
    T: serde::Serialize + serde::de::DeserializeOwned + PartialEq + std::fmt::Debug,
{
    assert_eq!(serde_json::to_string(message).unwrap(), line);
    assert_eq!(&serde_json::from_str::<T>(line).unwrap(), message);
}

fn request_error(value: serde_json::Value) -> String {
    serde_json::from_value::<Request>(value)
        .unwrap_err()
        .to_string()
}

fn event_error(value: serde_json::Value) -> String {
    serde_json::from_value::<Event>(value)
        .unwrap_err()
        .to_string()
}

#[test]
fn set_layout_has_its_pinned_form() {
    assert_pinned(
        &Request::SetLayout { layout: layout() },
        concat!(
            r#"{"type":"set_layout","layout":{"surfaces":["#,
            r#"{"id":"timer","content":{"kind":"web"},"placement":{"kind":"fullscreen"}},"#,
            r#"{"id":"terminal","content":{"kind":"client","app_id":"foot"},"#,
            r#""placement":{"kind":"region","x":0.5,"y":0.0,"w":0.5,"h":1.0}}"#,
            r#"],"focus":"terminal"}}"#,
        ),
    );
    assert_pinned(
        &Request::SetLayout {
            layout: Layout::default(),
        },
        r#"{"type":"set_layout","layout":{"surfaces":[],"focus":null}}"#,
    );
}

#[test]
fn hello_has_its_pinned_form() {
    assert_eq!(PROTOCOL_VERSION, 1);
    assert_pinned(
        &Event::Hello {
            protocol: PROTOCOL_VERSION,
            windows: vec![
                OpenWindow {
                    window: WindowId(1),
                    app_id: "foot".to_owned(),
                },
                OpenWindow {
                    window: WindowId(4),
                    app_id: "org.example.Editor".to_owned(),
                },
            ],
        },
        concat!(
            r#"{"type":"hello","protocol":1,"windows":["#,
            r#"{"window":1,"app_id":"foot"},{"window":4,"app_id":"org.example.Editor"}]}"#,
        ),
    );
    assert_pinned(
        &Event::Hello {
            protocol: 1,
            windows: Vec::new(),
        },
        r#"{"type":"hello","protocol":1,"windows":[]}"#,
    );
}

#[test]
fn window_reports_have_their_pinned_forms() {
    assert_pinned(
        &Event::WindowOpened {
            window: WindowId(2),
            app_id: "org.example.Editor".to_owned(),
        },
        r#"{"type":"window_opened","window":2,"app_id":"org.example.Editor"}"#,
    );
    assert_pinned(
        &Event::WindowClosed {
            window: WindowId(2),
            app_id: "org.example.Editor".to_owned(),
        },
        r#"{"type":"window_closed","window":2,"app_id":"org.example.Editor"}"#,
    );
}

#[test]
fn error_has_its_pinned_form() {
    assert_pinned(
        &Event::Error {
            message: "invalid message: expected value at line 1 column 1".to_owned(),
        },
        r#"{"type":"error","message":"invalid message: expected value at line 1 column 1"}"#,
    );
    assert_pinned(
        &Event::Error {
            message: REFUSAL.to_owned(),
        },
        r#"{"type":"error","message":"a controller is already connected"}"#,
    );
}

#[test]
fn requests_reject_unknown_types_and_fields() {
    let empty = json!({"surfaces": [], "focus": null});

    assert!(request_error(json!({"type": "raise", "id": "timer"})).contains("unknown variant"));
    assert!(request_error(json!({"layout": empty})).contains("missing field `type`"));
    assert!(request_error(json!({"type": "set_layout"})).contains("missing field"));
    assert!(
        request_error(json!({"type": "set_layout", "layout": empty, "revision": 3}))
            .contains("unknown field")
    );
}

#[test]
fn a_request_carries_the_layout_rules() {
    let surface = json!({
        "id": "terminal",
        "content": {"kind": "client", "app_id": "foot"},
        "placement": {"kind": "fullscreen"}
    });

    assert!(
        request_error(json!({
            "type": "set_layout",
            "layout": {"surfaces": [surface, surface], "focus": null}
        }))
        .contains("more than one surface with id `terminal`")
    );
    assert!(
        request_error(json!({
            "type": "set_layout",
            "layout": {"surfaces": [surface], "focus": "photos"}
        }))
        .contains("focus names `photos`")
    );
    assert!(
        request_error(json!({
            "type": "set_layout",
            "layout": {
                "surfaces": [{
                    "id": "terminal",
                    "content": {"kind": "client", "app_id": "foot"},
                    "placement": {"kind": "region", "x": 0.5, "y": 0.0, "w": 0.75, "h": 1.0}
                }],
                "focus": null
            }
        }))
        .contains("region must lie within the screen")
    );
}

#[test]
fn a_request_can_not_name_a_program_by_an_empty_app_id() {
    assert!(
        request_error(json!({
            "type": "set_layout",
            "layout": {
                "surfaces": [{
                    "id": "terminal",
                    "content": {"kind": "client", "app_id": ""},
                    "placement": {"kind": "fullscreen"}
                }],
                "focus": null
            }
        }))
        .contains("app id must not be empty")
    );
}

#[test]
fn events_are_read_past_fields_this_version_does_not_know() {
    assert_eq!(
        serde_json::from_value::<Event>(
            json!({"type": "window_closed", "window": 1, "app_id": "foot", "code": 0})
        )
        .unwrap(),
        Event::WindowClosed {
            window: WindowId(1),
            app_id: "foot".to_owned(),
        }
    );
    assert_eq!(
        serde_json::from_value::<Event>(json!({
            "type": "hello",
            "protocol": 2,
            "output": {"w": 1280, "h": 800},
            "windows": [{"window": 1, "app_id": "foot", "title": "sh"}]
        }))
        .unwrap(),
        Event::Hello {
            protocol: 2,
            windows: vec![OpenWindow {
                window: WindowId(1),
                app_id: "foot".to_owned(),
            }],
        }
    );
}

#[test]
fn an_event_still_needs_the_fields_this_version_reads() {
    assert!(event_error(json!({"type": "window_opened", "window": 1})).contains("missing field"));
    assert!(event_error(json!({"type": "hello", "windows": []})).contains("missing field"));
    assert!(event_error(json!({"window": 1, "app_id": "foot"})).contains("missing field `type`"));
}

#[test]
fn the_control_socket_sits_next_to_the_wayland_socket() {
    assert_eq!(
        socket_path(Path::new("/run/user/1000"), OsStr::new("wayland-1")),
        Path::new("/run/user/1000/tabula-compositor-wayland-1.sock")
    );
}

#[test]
fn the_example_layout_file_is_a_layout() {
    let example: Layout = serde_json::from_str(include_str!("../examples/foot.json")).unwrap();

    assert_eq!(
        example,
        Layout::new(
            vec![LayoutSurface {
                id: id("terminal"),
                content: LayoutContent::Client {
                    app_id: AppId::new("foot").unwrap(),
                },
                placement: Placement::Fullscreen,
            }],
            Some(id("terminal")),
        )
        .unwrap()
    );
}
