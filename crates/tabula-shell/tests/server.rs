use std::net::SocketAddr;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use tabula_scene::{
    Content, Op, OpError, Patch, PatchError, Placement, Region, Revision, Scene, Surface, SurfaceId,
};
use tabula_shell::{
    Alike, Caption, ClientMessage, Color, Element, ElementKind, PersonInput, Point, Pointing,
    ServerMessage, Shell, ShellConfig, ShellHandle, Speaker, StageSize,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::{Error as SocketError, Message};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};

const PATIENCE: Duration = Duration::from_secs(5);

fn id(name: &str) -> SurfaceId {
    SurfaceId::new(name).unwrap()
}

fn surface(name: &str, html: &str, streaming: bool) -> Surface {
    Surface {
        id: id(name),
        title: name.to_owned(),
        content: Content::Web {
            html: html.to_owned(),
            streaming,
        },
        placement: Placement::Fullscreen,
    }
}

/// A surface whose document is complete.
fn web_surface(name: &str, html: &str) -> Surface {
    surface(name, html, false)
}

/// A surface whose document is still being written.
fn streaming_surface(name: &str, html: &str) -> Surface {
    surface(name, html, true)
}

fn append(name: &str, chunk: &str) -> Op {
    Op::AppendHtml {
        id: id(name),
        chunk: chunk.to_owned(),
    }
}

fn line(typed: &str) -> PersonInput {
    PersonInput::Line(typed.to_owned())
}

async fn shell(text_mode: bool) -> Shell {
    let any_port = SocketAddr::from(([127, 0, 0, 1], 0));
    Shell::bind(any_port, ShellConfig { text_mode })
        .await
        .unwrap()
}

/// Stands in for the runtime: owns the scene and reports every patch to the shell.
struct Runtime {
    scene: Scene,
    shell: ShellHandle,
}

impl Runtime {
    fn new(shell: &Shell) -> Self {
        Self {
            scene: Scene::default(),
            shell: shell.handle.clone(),
        }
    }

    fn apply(&mut self, ops: Vec<Op>) {
        let ops = self.apply_unreported(ops);
        self.shell.applied(&ops, &self.scene);
    }

    fn apply_unreported(&mut self, ops: Vec<Op>) -> Vec<Op> {
        let patch = Patch {
            base: self.scene.revision(),
            ops,
        };
        self.scene.apply(&patch).unwrap();
        patch.ops
    }
}

/// Stands in for the page: follows the protocol and keeps the scene it is told about.
struct Page {
    socket: WebSocketStream<MaybeTlsStream<TcpStream>>,
    text_mode: bool,
    max_message_bytes: usize,
    max_stage_side: u32,
    /// The epoch of `scene`. Empty until the first scene, which no server's epoch is.
    epoch: String,
    scene: Scene,
    scenes_received: usize,
    /// How many of the scenes received replaced what the page held.
    scenes_taken: usize,
    captions: Vec<Caption>,
    /// Every standing message the page was sent, the last being the one it shows.
    standing: Vec<Option<String>>,
    /// Who pointed at which part of which surface, each time the page was sent a highlight.
    highlights: Vec<(Speaker, SurfaceId, Region)>,
    /// How many scenes the page had received each time it was told, after its greeting, that
    /// text mode had ended.
    told_text_mode_ended: Vec<usize>,
}

impl Page {
    /// Connects and reads as far as the first scene.
    async fn connect(addr: SocketAddr) -> Self {
        let (socket, text_mode, max_message_bytes, max_stage_side) = open(addr).await;
        let mut page = Self {
            socket,
            text_mode,
            max_message_bytes,
            max_stage_side,
            epoch: String::new(),
            scene: Scene::default(),
            scenes_received: 0,
            scenes_taken: 0,
            captions: Vec::new(),
            standing: Vec::new(),
            highlights: Vec::new(),
            told_text_mode_ended: Vec::new(),
        };
        page.step().await;
        assert_eq!(
            page.scenes_received, 1,
            "the second message must be the scene"
        );
        page
    }

    /// Connects again as a page does that lost its connection: it still holds its scene.
    async fn reconnect(&mut self, addr: SocketAddr) {
        (
            self.socket,
            self.text_mode,
            self.max_message_bytes,
            self.max_stage_side,
        ) = open(addr).await;
    }

    /// Takes in one message. Ops that do not follow the page's scene fail the test, as they
    /// would make a real page render a wrong scene.
    async fn step(&mut self) {
        let message = read(&mut self.socket).await;
        self.take(message);
    }

    fn take(&mut self, message: ServerMessage<'static>) {
        match message {
            ServerMessage::Hello { .. } => panic!("hello is sent once"),
            ServerMessage::Scene { epoch, scene } => {
                self.scenes_received += 1;
                if epoch != self.epoch || scene.revision() > self.scene.revision() {
                    self.epoch = epoch.into_owned();
                    self.scene = scene.into_owned();
                    self.scenes_taken += 1;
                }
            }
            ServerMessage::Ops { revision, ops } => {
                if revision <= self.scene.revision() {
                    return;
                }
                let patch = Patch {
                    base: self.scene.revision(),
                    ops: ops.into_owned(),
                };
                assert_eq!(self.scene.apply(&patch), Ok(revision));
            }
            ServerMessage::Caption(caption) => self.captions.push(caption),
            ServerMessage::Standing { text } => self.standing.push(text),
            ServerMessage::Highlight {
                by,
                surface,
                bounds,
            } => self.highlights.push((by, surface, bounds)),
            ServerMessage::TextModeEnded {} => {
                self.text_mode = false;
                self.told_text_mode_ended.push(self.scenes_received);
            }
        }
    }

    /// Takes messages in until `met` holds for what the page has been sent.
    async fn until(&mut self, met: impl Fn(&Self) -> bool) {
        while !met(self) {
            self.step().await;
        }
    }

    async fn reach(&mut self, revision: Revision) {
        while self.scene.revision() != revision {
            self.step().await;
        }
    }

    async fn send(&mut self, json: &str) {
        self.socket.send(Message::text(json)).await.unwrap();
    }

    /// Waits for the server to end the connection, with or without a close frame.
    async fn ended(&mut self) {
        loop {
            let message = timeout(PATIENCE, self.socket.next())
                .await
                .expect("the server should end the connection");
            if matches!(message, None | Some(Err(_) | Ok(Message::Close(_)))) {
                return;
            }
        }
    }

    /// Takes in everything the server still sends, up to the close frame it ends the
    /// connection with.
    async fn follow_to_the_close(&mut self) -> CloseCode {
        loop {
            let message = timeout(PATIENCE, self.socket.next())
                .await
                .expect("the server should close the connection")
                .expect("the server should send a close frame")
                .unwrap();
            match message {
                Message::Close(frame) => {
                    return frame.expect("the close frame should say why").code;
                }
                message => self.take(serde_json::from_str(message.to_text().unwrap()).unwrap()),
            }
        }
    }

    /// The close frame the server ends the connection with.
    async fn closed(&mut self) -> (CloseCode, String) {
        loop {
            let message = timeout(PATIENCE, self.socket.next())
                .await
                .expect("the server should close the connection")
                .expect("the server should send a close frame")
                .unwrap();
            if let Message::Close(frame) = message {
                let frame = frame.expect("the close frame should say why");
                return (frame.code, frame.reason.to_string());
            }
        }
    }
}

/// Opens a socket and reads the greeting: whether text mode is on, the largest message the
/// server takes, and the longest side of a stage it believes.
async fn open(addr: SocketAddr) -> (WebSocketStream<MaybeTlsStream<TcpStream>>, bool, usize, u32) {
    let (mut socket, _) = connect_async(format!("ws://{addr}/ws")).await.unwrap();
    let ServerMessage::Hello {
        text_mode,
        max_message_bytes,
        max_stage_side,
    } = read(&mut socket).await
    else {
        panic!("the first message must be hello");
    };
    (socket, text_mode, max_message_bytes, max_stage_side)
}

