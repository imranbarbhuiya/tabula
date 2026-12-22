//! The control channel: how the process that owns the scene tells the compositor what to show,
//! and how the compositor tells it which programs have windows.
//!
//! # Transport
//!
//! The compositor listens on a Unix domain socket. Each message is one JSON object on one line,
//! ended by `\n`. Blank lines are ignored. A line may be at most [`MAX_LINE_BYTES`] long.
//!
//! The socket is at `$XDG_RUNTIME_DIR/tabula-compositor-<wayland socket name>.sock`, next to
//! the Wayland socket it belongs to ([`socket_path`]), unless the compositor was started with
//! `--control-socket <path>`. Only the user who runs the compositor can connect.
//!
//! # Messages
//!
//! The controller sends [`Request`]s:
//!
//! ```json
//! {"type":"set_layout","layout":{"surfaces":[{"id":"shell","content":{"kind":"client","app_id":"foot"},"placement":{"kind":"fullscreen"}}],"focus":"shell"}}
//! ```
//!
//! `set_layout` replaces the layout the compositor arranges its windows by. It carries the whole
//! [`Layout`](tabula_scene::Layout) every time and is not answered. The layout stays in force
//! until the next one, also while no controller is connected.
//!
//! The compositor sends [`Event`]s:
//!
//! ```json
//! {"type":"hello","protocol":1,"windows":[{"window":1,"app_id":"foot"}]}
//! {"type":"window_opened","window":2,"app_id":"org.example.Editor"}
//! {"type":"window_closed","window":2,"app_id":"org.example.Editor"}
//! {"type":"error","message":"invalid message: unknown variant `raise`, expected `set_layout` at line 1 column 15"}
//! ```
//!
//! - `hello` is the first message on every connection: the protocol version and every window
//!   that is open at that moment. Windows opened or closed afterwards are reported one by one.
//! - `window_opened` says a program's window can now be shown: it has an app id and has asked to
//!   be configured. `window_closed` says it no longer can, because it was destroyed. A window
//!   that changes its app id is reported closed under the old one and opened under the new one,
//!   with the same `window` number. A window without an app id is never reported and never
//!   shown. `window` numbers are not reused while the compositor runs.
//! - `error` answers a line that could not be acted on: too long, not JSON, or not a known
//!   request. The connection stays open and later lines are handled as usual.
//!
//! # One controller
//!
//! The compositor obeys one controller at a time, the one that connected last. When another
//! connects, the earlier connection is sent an `error` saying it was replaced and is then
//! closed, so a restarted controller takes over from a stuck one without help.

mod client;
mod framing;
mod message;
mod server;

use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
};

pub use client::{Events, Requests, connect};
pub use message::{Event, OpenWindow, PROTOCOL_VERSION, Request, WindowId};
pub use server::{Accepted, ConnectionId, Incoming, Server};

/// The longest line the compositor accepts, not counting the newline.
pub const MAX_LINE_BYTES: usize = 1024 * 1024;

/// Where the control socket of the compositor listening on `wayland_socket` is, when it was not
/// given another path. `wayland_socket` is the name the compositor's clients find in
/// `WAYLAND_DISPLAY`, such as `wayland-1`, and `runtime_dir` is `XDG_RUNTIME_DIR`.
pub fn socket_path(runtime_dir: &Path, wayland_socket: &OsStr) -> PathBuf {
    let mut name = OsStr::new("tabula-compositor-").to_os_string();
    name.push(wayland_socket);
    name.push(".sock");
    runtime_dir.join(name)
}
