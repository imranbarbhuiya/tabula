use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade, close_code};
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use hyper::server::conn::http1;
use hyper_util::rt::TokioIo;
use hyper_util::service::TowerToHyperService;
use tabula_scene::{Op, Scene};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::broadcast::error::RecvError;
use tokio::sync::mpsc::error::TrySendError;
use tokio::sync::{mpsc, watch};
use tokio::task::{JoinHandle, JoinSet};

use crate::error::ShellError;
use crate::feed::{Feed, Subscription, encode};
use crate::host::names_server;
use crate::protocol::{Caption, ClientMessage, ServerMessage};

const LINE_CAPACITY: usize = 64;

/// A page only ever sends typed lines.
const MAX_CLIENT_MESSAGE_BYTES: usize = 64 * 1024;

const CLOSE_TIMEOUT: Duration = Duration::from_secs(1);

/// How long a connection that is busy when the server stops is given to finish. The page's
/// files are small and local, so one that takes longer is not going to.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(1);

/// How long to leave the listener alone after it fails for a reason of the machine's, such as
/// having no file descriptor to spare, rather than of one connection's.
const ACCEPT_RETRY: Duration = Duration::from_secs(1);

const SEC_FETCH_DEST: HeaderName = HeaderName::from_static("sec-fetch-dest");
const SEC_FETCH_SITE: HeaderName = HeaderName::from_static("sec-fetch-site");

const SURFACE_PATH: &str = "/surface";

const HTML: &str = "text/html; charset=utf-8";
const CSS: &str = "text/css; charset=utf-8";
const JAVASCRIPT: &str = "text/javascript; charset=utf-8";

const PAGE_POLICY: &str = "default-src 'none'; script-src 'self'; style-src 'self'; \
    connect-src 'self'; frame-src 'self'; base-uri 'none'; form-action 'none'; \
    frame-ancestors 'none'";

/// The policy of a surface's document, and of every frame that document nests, which inherits
/// it. `sandbox` gives it an opaque origin however it is loaded, and keeps it from opening
/// windows and from navigating the page. The rest refuses every load and every connection that
/// a content security policy governs: fetches, sockets, scripts, styles, images, media, fonts,
/// workers, frames and form submissions that would go to the network.
///
/// WebRTC is not among them. No directive this page can send makes the engine refuse a peer
/// connection, so that has to be switched off in the engine.
const SURFACE_POLICY: &str = "sandbox allow-scripts; default-src 'none'; \
    script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data: blob:; \
    media-src data: blob:; font-src data:; base-uri 'none'; form-action 'none'; \
    frame-ancestors 'self'";

const ASSETS: &[(&str, &str, &str)] = &[
    ("/shell.css", CSS, include_str!("../page/shell.css")),
    ("/main.js", JAVASCRIPT, include_str!("../page/main.js")),
    (
        "/connection.js",
        JAVASCRIPT,
        include_str!("../page/connection.js"),
    ),
    ("/stage.js", JAVASCRIPT, include_str!("../page/stage.js")),
    (
        "/surface.js",
        JAVASCRIPT,
        include_str!("../page/surface.js"),
    ),
    (
        "/captions.js",
        JAVASCRIPT,
        include_str!("../page/captions.js"),
    ),
    (
        "/text-line.js",
        JAVASCRIPT,
        include_str!("../page/text-line.js"),
    ),
];

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ShellConfig {
    /// Whether pages show a single-line input whose lines arrive on [`Shell::lines`].
    pub text_mode: bool,
}

/// A running shell server. Dropping it stops the server; [`Shell::shutdown`] also waits for it.
/// Either way a connection that is in the middle of a request gets a moment to finish and is
/// then cut off.
#[derive(Debug)]
pub struct Shell {
    pub handle: ShellHandle,
    /// Lines typed into any connected page, in the order they arrived. `None` when text mode is
    /// off. The stream ends once the server has stopped.
    ///
    /// A page whose lines are not being read is kept waiting with its next one, and is sent the
    /// scene all the while.
    pub lines: Option<mpsc::Receiver<String>>,
    local_addr: SocketAddr,
    stopping: watch::Sender<bool>,
    server: JoinHandle<()>,
}