async fn read(socket: &mut WebSocketStream<MaybeTlsStream<TcpStream>>) -> ServerMessage<'static> {
    let message = timeout(PATIENCE, socket.next())
        .await
        .expect("the server should send a message")
        .expect("the connection should stay open")
        .unwrap();
    serde_json::from_str(message.to_text().unwrap()).unwrap()
}

/// The status line, headers and body of a plain HTTP response.
async fn get(addr: SocketAddr, path: &str) -> (String, String, String) {
    request(addr, path, &format!("Host: {addr}\r\n")).await
}

/// The status line of the response to a request that names the server as `host`.
async fn status_as(addr: SocketAddr, host: &str, path: &str) -> String {
    request(addr, path, &format!("Host: {host}\r\n")).await.0
}

/// The status line of the response to a request that a browser sends to fill a frame, on behalf
/// of a document that is `site` to the server.
async fn status_for_a_frame(addr: SocketAddr, path: &str, site: &str) -> String {
    let headers = format!("Host: {addr}\r\nSec-Fetch-Dest: iframe\r\nSec-Fetch-Site: {site}\r\n");
    request(addr, path, &headers).await.0
}

/// Sends a request to `addr` with `headers` as its header lines, `Host` among them or not.
async fn request(addr: SocketAddr, path: &str, headers: &str) -> (String, String, String) {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let request = format!("GET {path} HTTP/1.1\r\n{headers}Connection: close\r\n\r\n");
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut response = String::new();
    timeout(PATIENCE, stream.read_to_string(&mut response))
        .await
        .unwrap()
        .unwrap();
    let (head, body) = response.split_once("\r\n\r\n").unwrap();
    let (status, headers) = head.split_once("\r\n").unwrap();
    (
        status.to_owned(),
        headers.to_ascii_lowercase(),
        body.to_owned(),
    )
}

async fn handshake_status(addr: SocketAddr, origin: &str) -> Result<(), u16> {
    handshake_status_as(addr, &addr.to_string(), origin).await
}

/// Opens a socket to `addr` the way a browser would for a page it loaded from `host`.
async fn handshake_status_as(addr: SocketAddr, host: &str, origin: &str) -> Result<(), u16> {
    let mut request = format!("ws://{addr}/ws").into_client_request().unwrap();
    let headers = request.headers_mut();
    headers.insert("host", host.parse().unwrap());
    headers.insert("origin", origin.parse().unwrap());
    match connect_async(request).await {
        Ok(_) => Ok(()),
        Err(SocketError::Http(response)) => Err(response.status().as_u16()),
        Err(other) => panic!("unexpected handshake failure: {other}"),
    }
}

#[tokio::test]
async fn a_page_that_connects_is_brought_to_the_current_scene() {
    let shell = shell(true).await;
    let mut runtime = Runtime::new(&shell);
    runtime.apply(vec![Op::Open {
        surface: web_surface("timer", "<h1>05:00</h1>"),
    }]);
    runtime.apply(vec![Op::Focus {
        id: Some(id("timer")),
    }]);

    let mut page = Page::connect(shell.local_addr()).await;
    assert!(page.text_mode);
    page.reach(runtime.scene.revision()).await;
    assert_eq!(page.scene, runtime.scene);
}

#[tokio::test]
async fn a_scene_set_whole_is_the_first_scene_a_page_sees() {
    let shell = shell(false).await;
    let mut runtime = Runtime::new(&shell);
    runtime.apply_unreported(vec![Op::Open {
        surface: web_surface("notes", "<p>restored</p>"),
    }]);
    shell.handle.set_scene(&runtime.scene);

    let page = Page::connect(shell.local_addr()).await;
    assert_eq!(page.scene, runtime.scene);
}

#[tokio::test]
async fn ops_reach_every_connected_page_without_the_scene_being_resent() {
    let shell = shell(false).await;
    let mut runtime = Runtime::new(&shell);
    let mut first = Page::connect(shell.local_addr()).await;
    let mut second = Page::connect(shell.local_addr()).await;

    runtime.apply(vec![Op::Open {
        surface: streaming_surface("notes", ""),
    }]);
    for chunk in ["<h1>Tea", "</h1><p>Boil", " the water.</p>"] {
        runtime.apply(vec![append("notes", chunk)]);
    }
    runtime.apply(vec![
        Op::FinishHtml { id: id("notes") },
        Op::Place {
            id: id("notes"),
            placement: Placement::Region(Region::new(0.5, 0.0, 0.5, 1.0).unwrap()),
        },
        Op::SetTitle {
            id: id("notes"),
            title: "Tea".to_owned(),
        },
    ]);

    for page in [&mut first, &mut second] {
        page.reach(runtime.scene.revision()).await;
        assert_eq!(page.scene, runtime.scene);
        assert_eq!(page.scenes_received, 1);
    }
    assert_eq!(
        runtime.scene.surface(&id("notes")).unwrap().content,
        web_surface("notes", "<h1>Tea</h1><p>Boil the water.</p>").content
    );
}

#[tokio::test]
async fn a_page_that_connects_mid_stream_starts_from_the_unfinished_document() {
    let shell = shell(false).await;
    let mut runtime = Runtime::new(&shell);
    runtime.apply_unreported(vec![
        Op::Open {
            surface: streaming_surface("notes", ""),
        },
        append("notes", "<h1>Tea</h1><p>Boil"),
    ]);
    shell.handle.set_scene(&runtime.scene);

    let mut page = Page::connect(shell.local_addr()).await;
    assert_eq!(
        page.scene.surface(&id("notes")),
        Some(&streaming_surface("notes", "<h1>Tea</h1><p>Boil"))
    );

    runtime.apply(vec![append("notes", " the water.</p>")]);
    runtime.apply(vec![Op::FinishHtml { id: id("notes") }]);
    page.reach(runtime.scene.revision()).await;
    assert_eq!(page.scene, runtime.scene);
    assert_eq!(
        page.scene.surface(&id("notes")),
        Some(&web_surface("notes", "<h1>Tea</h1><p>Boil the water.</p>"))
    );
    assert_eq!(page.scenes_received, 1);
}

#[tokio::test]
async fn html_the_scene_refuses_never_reaches_a_page() {
    let shell = shell(false).await;
    let mut runtime = Runtime::new(&shell);
    let mut page = Page::connect(shell.local_addr()).await;

    runtime.apply(vec![
        Op::Open {
            surface: streaming_surface("notes", "<p>one</p>"),
        },
        Op::FinishHtml { id: id("notes") },
    ]);
    let late = Patch {
        base: runtime.scene.revision(),
        ops: vec![append("notes", "<p>two</p>")],
    };
    assert_eq!(
        runtime.scene.apply(&late),
        Err(PatchError::Op {
            index: 0,
            error: OpError::NotStreaming(id("notes")),
        })
    );
    runtime.apply(vec![Op::SetTitle {
        id: id("notes"),
        title: "Notes".to_owned(),
    }]);

    page.reach(runtime.scene.revision()).await;
    assert_eq!(page.scene, runtime.scene);
    assert_eq!(
        page.scene.surface(&id("notes")).unwrap().content,
        web_surface("notes", "<p>one</p>").content
    );
}

#[tokio::test]
async fn a_page_that_reconnects_gets_the_latest_scene() {
    let shell = shell(false).await;
    let mut runtime = Runtime::new(&shell);

    let mut page = Page::connect(shell.local_addr()).await;
    runtime.apply(vec![Op::Open {
        surface: streaming_surface("notes", "<p>one</p>"),
    }]);
    page.reach(runtime.scene.revision()).await;
    drop(page);

    runtime.apply(vec![append("notes", "<p>two</p>")]);
    runtime.apply(vec![Op::Open {
        surface: web_surface("timer", "<h1>05:00</h1>"),
    }]);

    let mut page = Page::connect(shell.local_addr()).await;
    page.reach(runtime.scene.revision()).await;
    assert_eq!(page.scene, runtime.scene);
}

