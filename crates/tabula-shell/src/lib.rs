//! The shell: the full-screen page that renders the scene's web surfaces, and the server that
//! feeds it.
//!
//! [`Shell::bind`] serves the page and one WebSocket endpoint, `/ws`. The runtime keeps the
//! authoritative [`Scene`](tabula_scene::Scene) and, after every patch it applies, calls
//! [`ShellHandle::applied`] with the ops and the scene they produced. Every connected page
//! mirrors that scene, and typed lines come back on [`Shell::lines`] when text mode is on.
//!
//! # Protocol
//!
//! Every WebSocket message is one JSON object in a text frame, tagged by `type`: a
//! [`ServerMessage`] going to the page, a [`ClientMessage`] coming from it.
//!
//! A page that connects receives `hello`, then a `scene`, then the `ops` applied since that
//! scene was captured, then whatever happens next as it happens. `ops` carries the revision the
//! scene reaches once those ops are applied, which is always the previous revision plus one. A
//! page that sees any other revision closes the socket and connects again, which starts it from
//! a full scene. A `scene` may also arrive mid-connection and replaces everything the page
//! holds.
//!
//! # Isolation
//!
//! Each web surface is a document written by a model, so the page gives it a frame of its own
//! with an opaque origin: it can run scripts, but it cannot reach the page, another surface or
//! the network. The WebSocket endpoint refuses a handshake whose `Origin` is not the server's
//! own, which is what a surface would send.
//!
//! The server refuses every request, for the page or the socket, whose `Host` is not the address
//! it is bound to, a loopback address or `localhost`, on its own port. A page on some other site
//! that has its name resolve to this machine still sends that name, so it reaches nothing.
//!
//! # Documents
//!
//! A surface's document is written into its frame as the scene receives it. The page closes the
//! document, which is when its load events fire and its module scripts run, exactly when the
//! scene says it is complete: at once for content that is not `streaming`, and on `finish_html`
//! for content that is. A page that connects while a document is streaming is given what has
//! been written so far and carries on from there.

mod error;
mod feed;
mod host;
mod protocol;
mod server;

pub use error::ShellError;
pub use protocol::{Caption, ClientMessage, ServerMessage};
pub use server::{Shell, ShellConfig, ShellHandle};
pub use tabula_live::Speaker;
