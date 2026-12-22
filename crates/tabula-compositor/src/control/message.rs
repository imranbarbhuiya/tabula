use serde::{Deserialize, Serialize};
use tabula_scene::Layout;

/// The version of the protocol this crate speaks, announced in [`Event::Hello`].
pub const PROTOCOL_VERSION: u32 = 1;

/// The compositor's name for a window. Unique for as long as the compositor runs, and larger
/// for a window that opened later.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct WindowId(pub u64);

/// A window that can be shown, and the app id a layout names it by.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenWindow {
    pub window: WindowId,
    pub app_id: String,
}

/// A message from the controller to the compositor.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    SetLayout { layout: Layout },
}

/// A message from the compositor to the controller.
///
/// Reading one ignores fields it does not know, so that a later compositor can say more
/// without breaking the controllers that exist.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    Hello {
        protocol: u32,
        windows: Vec<OpenWindow>,
    },
    WindowOpened {
        window: WindowId,
        app_id: String,
    },
    WindowClosed {
        window: WindowId,
        app_id: String,
    },
    Error {
        message: String,
    },
}

/// Whether a line is an event of a type this version knows.
#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum EventType {
    Hello,
    WindowOpened,
    WindowClosed,
    Error,
    #[serde(other)]
    Unknown,
}

/// Reads one line from the compositor. `None` is an event of a type this version does not
/// know, which a controller skips; a known type that does not read as its event is an error.
pub(super) fn event_from_line(line: &str) -> serde_json::Result<Option<Event>> {
    match serde_json::from_str(line)? {
        EventType::Unknown => Ok(None),
        EventType::Hello | EventType::WindowOpened | EventType::WindowClosed | EventType::Error => {
            serde_json::from_str(line).map(Some)
        }
    }
}

/// `message` as one line, newline included.
pub(super) fn to_line<T: Serialize>(message: &T) -> Vec<u8> {
    let mut line =
        serde_json::to_vec(message).expect("control messages have string keys and finite numbers");
    line.push(b'\n');
    line
}