#[tokio::test]
async fn a_page_that_reconnects_can_tell_that_it_already_has_the_scene() {
    let shell = shell(false).await;
    let mut runtime = Runtime::new(&shell);
    let mut page = Page::connect(shell.local_addr()).await;

    runtime.apply(vec![Op::Open {
        surface: streaming_surface("notes", "<p>one</p>"),
    }]);
    for _ in 0..20 {
        runtime.apply(vec![append("notes", "<p>more</p>")]);
    }
    page.reach(runtime.scene.revision()).await;
    let epoch = page.epoch.clone();

    // The catch-up is an older scene and every op since, all of which the page has applied.
    page.reconnect(shell.local_addr()).await;
    runtime.apply(vec![Op::FinishHtml { id: id("notes") }]);
    page.reach(runtime.scene.revision()).await;
    assert_eq!(page.scene, runtime.scene);
    assert_eq!(page.epoch, epoch);
    assert_eq!(page.scenes_received, 2);
    assert_eq!(
        page.scenes_taken, 1,
        "the scene sent on reconnecting was one the page already had"
    );

    // The same once the document is complete and nothing more is happening.
    page.reconnect(shell.local_addr()).await;
    runtime.apply(vec![Op::Focus {
        id: Some(id("notes")),
    }]);
    page.reach(runtime.scene.revision()).await;
    assert_eq!(page.scene, runtime.scene);
    assert_eq!((page.scenes_received, page.scenes_taken), (3, 1));
}

#[tokio::test]
async fn a_scene_set_whole_starts_an_epoch_and_is_taken_at_any_revision() {
    let shell = shell(false).await;
    let mut runtime = Runtime::new(&shell);
    let mut page = Page::connect(shell.local_addr()).await;

    for title in ["one", "two", "three"] {
        runtime.apply(vec![Op::Open {
            surface: web_surface(title, "<p>before</p>"),
        }]);
    }
    page.reach(runtime.scene.revision()).await;
    let before = page.epoch.clone();

    // A scene restored from elsewhere, at a revision the page is already past.
    let mut restored = Runtime::new(&shell);
    restored.apply_unreported(vec![Op::Open {
        surface: web_surface("notes", "<p>restored</p>"),
    }]);
    assert!(restored.scene.revision() < page.scene.revision());
    shell.handle.set_scene(&restored.scene);

    page.step().await;
    assert_eq!(page.scene, restored.scene);
    assert_ne!(page.epoch, before);
    assert_eq!(page.scenes_taken, 2);

    // A page that was away while it happened is told the same on its return.
    let mut returning = Page::connect(shell.local_addr()).await;
    assert_eq!(returning.epoch, page.epoch);
    restored.apply(vec![Op::Raise { id: id("notes") }]);
    returning.reach(restored.scene.revision()).await;
    assert_eq!(returning.scene, restored.scene);
}

#[tokio::test]
async fn two_servers_never_share_an_epoch() {
    let first = Page::connect(shell(false).await.local_addr()).await;
    let second = Page::connect(shell(false).await.local_addr()).await;
    assert!(!first.epoch.is_empty());
    assert_ne!(first.epoch, second.epoch);
    assert_eq!(first.scene.revision(), second.scene.revision());
}

#[tokio::test]
async fn a_long_stream_is_folded_into_the_scene_a_new_page_starts_from() {
    let shell = shell(false).await;
    let mut runtime = Runtime::new(&shell);
    runtime.apply(vec![Op::Open {
        surface: streaming_surface("notes", ""),
    }]);
    let chunk = "<p>".to_owned() + &"steep ".repeat(160) + "</p>";
    for _ in 0..300 {
        runtime.apply(vec![append("notes", &chunk)]);
    }

    let mut page = Page::connect(shell.local_addr()).await;
    let started_at = page.scene.revision();
    assert!(
        started_at > Revision(100),
        "a new page should not replay the whole stream, but it started at revision {started_at}"
    );
    let Content::Web { html, streaming } = &page.scene.surface(&id("notes")).unwrap().content
    else {
        panic!("notes is a web surface");
    };
    assert!(*streaming, "the document is not finished yet");
    assert!(html.starts_with(&chunk));

    runtime.apply(vec![Op::FinishHtml { id: id("notes") }]);
    page.reach(runtime.scene.revision()).await;
    assert_eq!(page.scene, runtime.scene);
    assert_eq!(
        page.scene.surface(&id("notes")),
        Some(&web_surface("notes", &chunk.repeat(300)))
    );
}

#[tokio::test]
async fn a_page_that_falls_behind_is_started_again_from_a_scene() {
    let shell = shell(false).await;
    let mut runtime = Runtime::new(&shell);
    let mut page = Page::connect(shell.local_addr()).await;

    runtime.apply(vec![Op::Open {
        surface: streaming_surface("notes", ""),
    }]);
    // Nothing yields here, so the page's connection cannot drain any of these as they are
    // published, and there are more than it is allowed to fall behind by.
    for _ in 0..3000 {
        runtime.apply(vec![append("notes", "<i>.</i>")]);
    }

    let epoch = page.epoch.clone();
    page.reach(runtime.scene.revision()).await;
    assert_eq!(page.scene, runtime.scene);
    assert_eq!(page.scenes_received, 2);
    assert_eq!(page.epoch, epoch, "falling behind is not a new epoch");
}

#[tokio::test]
async fn a_scene_the_ops_do_not_lead_to_is_sent_whole() {
    let shell = shell(false).await;
    let mut runtime = Runtime::new(&shell);
    let mut page = Page::connect(shell.local_addr()).await;
    let epoch = page.epoch.clone();

    runtime.apply_unreported(vec![Op::Open {
        surface: web_surface("notes", "<p>missed</p>"),
    }]);
    runtime.apply(vec![Op::Raise { id: id("notes") }]);

    page.reach(runtime.scene.revision()).await;
    assert_eq!(page.scene, runtime.scene);
    assert_eq!(page.scenes_received, 2);
    assert_ne!(page.epoch, epoch);
}

#[tokio::test]
async fn captions_reach_every_connected_page() {
    let shell = shell(false).await;
    let mut first = Page::connect(shell.local_addr()).await;
    let mut second = Page::connect(shell.local_addr()).await;

    let captions = [
        Caption {
            speaker: Speaker::User,
            text: "set a".to_owned(),
            is_final: false,
        },
        Caption {
            speaker: Speaker::User,
            text: "set a timer".to_owned(),
            is_final: true,
        },
        Caption {
            speaker: Speaker::Model,
            text: "Done.".to_owned(),
            is_final: true,
        },
    ];
    for caption in &captions {
        shell.handle.caption(caption.clone());
    }

    for page in [&mut first, &mut second] {
        while page.captions.len() < captions.len() {
            page.step().await;
        }
        assert_eq!(page.captions, captions);
    }
}

fn standing(text: &str) -> Option<String> {
    Some(text.to_owned())
}

#[tokio::test]
async fn a_standing_message_reaches_every_page_and_those_that_connect_later() {
    let shell = shell(false).await;
    let mut runtime = Runtime::new(&shell);
    let mut early = Page::connect(shell.local_addr()).await;

    shell.handle.standing(standing("Nobody is listening."));
    runtime.apply(vec![Op::Open {
        surface: web_surface("notes", "<p>after the message</p>"),
    }]);
    early.reach(runtime.scene.revision()).await;
    assert_eq!(early.standing, [standing("Nobody is listening.")]);

    // A page that was not there when it was said is shown it all the same.
    let mut late = Page::connect(shell.local_addr()).await;
    late.until(|page| !page.standing.is_empty()).await;
    assert_eq!(late.standing, [standing("Nobody is listening.")]);
    assert_eq!(late.scene, runtime.scene);

    // The next one replaces it, and none at all takes it away, for later pages as well.
    shell.handle.standing(standing("Still nobody."));
    shell.handle.standing(None);
    for page in [&mut early, &mut late] {
        page.until(|page| page.standing.last() == Some(&None)).await;
    }
    assert_eq!(
        early.standing,
        [
            standing("Nobody is listening."),
            standing("Still nobody."),
            None
        ]
    );
    let mut later = Page::connect(shell.local_addr()).await;
    later.until(|page| !page.standing.is_empty()).await;
    assert_eq!(later.standing, [None]);
}