impl Shell {
    /// Starts serving on `addr`. Bind port 0 and read [`Shell::local_addr`] to get a free port.
    ///
    /// The server answers only requests whose `Host` is the address it is bound to, a loopback
    /// address or `localhost`, on the bound port. Bound to a wildcard address it is therefore
    /// not reachable under the machine's other addresses or names.
    pub async fn bind(addr: SocketAddr, config: ShellConfig) -> Result<Self, ShellError> {
        let bind_error = |source| ShellError::Bind { addr, source };
        let listener = TcpListener::bind(addr).await.map_err(bind_error)?;
        let local_addr = listener.local_addr().map_err(bind_error)?;

        let feed = Arc::new(Feed::new());
        let (lines_tx, lines_rx) = if config.text_mode {
            let (tx, rx) = mpsc::channel(LINE_CAPACITY);
            (Some(tx), Some(rx))
        } else {
            (None, None)
        };
        let (stopping, stopped) = watch::channel(false);

        let router = router(
            Page {
                feed: Arc::clone(&feed),
                lines: lines_tx,
                stopped: stopped.clone(),
            },
            local_addr,
        );
        let server = tokio::spawn(serve(listener, router, stopped));

        Ok(Self {
            handle: ShellHandle { feed },
            lines: lines_rx,
            local_addr,
            stopping,
            server,
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Where a browser finds the page.
    pub fn url(&self) -> String {
        format!("http://{}/", self.local_addr)
    }

    /// Closes every connection and waits for the server to stop, which takes no longer than a
    /// moment whatever its clients do.
    pub async fn shutdown(mut self) {
        self.stopping.send_replace(true);
        if let Err(join) = (&mut self.server).await {
            std::panic::resume_unwind(join.into_panic());
        }
    }
}

impl Drop for Shell {
    fn drop(&mut self) {
        self.stopping.send_replace(true);
    }
}

/// The runtime's side of the shell. Cheap to clone, and callable from any thread or task.
#[derive(Clone)]
pub struct ShellHandle {
    feed: Arc<Feed>,
}

impl std::fmt::Debug for ShellHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShellHandle").finish_non_exhaustive()
    }
}

impl ShellHandle {
    /// Tells the shell that a patch was applied: `ops` are its ops and `scene` is the scene
    /// right after it. Connected pages are sent only the ops.
    ///
    /// The scene is borrowed and is serialised only now and then, to keep a snapshot for pages
    /// that connect later, so this is cheap to call for every chunk of a streamed document.
    ///
    /// If `scene` is not exactly one revision past the last scene the shell saw, the ops cannot
    /// take pages there, and every page is sent the whole scene instead, as a new epoch.
    pub fn applied(&self, ops: &[Op], scene: &Scene) {
        self.feed.applied(ops, scene);
    }

    /// Replaces the scene on every page, for a scene that did not come about through
    /// [`ShellHandle::applied`], such as one restored at startup. It starts a new epoch, so a
    /// page takes it whatever revision it was at.
    pub fn set_scene(&self, scene: &Scene) {
        self.feed.set_scene(scene);
    }

    /// Shows a line of subtitles on every connected page.
    pub fn caption(&self, caption: Caption) {
        self.feed.caption(caption);
    }
}

#[derive(Clone)]
struct Page {
    feed: Arc<Feed>,
    lines: Option<mpsc::Sender<String>>,
    stopped: watch::Receiver<bool>,
}

/// Accepts connections until the server is told to stop, then gives those still busy
/// [`SHUTDOWN_GRACE`] and ends the rest. Every connection is a task of this one's, so none
/// outlives it.
async fn serve(listener: TcpListener, router: Router, stopped: watch::Receiver<bool>) {
    let mut connections = JoinSet::new();
    let stop = until_stopped(stopped.clone());
    tokio::pin!(stop);
    loop {
        tokio::select! {
            () = &mut stop => break,
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => {
                    connections.spawn(serve_connection(stream, router.clone(), stopped.clone()));
                }
                Err(error) if is_of_one_connection(&error) => {}
                Err(_) => tokio::time::sleep(ACCEPT_RETRY).await,
            },
            Some(_) = connections.join_next() => {}
        }
    }
    drop(listener);

    let finished = async { while connections.join_next().await.is_some() {} };
    if tokio::time::timeout(SHUTDOWN_GRACE, finished)
        .await
        .is_err()
    {
        connections.shutdown().await;
    }
}

