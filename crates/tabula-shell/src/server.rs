use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::extract::ws::{CloseFrame, Message, Utf8Bytes, WebSocket, WebSocketUpgrade, close_code};
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use hyper::server::conn::http1;
use hyper_util::rt::TokioIo;
use hyper_util::service::TowerToHyperService;
use tabula_live::Speaker;
use tabula_scene::{Op, Region, Scene, SurfaceId};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::broadcast::error::{RecvError, TryRecvError};
use tokio::sync::mpsc::error::TrySendError;
use tokio::sync::{broadcast, mpsc, watch};
use tokio::task::{JoinHandle, JoinSet};

use crate::error::ShellError;
use crate::feed::{Feed, Subscription, encode};
use crate::host::names_server;
use crate::pages::{Pages, Seat, lock};
use crate::protocol::{Caption, ClientMessage, PersonInput, ServerMessage, StageSize};
use crate::view::View;

/// How many of the person's lines and pointings may wait for the runtime to read them.
const INPUT_CAPACITY: usize = 64;

/// A page sends typed lines, what is drawn on its surfaces and little else. A report of a surface
/// at its limits comes to less than half of this.
const MAX_CLIENT_MESSAGE_BYTES: usize = 64 * 1024;

/// How many sockets may wait for the server to give them a task. A handshake that finds no room
/// waits for it.
const SOCKET_BACKLOG: usize = 16;

const CLOSE_TIMEOUT: Duration = Duration::from_secs(1);

/// How long a connection that is busy when the server stops is given to finish. The page's
/// files are small and local, so one that takes longer is not going to.
const SHUTDOWN_GRACE: Duration = Duration::from_secs(1);

/// How long a page is given, once the server stops, to take what was published before that.
/// It is half of [`SHUTDOWN_GRACE`], so that a page which has stopped reading still leaves
/// time for its close frame.
const DELIVERY_TIMEOUT: Duration = Duration::from_millis(500);

/// How long to leave the listener alone after it fails for a reason of the machine's, such as
/// having no file descriptor to spare, rather than of one connection's.
const ACCEPT_RETRY: Duration = Duration::from_secs(1);

/// The longest side of a stage that is believed, in CSS pixels. An 8K screen is 7680 wide, and
/// a browser zoomed out as far as it goes makes four times that of it, which is still less.
const MAX_STAGE_SIDE: u32 = 32_768;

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
    (
        "/pointer.js",
        JAVASCRIPT,
        include_str!("../page/pointer.js"),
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
    /// Whether pages show a single-line input and take a click for pointing, both of which
    /// arrive on [`Shell::input`].
    pub text_mode: bool,
}

/// A running shell server. Dropping it stops the server; [`Shell::shutdown`] also waits for it.
/// Either way a page is sent everything that was published before the server stopped, and is
/// then closed. A connection that is in the middle of a request, or a page that does not take
/// what it is sent, gets a moment to finish and is then cut off.
#[derive(Debug)]
pub struct Shell {
    pub handle: ShellHandle,
    /// What the person types and points at on any connected page, in the order it arrived, so
    /// that a pointing always comes ahead of the line typed after it. `None` when text mode is
    /// off. The stream ends once the server has stopped.
    ///
    /// A page whose input is not being read is kept waiting with its next one, and is sent the
    /// scene all the while.
    ///
    /// Dropping or closing the receiver ends text mode: every page takes its text line away and
    /// takes no more clicks, and a page that connects later is not offered either. What a page
    /// offers always has someone to read it.
    pub input: Option<mpsc::Receiver<PersonInput>>,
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
        let (input_tx, input_rx) = if config.text_mode {
            let (tx, rx) = mpsc::channel(INPUT_CAPACITY);
            (Some(tx), Some(rx))
        } else {
            (None, None)
        };
        let (stopping, stopped) = watch::channel(false);
        let (sockets_tx, sockets_rx) = mpsc::channel(SOCKET_BACKLOG);

        let pages = Arc::new(Mutex::new(Pages::new(feed.epoch())));
        let page = Page {
            feed: Arc::clone(&feed),
            input: input_tx,
            pages: Arc::clone(&pages),
            stopped,
        };
        let server = tokio::spawn(serve(
            listener,
            router(sockets_tx, local_addr),
            page,
            sockets_rx,
        ));