#[tokio::test]
async fn a_page_that_falls_behind_is_sent_the_standing_message_again() {
    let shell = shell(false).await;
    let mut runtime = Runtime::new(&shell);
    let mut page = Page::connect(shell.local_addr()).await;

    runtime.apply(vec![Op::Open {
        surface: streaming_surface("notes", ""),
    }]);
    shell.handle.standing(standing("Nobody is listening."));
    // Nothing yields here, so the message is among what the page's connection misses.
    for _ in 0..3000 {
        runtime.apply(vec![append("notes", "<i>.</i>")]);
    }

    page.reach(runtime.scene.revision()).await;
    page.until(|page| !page.standing.is_empty()).await;
    assert_eq!(page.scenes_received, 2, "the page was started again");
    assert_eq!(page.standing, [standing("Nobody is listening.")]);
}

#[tokio::test]
async fn text_mode_ends_on_every_page_once_no_one_reads_the_lines() {
    let mut shell = shell(true).await;
    let lines = shell.input.take().unwrap();
    let mut page = Page::connect(shell.local_addr()).await;
    assert!(page.text_mode);

    drop(lines);

    page.until(|page| !page.text_mode).await;
    let late = Page::connect(shell.local_addr()).await;
    assert!(
        !late.text_mode,
        "a page that connects now is not offered an input"
    );

    // A line that was on its way when text mode ended costs the page nothing.
    page.send(r#"{"type":"text","line":"anyone there?"}"#).await;
    let last_words = Caption {
        speaker: Speaker::Model,
        text: "No one.".to_owned(),
        is_final: true,
    };
    shell.handle.caption(last_words.clone());
    page.until(|page| !page.captions.is_empty()).await;
    assert_eq!(page.captions, [last_words]);
}

#[tokio::test]
async fn a_page_that_falls_behind_still_learns_that_text_mode_ended() {
    let mut shell = shell(true).await;
    let lines = shell.input.take().unwrap();
    let mut runtime = Runtime::new(&shell);
    let mut page = Page::connect(shell.local_addr()).await;
    runtime.apply(vec![Op::Open {
        surface: streaming_surface("notes", ""),
    }]);
    page.reach(runtime.scene.revision()).await;

    // The server tells its pages on a task of its own. Once another page has been told, it
    // has done so.
    let mut witness = Page::connect(shell.local_addr()).await;
    drop(lines);
    witness.until(|page| !page.text_mode).await;
    // Nothing yields here, so the page's connection falls behind and is started again.
    for _ in 0..3000 {
        runtime.apply(vec![append("notes", "<i>.</i>")]);
    }

    page.reach(runtime.scene.revision()).await;
    page.until(|page| page.told_text_mode_ended.contains(&2))
        .await;
    assert!(!page.text_mode);
}

/// Waits until the shell takes the stage to be of `size`.
async fn stage_becomes(shell: &Shell, size: StageSize) {
    let reported = async {
        while shell.handle.stage_size() != Some(size) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    timeout(PATIENCE, reported).await.unwrap_or_else(|_| {
        panic!(
            "the stage never became {size:?}, it is {:?}",
            shell.handle.stage_size()
        )
    });
}

const TELEVISION: StageSize = StageSize {
    width: 1920,
    height: 1080,
};
const WINDOW: StageSize = StageSize {
    width: 1280,
    height: 633,
};

#[tokio::test]
async fn the_stage_is_as_large_as_the_latest_report_of_a_page_that_is_still_connected() {
    let shell = shell(false).await;
    let addr = shell.local_addr();
    assert_eq!(shell.handle.stage_size(), None);

    // A page says how large its stage is whether or not text mode is on.
    let mut television = Page::connect(addr).await;
    television
        .send(r#"{"type":"stage","width":1920,"height":1080}"#)
        .await;
    stage_becomes(&shell, TELEVISION).await;

    // With several pages, the one that said last is believed.
    let mut window = Page::connect(addr).await;
    window
        .send(r#"{"type":"stage","width":1280,"height":633}"#)
        .await;
    stage_becomes(&shell, WINDOW).await;

    // A page that is resized has said last again.
    television
        .send(r#"{"type":"stage","width":1920,"height":1000}"#)
        .await;
    let shorter = StageSize {
        width: 1920,
        height: 1000,
    };
    stage_becomes(&shell, shorter).await;
    window
        .send(r#"{"type":"stage","width":1280,"height":633}"#)
        .await;
    stage_becomes(&shell, WINDOW).await;

    // The window leaves, and takes its report with it: the television is still the screen.
    window.socket.close(None).await.unwrap();
    window.ended().await;
    stage_becomes(&shell, shorter).await;

    // Once no page is connected, the stage stays what it last was.
    television.socket.close(None).await.unwrap();
    television.ended().await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(shell.handle.stage_size(), Some(shorter));
}

#[tokio::test]
async fn a_stage_of_no_size_or_of_no_screens_size_is_refused() {
    let refusals = [
        (
            r#"{"type":"stage","width":1920,"height":0}"#,
            "a stage is at least a pixel each way",
        ),
        (
            r#"{"type":"stage","width":0,"height":1080}"#,
            "a stage is at least a pixel each way",
        ),
        (
            r#"{"type":"stage","width":4294967295,"height":1}"#,
            "a stage is at most 32768 pixels each way",
        ),
        (
            r#"{"type":"stage","width":1920,"height":32769}"#,
            "a stage is at most 32768 pixels each way",
        ),
    ];
    for (report, refusal) in refusals {
        let shell = shell(false).await;
        let addr = shell.local_addr();
        let mut television = Page::connect(addr).await;
        television
            .send(r#"{"type":"stage","width":1920,"height":1080}"#)
            .await;
        stage_becomes(&shell, TELEVISION).await;

        let mut other = Page::connect(addr).await;
        other.send(report).await;

        assert_eq!(
            other.closed().await,
            (CloseCode::Policy, refusal.to_owned()),
            "{report}"
        );
        assert_eq!(shell.handle.stage_size(), Some(TELEVISION), "{report}");
    }

    // The longest side the greeting names is believed, and a pixel more is refused by that
    // number, so a page that keeps to its greeting is never turned away.
    let shell = shell(false).await;
    let mut wall = Page::connect(shell.local_addr()).await;
    let longest = wall.max_stage_side;
    assert_eq!(longest, 32768);
    wall.send(&format!(
        r#"{{"type":"stage","width":{longest},"height":{longest}}}"#
    ))
    .await;
    let largest = StageSize {
        width: longest,
        height: longest,
    };
    stage_becomes(&shell, largest).await;
    wall.send(&format!(
        r#"{{"type":"stage","width":{},"height":1080}}"#,
        longest + 1
    ))
    .await;
    assert_eq!(
        wall.closed().await,
        (
            CloseCode::Policy,
            format!("a stage is at most {longest} pixels each way")
        )
    );
}

fn region(x: f64, y: f64, w: f64, h: f64) -> Region {
    Region::new(x, y, w, h).unwrap()
}

fn element(id: u64, label: &str, bounds: Region) -> Element {
    Element {
        alike: None,
        id,
        kind: ElementKind::ListItem,
        label: label.to_owned(),
        color: None,
        bounds,
    }
}

/// What a page says is drawn on `surface` in the scene it holds.
fn drawn(page: &Page, surface: &str, elements: Vec<Element>) -> String {
    serde_json::to_string(&ClientMessage::Elements {
        epoch: page.epoch.clone(),
        revision: page.scene.revision(),
        surface: id(surface),
        elements,
    })
    .unwrap()
}

/// The labels the shell has for what is on `surface`, or `None` while it knows of nothing.
fn labels(shell: &Shell, surface: &str) -> Option<Vec<String>> {
    let view = shell.handle.view();
    let elements = view.surface(&id(surface))?.elements.as_ref()?;
    Some(
        elements
            .iter()
            .map(|element| element.label.clone())
            .collect(),
    )
}

/// Waits until the shell has exactly `wanted` for the labels of what is on `surface`.
async fn labels_become(shell: &Shell, surface: &str, wanted: Option<&[&str]>) {
    let wanted = wanted.map(|labels| labels.iter().map(|label| (*label).to_owned()).collect());
    let known = async {
        while labels(shell, surface) != wanted {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    };
    timeout(PATIENCE, known).await.unwrap_or_else(|_| {
        panic!(
            "the elements never became {wanted:?}, they are {:?}",
            labels(shell, surface)
        )
    });
}

/// Waits until the shell has taken in everything `page` has sent: whatever a page says is taken
/// in the order it was said, and a line comes out where it can be seen.
async fn all_taken_in(page: &mut Page, input: &mut tokio::sync::mpsc::Receiver<PersonInput>) {
    page.send(r#"{"type":"text","line":"that is all"}"#).await;
    assert_eq!(
        timeout(PATIENCE, input.recv()).await.unwrap(),
        Some(line("that is all"))
    );
}

/// A page that has said how large its stage is and shows the runtime's scene.
async fn page_of(shell: &Shell, runtime: &Runtime, width: u32, height: u32) -> Page {
    let mut page = Page::connect(shell.local_addr()).await;
    page.reach(runtime.scene.revision()).await;
    page.send(&format!(
        r#"{{"type":"stage","width":{width},"height":{height}}}"#
    ))
    .await;
    stage_becomes(shell, StageSize { width, height }).await;
    page
}

#[tokio::test]
async fn a_page_says_what_is_drawn_and_is_held_to_the_limits_of_a_report() {
    let shell = shell(true).await;
    let mut runtime = Runtime::new(&shell);
    let right_half = Placement::Region(region(0.5, 0.0, 0.5, 1.0));
    runtime.apply(vec![
        Op::Open {
            surface: web_surface("notes", "<li>one</li>"),
        },
        Op::Place {
            id: id("notes"),
            placement: right_half,
        },
    ]);
    let mut page = page_of(&shell, &runtime, 1920, 1080).await;
    assert_eq!(
        labels(&shell, "notes"),
        None,
        "nothing is known before a report"
    );

    let red = Element {
        color: Some(Color::Red),
        alike: Some(Alike { nth: 2, of: 5 }),
        ..element(7, "  one\n\u{7}two ", region(0.6, 0.1, 0.2, 0.1))
    };
    let report = drawn(
        &page,
        "notes",
        vec![
            red,
            element(7, "the same number again", region(0.6, 0.3, 0.2, 0.1)),
            Element {
                alike: Some(Alike { nth: 6, of: 5 }),
                ..element(8, "half outside", region(0.4, 0.4, 0.2, 0.1))
            },
            element(9, "all outside", region(0.1, 0.5, 0.2, 0.1)),
            element(10, &"x".repeat(500), region(0.6, 0.6, 0.2, 0.1)),
        ],
    );
    page.send(&report).await;
    let long = format!("{}…", "x".repeat(79));
    labels_become(&shell, "notes", Some(&["one two", "half outside", &long])).await;

    let view = shell.handle.view();
    let known = view
        .surface(&id("notes"))
        .unwrap()
        .elements
        .clone()
        .unwrap();
    assert_eq!(known[0].color, Some(Color::Red));
    assert_eq!(known[0].alike, Some(Alike { nth: 2, of: 5 }));
    assert_eq!(known[1].alike, None, "there is no sixth of five");
    let kept = known[1].bounds;
    assert!(
        (kept.x() - 0.5).abs() < 1e-9 && (kept.w() - 0.1).abs() < 1e-9,
        "what lies outside the surface is cut off: {kept:?}"
    );

    let flood = (0..500)
        .map(|n| element(n, &n.to_string(), region(0.6, 0.1, 0.2, 0.1)))
        .collect();
    let report = drawn(&page, "notes", flood);
    assert!(report.len() < page.max_message_bytes);
    page.send(&report).await;
    let first: Vec<String> = (0..64).map(|n| n.to_string()).collect();
    let first: Vec<&str> = first.iter().map(String::as_str).collect();
    labels_become(&shell, "notes", Some(&first)).await;

    // A box that is none at all is not a message the shell knows.
    page.send(&report.replacen("\"w\":0.2", "\"w\":-1", 1))
        .await;
    assert_eq!(page.closed().await.0, CloseCode::Policy);
}

#[tokio::test]
async fn an_element_keeps_its_number_and_no_other_is_ever_given_it() {
    let mut shell = shell(true).await;
    let mut input = shell.input.take().unwrap();
    let mut runtime = Runtime::new(&shell);
    runtime.apply(vec![
        Op::Open {
            surface: web_surface("notes", "<li>one</li>"),
        },
        Op::Open {
            surface: web_surface("timer", "<li>one</li>"),
        },
    ]);
    let mut page = page_of(&shell, &runtime, 1920, 1080).await;
    let numbers = |surface: &str| -> Vec<u64> {
        let view = shell.handle.view();
        let elements = view.surface(&id(surface)).unwrap().elements.clone();
        elements.unwrap().iter().map(|element| element.id).collect()
    };
    let place = region(0.1, 0.1, 0.2, 0.1);

    let two = vec![element(1, "one", place), element(2, "two", place)];
    page.send(&drawn(&page, "notes", two.clone())).await;
    page.send(&drawn(&page, "timer", two.clone())).await;
    all_taken_in(&mut page, &mut input).await;
    let (notes, timer) = (numbers("notes"), numbers("timer"));
    assert!(notes.iter().all(|number| !timer.contains(number)));

    // The second stays, the first goes and another comes.
    let changed = vec![element(2, "two, now", place), element(3, "three", place)];
    page.send(&drawn(&page, "notes", changed)).await;
    all_taken_in(&mut page, &mut input).await;
    let later = numbers("notes");
    assert_eq!(later[0], notes[1]);
    assert!(!notes.contains(&later[1]) && !timer.contains(&later[1]));

    // A new document numbers its elements from the start again, and they are others.
    runtime.apply(vec![Op::SetContent {
        id: id("notes"),
        content: web_surface("notes", "<li>one</li>").content,
    }]);
    page.reach(runtime.scene.revision()).await;
    page.send(&drawn(&page, "notes", two)).await;
    all_taken_in(&mut page, &mut input).await;
    let replaced = numbers("notes");
    assert!(
        replaced
            .iter()
            .all(|number| !notes.contains(number) && !later.contains(number)),
        "{replaced:?}"
    );
    assert_eq!(numbers("timer"), timer);
}

#[tokio::test]
async fn a_report_of_a_document_that_has_been_replaced_is_dropped() {
    let mut shell = shell(true).await;
    let mut input = shell.input.take().unwrap();
    let mut runtime = Runtime::new(&shell);
    runtime.apply(vec![Op::Open {
        surface: streaming_surface("notes", "<li>one</li>"),
    }]);
    let mut page = page_of(&shell, &runtime, 1920, 1080).await;
    let place = region(0.1, 0.1, 0.2, 0.1);
    let first = drawn(&page, "notes", vec![element(1, "one", place)]);
    page.send(&first).await;
    labels_become(&shell, "notes", Some(&["one"])).await;

    // A document that grows is still the same one, and so is one that is finished.
    runtime.apply(vec![append("notes", "<li>two</li>")]);
    runtime.apply(vec![Op::FinishHtml { id: id("notes") }]);
    assert_eq!(labels(&shell, "notes"), Some(vec!["one".to_owned()]));
    page.send(&first).await;
    all_taken_in(&mut page, &mut input).await;
    assert_eq!(labels(&shell, "notes"), Some(vec!["one".to_owned()]));

    runtime.apply(vec![Op::SetContent {
        id: id("notes"),
        content: web_surface("notes", "<li>other</li>").content,
    }]);
    assert_eq!(
        labels(&shell, "notes"),
        None,
        "what the old document drew is forgotten with it"
    );
    page.send(&first).await;
    all_taken_in(&mut page, &mut input).await;
    assert_eq!(labels(&shell, "notes"), None);

    page.reach(runtime.scene.revision()).await;
    page.send(&drawn(&page, "notes", vec![element(1, "other", place)]))
        .await;
    labels_become(&shell, "notes", Some(&["other"])).await;

    // The scene is replaced, and starts counting again from a revision the page is past.
    let stale = drawn(&page, "notes", vec![element(1, "stale", place)]);
    let mut restored = Runtime::new(&shell);
    restored.apply_unreported(vec![Op::Open {
        surface: web_surface("notes", "<li>restored</li>"),
    }]);
    shell.handle.set_scene(&restored.scene);
    assert_eq!(labels(&shell, "notes"), None);
    page.send(&stale).await;
    all_taken_in(&mut page, &mut input).await;
    assert_eq!(
        labels(&shell, "notes"),
        None,
        "a report of another epoch says nothing, whatever its revision"
    );

    // A surface that is not there has nothing on it, and saying so costs nothing.
    let elsewhere = first.replace("\"notes\"", "\"nowhere\"");
    page.send(&elsewhere).await;
    all_taken_in(&mut page, &mut input).await;
    assert!(shell.handle.view().surface(&id("nowhere")).is_none());
}

#[tokio::test]
async fn a_surface_that_moves_takes_its_elements_along() {
    let mut shell = shell(true).await;
    let mut input = shell.input.take().unwrap();
    let mut runtime = Runtime::new(&shell);
    runtime.apply(vec![Op::Open {
        surface: web_surface("notes", "<li>one</li>"),
    }]);
    let mut page = page_of(&shell, &runtime, 1920, 1080).await;
    let before = drawn(
        &page,
        "notes",
        vec![element(1, "one", region(0.2, 0.4, 0.2, 0.1))],
    );
    page.send(&before).await;
    labels_become(&shell, "notes", Some(&["one"])).await;

    runtime.apply(vec![Op::Place {
        id: id("notes"),
        placement: Placement::Region(region(0.5, 0.5, 0.5, 0.5)),
    }]);

    let bounds = |shell: &Shell| {
        let view = shell.handle.view();
        view.surface(&id("notes"))
            .unwrap()
            .elements
            .as_ref()
            .unwrap()[0]
            .bounds
    };
    let close = |a: Region, b: Region| {
        [
            (a.x(), b.x()),
            (a.y(), b.y()),
            (a.w(), b.w()),
            (a.h(), b.h()),
        ]
        .iter()
        .all(|(a, b)| (a - b).abs() < 1e-9)
    };
    let carried = bounds(&shell);
    assert!(close(carried, region(0.6, 0.7, 0.1, 0.05)), "{carried:?}");

    // A report from before the move would put it back where it was.
    page.send(&before).await;
    all_taken_in(&mut page, &mut input).await;
    assert!(close(bounds(&shell), carried));
}

#[tokio::test]
async fn with_several_pages_the_elements_are_those_of_the_page_whose_stage_counts() {
    let shell = shell(true).await;
    let mut runtime = Runtime::new(&shell);
    runtime.apply(vec![Op::Open {
        surface: web_surface("notes", "<li>one</li>"),
    }]);
    let place = region(0.1, 0.1, 0.2, 0.1);
    let mut television = page_of(&shell, &runtime, 1920, 1080).await;
    let on_television = drawn(&television, "notes", vec![element(1, "wide", place)]);
    television.send(&on_television).await;
    labels_become(&shell, "notes", Some(&["wide"])).await;

    // The window has said how large it is and not yet what it draws.
    let mut window = page_of(&shell, &runtime, 800, 600).await;
    assert_eq!(labels(&shell, "notes"), None);
    let on_window = drawn(&window, "notes", vec![element(1, "narrow", place)]);
    window.send(&on_window).await;
    labels_become(&shell, "notes", Some(&["narrow"])).await;

    // Pointing at the television makes it the page that counts, for the stage as well.
    television
        .send(r#"{"type":"point","x":0.15,"y":0.15}"#)
        .await;
    labels_become(&shell, "notes", Some(&["wide"])).await;
    assert_eq!(shell.handle.stage_size(), Some(TELEVISION));
    assert!((shell.handle.view().aspect - TELEVISION.aspect()).abs() < 1e-9);

    // It leaves, and the window's word counts again.
    television.socket.close(None).await.unwrap();
    television.ended().await;
    labels_become(&shell, "notes", Some(&["narrow"])).await;

    // The last page leaves, and what it drew is still taken to be on the screen until the
    // document is another one.
    window.socket.close(None).await.unwrap();
    window.ended().await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(labels(&shell, "notes"), Some(vec!["narrow".to_owned()]));
    runtime.apply(vec![Op::SetContent {
        id: id("notes"),
        content: web_surface("notes", "<li>other</li>").content,
    }]);
    assert_eq!(labels(&shell, "notes"), None);
}

#[tokio::test]
async fn pointing_marks_what_lies_there_and_reaches_the_runtime_ahead_of_the_line_after_it() {
    let mut shell = shell(true).await;
    let mut input = shell.input.take().unwrap();
    let mut runtime = Runtime::new(&shell);
    runtime.apply(vec![Op::Open {
        surface: web_surface("notes", "<li>one</li>"),
    }]);
    let mut page = page_of(&shell, &runtime, 1920, 1080).await;
    let mut other = page_of(&shell, &runtime, 1920, 1080).await;
    let place = region(0.1, 0.1, 0.2, 0.1);
    let report = drawn(&page, "notes", vec![element(1, "one", place)]);
    page.send(&report).await;

    page.send(r#"{"type":"point","x":0.15,"y":0.15}"#).await;
    page.send(r#"{"type":"text","line":"make this bigger"}"#)
        .await;

    let Some(PersonInput::Pointing(Pointing { at, surface, found })) =
        timeout(PATIENCE, input.recv()).await.unwrap()
    else {
        panic!("the pointing should come first");
    };
    assert_eq!(at, Point { x: 0.15, y: 0.15 });
    assert_eq!(surface, Some(id("notes")));
    assert_eq!(found.len(), 1);
    assert!(found[0].hit && found[0].element.label == "one");
    assert_eq!(
        timeout(PATIENCE, input.recv()).await.unwrap(),
        Some(line("make this bigger"))
    );

    // Every page marks it, since all of them show the same screen.
    for page in [&mut page, &mut other] {
        page.until(|page| !page.highlights.is_empty()).await;
        assert_eq!(page.highlights, [(Speaker::User, id("notes"), place)]);
    }

    // Beside it there is nothing to mark, and the runtime is told what is nearest.
    page.send(r#"{"type":"point","x":0.15,"y":0.25}"#).await;
    let Some(PersonInput::Pointing(beside)) = timeout(PATIENCE, input.recv()).await.unwrap() else {
        panic!("a pointing should arrive");
    };
    assert!(beside.found.len() == 1 && !beside.found[0].hit);
    shell.handle.highlight(id("notes"), place);
    page.until(|page| page.highlights.len() > 1).await;
    assert_eq!(
        page.highlights[1..],
        [(Speaker::Model, id("notes"), place)],
        "the only other mark is the model's"
    );
}

#[tokio::test]
async fn a_place_that_is_not_on_the_stage_is_refused_and_so_is_pointing_without_text_mode() {
    let shell_in_text_mode = shell(true).await;
    for place in [r#""x":1.01,"y":0.5"#, r#""x":0.5,"y":-0.1"#] {
        let mut page = Page::connect(shell_in_text_mode.local_addr()).await;
        page.send(&format!(r#"{{"type":"point",{place}}}"#)).await;
        assert_eq!(
            page.closed().await,
            (
                CloseCode::Policy,
                "a point is a share of the stage, between 0 and 1 each way".to_owned()
            )
        );
    }

    let without = shell(false).await;
    let mut page = Page::connect(without.local_addr()).await;
    page.send(r#"{"type":"point","x":0.5,"y":0.5}"#).await;
    assert_eq!(
        page.closed().await,
        (CloseCode::Policy, "text mode is off".to_owned())
    );
}

/// Where the stage ends when the input is on the page is for a browser to say, and the browser
/// checks do. What they cannot see, running in an engine that has it, is a rule that leans on
/// `:has()`: an engine without it would drop the rule and lay the stage under the input.
#[tokio::test]
async fn the_stylesheet_does_not_lean_on_has() {
    let shell = shell(true).await;

    let (_, _, css) = get(shell.local_addr(), "/shell.css").await;

    assert!(css.contains("#stage"), "{css}");
    assert!(!css.contains(":has("), "{css}");
}

#[tokio::test]
async fn typed_lines_reach_the_runtime_in_text_mode() {
    let mut shell = shell(true).await;
    let mut first = Page::connect(shell.local_addr()).await;
    let mut second = Page::connect(shell.local_addr()).await;
    let lines = shell.input.as_mut().unwrap();

    first
        .send(r#"{"type":"text","line":"set a timer for five minutes"}"#)
        .await;
    assert_eq!(
        timeout(PATIENCE, lines.recv()).await.unwrap(),
        Some(line("set a timer for five minutes"))
    );

    second.send(r#"{"type":"text","line":"thanks"}"#).await;
    assert_eq!(
        timeout(PATIENCE, lines.recv()).await.unwrap(),
        Some(line("thanks"))
    );
}

#[tokio::test]
async fn lines_nobody_reads_hold_up_neither_the_scene_nor_each_other() {
    let mut shell = shell(true).await;
    let mut runtime = Runtime::new(&shell);
    let mut lines = shell.input.take().unwrap();
    let mut page = Page::connect(shell.local_addr()).await;

    // More than the runtime's queue holds, so the server is left with one it cannot hand over.
    let typed: Vec<String> = (0..70).map(|n| format!("line {n}")).collect();
    for line in &typed {
        page.send(&format!(r#"{{"type":"text","line":"{line}"}}"#))
            .await;
    }
    timeout(PATIENCE, async {
        while lines.len() < lines.max_capacity() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the queue should fill");

    runtime.apply(vec![Op::Open {
        surface: streaming_surface("notes", ""),
    }]);
    for _ in 0..40 {
        runtime.apply(vec![append("notes", "<p>still arriving</p>")]);
    }
    page.reach(runtime.scene.revision()).await;
    assert_eq!(page.scene, runtime.scene);

    for typed in &typed {
        assert_eq!(
            timeout(PATIENCE, lines.recv()).await.unwrap(),
            Some(line(typed))
        );
    }
}

#[tokio::test]
async fn a_message_over_the_limit_the_greeting_names_ends_the_connection() {
    let mut shell = shell(true).await;
    let mut lines = shell.input.take().unwrap();
    let message_of = |bytes: usize| {
        let line = "a".repeat(bytes - r#"{"type":"text","line":""}"#.len());
        format!(r#"{{"type":"text","line":"{line}"}}"#)
    };

    let mut page = Page::connect(shell.local_addr()).await;
    let limit = page.max_message_bytes;
    assert_eq!(limit, 64 * 1024);
    page.send(&message_of(limit)).await;
    let Some(PersonInput::Line(line)) = timeout(PATIENCE, lines.recv()).await.unwrap() else {
        panic!("a typed line should arrive as one");
    };
    assert_eq!(line.len() + r#"{"type":"text","line":""}"#.len(), limit);

    page.send(&message_of(limit + 1)).await;
    page.ended().await;
    assert!(lines.try_recv().is_err(), "the line over the limit is lost");
}

#[tokio::test]
async fn a_typed_line_is_refused_when_text_mode_is_off() {
    let shell = shell(false).await;
    assert!(shell.input.is_none());

    let mut page = Page::connect(shell.local_addr()).await;
    assert!(!page.text_mode);
    page.send(r#"{"type":"text","line":"hello?"}"#).await;
    assert_eq!(
        page.closed().await,
        (CloseCode::Policy, "text mode is off".to_owned())
    );
}

#[tokio::test]
async fn a_message_the_shell_does_not_know_closes_the_connection() {
    let shell = shell(true).await;

    let mut page = Page::connect(shell.local_addr()).await;
    page.send(r#"{"type":"click","x":1,"y":2}"#).await;
    assert_eq!(
        page.closed().await,
        (
            CloseCode::Policy,
            "not a message the shell knows".to_owned()
        )
    );

    let mut page = Page::connect(shell.local_addr()).await;
    page.socket
        .send(Message::binary(vec![1, 2, 3]))
        .await
        .unwrap();
    assert_eq!(page.closed().await.0, CloseCode::Unsupported);
}

#[tokio::test]
async fn the_socket_refuses_any_origin_but_the_pages_own() {
    let shell = shell(true).await;
    let addr = shell.local_addr();

    assert_eq!(
        handshake_status(addr, &format!("http://{addr}")).await,
        Ok(())
    );
    // What a surface's document sends: its origin is opaque.
    assert_eq!(handshake_status(addr, "null").await, Err(403));
    assert_eq!(handshake_status(addr, "http://example.com").await, Err(403));
    assert_eq!(
        handshake_status(addr, &format!("http://{addr}.example.com")).await,
        Err(403)
    );
}

#[tokio::test]
async fn requests_are_answered_only_under_the_servers_own_address_or_a_loopback_name() {
    let shell = shell(false).await;
    let addr = shell.local_addr();
    let port = addr.port();

    for host in [
        addr.to_string(),
        format!("localhost:{port}"),
        format!("LOCALHOST:{port}"),
        format!("127.0.0.2:{port}"),
        format!("[::1]:{port}"),
    ] {
        for path in ["/", "/surface", "/main.js"] {
            assert_eq!(
                status_as(addr, &host, path).await,
                "HTTP/1.1 200 OK",
                "{host}{path}"
            );
        }
    }

    for host in [
        format!("example.com:{port}"),
        format!("localhost.example.com:{port}"),
        format!("{addr}.example.com"),
        format!("192.168.1.20:{port}"),
        format!("localhost:{}", port.wrapping_add(1).max(1)),
        "localhost".to_owned(),
        "127.0.0.1".to_owned(),
        "example.com".to_owned(),
    ] {
        for path in ["/", "/surface", "/main.js", "/ws", "/missing.js"] {
            assert_eq!(
                status_as(addr, &host, path).await,
                "HTTP/1.1 403 Forbidden",
                "{host}{path}"
            );
        }
    }

    let (status, _, body) = request(addr, "/", "").await;
    assert_eq!(status, "HTTP/1.1 403 Forbidden", "no Host at all");
    assert!(!body.contains("stage"));
    let twice = format!("Host: {addr}\r\nHost: example.com:{port}\r\n");
    assert_eq!(
        request(addr, "/", &twice).await.0,
        "HTTP/1.1 403 Forbidden",
        "two Hosts"
    );
}

#[tokio::test]
async fn the_socket_refuses_a_page_loaded_under_another_name() {
    let shell = shell(true).await;
    let addr = shell.local_addr();
    let port = addr.port();

    // A page that reached the server under a name of its own has that name as both its origin
    // and its host, so the two agree with each other and only the name gives it away.
    for name in [
        format!("example.com:{port}"),
        format!("localhost.example.com:{port}"),
        "example.com".to_owned(),
    ] {
        assert_eq!(
            handshake_status_as(addr, &name, &format!("http://{name}")).await,
            Err(403),
            "{name}"
        );
        assert_eq!(
            handshake_status_as(addr, &name, &format!("http://{addr}")).await,
            Err(403),
            "{name}"
        );
    }

    for name in [format!("localhost:{port}"), format!("[::1]:{port}")] {
        assert_eq!(
            handshake_status_as(addr, &name, &format!("http://{name}")).await,
            Ok(()),
            "{name}"
        );
    }
    assert_eq!(
        handshake_status_as(addr, &format!("localhost:{port}"), "http://example.com").await,
        Err(403)
    );
}

#[tokio::test]
async fn the_page_and_everything_it_imports_are_served() {
    let shell = shell(false).await;
    let addr = shell.local_addr();

    let (status, headers, index) = get(addr, "/").await;
    assert_eq!(status, "HTTP/1.1 200 OK");
    assert!(headers.contains("content-type: text/html; charset=utf-8"));
    assert!(headers.contains("frame-ancestors 'none'"));
    assert!(index.contains(r#"<main id="stage">"#));

    let mut pending = vec!["/shell.css".to_owned(), "/main.js".to_owned()];
    assert!(pending.iter().all(|path| index.contains(path.as_str())));
    let mut modules = Vec::new();
    while let Some(path) = pending.pop() {
        let (status, headers, body) = get(addr, &path).await;
        assert_eq!(status, "HTTP/1.1 200 OK", "{path}");
        let content_type = if path.ends_with(".css") {
            "text/css"
        } else {
            "text/javascript"
        };
        assert!(
            headers.contains(&format!("content-type: {content_type}; charset=utf-8")),
            "{path}"
        );
        for import in body.split("from \"./").skip(1) {
            let module = format!("/{}", import.split_once('"').unwrap().0);
            if !modules.contains(&module) {
                modules.push(module.clone());
                pending.push(module);
            }
        }
    }
    modules.sort();
    assert_eq!(
        modules,
        [
            "/captions.js",
            "/connection.js",
            "/pointer.js",
            "/stage.js",
            "/surface.js",
            "/text-line.js"
        ]
    );

    assert_eq!(get(addr, "/missing.js").await.0, "HTTP/1.1 404 Not Found");
}

#[tokio::test]
async fn a_surface_document_is_served_sandboxed_and_cut_off_from_the_network() {
    let shell = shell(false).await;

    let (status, headers, body) = get(shell.local_addr(), "/surface").await;
    assert_eq!(status, "HTTP/1.1 200 OK");
    let policy = headers
        .lines()
        .find_map(|line| line.strip_prefix("content-security-policy: "))
        .unwrap();
    assert!(policy.starts_with("sandbox allow-scripts;"));
    assert!(policy.contains("default-src 'none';"));
    assert!(!policy.contains("connect-src"));
    assert!(!policy.contains("allow-same-origin"));
    assert!(body.contains("event.source !== parent"));
}

#[tokio::test]
async fn a_navigation_a_surface_starts_is_answered_with_no_content() {
    let shell = shell(false).await;
    let addr = shell.local_addr();

    // The shell page loading a surface's frame.
    assert_eq!(
        status_for_a_frame(addr, "/surface", "same-origin").await,
        "HTTP/1.1 200 OK"
    );

    // A surface's document reloading, following a link or redirecting: its origin is opaque,
    // which a browser reports as cross-site.
    for path in ["/surface", "/surface?again", "/page2.html", "/", "/main.js"] {
        assert_eq!(
            status_for_a_frame(addr, path, "cross-site").await,
            "HTTP/1.1 204 No Content",
            "{path}"
        );
    }
    // Nothing but a surface's document belongs in a frame, whoever asks.
    assert_eq!(
        status_for_a_frame(addr, "/", "same-origin").await,
        "HTTP/1.1 204 No Content"
    );
    let cross_site =
        format!("Host: {addr}\r\nSec-Fetch-Dest: iframe\r\nSec-Fetch-Site: cross-site\r\n");
    let (_, headers, body) = request(addr, "/surface", &cross_site).await;
    assert!(body.is_empty());
    assert!(!headers.contains("content-security-policy"));

    // Requests that fill no frame are answered as ever, with fetch metadata or without.
    for (path, dest, site) in [
        ("/", "document", "none"),
        ("/main.js", "script", "same-origin"),
        ("/surface", "document", "cross-site"),
    ] {
        let headers =
            format!("Host: {addr}\r\nSec-Fetch-Dest: {dest}\r\nSec-Fetch-Site: {site}\r\n");
        assert_eq!(
            request(addr, path, &headers).await.0,
            "HTTP/1.1 200 OK",
            "{path} as {dest}"
        );
    }
    assert_eq!(get(addr, "/surface").await.0, "HTTP/1.1 200 OK");
}

#[tokio::test]
async fn shutting_down_closes_pages_and_ends_the_lines() {
    let mut shell = shell(true).await;
    let mut lines = shell.input.take().unwrap();
    let mut page = Page::connect(shell.local_addr()).await;

    timeout(PATIENCE, shell.shutdown()).await.unwrap();

    assert_eq!(page.closed().await.0, CloseCode::Away);
    assert_eq!(timeout(PATIENCE, lines.recv()).await.unwrap(), None);
}

#[tokio::test]
async fn what_was_published_before_shutting_down_reaches_the_page() {
    // Whether a connection notices the stop before the frames that were published ahead of it
    // is left to chance, so one round would prove little.
    for round in 0..16 {
        let shell = shell(false).await;
        let mut runtime = Runtime::new(&shell);
        let mut page = Page::connect(shell.local_addr()).await;
        runtime.apply(vec![Op::Open {
            surface: streaming_surface("guide", "<h1>Tea"),
        }]);
        page.reach(runtime.scene.revision()).await;

        runtime.apply(vec![append("guide", "</h1>")]);
        runtime.apply(vec![Op::FinishHtml { id: id("guide") }]);
        let last_words = Caption {
            speaker: Speaker::Model,
            text: "That is all.".to_owned(),
            is_final: true,
        };
        shell.handle.caption(last_words.clone());
        timeout(PATIENCE, shell.shutdown()).await.unwrap();

        assert_eq!(page.follow_to_the_close().await, CloseCode::Away);
        assert_eq!(page.scene, runtime.scene, "round {round}");
        assert_eq!(page.captions, [last_words], "round {round}");
    }
}

#[tokio::test]
async fn a_page_that_fell_behind_is_still_brought_to_the_last_scene_on_shutting_down() {
    // Left to chance like the above, so played more than once.
    for round in 0..8 {
        let shell = shell(false).await;
        let mut runtime = Runtime::new(&shell);
        let mut page = Page::connect(shell.local_addr()).await;
        runtime.apply(vec![Op::Open {
            surface: streaming_surface("guide", ""),
        }]);
        page.reach(runtime.scene.revision()).await;

        // More than a connection may fall behind by, published before it can send any.
        for _ in 0..1_100 {
            runtime.apply(vec![append("guide", "<p>tea</p>")]);
        }
        runtime.apply(vec![Op::FinishHtml { id: id("guide") }]);
        timeout(PATIENCE, shell.shutdown()).await.unwrap();

        assert_eq!(page.follow_to_the_close().await, CloseCode::Away);
        assert_eq!(page.scene, runtime.scene, "round {round}");
    }
}

/// Opens a connection and sends part of a request, as a client does that then stops. The
/// connection is one the server has already taken when this returns.
async fn half_sent_request(addr: SocketAddr) -> TcpStream {
    let mut stalled = TcpStream::connect(addr).await.unwrap();
    stalled
        .write_all(b"GET / HTTP/1.1\r\nHost: ")
        .await
        .unwrap();
    // Connections are taken in the order they were made, so this one was taken first.
    assert_eq!(get(addr, "/").await.0, "HTTP/1.1 200 OK");
    stalled
}

/// Waits for the server to end a connection it never answered.
async fn cut_off(mut stalled: TcpStream) {
    let mut answer = Vec::new();
    // A reset says as much as an orderly end.
    let _ = timeout(PATIENCE, stalled.read_to_end(&mut answer))
        .await
        .expect("the server should end the connection");
    assert!(answer.is_empty());
}

#[tokio::test]
async fn shutting_down_does_not_wait_for_a_request_that_never_ends() {
    let mut shell = shell(true).await;
    let mut lines = shell.input.take().unwrap();
    let stalled = half_sent_request(shell.local_addr()).await;

    timeout(PATIENCE, shell.shutdown())
        .await
        .expect("shutting down should not wait for a client that has stopped sending");

    cut_off(stalled).await;
    assert_eq!(timeout(PATIENCE, lines.recv()).await.unwrap(), None);
}

#[tokio::test]
async fn dropping_the_shell_cuts_off_a_request_that_never_ends() {
    let mut shell = shell(true).await;
    let mut lines = shell.input.take().unwrap();
    let stalled = half_sent_request(shell.local_addr()).await;

    drop(shell);

    cut_off(stalled).await;
    assert_eq!(timeout(PATIENCE, lines.recv()).await.unwrap(), None);
}

#[tokio::test]
async fn binding_an_address_in_use_fails() {
    let first = shell(false).await;
    let error = Shell::bind(first.local_addr(), ShellConfig::default())
        .await
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        format!("failed to listen on {}", first.local_addr())
    );
}