/// Whether accepting failed because the connection being accepted went away.
fn is_of_one_connection(error: &std::io::Error) -> bool {
    use std::io::ErrorKind::{ConnectionAborted, ConnectionRefused, ConnectionReset};
    matches!(
        error.kind(),
        ConnectionAborted | ConnectionRefused | ConnectionReset
    )
}

/// Answers the requests of one connection. A request that becomes a WebSocket leaves this task
/// for one of its own, which watches `stopped` itself.
async fn serve_connection(stream: TcpStream, router: Router, stopped: watch::Receiver<bool>) {
    let connection = http1::Builder::new()
        .serve_connection(TokioIo::new(stream), TowerToHyperService::new(router))
        .with_upgrades();
    tokio::pin!(connection);
    // An error either way means the client broke the connection off, which ends it as well.
    tokio::select! {
        _ = connection.as_mut() => return,
        () = until_stopped(stopped) => {}
    }
    connection.as_mut().graceful_shutdown();
    let _ = connection.await;
}

fn router(page: Page, bound: SocketAddr) -> Router {
    let mut router = Router::new()
        .route(
            "/",
            get(|| async { document(HTML, PAGE_POLICY, include_str!("../page/index.html")) }),
        )
        .route(
            SURFACE_PATH,
            get(|| async { document(HTML, SURFACE_POLICY, include_str!("../page/surface.html")) }),
        )
        .route("/ws", get(upgrade));
    for &(path, content_type, body) in ASSETS {
        router = router.route(
            path,
            get(move || async move { document(content_type, PAGE_POLICY, body) }),
        );
    }
    router
        .layer(middleware::from_fn(keep_surfaces_in_place))
        .layer(middleware::from_fn_with_state(bound, refuse_other_hosts))
        .with_state(page)
}

/// Answers a navigation that would replace a surface's document with nothing at all, which
/// makes the browser drop the navigation and leave the document where it is.
///
/// A browser that sends fetch metadata says what a request is for and who asked. The only
/// navigation of a frame the shell page ever asks for is the load of [`SURFACE_PATH`]. Any
/// other comes from a surface's own document, whose opaque origin makes it cross-site: a link
/// that was followed, a reload, a timed refresh. The page's policy confines those to this
/// server, so this is where they all arrive.
///
/// A browser that sends no fetch metadata is answered as usual, and the page then rebuilds the
/// surface it lost.
async fn keep_surfaces_in_place(request: Request, next: Next) -> Response {
    let headers = request.headers();
    let fills_a_frame = headers
        .get(SEC_FETCH_DEST)
        .is_some_and(|dest| dest == "iframe");
    let from_the_page = request.uri().path() == SURFACE_PATH
        && headers
            .get(SEC_FETCH_SITE)
            .is_some_and(|site| site == "same-origin");
    if fills_a_frame && !from_the_page {
        StatusCode::NO_CONTENT.into_response()
    } else {
        next.run(request).await
    }
}

/// Turns away every request, to the page or to the socket, that was not addressed to this
/// server by an address or name that can only mean this machine.
async fn refuse_other_hosts(
    State(bound): State<SocketAddr>,
    request: Request,
    next: Next,
) -> Response {
    let mut hosts = request.headers().get_all(header::HOST).iter();
    let host = match (hosts.next(), hosts.next()) {
        (Some(host), None) => host.to_str().ok(),
        _ => None,
    };
    if host.is_some_and(|host| names_server(host, bound)) {
        next.run(request).await
    } else {
        (
            StatusCode::FORBIDDEN,
            "the shell answers only to its own address, a loopback address or localhost",
        )
            .into_response()
    }
}

