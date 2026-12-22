//! The shell: the full-screen page that renders the scene's web surfaces, and the server that
//! feeds it.
//!
//! [`Shell::bind`] serves the page and one WebSocket endpoint, `/ws`. The runtime keeps the
//! authoritative [`Scene`](tabula_scene::Scene) and, after every patch it applies, calls
//! [`ShellHandle::applied`] with the ops and the scene they produced. Every connected page
//! mirrors that scene, and typed lines come back on [`Shell::lines`] when text mode is on. A
//! page also says how large its stage is, which [`ShellHandle::stage_size`] gives.
//!
//! # Protocol
//!
//! Every WebSocket message is one JSON object in a text frame, tagged by `type`: a
//! [`ServerMessage`] going to the page, a [`ClientMessage`] coming from it.
//!
//! A page that connects receives `hello`, which says whether to offer the text input, how
//! large a message the server reads and how long a side of a stage it believes, then a `scene`,
//! then the `ops` applied since that scene was captured, then the last `standing` message if
//! there has been one and `text_mode_ended` if text mode has ended, then whatever happens next
//! as it happens. `ops` carries the revision the
//! scene reaches once those ops are applied, which is always the previous revision plus one. A
//! page that sees a later revision than that has missed a message: it closes the socket and
//! connects again.
//!
//! Every `scene` names its epoch. Revisions count up within an epoch, and an epoch ends when
//! the scene is replaced other than by the ops pages were sent, or when the server restarts. A
//! page that connects again, or that fell too far behind to be sent what it missed, is sent a
//! scene and ops it may already have. If the scene is of the page's own epoch and no newer than
//! what the page shows, the page keeps what it shows and skips the ops up to its own revision,
//! so nothing on screen is rebuilt. Any other scene, on a new connection or in the middle of
//! one, replaces everything the page holds.
//!
//! A `caption` is shown for a while and fades. A `standing` message stays until the next one
//! replaces it or takes it away, and is part of what a new page catches up on, so it is how a
//! page is told what holds until further notice. Text mode ends when the receiver of
//! [`Shell::lines`] is dropped or closed: connected pages are sent `text_mode_ended` and take
//! their input away, and a page that connects afterwards is greeted with text mode off.
//!
//! A page answers `hello` with `stage`, the size of the area it places surfaces in, and sends
//! it again whenever that size changes. A size with a side of nothing, or with one longer than
//! `hello` said is believed, ends the connection, so a page keeps such a size to itself. With
//! several pages connected, the stage is as large as the latest of their reports says, and a
//! page that leaves takes its report with it.
//!
//! # Isolation
//!
//! Each web surface is a document written by a model, so the page gives it a frame of its own
//! with an opaque origin and a policy of its own. It can run scripts. It cannot reach the page
//! or another surface, open a window or navigate the page. It cannot load or connect to
//! anything over HTTP or a WebSocket, as a request, a subresource, a worker, a nested frame or
//! a form. The WebSocket endpoint refuses a handshake whose `Origin` is not the server's own,
//! which is what a surface would send.
//!
//! Two things the page cannot take from a surface, and the engine that runs the page has to:
//!
//! - WebRTC. A peer connection sends packets to any address it is told to try, and no policy
//!   the page can send stops it. The page removes the constructors from the realm a surface's
//!   document runs in, but a frame that document nests gets a realm of its own, with them back.
//! - The processor. A surface whose script never yields stalls every surface that shares its
//!   process, and the page as well if the page shares it.
//!
//! A surface can still navigate its own frame. The page's policy lets a frame load only from
//! this server, and the server answers such a navigation with `204 No Content` when the browser
//! sends fetch metadata, so the document stays where it is. A document that is lost all the
//! same, to a link that leads off this server or under a browser without fetch metadata, tells
//! the page as it goes, and the page loads the surface's html again in a fresh frame.
//!
//! The channel that carries html into a frame is within reach of the document's own scripts.
//! The page believes nothing that arrives on it: the most a document can do there is decide
//! when it replaces the document before it, within a time limit, or have itself loaded again.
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
pub use protocol::{Caption, ClientMessage, ServerMessage, StageSize};
pub use server::{Shell, ShellConfig, ShellHandle};
pub use tabula_live::Speaker;