        Ok(Self {
            handle: ShellHandle { feed, pages },
            input: input_rx,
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

    /// Sends every page what was published up to now, closes every connection and waits for
    /// the server to stop, which takes no longer than a moment whatever its clients do.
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
    pages: Arc<Mutex<Pages>>,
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
        // Held while pages are told, so that nothing one of them says of the new scene is
        // held against the old.
        let mut pages = lock(&self.pages);
        let epoch = self.feed.applied(ops, scene);
        pages.follow(epoch, ops, scene);
    }

    /// Replaces the scene on every page, for a scene that did not come about through
    /// [`ShellHandle::applied`], such as one restored at startup. It starts a new epoch, so a
    /// page takes it whatever revision it was at.
    pub fn set_scene(&self, scene: &Scene) {
        let mut pages = lock(&self.pages);
        let epoch = self.feed.set_scene(scene);
        pages.follow(epoch, &[], scene);
    }

    /// Shows a line of subtitles on every connected page.
    pub fn caption(&self, caption: Caption) {
        self.feed.caption(caption);
    }

    /// Puts a message on every page that stays there, where a caption would fade, and that a
    /// page which connects later is shown as well. It replaces the standing message before it,
    /// and `None` takes it away.
    pub fn standing(&self, text: Option<String>) {
        self.feed.standing(text);
    }

    /// How large the stage is that surfaces are placed in. `None` until a page has said.
    ///
    /// With several pages connected this is the size of whichever reported last, on connecting
    /// or on being resized, or was last pointed at. A page that leaves takes its report with it,
    /// and the latest of the others' counts again. Once no page that reported is connected, the
    /// size stays what it last was, since the screen that page was on is most likely still the
    /// screen.
    pub fn stage_size(&self) -> Option<StageSize> {
        lock(&self.pages).stage_size()
    }

    /// What is drawn on the stage now, as far as a page has said, and what a place on it stands
    /// for.
    ///
    /// With several pages connected this is the word of the page whose size
    /// [`stage_size`](Self::stage_size) gives, and it stays like that once the last page has
    /// gone. A surface has no elements in it from when its document is replaced until the page
    /// has said what the new one draws. One that is moved takes its elements with it.
    pub fn view(&self) -> View {
        lock(&self.pages).view()
    }

    /// Points out a part of a surface to the person on every connected page, on the model's
    /// behalf: `bounds` in shares of the stage, such as those of an
    /// [`Element`](crate::Element). It fades by itself.
    pub fn highlight(&self, surface: SurfaceId, bounds: Region) {
        self.feed.highlight(Speaker::Model, surface, bounds);
    }
}

#[derive(Clone)]
struct Page {
    feed: Arc<Feed>,
    input: Option<mpsc::Sender<PersonInput>>,
    pages: Arc<Mutex<Pages>>,
    stopped: watch::Receiver<bool>,
}

impl Page {
    /// Whether what the person does on the page now would have someone to read it.
    fn takes_input(&self) -> bool {
        self.input.as_ref().is_some_and(|input| !input.is_closed())
    }
}

/// Accepts connections until the server is told to stop, then gives those still busy
/// [`SHUTDOWN_GRACE`] and ends the rest. Every connection is a task of this one's, a page's
/// socket included, so none outlives it and all of them are waited for.
async fn serve(
    listener: TcpListener,
    router: Router,
    page: Page,
    mut sockets: mpsc::Receiver<WebSocket>,
) {
    let mut connections = JoinSet::new();
    let stop = until_stopped(page.stopped.clone());
    tokio::pin!(stop);
    let mut text_mode = page.input.is_some();
    loop {
        tokio::select! {
            () = &mut stop => break,
            () = until_no_one_reads(&page.input), if text_mode => {
                text_mode = false;
                page.feed.text_mode_ended();
            }
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => {
                    let stopped = page.stopped.clone();
                    connections.spawn(serve_connection(stream, router.clone(), stopped));
                }
                Err(error) if is_of_one_connection(&error) => {}
                Err(_) => tokio::time::sleep(ACCEPT_RETRY).await,
            },
            Some(socket) = sockets.recv() => {
                connections.spawn(connection(socket, page.clone()));
            }
            Some(_) = connections.join_next() => {}
        }
    }
    drop(listener);
    // A socket that was on its way here is closed like the others. One that arrives later
    // finds no one to take it and is dropped.
    sockets.close();
    while let Some(socket) = sockets.recv().await {
        connections.spawn(connection(socket, page.clone()));
    }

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

/// Answers the requests of one connection. A request that becomes a WebSocket leaves this task:
/// its socket goes to [`serve`], which gives it a task that watches for the stop itself.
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

fn router(sockets: mpsc::Sender<WebSocket>, bound: SocketAddr) -> Router {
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
        .with_state(sockets)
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
    State(sockets): State<mpsc::Sender<WebSocket>>,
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
        .on_upgrade(move |socket| async move {
            // An error means the server has stopped, and dropping the socket ends it.
            let _ = sockets.send(socket).await;
        })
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

/// What one page is still to be sent.
#[derive(Default)]
struct Outbox {
    /// The frames taken from the feed whose sending has not finished, oldest first. A frame
    /// stays at the front until it is sent, so one whose sending was broken off is sent again,
    /// and the protocol lets a page skip what it already has.
    unsent: VecDeque<Utf8Bytes>,
    /// Where the frames after those come from. `None` until the page has been greeted.
    live: Option<broadcast::Receiver<Utf8Bytes>>,
}

async fn connection(mut socket: WebSocket, page: Page) {
    let seat = Seat::take(&page.pages);
    let mut outbox = Outbox::default();
    let stopped = tokio::select! {
        () = mirror(&mut socket, &page, &seat, &mut outbox) => false,
        () = until_stopped(page.stopped.clone()) => true,
    };
    if stopped {
        // The stop can win over frames that were published before it. They are owed to the
        // page all the same, for as long as it takes them.
        let published = deliver_published(&mut socket, &page.feed, &mut outbox);
        let _ = tokio::time::timeout(DELIVERY_TIMEOUT, published).await;
        close(&mut socket, close_code::AWAY, "the shell is shutting down").await;
    }
}

/// Sends a page everything the feed holds for it, without waiting for more. Stops early when
/// the page is gone.
async fn deliver_published(socket: &mut WebSocket, feed: &Feed, outbox: &mut Outbox) {
    let Some(live) = &mut outbox.live else {
        return;
    };
    loop {
        if send_all(socket, &mut outbox.unsent).await.is_err() {
            return;
        }
        match live.try_recv() {
            Ok(frame) => outbox.unsent.push_back(frame),
            // The page fell too far behind to be sent what it missed, so it starts again from
            // a scene.
            Err(TryRecvError::Lagged(_)) => {
                let Subscription {
                    catch_up,
                    live: fresh,
                } = feed.subscribe();
                outbox.unsent = catch_up.into();
                *live = fresh;
            }
            Err(TryRecvError::Empty | TryRecvError::Closed) => return,
        }
    }
}

async fn send_all(
    socket: &mut WebSocket,
    unsent: &mut VecDeque<Utf8Bytes>,
) -> Result<(), axum::Error> {
    while let Some(frame) = unsent.front() {
        socket.send(Message::Text(frame.clone())).await?;
        unsent.pop_front();
    }
    Ok(())
}

/// Keeps one page on the current scene until it leaves or breaks the protocol.
async fn mirror(socket: &mut WebSocket, page: &Page, seat: &Seat, outbox: &mut Outbox) {
    let hello = encode(&ServerMessage::Hello {
        text_mode: page.takes_input(),
        max_message_bytes: MAX_CLIENT_MESSAGE_BYTES,
        max_stage_side: MAX_STAGE_SIDE,
    });
    if socket.send(Message::Text(hello)).await.is_err() {
        return;
    }

    // A line or a pointing the runtime has no room for yet. While one waits, nothing more is
    // read from the page, which holds its typing back but never its scene. The price is that a
    // page which leaves in that time is only noticed once there is something to send it.
    let mut waiting: Option<PersonInput> = None;

    loop {
        let Subscription { catch_up, live } = page.feed.subscribe();
        outbox.unsent = catch_up.into();
        let live = outbox.live.insert(live);
        if send_all(socket, &mut outbox.unsent).await.is_err() {
            return;
        }

        loop {
            tokio::select! {
                frame = live.recv() => match frame {
                    Ok(frame) => {
                        outbox.unsent.push_back(frame);
                        if send_all(socket, &mut outbox.unsent).await.is_err() {
                            return;
                        }
                    }
                    // The page fell too far behind to be sent what it missed.
                    Err(RecvError::Lagged(_)) => break,
                    Err(RecvError::Closed) => return,
                },
                room = room_for_input(&page.input), if waiting.is_some() => {
                    // No room to be had means the runtime has stopped listening.
                    if let (Some(room), Some(input)) = (room, waiting.take()) {
                        room.send(input);
                    }
                }
                message = socket.recv(), if waiting.is_none() => match message {
                    Some(Ok(Message::Text(text))) => match receive(page, seat, &text) {
                        Ok(unsent) => waiting = unsent,
                        Err(refusal) => {
                            close(socket, close_code::POLICY, &refusal).await;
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

/// Takes in one message from a page. Gives back what the runtime has no room for yet, and the
/// reason when the message is one to end the connection over.
fn receive(page: &Page, seat: &Seat, text: &str) -> Result<Option<PersonInput>, String> {
    let Ok(message) = serde_json::from_str::<ClientMessage>(text) else {
        return Err("not a message the shell knows".to_owned());
    };
    match message {
        ClientMessage::Text { line } => hand_over(page, || PersonInput::Line(line)),
        ClientMessage::Point(point) => {
            if !point.is_on_stage() {
                return Err("a point is a share of the stage, between 0 and 1 each way".to_owned());
            }
            hand_over(page, || {
                let pointing = seat.point(point);
                if let Some(found) = pointing.found.first().filter(|found| found.hit) {
                    let surface = found.surface.clone();
                    page.feed
                        .highlight(Speaker::User, surface, found.element.bounds);
                }
                PersonInput::Pointing(pointing)
            })
        }
        ClientMessage::Stage(size) => {
            if size.width == 0 || size.height == 0 {
                return Err("a stage is at least a pixel each way".to_owned());
            }
            if size.width > MAX_STAGE_SIDE || size.height > MAX_STAGE_SIDE {
                return Err(format!(
                    "a stage is at most {MAX_STAGE_SIDE} pixels each way"
                ));
            }
            seat.report_stage(size);
            Ok(None)
        }
        ClientMessage::Elements {
            epoch,
            revision,
            surface,
            elements,
        } => {
            seat.report_elements(&epoch, revision, surface, elements);
            Ok(None)
        }
    }
}

/// Passes on what the person did, or gives it back when the runtime has no room for it yet.
fn hand_over(
    page: &Page,
    input: impl FnOnce() -> PersonInput,
) -> Result<Option<PersonInput>, String> {
    let Some(runtime) = &page.input else {
        return Err("text mode is off".to_owned());
    };
    match runtime.try_send(input()) {
        Ok(()) => Ok(None),
        Err(TrySendError::Full(input)) => Ok(Some(input)),
        // The runtime dropped its receiver, which ends text mode. This was sent before its page
        // could know. The page stays connected so that it keeps mirroring the scene.
        Err(TrySendError::Closed(_)) => Ok(None),
    }
}

/// Waits until the runtime can take one more line or pointing. `None` when it never will.
async fn room_for_input(
    input: &Option<mpsc::Sender<PersonInput>>,
) -> Option<mpsc::Permit<'_, PersonInput>> {
    input.as_ref()?.reserve().await.ok()
}

async fn close(socket: &mut WebSocket, code: u16, reason: &str) {
    let frame = CloseFrame {
        code,
        reason: reason.into(),
    };
    // Best effort: the page may already be gone, and one that has stopped reading must not hold
    // up a shutdown.
    let _ = tokio::time::timeout(CLOSE_TIMEOUT, socket.send(Message::Close(Some(frame)))).await;
}

/// Waits until the receiver of what the person does is dropped or closed. Never returns when
/// text mode was off from the start.
async fn until_no_one_reads(input: &Option<mpsc::Sender<PersonInput>>) {
    match input {
        Some(input) => input.closed().await,
        None => std::future::pending().await,
    }
}

async fn until_stopped(mut stopped: watch::Receiver<bool>) {
    // An error means the `Shell` is gone, which stops the server as well.
    let _ = stopped.wait_for(|stopped| *stopped).await;
}