fn document(content_type: &'static str, policy: &'static str, body: &'static str) -> Response {
    (
        [
            (header::CONTENT_TYPE, content_type),
            (header::CONTENT_SECURITY_POLICY, policy),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        body,
    )
        .into_response()
}

async fn upgrade(
    State(page): State<Page>,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Response {
    if !is_own_origin(&headers) {
        return (
            StatusCode::FORBIDDEN,
            "the socket only accepts the shell page",
        )
            .into_response();
    }
    upgrade
        .max_message_size(MAX_CLIENT_MESSAGE_BYTES)
        .on_upgrade(move |socket| connection(socket, page))
}

/// A browser names the origin of the document that opens a WebSocket, and a surface's document
/// has none, so it sends `null`. A request with no `Origin` does not come from a browser.
fn is_own_origin(headers: &HeaderMap) -> bool {
    let Some(origin) = headers.get(header::ORIGIN) else {
        return true;
    };
    let host = headers.get(header::HOST).map(HeaderValue::to_str);
    let (Ok(origin), Some(Ok(host))) = (origin.to_str(), host) else {
        return false;
    };
    origin
        .split_once("://")
        .is_some_and(|(_, authority)| authority.eq_ignore_ascii_case(host))
}

async fn connection(mut socket: WebSocket, page: Page) {
    let stopped = tokio::select! {
        () = mirror(&mut socket, &page) => false,
        () = until_stopped(page.stopped.clone()) => true,
    };
    if stopped {
        close(&mut socket, close_code::AWAY, "the shell is shutting down").await;
    }
}

/// Keeps one page on the current scene until it leaves or breaks the protocol.
async fn mirror(socket: &mut WebSocket, page: &Page) {
    let hello = encode(&ServerMessage::Hello {
        text_mode: page.lines.is_some(),
        max_message_bytes: MAX_CLIENT_MESSAGE_BYTES,
    });
    if socket.send(Message::Text(hello)).await.is_err() {
        return;
    }

    // A typed line the runtime has no room for yet. While one waits, nothing more is read from
    // the page, which holds its typing back but never its scene. The price is that a page
    // which leaves in that time is only noticed once there is something to send it.
    let mut waiting: Option<String> = None;

    loop {
        let Subscription { catch_up, mut live } = page.feed.subscribe();
        for frame in catch_up {
            if socket.send(Message::Text(frame)).await.is_err() {
                return;
            }
        }

        loop {
            tokio::select! {
                frame = live.recv() => match frame {
                    Ok(frame) => {
                        if socket.send(Message::Text(frame)).await.is_err() {
                            return;
                        }
                    }
                    // The page fell too far behind to be sent what it missed.
                    Err(RecvError::Lagged(_)) => break,
                    Err(RecvError::Closed) => return,
                },
                room = room_for_a_line(&page.lines), if waiting.is_some() => {
                    // No room to be had means the runtime has stopped listening.
                    if let (Some(room), Some(line)) = (room, waiting.take()) {
                        room.send(line);
                    }
                }
                message = socket.recv(), if waiting.is_none() => match message {
                    Some(Ok(Message::Text(text))) => match receive(page, &text) {
                        Ok(unsent) => waiting = unsent,
                        Err(refusal) => {
                            close(socket, close_code::POLICY, refusal).await;
                            return;
                        }
                    },
                    Some(Ok(Message::Binary(_))) => {
                        close(socket, close_code::UNSUPPORTED, "messages are JSON text").await;
                        return;
                    }
                    Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                    Some(Ok(Message::Close(_)) | Err(_)) | None => return,
                },
            }
        }
    }
}

/// Takes in one message from a page. Gives back a typed line that the runtime has no room for
/// yet, and the reason when the message is one to end the connection over.
fn receive(page: &Page, text: &str) -> Result<Option<String>, &'static str> {
    let Ok(message) = serde_json::from_str::<ClientMessage>(text) else {
        return Err("not a message the shell knows");
    };
    match message {
        ClientMessage::Text { line } => {
            let Some(lines) = &page.lines else {
                return Err("text mode is off");
            };
            match lines.try_send(line) {
                Ok(()) => Ok(None),
                Err(TrySendError::Full(line)) => Ok(Some(line)),
                // The runtime dropped its receiver, which is its way of not listening. The
                // page stays connected so that it keeps mirroring the scene.
                Err(TrySendError::Closed(_)) => Ok(None),
            }
        }
    }
}

/// Waits until the runtime can take one more typed line. `None` when it never will.
async fn room_for_a_line(lines: &Option<mpsc::Sender<String>>) -> Option<mpsc::Permit<'_, String>> {
    lines.as_ref()?.reserve().await.ok()
}

async fn close(socket: &mut WebSocket, code: u16, reason: &'static str) {
    let frame = CloseFrame {
        code,
        reason: reason.into(),
    };
    // Best effort: the page may already be gone, and one that has stopped reading must not hold
    // up a shutdown.
    let _ = tokio::time::timeout(CLOSE_TIMEOUT, socket.send(Message::Close(Some(frame)))).await;
}

async fn until_stopped(mut stopped: watch::Receiver<bool>) {
    // An error means the `Shell` is gone, which stops the server as well.
    let _ = stopped.wait_for(|stopped| *stopped).await;
}
