//! The runtime from end to end: scripted models in both roles, a real shell on a free port, and
//! a WebSocket client standing in for the page.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tabula_agent::{
    Runtime, RuntimeError, TextProvider, Trouble, WRITER_INSTRUCTIONS, Writer, serve,
    session_config,
};
use tabula_live::{Event, Input, LiveError, Provider, Session};
use tabula_model::{
    Block, Model, ModelError, Request, ScriptedModel, ScriptedResponse, StopReason, StreamItem,
};
use tabula_scene::{Content, Op, Patch, Placement, Region, Scene, Surface, SurfaceId};
use tabula_shell::{
    Alike, Caption, ClientMessage, Color, Element, ElementKind, Point, ServerMessage, Shell,
    ShellConfig, Speaker,
};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::{Instant, timeout_at};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};

use crate::support::{
    Broken, NO_DELAY, PATIENCE, Paced, Pen, bad_key, call, eventually, finish, overloaded, settle,
    text, text_of,
};

const BRIEF: &str = "Five steps for making a pot of tea, numbered, with the steeping time.";
const GUIDE_START: &str = "<!doctype html><title>Tea</title><h1>A pot of tea</h1>";
const GUIDE_REST: &str = "<ol><li>Boil fresh water.</li></ol>";
const GUIDE: &str =
    "<!doctype html><title>Tea</title><h1>A pot of tea</h1><ol><li>Boil fresh water.</li></ol>";
const GREEN_GUIDE: &str = "<!doctype html><title>Tea</title><h1 style=\"color:#6ee7b7\">Tea</h1>";
const TIMER: &str = "<!doctype html><title>Timer</title><h1>05:00</h1>";
const FITTED_GUIDE: &str =
    "<!doctype html><title>Tea</title><h1>A pot<br>of tea</h1><ol><li>Boil fresh water.</li></ol>";
const FITTED_TIMER: &str = "<!doctype html><title>Timer</title><h1 class=\"tall\">05:00</h1>";

/// The change a writer is asked to make to a document whose surface was given a new shape.
const REFIT: &str = "The surface has been given a new shape, which is the one described above. \
    Lay the same content out again so that it fits that shape and reads well in it, and change \
    nothing but the layout.";

/// What a writer is told of a surface in the left half of a screen that no page has measured.
const IN_THE_LEFT_HALF: &str = "Where it sits: the surface is a region of the screen, a \
    television in landscape, most often 16:9. It covers 50% of the screen's width and 100% of its \
    height, with its left edge 0% of the way across and its top edge 0% of the way down, which \
    makes its viewport about 1.1 times as tall as it is wide.";

fn id(name: &str) -> SurfaceId {
    SurfaceId::new(name).unwrap()
}

fn left_half() -> Placement {
    Placement::Region(Region::new(0.0, 0.0, 0.5, 1.0).unwrap())
}

fn right_half() -> Placement {
    Placement::Region(Region::new(0.5, 0.0, 0.5, 1.0).unwrap())
}

fn open(call_id: &str, surface: &str, title: &str, placement: Value) -> StreamItem {
    call(
        call_id,
        "open_surface",
        json!({ "id": surface, "title": title, "brief": BRIEF, "placement": placement }),
    )
}

fn open_guide(call_id: &str) -> StreamItem {
    open(
        call_id,
        "guide",
        "Tea guide",
        json!({ "kind": "fullscreen" }),
    )
}

fn says(words: &str) -> Vec<StreamItem> {
    vec![text(words), finish(StopReason::EndTurn)]
}

fn says_nothing() -> Vec<StreamItem> {
    vec![finish(StopReason::EndTurn)]
}

/// The results of the calls a request answers: what each said, and whether it was an error.
fn results(request: &Request) -> Vec<(Value, bool)> {
    let last = request.messages.last().expect("a request has a message");
    last.content
        .iter()
        .filter_map(|block| match block {
            Block::ToolResult {
                content, is_error, ..
            } => Some((serde_json::from_str(content).unwrap(), *is_error)),
            _ => None,
        })
        .collect()
}

/// The text of the message a request adds to the conversation.
fn news(request: &Request) -> String {
    text_of(request.messages.last().expect("a request has a message"))
}

/// A shell, a runtime behind it, and a page connected to it.
struct Stage {
    shell: Shell,
    page: Page,
    runtime: JoinHandle<Result<(), RuntimeError>>,
}

impl Stage {
    async fn start(front: impl Model + 'static, writer: impl Model + 'static) -> Self {
        Self::start_with(front, Writer::new(writer).with_retry(NO_DELAY)).await
    }

    async fn start_with(front: impl Model + 'static, writer: Writer) -> Self {
        let (shell, runtime) = shell_and_runtime(front, writer).await;
        let runtime = tokio::spawn(runtime.run());
        let page = Page::connect(shell.local_addr()).await;
        Self {
            shell,
            page,
            runtime,
        }
    }

    /// Stops the shell, which ends the runtime, and gives how the runtime ended.
    async fn stop(self) -> Result<(), RuntimeError> {
        self.shell.shutdown().await;
        self.runtime.await.expect("the runtime should not panic")
    }
}

async fn shell_and_runtime(front: impl Model + 'static, writer: Writer) -> (Shell, Runtime) {
    let any_port = SocketAddr::from(([127, 0, 0, 1], 0));
    let mut shell = Shell::bind(any_port, ShellConfig { text_mode: true })
        .await
        .unwrap();
    let input = shell.input.take().expect("text mode is on");
    let session = TextProvider::new(front)
        .with_retry(NO_DELAY)
        .connect(session_config())
        .await
        .unwrap();
    let runtime = Runtime::new(session, shell.handle.clone(), input, writer);
    (shell, runtime)
}

/// A shell and a runtime behind it, run the way the binary runs them: until they are told to
/// stop, which here is a message instead of Ctrl-C.
struct Served {
    addr: SocketAddr,
    page: Page,
    stop: oneshot::Sender<()>,
    ended: JoinHandle<Result<(), RuntimeError>>,
}

impl Served {
    async fn start(front: impl Model + 'static, writer: impl Model + 'static) -> Self {
        let writer = Writer::new(writer).with_retry(NO_DELAY);
        let (shell, runtime) = shell_and_runtime(front, writer).await;
        let addr = shell.local_addr();
        let (stop, stopped) = oneshot::channel();
        let ended = tokio::spawn(serve(runtime, shell, async {
            let _ = stopped.await;
        }));
        let page = Page::connect(addr).await;
        Self {
            addr,
            page,
            stop,
            ended,
        }
    }
}

/// Stands in for the page: follows the protocol, keeps the scene it is told about, and
/// remembers every op and caption it was sent.
struct Page {
    socket: WebSocketStream<MaybeTlsStream<TcpStream>>,
    epoch: String,
    scene: Scene,
    ops: Vec<Op>,
    captions: Vec<Caption>,
    /// Who pointed at which part of which surface, each time the page was told to mark one.
    highlights: Vec<(Speaker, SurfaceId, Region)>,
    /// The message that stands on the page, when there is one.
    standing: Option<String>,
    /// Whether the page offers the input.
    text_mode: bool,
}

impl Page {
    /// Connects a page, which is offered the input.
    async fn connect(addr: SocketAddr) -> Self {
        let page = Self::connect_any(addr).await;
        assert!(page.text_mode, "the greeting must offer the input");
        page
    }

    /// Connects a page, whether or not it is offered the input.
    async fn connect_any(addr: SocketAddr) -> Self {
        let (socket, _) = connect_async(format!("ws://{addr}/ws")).await.unwrap();
        let mut page = Self {
            socket,
            epoch: String::new(),
            scene: Scene::default(),
            ops: Vec::new(),
            captions: Vec::new(),
            highlights: Vec::new(),
            standing: None,
            text_mode: false,
        };
        let deadline = Instant::now() + PATIENCE;
        let ServerMessage::Hello { text_mode, .. } = page.read(deadline).await else {
            panic!("the first message must be hello");
        };
        page.text_mode = text_mode;
        let ServerMessage::Scene { epoch, scene } = page.read(deadline).await else {
            panic!("the second message must be the scene");
        };
        page.epoch = epoch.into_owned();
        page.scene = scene.into_owned();
        page
    }

    async fn read(&mut self, deadline: Instant) -> ServerMessage<'static> {
        let message = timeout_at(deadline, self.socket.next())
            .await
            .ok()
            .flatten()
            .unwrap_or_else(|| {
                panic!(
                    "the server sent nothing more. The scene is {:#?} and the captions are {:#?}",
                    self.scene, self.captions
                )
            })
            .unwrap();
        serde_json::from_str(message.to_text().unwrap()).unwrap()
    }

    /// Takes in one message. Ops that do not follow from the page's scene fail the test, as
    /// they would make a real page lose track.
    async fn step(&mut self, deadline: Instant) {
        let message = self.read(deadline).await;
        self.take(message);
    }

    fn take(&mut self, message: ServerMessage<'static>) {
        match message {
            ServerMessage::Hello { .. } => panic!("hello is sent once"),
            ServerMessage::Scene { .. } => panic!("the scene is only sent whole at the start"),
            ServerMessage::Ops { revision, ops } => {
                let patch = Patch {
                    base: self.scene.revision(),
                    ops: ops.into_owned(),
                };
                assert_eq!(self.scene.apply(&patch), Ok(revision));
                self.ops.extend(patch.ops);
            }
            ServerMessage::Caption(caption) => self.captions.push(caption),
            ServerMessage::Standing { text } => self.standing = text,
            ServerMessage::Highlight {
                by,
                surface,
                bounds,
            } => self.highlights.push((by, surface, bounds)),
            ServerMessage::TextModeEnded {} => self.text_mode = false,
        }
    }

    /// Reads on until `met` holds for what the page has been sent.
    async fn until(&mut self, what: &str, met: impl Fn(&Self) -> bool) {
        let deadline = Instant::now() + PATIENCE;
        while !met(self) {
            assert!(Instant::now() < deadline, "waited too long for {what}");
            self.step(deadline).await;
        }
    }

    /// Takes in everything the server still sends, until it closes the connection.
    async fn until_closed(&mut self) {
        let deadline = Instant::now() + PATIENCE;
        loop {
            let message = timeout_at(deadline, self.socket.next())
                .await
                .expect("the server should close the connection");
            match message {
                Some(Ok(Message::Text(text))) => {
                    self.take(serde_json::from_str(text.as_str()).unwrap());
                }
                Some(Ok(Message::Close(_)) | Err(_)) | None => return,
                Some(Ok(other)) => panic!("the server sends text frames, not {other:?}"),
            }
        }
    }

    async fn type_line(&mut self, line: &str) {
        let message = json!({ "type": "text", "line": line }).to_string();
        self.socket.send(Message::text(message)).await.unwrap();
    }

    /// Says how large the page's stage is, as a page does once it has been greeted.
    async fn report_stage(&mut self, width: u32, height: u32) {
        let message = json!({ "type": "stage", "width": width, "height": height }).to_string();
        self.socket.send(Message::text(message)).await.unwrap();
    }

    async fn send(&mut self, message: &ClientMessage) {
        let message = serde_json::to_string(message).unwrap();
        self.socket.send(Message::text(message)).await.unwrap();
    }

    /// Says what the page draws on a surface, as a page does whenever that has changed.
    async fn draws(&mut self, surface: &str, elements: Vec<Element>) {
        self.send(&ClientMessage::Elements {
            epoch: self.epoch.clone(),
            revision: self.scene.revision(),
            surface: id(surface),
            elements,
        })
        .await;
    }

    async fn click(&mut self, x: f64, y: f64) {
        self.send(&ClientMessage::Point(Point { x, y })).await;
    }

    /// Whether the page stands as one does whose session has failed: told so in a message
    /// that stays, and without an input.
    fn says_the_session_is_lost(&self) -> bool {
        let told = self
            .standing
            .as_deref()
            .is_some_and(|text| text.starts_with("I can't reach the model"));
        told && !self.text_mode
    }

    fn surface(&self, name: &str) -> &Surface {
        self.scene
            .surface(&id(name))
            .unwrap_or_else(|| panic!("no surface `{name}` in {:#?}", self.scene))
    }

    /// A surface's document so far and whether it is still being written, once it is there.
    fn document(&self, name: &str) -> Option<(&str, bool)> {
        match &self.scene.surface(&id(name))?.content {
            Content::Web { html, streaming } => Some((html, *streaming)),
            Content::Client { .. } => None,
        }
    }

    /// Whether the surface shows exactly `html` as a complete document.
    fn shows(&self, name: &str, html: &str) -> bool {
        self.document(name) == Some((html, false))
    }

    /// Whether the surface's unfinished document reads `html` so far.
    fn is_writing(&self, name: &str, html: &str) -> bool {
        self.document(name) == Some((html, true))
    }

    fn was_said(&self, speaker: Speaker, words: &str) -> bool {
        self.captions
            .iter()
            .any(|caption| caption.speaker == speaker && caption.text == words && caption.is_final)
    }

    async fn hears(&mut self, speaker: Speaker, words: &str) {
        self.until(&format!("{speaker:?} to have said {words:?}"), |page| {
            page.was_said(speaker, words)
        })
        .await;
    }

    fn count_ops(&self, counted: impl Fn(&Op) -> bool) -> usize {
        self.ops.iter().filter(|op| counted(op)).count()
    }
}

async fn asked(model: &ScriptedModel, requests: usize) {
    eventually(
        &format!("the front model's request number {requests}"),
        || model.requests().len() >= requests,
    )
    .await;
}

#[tokio::test]
async fn a_typed_line_is_answered_with_captions_and_a_document_that_grows_on_screen() {
    let front = ScriptedModel::new([
        vec![
            text("Putting up "),
            text("a tea guide."),
            open_guide("call_1"),
            finish(StopReason::ToolUse),
        ],
        says("One moment."),
        says("There it is."),
    ]);
    let writer = Paced::default();
    let pen = writer.response();
    let mut stage = Stage::start(front.clone(), writer.clone()).await;
    let page = &mut stage.page;

    page.type_line("show me how to make tea").await;

    page.hears(Speaker::User, "show me how to make tea").await;
    page.until("the surface to open", |page| page.is_writing("guide", ""))
        .await;
    assert_eq!(page.surface("guide").title, "Tea guide");
    assert_eq!(page.surface("guide").placement, Placement::Fullscreen);
    // The call returned before a word of the document existed, and the model went on talking.
    page.hears(Speaker::Model, "Putting up a tea guide. One moment.")
        .await;
    assert!(page.is_writing("guide", ""));
    assert!(
        page.captions.contains(&Caption {
            speaker: Speaker::Model,
            text: "Putting up ".to_owned(),
            is_final: false,
        }),
        "captions follow the model as it speaks: {:#?}",
        page.captions
    );

    pen.write(GUIDE_START).await;
    page.until("the document to start", |page| {
        page.is_writing("guide", GUIDE_START)
    })
    .await;
    pen.write(GUIDE_REST).await;
    page.until("the document to grow", |page| {
        page.is_writing("guide", GUIDE)
    })
    .await;
    pen.finish(StopReason::EndTurn).await;
    page.until("the document to be finished", |page| {
        page.shows("guide", GUIDE)
    })
    .await;
    page.hears(Speaker::Model, "There it is.").await;

    let requests = front.requests();
    assert_eq!(requests.len(), 3);
    assert_eq!(
        requests[0].system,
        format!(
            "{}\n\nA passage wrapped in <notice> tags is the system telling you something. The \
         person did not say it and cannot see it.",
            tabula_agent::FRONT_INSTRUCTIONS
        )
    );
    assert_eq!(requests[0].tools.len(), 5);
    let (result, is_error) = &results(&requests[1])[0];
    assert!(!is_error);
    assert_eq!(result["status"], "writing");
    assert_eq!(result["id"], "guide");
    assert_eq!(
        result["screen"],
        json!({
            "back_to_front": [{
                "id": "guide",
                "title": "Tea guide",
                "placement": { "kind": "fullscreen" },
                "document": "writing"
            }]
        })
    );
    assert_eq!(
        news(&requests[2]),
        "<notice>The document for surface `guide` is finished and on screen.</notice>"
    );

    let written = writer.requests();
    assert_eq!(written.len(), 1);
    assert_eq!(written[0].system, WRITER_INSTRUCTIONS);
    assert!(written[0].tools.is_empty());
    assert_eq!(written[0].max_output_tokens, 64_000);
    let asked_for = news(&written[0]);
    assert!(
        asked_for.starts_with(
            "Surface title: Tea guide\nWhere it sits: the surface fills the whole screen, a \
             television in landscape, most often 16:9.\n"
        ),
        "no page has said how large its stage is: {asked_for}"
    );
    assert!(
        asked_for.ends_with(&format!("Brief:\n{BRIEF}")),
        "{asked_for}"
    );

    assert!(matches!(stage.stop().await, Ok(())));
}

#[tokio::test]
async fn many_small_pieces_reach_the_screen_as_a_few_patches_with_the_fence_taken_off() {
    let front = ScriptedModel::new([
        vec![open_guide("call_1"), finish(StopReason::ToolUse)],
        says_nothing(),
        says_nothing(),
    ]);
    let mut reply = vec![text("```html\n")];
    reply.extend(GUIDE.chars().map(|character| text(&character.to_string())));
    reply.extend([text("\n```\n"), finish(StopReason::EndTurn)]);
    let mut stage = Stage::start(front, ScriptedModel::new([reply])).await;
    let page = &mut stage.page;

    page.type_line("show me how to make tea").await;

    page.until("the document to be finished", |page| {
        page.shows("guide", GUIDE)
    })
    .await;
    let patches = page.count_ops(|op| matches!(op, Op::AppendHtml { .. }));
    assert!(
        (1..GUIDE.len() / 4).contains(&patches),
        "{} one-character pieces arrived as {patches} patches",
        GUIDE.len()
    );
}

#[tokio::test]
async fn surfaces_are_rearranged_looked_at_and_closed() {
    let front = ScriptedModel::new([
        vec![
            open_guide("call_1"),
            open(
                "call_2",
                "timer",
                "Timer",
                json!({ "kind": "region", "x": 0.6, "y": 0.1, "w": 0.3, "h": 0.3 }),
            ),
            finish(StopReason::ToolUse),
        ],
        says("Two things coming."),
        says_nothing(),
        says_nothing(),
        vec![
            call(
                "call_3",
                "arrange",
                json!({ "ops": [
                    { "op": "place", "id": "guide", "placement": { "kind": "region", "x": 0, "y": 0, "w": 0.5, "h": 1 } },
                    { "op": "place", "id": "timer", "placement": { "kind": "region", "x": 0.5, "y": 0, "w": 0.5, "h": 1 } },
                    { "op": "raise", "id": "guide" },
                    { "op": "set_title", "id": "guide", "title": "Tea" }
                ] }),
            ),
            call("call_4", "look", json!({ "id": "guide" })),
            finish(StopReason::ToolUse),
        ],
        says("Side by side now."),
        vec![
            call(
                "call_5",
                "arrange",
                json!({ "ops": [{ "op": "close", "id": "timer" }] }),
            ),
            finish(StopReason::ToolUse),
        ],
        says("Closed."),
    ]);
    let writer = Paced::default();
    let guide = writer.response();
    let timer = writer.response();
    // Both surfaces change shape, so both documents are written again, the one at the back
    // first.
    let timer_fitted = writer.response();
    let guide_fitted = writer.response();
    let mut stage = Stage::start(front.clone(), writer.clone()).await;
    let page = &mut stage.page;

    page.type_line("a tea guide and a timer").await;
    page.hears(Speaker::Model, "Two things coming.").await;
    guide.write(GUIDE).await;
    guide.finish(StopReason::EndTurn).await;
    asked(&front, 3).await;
    timer.write(TIMER).await;
    timer.finish(StopReason::EndTurn).await;
    asked(&front, 4).await;
    settle().await;

    page.type_line("put them side by side").await;
    page.hears(Speaker::Model, "Side by side now.").await;

    let order: Vec<&str> = page
        .scene
        .surfaces()
        .iter()
        .map(|surface| surface.id.as_str())
        .collect();
    assert_eq!(order, ["timer", "guide"], "the guide was raised");
    assert_eq!(page.surface("guide").placement, left_half());
    assert_eq!(page.surface("guide").title, "Tea");
    assert_eq!(page.surface("timer").placement, right_half());
    assert!(page.shows("guide", GUIDE) && page.shows("timer", TIMER));

    let answered = results(&front.requests()[5]);
    assert_eq!(
        answered[0],
        (
            json!({
                "status": "done",
                "rewriting_to_fit": ["timer", "guide"],
                "screen": {
                    "back_to_front": [
                        {
                            "id": "timer",
                            "title": "Timer",
                            "placement": { "kind": "region", "x": 0.5, "y": 0.0, "w": 0.5, "h": 1.0 },
                            "document": "writing"
                        },
                        {
                            "id": "guide",
                            "title": "Tea",
                            "placement": { "kind": "region", "x": 0.0, "y": 0.0, "w": 0.5, "h": 1.0 },
                            "document": "writing"
                        }
                    ]
                }
            }),
            false
        )
    );
    assert_eq!(
        answered[1].0["document"],
        json!({
            "id": "guide",
            "html": GUIDE,
            "truncated": false,
            "elements": "not known yet, as this has only just been put on screen or no screen is \
                         connected. Look again in a moment."
        })
    );

    guide_fitted.write(FITTED_GUIDE).await;
    guide_fitted.finish(StopReason::EndTurn).await;
    page.until("the guide to fit its half", |page| {
        page.shows("guide", FITTED_GUIDE)
    })
    .await;
    settle().await;

    // The timer is closed while its document is still to be written again.
    page.type_line("close the timer").await;
    page.hears(Speaker::Model, "Closed.").await;
    timer_fitted.dropped().await;

    assert_eq!(page.scene.surfaces().len(), 1);
    assert!(page.shows("guide", FITTED_GUIDE));
    assert_eq!(writer.requests().len(), 4);
    assert_eq!(
        page.count_ops(|op| matches!(op, Op::Focus { .. })),
        0,
        "the keyboard stays with the line the person types into"
    );
}

#[tokio::test]
async fn a_surface_is_amended_from_the_document_it_shows() {
    let front = ScriptedModel::new([
        vec![open_guide("call_1"), finish(StopReason::ToolUse)],
        says_nothing(),
        says_nothing(),
        vec![
            call(
                "call_2",
                "revise_surface",
                json!({ "id": "guide", "mode": "amend", "brief": "Make the heading green." }),
            ),
            finish(StopReason::ToolUse),
        ],
        says("Making it green."),
        says("Green now."),
    ]);
    let writer = Paced::default();
    let first = writer.response();
    let second = writer.response();
    let mut stage = Stage::start(front.clone(), writer.clone()).await;
    let page = &mut stage.page;

    page.type_line("show me how to make tea").await;
    page.until("the surface to open", |page| page.is_writing("guide", ""))
        .await;
    first.write(GUIDE).await;
    first.finish(StopReason::EndTurn).await;
    page.until("the guide", |page| page.shows("guide", GUIDE))
        .await;
    asked(&front, 3).await;
    settle().await;

    page.type_line("make the heading green").await;
    page.hears(Speaker::Model, "Making it green.").await;

    // The old document stays, complete, until the new one starts to arrive.
    assert!(page.shows("guide", GUIDE));
    assert_eq!(page.count_ops(|op| matches!(op, Op::SetContent { .. })), 0);
    let asked_for = news(&writer.requests()[1]);
    assert!(
        asked_for.ends_with(&format!(
            "The surface shows this document now:\n\n<current_document>\n{GUIDE}\n\
             </current_document>\n\nChange to make:\nMake the heading green."
        )),
        "{asked_for}"
    );
    assert_eq!(
        results(&front.requests()[4])[0].0["screen"]["back_to_front"][0]["document"],
        "writing"
    );

    second.write(GREEN_GUIDE).await;
    page.until("the new document to start", |page| {
        page.is_writing("guide", GREEN_GUIDE)
    })
    .await;
    second.finish(StopReason::EndTurn).await;
    page.until("the new document to be finished", |page| {
        page.shows("guide", GREEN_GUIDE)
    })
    .await;
    page.hears(Speaker::Model, "Green now.").await;
    assert_eq!(
        news(&front.requests()[5]),
        "<notice>The document for surface `guide` is finished and on screen.</notice>"
    );
}

#[tokio::test]
async fn a_writer_that_fails_mid_document_leaves_a_note_and_the_person_is_told() {
    let front = ScriptedModel::new([
        vec![open_guide("call_1"), finish(StopReason::ToolUse)],
        says("One moment."),
        says("Sorry, I could not write that guide. Shall I try again?"),
        vec![
            call("call_2", "look", json!({})),
            finish(StopReason::ToolUse),
        ],
        says_nothing(),
    ]);
    let writer = Paced::default();
    let pen = writer.response();
    let mut stage = Stage::start(front.clone(), writer.clone()).await;
    let page = &mut stage.page;

    page.type_line("show me how to make tea").await;
    page.hears(Speaker::Model, "One moment.").await;
    pen.write(GUIDE_START).await;
    page.until("the document to start", |page| {
        page.is_writing("guide", GUIDE_START)
    })
    .await;

    pen.fail(overloaded()).await;

    page.until("the surface to stop being written", |page| {
        matches!(page.document("guide"), Some((_, false)))
    })
    .await;
    let (note, _) = page.document("guide").unwrap();
    assert!(note.contains("This could not be written."), "{note}");
    assert!(!note.contains("A pot of tea"), "{note}");
    page.hears(
        Speaker::Model,
        "Sorry, I could not write that guide. Shall I try again?",
    )
    .await;

    // The model is told the kind of failure in a fixed phrase, and none of the provider's
    // own words.
    assert_eq!(
        news(&front.requests()[2]),
        "<notice>Writing the document for surface `guide` failed: the writer's model is busy. \
         The surface now shows only a short note saying that it could not be written. Tell the \
         person that it did not work. You can try again with revise_surface, or close the \
         surface.</notice>"
    );
    assert_eq!(
        writer.requests().len(),
        1,
        "a document that is partly on screen is not started over behind the model's back"
    );

    page.type_line("what is on screen?").await;
    asked(&front, 5).await;
    assert_eq!(
        results(&front.requests()[4])[0].0["screen"]["back_to_front"][0]["document"],
        "failed"
    );
}

#[tokio::test]
async fn a_request_the_writer_cannot_start_is_tried_again_before_anything_is_shown() {
    let front = ScriptedModel::new([
        vec![open_guide("call_1"), finish(StopReason::ToolUse)],
        says_nothing(),
        says_nothing(),
    ]);
    let writer = ScriptedModel::new([
        ScriptedResponse::rejected(overloaded()),
        vec![text(GUIDE), finish(StopReason::EndTurn)].into(),
    ]);
    let mut stage = Stage::start(front.clone(), writer.clone()).await;
    let page = &mut stage.page;

    page.type_line("show me how to make tea").await;

    page.until("the guide", |page| page.shows("guide", GUIDE))
        .await;
    assert_eq!(writer.requests().len(), 2);
    assert_eq!(writer.requests()[0], writer.requests()[1]);
    asked(&front, 3).await;
    assert!(news(&front.requests()[2]).contains("is finished and on screen"));
}

#[tokio::test]
async fn closing_a_surface_stops_the_writing_of_its_document() {
    let front = ScriptedModel::new([
        vec![open_guide("call_1"), finish(StopReason::ToolUse)],
        says("One moment."),
        vec![
            call(
                "call_2",
                "arrange",
                json!({ "ops": [{ "op": "close", "id": "guide" }] }),
            ),
            finish(StopReason::ToolUse),
        ],
        says("Gone."),
    ]);
    let writer = Paced::default();
    let pen = writer.response();
    let mut stage = Stage::start(front.clone(), writer).await;
    let page = &mut stage.page;

    page.type_line("show me how to make tea").await;
    page.hears(Speaker::Model, "One moment.").await;
    pen.write(GUIDE_START).await;
    page.until("the document to start", |page| {
        page.is_writing("guide", GUIDE_START)
    })
    .await;

    page.type_line("never mind, close it").await;

    page.hears(Speaker::Model, "Gone.").await;
    assert!(page.scene.surfaces().is_empty());
    pen.dropped().await;
    settle().await;
    assert_eq!(
        front.requests().len(),
        4,
        "a document the model called off itself is not reported to it"
    );
    assert!(!stage.runtime.is_finished());
    assert!(matches!(stage.stop().await, Ok(())));
}

#[tokio::test]
async fn a_bad_call_is_refused_with_what_was_wrong_and_changes_nothing() {
    let front = ScriptedModel::new([
        vec![open_guide("call_1"), finish(StopReason::ToolUse)],
        says_nothing(),
        says_nothing(),
        vec![
            call(
                "call_2",
                "arrange",
                json!({ "ops": [
                    { "op": "place", "id": "guide", "placement": { "kind": "region", "x": 0, "y": 0, "w": 0.9, "h": 1 } },
                    { "op": "close", "id": "ghost" }
                ] }),
            ),
            open(
                "call_3",
                "timer",
                "Timer",
                json!({ "kind": "region", "x": 0.6, "y": 0, "w": 0.5, "h": 1 }),
            ),
            open_guide("call_4"),
            call(
                "call_5",
                "revise_surface",
                json!({ "id": "timer", "mode": "amend", "brief": "Count up instead." }),
            ),
            call(
                "call_6",
                "open_surface",
                json!({ "id": "timer", "html": "<h1>5:00</h1>" }),
            ),
            finish(StopReason::ToolUse),
        ],
        vec![
            call(
                "call_7",
                "arrange",
                json!({ "ops": [
                    { "op": "place", "id": "guide", "placement": { "kind": "region", "x": 0, "y": 0, "w": 0.9, "h": 1 } }
                ] }),
            ),
            finish(StopReason::ToolUse),
        ],
        says("Moved it."),
    ]);
    let writer = ScriptedModel::new([vec![text(GUIDE), finish(StopReason::EndTurn)]]);
    let mut stage = Stage::start(front.clone(), writer.clone()).await;
    let page = &mut stage.page;

    page.type_line("show me how to make tea").await;
    page.until("the guide", |page| page.shows("guide", GUIDE))
        .await;
    asked(&front, 3).await;
    settle().await;
    let before = page.scene.clone();

    // The guide is made a tenth narrower, which is too little for it to be written again.
    page.type_line("make it a little narrower").await;
    asked(&front, 5).await;

    let refusals: Vec<(String, bool)> = results(&front.requests()[4])
        .into_iter()
        .map(|(result, is_error)| (result["error"].as_str().unwrap().to_owned(), is_error))
        .collect();
    assert_eq!(
        refusals,
        [
            (
                "ops[1]: id: there is no surface with id `ghost`. On screen: `guide`. Nothing \
                 was changed."
                    .to_owned(),
                true
            ),
            (
                "placement: region must lie within the screen: x, y, x + w and y + h must all \
                 be between 0 and 1"
                    .to_owned(),
                true
            ),
            (
                "id: a surface with id `guide` is already on screen. To change what it shows \
                 use revise_surface, or choose another id."
                    .to_owned(),
                true
            ),
            (
                "id: there is no surface with id `timer`. On screen: `guide`.".to_owned(),
                true
            ),
            (
                "arguments: unknown field `html`, expected one of `id`, `title`, `brief`, \
                 `placement`"
                    .to_owned(),
                true
            ),
        ]
    );

    // The model puts its call right, and only then does the screen change.
    page.hears(Speaker::Model, "Moved it.").await;
    let changes = &page.ops[page.ops.len() - 1..];
    assert_eq!(
        changes,
        [Op::Place {
            id: id("guide"),
            placement: Placement::Region(Region::new(0.0, 0.0, 0.9, 1.0).unwrap())
        }]
    );
    assert_eq!(
        page.scene.revision().0,
        before.revision().0 + 1,
        "the refused calls must not have changed the scene"
    );
    assert_eq!(writer.requests().len(), 1, "nothing new was written");
}

#[tokio::test]
async fn two_documents_are_written_at_the_same_time() {
    let front = ScriptedModel::new([
        vec![
            open(
                "call_1",
                "guide",
                "Tea guide",
                json!({ "kind": "region", "x": 0, "y": 0, "w": 0.5, "h": 1 }),
            ),
            open(
                "call_2",
                "timer",
                "Timer",
                json!({ "kind": "region", "x": 0.5, "y": 0, "w": 0.5, "h": 1 }),
            ),
            finish(StopReason::ToolUse),
        ],
        says("A guide and a timer, coming up."),
        says("The timer is ready."),
        says("And the guide."),
    ]);
    let writer = Paced::default();
    let guide = writer.response();
    let timer = writer.response();
    let mut stage = Stage::start(front.clone(), writer.clone()).await;
    let page = &mut stage.page;

    page.type_line("a tea guide and a timer").await;
    page.hears(Speaker::Model, "A guide and a timer, coming up.")
        .await;
    assert!(page.is_writing("guide", "") && page.is_writing("timer", ""));
    assert_eq!(page.surface("guide").placement, left_half());
    assert_eq!(page.surface("timer").placement, right_half());
    let asked_for: Vec<String> = writer.requests().iter().map(news).collect();
    assert!(asked_for[0].starts_with("Surface title: Tea guide\n"));
    assert!(asked_for[1].starts_with("Surface title: Timer\n"));

    guide.write(GUIDE_START).await;
    timer.write("<!doctype html><title>Timer</title>").await;
    page.until("both documents to start", |page| {
        page.is_writing("guide", GUIDE_START)
            && page.is_writing("timer", "<!doctype html><title>Timer</title>")
    })
    .await;
    timer.write("<h1>05:00</h1>").await;
    guide.write(GUIDE_REST).await;
    page.until("both documents to grow", |page| {
        page.is_writing("guide", GUIDE) && page.is_writing("timer", TIMER)
    })
    .await;

    timer.finish(StopReason::EndTurn).await;
    page.hears(Speaker::Model, "The timer is ready.").await;
    assert!(page.shows("timer", TIMER));
    assert!(page.is_writing("guide", GUIDE), "the guide is still open");
    guide.finish(StopReason::EndTurn).await;
    page.hears(Speaker::Model, "And the guide.").await;
    assert!(page.shows("guide", GUIDE));

    let requests = front.requests();
    assert!(news(&requests[2]).contains("surface `timer` is finished"));
    assert!(news(&requests[3]).contains("surface `guide` is finished"));
}

#[tokio::test]
async fn a_writer_that_goes_silent_is_failed_instead_of_waited_for() {
    const IDLE_TIMEOUT: Duration = Duration::from_secs(600);
    let front = ScriptedModel::new([
        vec![open_guide("call_1"), finish(StopReason::ToolUse)],
        says_nothing(),
        says("That did not work."),
    ]);
    let model = Paced::default();
    let pen = model.response();
    let writer = Writer::new(model).with_idle_timeout(IDLE_TIMEOUT);
    let mut stage = Stage::start_with(front.clone(), writer).await;
    let page = &mut stage.page;

    page.type_line("show me how to make tea").await;
    pen.write(GUIDE_START).await;
    page.until("the document to start", |page| {
        page.is_writing("guide", GUIDE_START)
    })
    .await;
    settle().await;
    assert_eq!(front.requests().len(), 2, "a slow writer is waited for");

    // The writer now waits for its model and for nothing else, so the time it would wait is
    // made to pass instead of sat through.
    tokio::time::pause();
    tokio::time::advance(IDLE_TIMEOUT + Duration::from_secs(1)).await;
    tokio::time::resume();

    page.hears(Speaker::Model, "That did not work.").await;
    assert!(matches!(page.document("guide"), Some((_, false))));
    assert!(
        news(&front.requests()[2]).contains("failed: the writer took too long."),
        "{}",
        news(&front.requests()[2])
    );
    pen.dropped().await;
}

#[tokio::test]
async fn a_revision_that_fails_leaves_the_document_that_was_there() {
    let revise = |call_id: &str| {
        vec![
            call(
                call_id,
                "revise_surface",
                json!({ "id": "guide", "mode": "replace", "brief": "A guide to coffee instead." }),
            ),
            finish(StopReason::ToolUse),
        ]
    };
    let front = ScriptedModel::new([
        vec![open_guide("call_1"), finish(StopReason::ToolUse)],
        says_nothing(),
        says_nothing(),
        revise("call_2"),
        says("Changing it."),
        says("The change did not work."),
        revise("call_3"),
        says("Trying again."),
        says("Still no luck."),
    ]);
    let writer = Paced::default();
    let first = writer.response();
    let second = writer.response();
    let third = writer.response();
    let mut stage = Stage::start(front.clone(), writer.clone()).await;
    let page = &mut stage.page;

    page.type_line("show me how to make tea").await;
    page.until("the surface to open", |page| page.is_writing("guide", ""))
        .await;
    first.write(GUIDE).await;
    first.finish(StopReason::EndTurn).await;
    page.until("the guide", |page| page.shows("guide", GUIDE))
        .await;
    asked(&front, 3).await;
    settle().await;

    // A revision that fails before it wrote anything never touches the screen.
    page.type_line("make it about coffee").await;
    page.hears(Speaker::Model, "Changing it.").await;
    second.fail(bad_key()).await;
    page.hears(Speaker::Model, "The change did not work.").await;
    assert!(page.shows("guide", GUIDE));
    assert_eq!(page.count_ops(|op| matches!(op, Op::SetContent { .. })), 0);
    assert_eq!(
        news(&front.requests()[5]),
        "<notice>Revising surface `guide` failed: the request to the writer's model was \
         refused. The surface still shows the document it had before. Tell the person that the \
         change did not happen. You can try again with revise_surface.</notice>"
    );
    let asked_for = news(&writer.requests()[1]);
    assert!(
        asked_for.ends_with("Brief:\nA guide to coffee instead.") && !asked_for.contains(GUIDE),
        "{asked_for}"
    );

    // One that fails part of the way puts the old document back.
    page.type_line("try again").await;
    page.hears(Speaker::Model, "Trying again.").await;
    third.write("<!doctype html><h1>Coffee").await;
    page.until("the new document to start", |page| {
        page.is_writing("guide", "<!doctype html><h1>Coffee")
    })
    .await;
    third.fail(ModelError::ConnectionLost(None)).await;
    page.hears(Speaker::Model, "Still no luck.").await;
    assert!(page.shows("guide", GUIDE));
    assert!(news(&front.requests()[8]).contains(
        "failed: the writing broke off before the end. The surface still shows the document it \
         had before"
    ));
}

#[tokio::test]
async fn revising_a_document_that_is_still_being_written_starts_it_over() {
    let front = ScriptedModel::new([
        vec![open_guide("call_1"), finish(StopReason::ToolUse)],
        says("One moment."),
        vec![
            call(
                "call_2",
                "revise_surface",
                json!({ "id": "guide", "mode": "amend", "brief": "Make the heading green." }),
            ),
            finish(StopReason::ToolUse),
        ],
        says("Green it is."),
        vec![
            call(
                "call_3",
                "revise_surface",
                json!({ "id": "guide", "mode": "replace", "brief": "A five minute timer." }),
            ),
            finish(StopReason::ToolUse),
        ],
        says("A timer instead."),
        says("There."),
    ]);
    let writer = Paced::default();
    let first = writer.response();
    let second = writer.response();
    let third = writer.response();
    let mut stage = Stage::start(front.clone(), writer.clone()).await;
    let page = &mut stage.page;

    page.type_line("show me how to make tea").await;
    page.hears(Speaker::Model, "One moment.").await;
    first.write(GUIDE_START).await;
    page.until("the document to start", |page| {
        page.is_writing("guide", GUIDE_START)
    })
    .await;

    page.type_line("make the heading green").await;
    page.hears(Speaker::Model, "Green it is.").await;
    first.dropped().await;
    assert!(
        page.is_writing("guide", ""),
        "the half-written document makes way for the new one"
    );
    let asked_for = news(&writer.requests()[1]);
    assert!(
        asked_for.ends_with(&format!(
            "Brief:\n{BRIEF}\n\nA change asked for afterwards: Make the heading green."
        )),
        "{asked_for}"
    );
    second.write(GREEN_GUIDE).await;
    page.until("the new document to start", |page| {
        page.is_writing("guide", GREEN_GUIDE)
    })
    .await;

    page.type_line("actually, a timer").await;
    page.hears(Speaker::Model, "A timer instead.").await;
    second.dropped().await;
    assert!(page.is_writing("guide", ""));
    assert!(news(&writer.requests()[2]).ends_with("Brief:\nA five minute timer."));
    third.write(TIMER).await;
    third.finish(StopReason::EndTurn).await;
    page.hears(Speaker::Model, "There.").await;
    assert!(page.shows("guide", TIMER));

    settle().await;
    let notices = front
        .requests()
        .iter()
        .filter(|request| news(request).contains("<notice>"))
        .count();
    assert_eq!(
        notices, 1,
        "only the document that was finished is reported"
    );
}

#[tokio::test]
async fn a_failed_session_tells_the_person_and_leaves_no_document_open() {
    let front = ScriptedModel::new([
        vec![open_guide("call_1"), finish(StopReason::ToolUse)].into(),
        ScriptedResponse::rejected(bad_key()),
    ]);
    let writer = Paced::default();
    let pen = writer.response();
    let mut stage = Stage::start(front, writer).await;
    let page = &mut stage.page;

    page.type_line("show me how to make tea").await;

    page.until(
        "the person to be told, and the input to be taken away",
        Page::says_the_session_is_lost,
    )
    .await;
    assert!(
        matches!(page.document("guide"), Some((_, false))),
        "the surface must not be left open: {:#?}",
        page.scene
    );
    assert!(
        !page
            .captions
            .iter()
            .any(|caption| caption.text.contains("I can't reach the model")),
        "a caption fades, so this is not said in one: {:#?}",
        page.captions
    );
    pen.dropped().await;
    let ended = stage.runtime.await.unwrap();
    assert!(
        matches!(&ended, Err(RuntimeError::Session(LiveError::Provider(_)))),
        "got {ended:?}"
    );
}

#[tokio::test]
async fn a_document_cut_off_at_the_length_limit_is_closed_and_reported_as_cut_off() {
    let front = ScriptedModel::new([
        vec![open_guide("call_1"), finish(StopReason::ToolUse)],
        says_nothing(),
        says("That one came out too long. I can shorten it."),
    ]);
    let writer = ScriptedModel::new([vec![text(GUIDE_START), finish(StopReason::MaxTokens)]]);
    let mut stage = Stage::start(front.clone(), writer).await;
    let page = &mut stage.page;

    page.type_line("show me how to make tea").await;

    page.hears(
        Speaker::Model,
        "That one came out too long. I can shorten it.",
    )
    .await;
    assert!(page.shows("guide", GUIDE_START));
    assert_eq!(
        news(&front.requests()[2]),
        "<notice>The document for surface `guide` ran into the length limit and was cut off. \
         What was written is on screen, but its end is missing. If that matters, revise it with \
         a brief that asks for less.</notice>"
    );
}

#[tokio::test]
async fn a_writer_that_declines_or_writes_nothing_fails_the_document() {
    let front = ScriptedModel::new([
        vec![
            open_guide("call_1"),
            open("call_2", "timer", "Timer", json!({ "kind": "fullscreen" })),
            finish(StopReason::ToolUse),
        ],
        says_nothing(),
        says_nothing(),
        says_nothing(),
    ]);
    let writer = ScriptedModel::new([
        vec![text("I cannot"), finish(StopReason::Refusal)],
        vec![text("```html\n```"), finish(StopReason::EndTurn)],
    ]);
    let mut stage = Stage::start(front.clone(), writer).await;
    let page = &mut stage.page;

    page.type_line("a tea guide and a timer").await;

    page.until("both surfaces to be settled", |page| {
        ["guide", "timer"]
            .iter()
            .all(|name| matches!(page.document(name), Some((_, false))))
    })
    .await;
    for name in ["guide", "timer"] {
        let (note, _) = page.document(name).unwrap();
        assert!(note.contains("This could not be written."), "{note}");
    }
    asked(&front, 3).await;
    settle().await;
    let told: String = front.requests()[2..].iter().map(news).collect();
    assert!(
        told.contains("surface `guide` failed: the writer declined to write it."),
        "{told}"
    );
    assert!(
        told.contains("surface `timer` failed: the writer wrote nothing."),
        "{told}"
    );
}

#[tokio::test]
async fn the_screen_takes_no_more_than_eight_surfaces() {
    let mut opens: Vec<StreamItem> = (1..=9)
        .map(|number| {
            open(
                &format!("call_{number}"),
                &format!("note-{number}"),
                "Note",
                json!({ "kind": "fullscreen" }),
            )
        })
        .collect();
    opens.push(finish(StopReason::ToolUse));
    let front = ScriptedModel::new([opens, says("That is as many as fit.")]);
    let writer = Paced::default();
    let pens: Vec<_> = (0..8).map(|_| writer.response()).collect();
    let mut stage = Stage::start(front.clone(), writer.clone()).await;
    let page = &mut stage.page;

    page.type_line("nine notes").await;
    page.hears(Speaker::Model, "That is as many as fit.").await;

    assert_eq!(page.scene.surfaces().len(), 8);
    let answered = results(&front.requests()[1]);
    assert!(answered[..8].iter().all(|(_, is_error)| !is_error));
    assert_eq!(
        answered[8],
        (
            json!({ "error": "the screen already holds 8 surfaces, which is as many as it takes. Close one first." }),
            true
        )
    );
    assert_eq!(writer.requests().len(), 8);
    drop(pens);
}

#[tokio::test]
async fn a_writer_that_panics_fails_its_document_and_nothing_else() {
    let front = ScriptedModel::new([
        vec![open_guide("call_1"), finish(StopReason::ToolUse)],
        says_nothing(),
        says("That did not work."),
    ]);
    let mut stage = Stage::start(front.clone(), Broken).await;
    let page = &mut stage.page;

    page.type_line("show me how to make tea").await;

    page.hears(Speaker::Model, "That did not work.").await;
    let (note, open) = page.document("guide").unwrap();
    assert!(
        !open && note.contains("This could not be written."),
        "{note}"
    );
    assert!(
        news(&front.requests()[2]).contains("failed: something went wrong while writing."),
        "{}",
        news(&front.requests()[2])
    );
    assert!(!stage.runtime.is_finished(), "the runtime carries on");
}

#[tokio::test]
async fn stopping_settles_open_documents_and_pages_are_sent_that_before_they_are_closed() {
    // Whether a page's connection notices the stop before what was published just ahead of it
    // is left to chance, so one round would prove little.
    for round in 0..12 {
        let front = ScriptedModel::new([
            vec![open_guide("call_1"), finish(StopReason::ToolUse)],
            says("One moment."),
        ]);
        let writer = Paced::default();
        let pen = writer.response();
        let mut served = Served::start(front, writer).await;
        let page = &mut served.page;
        page.type_line("show me how to make tea").await;
        page.hears(Speaker::Model, "One moment.").await;
        pen.write(GUIDE_START).await;
        page.until("the document to start", |page| {
            page.is_writing("guide", GUIDE_START)
        })
        .await;

        served.stop.send(()).unwrap();

        page.until_closed().await;
        let (note, open) = page.document("guide").unwrap();
        assert!(
            !open && note.contains("This could not be written."),
            "round {round}: the page was left with {note:?}, still open: {open}"
        );
        pen.dropped().await;
        assert!(matches!(served.ended.await.unwrap(), Ok(())));
    }
}

#[tokio::test]
async fn a_failed_session_leaves_its_last_screen_up_until_it_is_stopped() {
    let front = ScriptedModel::new([
        vec![open_guide("call_1"), finish(StopReason::ToolUse)].into(),
        ScriptedResponse::rejected(bad_key()),
    ]);
    let writer = Paced::default();
    let pen = writer.response();
    let mut served = Served::start(front, writer).await;
    let page = &mut served.page;
    let settled = |page: &Page| matches!(page.document("guide"), Some((note, false)) if note.contains("This could not be written."));

    page.type_line("show me how to make tea").await;
    page.until("the person to be told", Page::says_the_session_is_lost)
        .await;
    page.until("the document to be settled", settled).await;
    pen.dropped().await;

    settle().await;
    assert!(
        !served.ended.is_finished(),
        "a session that failed must not take the screen down with it"
    );
    // A page that is opened only now still finds the screen, is told what happened, and is
    // not offered an input whose lines no one would read.
    let mut late = Page::connect_any(served.addr).await;
    assert!(!late.text_mode);
    late.until("the last screen", settled).await;
    late.until("the message that stands", Page::says_the_session_is_lost)
        .await;

    // A line that was typed before the page knew is not answered, and costs it nothing.
    page.type_line("hello?").await;
    settle().await;
    assert!(page.says_the_session_is_lost());

    served.stop.send(()).unwrap();
    page.until_closed().await;
    late.until_closed().await;
    let ended = served.ended.await.unwrap();
    assert!(
        matches!(&ended, Err(RuntimeError::Session(LiveError::Provider(_)))),
        "got {ended:?}"
    );
}

#[tokio::test]
async fn a_second_amendment_before_the_first_has_begun_amends_the_document_on_screen() {
    let amend = |call_id: &str, change: &str| {
        vec![
            call(
                call_id,
                "revise_surface",
                json!({ "id": "guide", "mode": "amend", "brief": change }),
            ),
            finish(StopReason::ToolUse),
        ]
    };
    let front = ScriptedModel::new([
        vec![open_guide("call_1"), finish(StopReason::ToolUse)],
        says_nothing(),
        says_nothing(),
        amend("call_2", "Make the heading green."),
        says("Making it green."),
        amend("call_3", "Add a sixth step."),
        says("And a sixth step."),
        says("Both done."),
    ]);
    let writer = Paced::default();
    let first = writer.response();
    let second = writer.response();
    let third = writer.response();
    let mut stage = Stage::start(front.clone(), writer.clone()).await;
    let page = &mut stage.page;

    page.type_line("show me how to make tea").await;
    page.until("the surface to open", |page| page.is_writing("guide", ""))
        .await;
    first.write(GUIDE).await;
    first.finish(StopReason::EndTurn).await;
    page.until("the guide", |page| page.shows("guide", GUIDE))
        .await;
    asked(&front, 3).await;
    settle().await;

    // The second change arrives before the writer of the first has written a word.
    page.type_line("make the heading green").await;
    page.hears(Speaker::Model, "Making it green.").await;
    page.type_line("and add a sixth step").await;
    page.hears(Speaker::Model, "And a sixth step.").await;
    second.dropped().await;

    assert!(page.shows("guide", GUIDE), "the document is still whole");
    let asked_for = news(&writer.requests()[2]);
    assert!(
        asked_for.ends_with(&format!(
            "The surface shows this document now:\n\n<current_document>\n{GUIDE}\n\
             </current_document>\n\nChange to make:\nMake the heading green.\n\n\
             A change asked for afterwards: Add a sixth step."
        )),
        "the rest of the document has to be kept, so the writer needs it: {asked_for}"
    );

    third.write(GREEN_GUIDE).await;
    third.finish(StopReason::EndTurn).await;
    page.hears(Speaker::Model, "Both done.").await;
    assert!(page.shows("guide", GREEN_GUIDE));
    assert_eq!(writer.requests().len(), 3);
}

#[tokio::test]
async fn a_refusal_replaces_what_the_model_had_begun_to_say() {
    let front = ScriptedModel::new([vec![
        text("Sure, first you take"),
        finish(StopReason::Refusal),
    ]]);
    let mut stage = Stage::start(front, ScriptedModel::default()).await;
    let page = &mut stage.page;

    page.type_line("tell me something you won't").await;

    page.hears(Speaker::Model, "I can't help with that.").await;
    assert!(
        page.was_said(Speaker::Model, "Sure, first you take"),
        "what was said is settled as it stood: {:#?}",
        page.captions
    );
    let run_together: Vec<&Caption> = page
        .captions
        .iter()
        .filter(|caption| caption.text.contains("take I can't"))
        .collect();
    assert!(run_together.is_empty(), "{run_together:#?}");
}

#[tokio::test]
async fn a_writer_that_holds_nothing_back_passes_every_piece_on_as_it_comes() {
    const ENDING: &str = "<p>Enjoy.</p>";
    let front = ScriptedModel::new([
        vec![open_guide("call_1"), finish(StopReason::ToolUse)],
        says_nothing(),
        says_nothing(),
    ]);
    let reply = vec![
        text(GUIDE_START),
        text(GUIDE_REST),
        text(ENDING),
        finish(StopReason::EndTurn),
    ];
    let writer = Writer::new(ScriptedModel::new([reply]))
        .with_retry(NO_DELAY)
        .with_flush_interval(Duration::ZERO);
    let mut stage = Stage::start_with(front, writer).await;
    let page = &mut stage.page;

    page.type_line("show me how to make tea").await;

    page.until("the document to be finished", |page| {
        page.shows("guide", &format!("{GUIDE}{ENDING}"))
    })
    .await;
    assert_eq!(
        page.count_ops(|op| matches!(op, Op::AppendHtml { .. })),
        3,
        "one patch for each piece the model sent"
    );
}

#[tokio::test]
async fn a_surface_closed_and_opened_again_while_it_is_written_shows_only_the_new_document() {
    let front = ScriptedModel::new([
        vec![open_guide("call_1"), finish(StopReason::ToolUse)],
        says("One moment."),
        vec![
            call(
                "call_2",
                "arrange",
                json!({ "ops": [{ "op": "close", "id": "guide" }] }),
            ),
            open("call_3", "guide", "Timer", json!({ "kind": "fullscreen" })),
            finish(StopReason::ToolUse),
        ],
        says("A timer instead."),
        says("There."),
    ]);
    let writer = Paced::default();
    let first = writer.response();
    let second = writer.response();
    let mut stage = Stage::start(front.clone(), writer.clone()).await;
    let page = &mut stage.page;

    page.type_line("show me how to make tea").await;
    page.hears(Speaker::Model, "One moment.").await;
    first.write(GUIDE_START).await;
    page.until("the document to start", |page| {
        page.is_writing("guide", GUIDE_START)
    })
    .await;

    page.type_line("no, a timer").await;
    page.hears(Speaker::Model, "A timer instead.").await;
    first.dropped().await;
    assert!(
        page.is_writing("guide", ""),
        "nothing of the first document is carried over"
    );
    assert_eq!(page.surface("guide").title, "Timer");

    second.write(TIMER).await;
    second.finish(StopReason::EndTurn).await;
    page.hears(Speaker::Model, "There.").await;
    assert!(page.shows("guide", TIMER));
    settle().await;
    let notices: Vec<String> = front
        .requests()
        .iter()
        .map(news)
        .filter(|news| news.contains("<notice>"))
        .collect();
    assert_eq!(
        notices,
        ["<notice>The document for surface `guide` is finished and on screen.</notice>"],
        "the document that was called off is not reported"
    );
}

#[tokio::test]
async fn a_refused_arrangement_that_would_close_a_surface_leaves_its_writing_alone() {
    let front = ScriptedModel::new([
        vec![open_guide("call_1"), finish(StopReason::ToolUse)],
        says("One moment."),
        vec![
            call(
                "call_2",
                "arrange",
                json!({ "ops": [
                    { "op": "close", "id": "guide" },
                    { "op": "raise", "id": "ghost" }
                ] }),
            ),
            finish(StopReason::ToolUse),
        ],
        says("That did not work."),
        says("There it is."),
    ]);
    let writer = Paced::default();
    let pen = writer.response();
    let mut stage = Stage::start(front.clone(), writer).await;
    let page = &mut stage.page;

    page.type_line("show me how to make tea").await;
    page.hears(Speaker::Model, "One moment.").await;
    pen.write(GUIDE_START).await;
    page.until("the document to start", |page| {
        page.is_writing("guide", GUIDE_START)
    })
    .await;

    page.type_line("close it and raise the other one").await;
    page.hears(Speaker::Model, "That did not work.").await;
    assert_eq!(
        results(&front.requests()[3]),
        [(
            json!({ "error": "ops[1]: id: there is no surface with id `ghost`. On screen: `guide`. Nothing was changed." }),
            true
        )]
    );

    // The surface is still there, and its document is still being written.
    pen.write(GUIDE_REST).await;
    pen.finish(StopReason::EndTurn).await;
    page.hears(Speaker::Model, "There it is.").await;
    assert!(page.shows("guide", GUIDE));
    assert_eq!(page.count_ops(|op| matches!(op, Op::Close { .. })), 0);
}

#[tokio::test]
async fn a_failed_surface_is_revised_from_what_was_asked_for_and_not_from_its_note() {
    let front = ScriptedModel::new([
        vec![open_guide("call_1"), finish(StopReason::ToolUse)],
        says_nothing(),
        says("That did not work."),
        vec![
            call(
                "call_2",
                "revise_surface",
                json!({ "id": "guide", "mode": "amend", "brief": "Keep it to three steps." }),
            ),
            finish(StopReason::ToolUse),
        ],
        says("Trying again."),
        says("There it is."),
        vec![
            call("call_3", "look", json!({})),
            finish(StopReason::ToolUse),
        ],
        says_nothing(),
    ]);
    let writer = Paced::default();
    let first = writer.response();
    let second = writer.response();
    let mut stage = Stage::start(front.clone(), writer.clone()).await;
    let page = &mut stage.page;

    page.type_line("show me how to make tea").await;
    first.write(GUIDE_START).await;
    page.until("the document to start", |page| {
        page.is_writing("guide", GUIDE_START)
    })
    .await;
    first.fail(overloaded()).await;
    page.hears(Speaker::Model, "That did not work.").await;
    let (note, _) = page.document("guide").unwrap();
    assert!(note.contains("This could not be written."), "{note}");

    page.type_line("try again, shorter").await;
    page.hears(Speaker::Model, "Trying again.").await;
    assert!(
        page.is_writing("guide", ""),
        "the note makes way for the new document"
    );
    let asked_for = news(&writer.requests()[1]);
    assert!(
        asked_for.ends_with(&format!(
            "Brief:\n{BRIEF}\n\nA change asked for afterwards: Keep it to three steps."
        )) && !asked_for.contains("could not be written"),
        "{asked_for}"
    );

    second.write(GUIDE).await;
    second.finish(StopReason::EndTurn).await;
    page.hears(Speaker::Model, "There it is.").await;
    assert!(page.shows("guide", GUIDE));

    page.type_line("what is on screen?").await;
    asked(&front, 8).await;
    assert_eq!(
        results(&front.requests()[7])[0].0["screen"]["back_to_front"][0]["document"],
        "complete"
    );
}

const RETRYING: &str = "One moment, I'm having trouble reaching the model I think with.";

fn amend(call_id: &str, change: &str) -> StreamItem {
    call(
        call_id,
        "revise_surface",
        json!({ "id": "guide", "mode": "amend", "brief": change }),
    )
}

#[tokio::test]
async fn a_second_amendment_after_the_first_has_begun_amends_the_document_that_was_whole() {
    let front = ScriptedModel::new([
        vec![open_guide("call_1"), finish(StopReason::ToolUse)],
        says_nothing(),
        says_nothing(),
        vec![
            amend("call_2", "Make the heading green."),
            finish(StopReason::ToolUse),
        ],
        says("Making it green."),
        vec![
            amend("call_3", "Add a sixth step."),
            finish(StopReason::ToolUse),
        ],
        says("And a sixth step."),
        says("That did not work."),
    ]);
    let writer = Paced::default();
    let first = writer.response();
    let second = writer.response();
    let third = writer.response();
    let mut stage = Stage::start(front.clone(), writer.clone()).await;
    let page = &mut stage.page;

    page.type_line("show me how to make tea").await;
    page.until("the surface to open", |page| page.is_writing("guide", ""))
        .await;
    first.write(GUIDE).await;
    first.finish(StopReason::EndTurn).await;
    page.until("the guide", |page| page.shows("guide", GUIDE))
        .await;
    asked(&front, 3).await;
    settle().await;

    // The first amendment has begun to arrive when the second is asked for.
    page.type_line("make the heading green").await;
    page.hears(Speaker::Model, "Making it green.").await;
    second.write(GREEN_GUIDE).await;
    page.until("the green guide to start", |page| {
        page.is_writing("guide", GREEN_GUIDE)
    })
    .await;
    page.type_line("and add a sixth step").await;
    page.hears(Speaker::Model, "And a sixth step.").await;
    second.dropped().await;

    assert!(
        page.shows("guide", GUIDE),
        "the whole document is back on screen until the new one starts to arrive: {:?}",
        page.document("guide")
    );
    let asked_for = news(&writer.requests()[2]);
    assert!(
        asked_for.ends_with(&format!(
            "The surface shows this document now:\n\n<current_document>\n{GUIDE}\n\
             </current_document>\n\nChange to make:\nMake the heading green.\n\n\
             A change asked for afterwards: Add a sixth step."
        )),
        "both changes are made to the document that was whole: {asked_for}"
    );

    // And that document is what a failure goes back to.
    third.write("<!doctype html><h1>Six").await;
    page.until("the new document to start", |page| {
        page.is_writing("guide", "<!doctype html><h1>Six")
    })
    .await;
    third.fail(ModelError::ConnectionLost(None)).await;
    page.hears(Speaker::Model, "That did not work.").await;
    assert!(page.shows("guide", GUIDE));
    assert!(
        news(&front.requests()[7]).contains("The surface still shows the document it had before"),
        "{}",
        news(&front.requests()[7])
    );
    assert_eq!(writer.requests().len(), 3);
}

#[tokio::test]
async fn the_sentence_about_retrying_is_replaced_by_what_the_model_says_next() {
    let busy = || ScriptedResponse::rejected(overloaded());
    let front = ScriptedModel::new([
        // The request that carries a line.
        busy(),
        busy(),
        vec![
            text("Putting up a guide."),
            open_guide("call_1"),
            finish(StopReason::ToolUse),
        ]
        .into(),
        // The one that carries the result of a call.
        busy(),
        busy(),
        says("It is being written now.").into(),
        // The one that carries a notice.
        busy(),
        busy(),
        says("There it is.").into(),
    ]);
    let writer = Paced::default();
    let pen = writer.response();
    let mut stage = Stage::start(front.clone(), writer).await;
    let page = &mut stage.page;

    page.type_line("show me how to make tea").await;
    page.hears(Speaker::Model, RETRYING).await;
    page.hears(Speaker::Model, "Putting up a guide.").await;
    page.hears(Speaker::Model, "It is being written now.").await;
    pen.write(GUIDE).await;
    pen.finish(StopReason::EndTurn).await;
    page.hears(Speaker::Model, "There it is.").await;

    assert_eq!(front.requests().len(), 9);
    let glued: Vec<&Caption> = page
        .captions
        .iter()
        .filter(|caption| caption.text.contains(RETRYING) && !caption.text.ends_with(RETRYING))
        .collect();
    assert!(
        glued.is_empty(),
        "nothing may be added to that sentence: {glued:#?}"
    );
}

#[tokio::test]
async fn a_refusal_after_a_call_stands_alone() {
    let front = ScriptedModel::new([vec![
        text("Putting up a guide."),
        open_guide("call_1"),
        finish(StopReason::Refusal),
    ]]);
    let mut stage = Stage::start(front, ScriptedModel::default()).await;
    let page = &mut stage.page;

    page.type_line("show me something you won't").await;

    page.hears(Speaker::Model, "I can't help with that.").await;
    assert!(
        page.scene.surfaces().is_empty(),
        "the call of a refused turn is not carried out"
    );
    let run_together: Vec<&Caption> = page
        .captions
        .iter()
        .filter(|caption| caption.text.contains("guide. I can't"))
        .collect();
    assert!(run_together.is_empty(), "{run_together:#?}");
}

#[tokio::test]
async fn a_refusal_in_the_turn_after_a_call_stands_alone_as_well() {
    let front = ScriptedModel::new([
        vec![
            text("Putting up a guide."),
            open_guide("call_1"),
            finish(StopReason::ToolUse),
        ],
        vec![finish(StopReason::Refusal)],
    ]);
    let writer = Paced::default();
    let pen = writer.response();
    let mut stage = Stage::start(front, writer).await;
    let page = &mut stage.page;

    page.type_line("show me something you won't").await;

    page.hears(Speaker::Model, "I can't help with that.").await;
    assert!(
        page.was_said(Speaker::Model, "Putting up a guide.") && page.is_writing("guide", ""),
        "the turn before the refusal stands, and its call was carried out"
    );
    let run_together: Vec<&Caption> = page
        .captions
        .iter()
        .filter(|caption| caption.text.contains("guide. I can't"))
        .collect();
    assert!(run_together.is_empty(), "{run_together:#?}");
    drop(pen);
}

/// A change of exactly the longest length a call may ask for, which `number` tells apart.
fn longest_change(number: usize) -> String {
    let start = format!("Change {number}: ");
    format!("{start}{}", "x".repeat(8_000 - start.len()))
}

#[tokio::test]
async fn changes_that_wait_for_a_writer_are_limited_and_one_too_many_is_refused() {
    let front = ScriptedModel::new([
        vec![open_guide("call_1"), finish(StopReason::ToolUse)],
        says_nothing(),
        says_nothing(),
        vec![
            amend("call_2", &longest_change(1)),
            amend("call_3", &longest_change(2)),
            amend("call_4", &longest_change(3)),
            finish(StopReason::ToolUse),
        ],
        says("Two of those are on their way."),
        says("Done."),
    ]);
    let writer = Paced::answering_every_request();
    let first = writer.response();
    let mut stage = Stage::start(front.clone(), writer.clone()).await;
    let page = &mut stage.page;

    page.type_line("show me how to make tea").await;
    page.until("the surface to open", |page| page.is_writing("guide", ""))
        .await;
    first.write(GUIDE).await;
    first.finish(StopReason::EndTurn).await;
    page.until("the guide", |page| page.shows("guide", GUIDE))
        .await;
    asked(&front, 3).await;
    settle().await;

    // Three changes arrive in one turn, so the writer of each is called off by the next.
    page.type_line("three long changes").await;
    page.hears(Speaker::Model, "Two of those are on their way.")
        .await;

    let answered = results(&front.requests()[4]);
    assert_eq!(answered[0].0["status"], "writing");
    assert_eq!(answered[1].0["status"], "writing");
    assert_eq!(
        answered[2],
        (
            json!({ "error": "brief: with this one, the changes waiting to be made to surface `guide` come to 24000 characters, and the most is 16000. Nothing was changed. Wait for the notice that its document is finished and ask for this change then, or use mode \"replace\" with a brief that says everything the document should show." }),
            true
        )
    );
    assert!(page.shows("guide", GUIDE), "the document is still whole");

    // The refused change stopped nothing: the two before it are made to the whole document.
    let both = format!(
        "<current_document>\n{GUIDE}\n</current_document>\n\nChange to make:\n{}\n\n\
         A change asked for afterwards: {}",
        longest_change(1),
        longest_change(2)
    );
    let (_, second) = the_writing_left(&writer, 1, &both).await;
    let written = writer.requests().len();
    second.write(GREEN_GUIDE).await;
    second.finish(StopReason::EndTurn).await;
    page.hears(Speaker::Model, "Done.").await;
    assert!(page.shows("guide", GREEN_GUIDE));
    nothing_more_is_written(&writer, written).await;
}

#[tokio::test]
async fn a_document_that_was_never_whole_refuses_a_change_it_could_not_keep() {
    let front = ScriptedModel::new([
        vec![open_guide("call_1"), finish(StopReason::ToolUse)],
        says("One moment."),
        vec![
            amend("call_2", &longest_change(1)),
            amend("call_3", &longest_change(2)),
            amend("call_4", &longest_change(3)),
            finish(StopReason::ToolUse),
        ],
        says("Two of those are on their way."),
        says("Done."),
    ]);
    let writer = Paced::answering_every_request();
    let first = writer.response();
    let mut stage = Stage::start(front.clone(), writer.clone()).await;
    let page = &mut stage.page;

    // The first document is still being written when the changes are asked for, so each of
    // them starts it over from the brief and every change so far.
    page.type_line("show me how to make tea").await;
    page.hears(Speaker::Model, "One moment.").await;
    first.write(GUIDE_START).await;
    page.until("the document to start", |page| {
        page.is_writing("guide", GUIDE_START)
    })
    .await;
    page.type_line("three long changes").await;
    page.hears(Speaker::Model, "Two of those are on their way.")
        .await;
    first.dropped().await;

    let answered = results(&front.requests()[3]);
    assert_eq!(answered[0].0["status"], "writing");
    assert_eq!(answered[1].0["status"], "writing");
    assert_eq!(
        answered[2],
        (
            json!({ "error": "brief: surface `guide` has no finished document to make a change to, so it would be written again from its brief and every change asked for since. With this one those changes come to 24000 characters, and the most is 16000. Nothing was changed. Use mode \"replace\" with a brief that says everything the document should show." }),
            true
        )
    );

    // Nothing that was accepted is missing from what the document is written from.
    let both = format!(
        "Brief:\n{BRIEF}\n\nA change asked for afterwards: {}\n\n\
         A change asked for afterwards: {}",
        longest_change(1),
        longest_change(2)
    );
    let (_, second) = the_writing_left(&writer, 1, &both).await;
    let written = writer.requests().len();
    second.write(GUIDE).await;
    second.finish(StopReason::EndTurn).await;
    page.hears(Speaker::Model, "Done.").await;
    assert!(page.shows("guide", GUIDE));
    nothing_more_is_written(&writer, written).await;
}

#[tokio::test]
async fn the_writer_is_told_the_shape_of_the_stage_a_page_reported() {
    let front = ScriptedModel::new([
        vec![
            open_guide("call_1"),
            open(
                "call_2",
                "timer",
                "Timer",
                json!({ "kind": "region", "x": 0.5, "y": 0, "w": 0.5, "h": 1 }),
            ),
            finish(StopReason::ToolUse),
        ],
        says("Two things coming."),
    ]);
    let writer = Paced::default();
    let pens = [writer.response(), writer.response()];
    let mut stage = Stage::start(front, writer.clone()).await;
    let page = &mut stage.page;

    // A page in text mode at 1280 by 720, where the input's band leaves the stage 640 tall.
    page.report_stage(1280, 640).await;
    page.type_line("a tea guide and a timer").await;
    page.hears(Speaker::Model, "Two things coming.").await;

    let asked_for: Vec<String> = writer.requests().iter().map(news).collect();
    assert!(
        asked_for[0].starts_with(
            "Surface title: Tea guide\nWhere it sits: the surface fills the whole screen, which \
             makes its viewport about 2.0 times as wide as it is tall.\n"
        ),
        "{}",
        asked_for[0]
    );
    assert!(
        asked_for[1].contains("which makes its viewport about 1.0 times as wide as it is tall."),
        "{}",
        asked_for[1]
    );
    assert!(
        asked_for.iter().all(|asked| !asked.contains("16:9")),
        "{asked_for:#?}"
    );
    drop(pens);
}

fn region(x: f64, y: f64, w: f64, h: f64) -> Value {
    json!({ "kind": "region", "x": x, "y": y, "w": w, "h": h })
}

/// One call that gives each of these surfaces a placement, in order.
fn places(call_id: &str, placements: &[(&str, Value)]) -> StreamItem {
    let ops: Vec<Value> = placements
        .iter()
        .map(|(surface, placement)| json!({ "op": "place", "id": surface, "placement": placement }))
        .collect();
    call(call_id, "arrange", json!({ "ops": ops }))
}

/// A turn that puts the guide in the left half of the screen.
fn guide_to_the_left(call_id: &str) -> Vec<StreamItem> {
    vec![
        places(call_id, &[("guide", region(0.0, 0.0, 0.5, 1.0))]),
        finish(StopReason::ToolUse),
    ]
}

/// What a writer is asked when it is to fit `document` to the left half of the screen.
fn refit_for_the_left_half(document: &str) -> String {
    format!(
        "Surface title: Tea guide\n{IN_THE_LEFT_HALF}\n\nThe surface shows this document now:\n\n\
         <current_document>\n{document}\n</current_document>\n\nChange to make:\n{REFIT}"
    )
}

/// Asks for the guide, which fills the screen, and has `pen` write it to its end. The front
/// model has made three requests by then: the line, the result of its call, and the notice.
async fn guide_written(page: &mut Page, front: &ScriptedModel, pen: Pen) {
    page.type_line("show me how to make tea").await;
    page.until("the surface to open", |page| page.is_writing("guide", ""))
        .await;
    pen.write(GUIDE).await;
    pen.finish(StopReason::EndTurn).await;
    page.until("the guide", |page| page.shows("guide", GUIDE))
        .await;
    asked(front, 3).await;
    settle().await;
}

/// Every notice the front model was sent, in order.
fn notices(front: &ScriptedModel) -> Vec<String> {
    front
        .requests()
        .iter()
        .map(news)
        .filter(|news| news.contains("<notice>"))
        .collect()
}

/// Waits until the writer has made a request, its request number `from` or a later one, that
/// ends in `ending`. Gives what that request asked for and the pen that answers it, once every
/// other request from `from` on is seen to have been called off.
///
/// It is for a turn that starts a writer and calls it off again. Whether such a writer asked
/// its model first is up to the scheduler, so the requests of the turn cannot be counted, and
/// the one that is left is known by what it asks for. `writer` has to be a model that answers
/// every request.
async fn the_writing_left(writer: &Paced, from: usize, ending: &str) -> (String, Pen) {
    let found = || {
        let wanted = |request: &Request| news(request).ends_with(ending);
        let last = writer.requests().iter().rposition(wanted);
        last.filter(|number| *number >= from)
    };
    eventually("the writer to be asked for what the turn came to", || {
        found().is_some()
    })
    .await;
    let left = found().expect("the request was found a moment ago");
    let requests = writer.requests();
    for called_off in (from..requests.len()).filter(|number| *number != left) {
        writer.pen_of(called_off).dropped().await;
    }
    (news(&requests[left]), writer.pen_of(left))
}

/// Lets everything run to rest and checks that the writer was asked for nothing since it had
/// made `written` requests. A model that answers every request would answer one that should
/// never have been made, so a test that uses one has to look for it.
async fn nothing_more_is_written(writer: &Paced, written: usize) {
    settle().await;
    assert_eq!(
        writer.requests().len(),
        written,
        "the writer was asked for something more: {:#?}",
        writer.requests()[written..]
            .iter()
            .map(news)
            .collect::<Vec<_>>()
    );
}

#[tokio::test]
async fn a_reshaped_surface_has_its_document_written_again_to_fit() {
    let front = ScriptedModel::new([
        vec![open_guide("call_1"), finish(StopReason::ToolUse)],
        says_nothing(),
        says_nothing(),
        guide_to_the_left("call_2"),
        says("On the left now."),
        vec![
            call("call_3", "look", json!({})),
            finish(StopReason::ToolUse),
        ],
        says_nothing(),
    ]);
    let writer = Paced::default();
    let first = writer.response();
    let second = writer.response();
    let mut stage = Stage::start(front.clone(), writer.clone()).await;
    let page = &mut stage.page;
    guide_written(page, &front, first).await;

    page.type_line("put it on the left").await;
    page.hears(Speaker::Model, "On the left now.").await;

    assert_eq!(page.surface("guide").placement, left_half());
    assert_eq!(
        results(&front.requests()[4]),
        [(
            json!({
                "status": "done",
                "rewriting_to_fit": ["guide"],
                "screen": {
                    "back_to_front": [{
                        "id": "guide",
                        "title": "Tea guide",
                        "placement": { "kind": "region", "x": 0.0, "y": 0.0, "w": 0.5, "h": 1.0 },
                        "document": "writing"
                    }]
                }
            }),
            false
        )]
    );
    // The document it had stays, complete, until the new one starts to arrive.
    assert!(page.shows("guide", GUIDE));
    assert_eq!(page.count_ops(|op| matches!(op, Op::SetContent { .. })), 0);
    let written = writer.requests();
    assert_eq!(
        written.len(),
        2,
        "one request, for the one reshaped surface"
    );
    assert_eq!(written[1].system, WRITER_INSTRUCTIONS);
    assert_eq!(news(&written[1]), refit_for_the_left_half(GUIDE));

    second.write(FITTED_GUIDE).await;
    page.until("the new document to start", |page| {
        page.is_writing("guide", FITTED_GUIDE)
    })
    .await;
    second.finish(StopReason::EndTurn).await;
    page.until("the new document to be finished", |page| {
        page.shows("guide", FITTED_GUIDE)
    })
    .await;
    settle().await;
    assert_eq!(writer.requests().len(), 2);

    // Nobody asked for the fitting, so the front model is given no turn over it.
    assert_eq!(front.requests().len(), 5, "{:#?}", notices(&front));
    // What it is told of the screen from then on shows the document as complete.
    page.type_line("what is on screen?").await;
    asked(&front, 7).await;
    assert_eq!(
        results(&front.requests()[6])[0].0["screen"]["back_to_front"][0]["document"],
        "complete"
    );
    assert_eq!(notices(&front).len(), 1, "{:#?}", notices(&front));
}

#[tokio::test]
async fn a_move_or_a_nudge_has_nothing_written_until_nudges_add_up_to_a_reshape() {
    let nudge = |call_id: &str, x: f64, w: f64| {
        vec![
            places(call_id, &[("guide", region(x, 0.0, w, 1.0))]),
            finish(StopReason::ToolUse),
        ]
    };
    let front = ScriptedModel::new([
        vec![open_guide("call_1"), finish(StopReason::ToolUse)],
        says_nothing(),
        says_nothing(),
        nudge("call_2", 0.0, 0.9),
        says("A little narrower."),
        nudge("call_3", 0.1, 0.9),
        says("Moved across."),
        nudge("call_4", 0.1, 0.8),
        says("Narrower still."),
    ]);
    let writer = Paced::default();
    let first = writer.response();
    let second = writer.response();
    let mut stage = Stage::start(front.clone(), writer.clone()).await;
    let page = &mut stage.page;
    guide_written(page, &front, first).await;

    // A tenth narrower, and then the same size somewhere else.
    page.type_line("a little narrower").await;
    page.hears(Speaker::Model, "A little narrower.").await;
    page.type_line("and over to the right").await;
    page.hears(Speaker::Model, "Moved across.").await;
    settle().await;

    for request in [4, 6] {
        let (result, is_error) = &results(&front.requests()[request])[0];
        assert!(!is_error);
        assert_eq!(result["status"], "done");
        assert_eq!(result.get("rewriting_to_fit"), None, "{result}");
        assert_eq!(result["screen"]["back_to_front"][0]["document"], "complete");
    }
    assert_eq!(writer.requests().len(), 1, "nothing was written again");
    assert!(page.shows("guide", GUIDE));

    // Another tenth of the screen is little by itself, but the document was laid out for the
    // whole screen, and the surface is now a fifth narrower than that.
    page.type_line("narrower still").await;
    page.hears(Speaker::Model, "Narrower still.").await;

    assert_eq!(
        results(&front.requests()[8])[0].0["rewriting_to_fit"],
        json!(["guide"])
    );
    let written = writer.requests();
    assert_eq!(written.len(), 2);
    let asked_for = news(&written[1]);
    assert!(
        asked_for.contains("It covers 80% of the screen's width and 100% of its height")
            && asked_for.ends_with(&format!("Change to make:\n{REFIT}")),
        "{asked_for}"
    );
    second.write(FITTED_GUIDE).await;
    second.finish(StopReason::EndTurn).await;
    page.until("the guide to fit", |page| page.shows("guide", FITTED_GUIDE))
        .await;

    assert!(matches!(stage.stop().await, Ok(())));
}

/// A guide that fills the screen and a small timer over it, both asked for in one turn.
fn open_guide_and_timer() -> Vec<StreamItem> {
    vec![
        open_guide("call_1"),
        open("call_2", "timer", "Timer", region(0.6, 0.1, 0.3, 0.3)),
        finish(StopReason::ToolUse),
    ]
}

/// Has both documents of [`open_guide_and_timer`] written to their ends. The front model has
/// made four requests by then.
async fn guide_and_timer_written(page: &mut Page, front: &ScriptedModel, guide: Pen, timer: Pen) {
    page.type_line("a tea guide and a timer").await;
    page.hears(Speaker::Model, "Two things coming.").await;
    guide.write(GUIDE).await;
    guide.finish(StopReason::EndTurn).await;
    asked(front, 3).await;
    timer.write(TIMER).await;
    timer.finish(StopReason::EndTurn).await;
    asked(front, 4).await;
    settle().await;
}

#[tokio::test]
async fn every_surface_that_one_call_reshapes_is_written_again() {
    let front = ScriptedModel::new([
        open_guide_and_timer(),
        says("Two things coming."),
        says_nothing(),
        says_nothing(),
        vec![
            places(
                "call_3",
                &[
                    ("guide", region(0.0, 0.0, 0.5, 1.0)),
                    ("timer", region(0.5, 0.0, 0.5, 1.0)),
                ],
            ),
            finish(StopReason::ToolUse),
        ],
        says("Side by side now."),
    ]);
    let writer = Paced::default();
    let guide = writer.response();
    let timer = writer.response();
    let guide_fitted = writer.response();
    let timer_fitted = writer.response();
    let mut stage = Stage::start(front.clone(), writer.clone()).await;
    let page = &mut stage.page;
    guide_and_timer_written(page, &front, guide, timer).await;

    page.type_line("put them side by side").await;
    page.hears(Speaker::Model, "Side by side now.").await;

    let (result, is_error) = &results(&front.requests()[5])[0];
    assert!(!is_error);
    assert_eq!(result["status"], "done");
    assert_eq!(result["rewriting_to_fit"], json!(["guide", "timer"]));
    let documents: Vec<&Value> = result["screen"]["back_to_front"]
        .as_array()
        .unwrap()
        .iter()
        .map(|surface| &surface["document"])
        .collect();
    assert_eq!(documents, ["writing", "writing"]);
    assert!(page.shows("guide", GUIDE) && page.shows("timer", TIMER));

    let written = writer.requests();
    assert_eq!(written.len(), 4);
    assert_eq!(news(&written[2]), refit_for_the_left_half(GUIDE));
    let for_the_timer = news(&written[3]);
    assert!(
        for_the_timer.starts_with("Surface title: Timer\n")
            && for_the_timer.contains("with its left edge 50% of the way across")
            && for_the_timer.ends_with(&format!(
                "<current_document>\n{TIMER}\n</current_document>\n\nChange to make:\n{REFIT}"
            )),
        "{for_the_timer}"
    );

    // Each is finished by itself, and neither costs the front model a turn.
    timer_fitted.write(FITTED_TIMER).await;
    timer_fitted.finish(StopReason::EndTurn).await;
    page.until("the timer to fit", |page| page.shows("timer", FITTED_TIMER))
        .await;
    assert!(page.shows("guide", GUIDE), "the guide still waits");
    guide_fitted.write(FITTED_GUIDE).await;
    guide_fitted.finish(StopReason::EndTurn).await;
    page.until("the guide to fit", |page| page.shows("guide", FITTED_GUIDE))
        .await;
    settle().await;

    assert_eq!(front.requests().len(), 6);
    assert_eq!(notices(&front).len(), 2, "{:#?}", notices(&front));
}

#[tokio::test]
async fn a_surface_reshaped_while_its_document_is_written_starts_over_for_the_new_shape() {
    let front = ScriptedModel::new([
        vec![open_guide("call_1"), finish(StopReason::ToolUse)],
        says("One moment."),
        guide_to_the_left("call_2"),
        says("On the left now."),
        says("There it is."),
    ]);
    let writer = Paced::default();
    let first = writer.response();
    let second = writer.response();
    let mut stage = Stage::start(front.clone(), writer.clone()).await;
    let page = &mut stage.page;

    page.type_line("show me how to make tea").await;
    page.hears(Speaker::Model, "One moment.").await;
    first.write(GUIDE_START).await;
    page.until("the document to start", |page| {
        page.is_writing("guide", GUIDE_START)
    })
    .await;

    page.type_line("put it on the left").await;
    page.hears(Speaker::Model, "On the left now.").await;
    first.dropped().await;

    assert!(
        page.is_writing("guide", ""),
        "what was written for the whole screen makes way"
    );
    let (result, _) = &results(&front.requests()[3])[0];
    assert_eq!(result["rewriting_to_fit"], json!(["guide"]));
    assert_eq!(result["screen"]["back_to_front"][0]["document"], "writing");
    // Nothing of it was ever whole, so it is written from its brief, for the shape it has now.
    assert_eq!(writer.requests().len(), 2);
    assert_eq!(
        news(&writer.requests()[1]),
        format!("Surface title: Tea guide\n{IN_THE_LEFT_HALF}\n\nBrief:\n{BRIEF}")
    );

    second.write(GUIDE).await;
    second.finish(StopReason::EndTurn).await;
    page.hears(Speaker::Model, "There it is.").await;
    assert!(page.shows("guide", GUIDE));
    settle().await;
    assert_eq!(
        notices(&front),
        ["<notice>The document for surface `guide` is finished and on screen.</notice>"],
        "it is the document the person is waiting for, and is reported as that"
    );
}

#[tokio::test]
async fn a_failed_surface_that_is_reshaped_keeps_its_note_and_has_nothing_written() {
    let front = ScriptedModel::new([
        vec![open_guide("call_1"), finish(StopReason::ToolUse)],
        says_nothing(),
        says("That did not work."),
        guide_to_the_left("call_2"),
        says("On the left now."),
    ]);
    let writer = Paced::default();
    let pen = writer.response();
    let mut stage = Stage::start(front.clone(), writer.clone()).await;
    let page = &mut stage.page;

    page.type_line("show me how to make tea").await;
    pen.write(GUIDE_START).await;
    page.until("the document to start", |page| {
        page.is_writing("guide", GUIDE_START)
    })
    .await;
    pen.fail(overloaded()).await;
    page.hears(Speaker::Model, "That did not work.").await;

    page.type_line("put it on the left").await;
    page.hears(Speaker::Model, "On the left now.").await;
    settle().await;

    assert_eq!(page.surface("guide").placement, left_half());
    assert_eq!(
        results(&front.requests()[4]),
        [(
            json!({
                "status": "done",
                "screen": {
                    "back_to_front": [{
                        "id": "guide",
                        "title": "Tea guide",
                        "placement": { "kind": "region", "x": 0.0, "y": 0.0, "w": 0.5, "h": 1.0 },
                        "document": "failed"
                    }]
                }
            }),
            false
        )]
    );
    let (note, open) = page.document("guide").unwrap();
    assert!(
        !open && note.contains("This could not be written."),
        "{note}"
    );
    assert_eq!(
        writer.requests().len(),
        1,
        "trying again is for the front model to ask for"
    );
    assert_eq!(notices(&front).len(), 1);
}

#[tokio::test]
async fn a_surface_reshaped_and_closed_by_one_call_is_closed_and_the_others_are_written_again() {
    let front = ScriptedModel::new([
        open_guide_and_timer(),
        says("Two things coming."),
        says_nothing(),
        says_nothing(),
        vec![
            call(
                "call_3",
                "arrange",
                json!({ "ops": [
                    { "op": "place", "id": "timer", "placement": region(0.5, 0.0, 0.5, 1.0) },
                    { "op": "place", "id": "guide", "placement": region(0.0, 0.0, 0.5, 1.0) },
                    { "op": "close", "id": "timer" }
                ] }),
            ),
            finish(StopReason::ToolUse),
        ],
        says("Just the guide, on the left."),
    ]);
    let writer = Paced::default();
    let guide = writer.response();
    let timer = writer.response();
    let guide_fitted = writer.response();
    let mut stage = Stage::start(front.clone(), writer.clone()).await;
    let page = &mut stage.page;
    guide_and_timer_written(page, &front, guide, timer).await;

    page.type_line("the guide on the left, and no timer").await;
    page.hears(Speaker::Model, "Just the guide, on the left.")
        .await;

    assert_eq!(page.scene.surfaces().len(), 1);
    let (result, is_error) = &results(&front.requests()[5])[0];
    assert!(!is_error);
    assert_eq!(result["rewriting_to_fit"], json!(["guide"]));
    assert_eq!(
        result["screen"]["back_to_front"].as_array().unwrap().len(),
        1
    );

    guide_fitted.write(FITTED_GUIDE).await;
    guide_fitted.finish(StopReason::EndTurn).await;
    page.until("the guide to fit", |page| page.shows("guide", FITTED_GUIDE))
        .await;
    settle().await;
    let written = writer.requests();
    assert_eq!(written.len(), 3, "nothing was written for the closed timer");
    assert_eq!(news(&written[2]), refit_for_the_left_half(GUIDE));
    assert_eq!(notices(&front).len(), 2);
}

#[tokio::test]
async fn a_refit_that_fails_leaves_the_document_that_was_there_and_the_front_model_is_told() {
    let front = ScriptedModel::new([
        vec![open_guide("call_1"), finish(StopReason::ToolUse)],
        says_nothing(),
        says_nothing(),
        guide_to_the_left("call_2"),
        says("On the left now."),
        says("It may look cramped for a moment. Shall I tidy it up?"),
        vec![
            places("call_3", &[("guide", region(0.0, 0.0, 0.55, 1.0))]),
            finish(StopReason::ToolUse),
        ],
        says("A touch wider."),
    ]);
    let writer = Paced::default();
    let first = writer.response();
    let second = writer.response();
    let third = writer.response();
    let mut stage = Stage::start(front.clone(), writer.clone()).await;
    let page = &mut stage.page;
    guide_written(page, &front, first).await;

    page.type_line("put it on the left").await;
    page.hears(Speaker::Model, "On the left now.").await;
    second.write("<!doctype html><h1>A pot").await;
    page.until("the new document to start", |page| {
        page.is_writing("guide", "<!doctype html><h1>A pot")
    })
    .await;
    second.fail(ModelError::ConnectionLost(None)).await;

    page.hears(
        Speaker::Model,
        "It may look cramped for a moment. Shall I tidy it up?",
    )
    .await;
    assert!(page.shows("guide", GUIDE), "{:?}", page.document("guide"));
    assert_eq!(page.surface("guide").placement, left_half());
    assert_eq!(
        news(&front.requests()[5]),
        "<notice>Fitting the document for surface `guide` to the surface's new shape failed: \
         the writing broke off before the end. The surface still shows the document it had \
         before, laid out for the old shape, so it may not sit well in the new one. The fitting \
         was not something the person asked for. Tell the person in a few words that it may not fit its new \
         place well yet. Offer to try again, which you do with revise_surface in mode \
         \"amend\", asking for the same content laid out to fit.</notice>"
    );

    // The document on screen is still the one laid out for the whole screen, so the next
    // change to the surface's size has it fitted, however small that change is.
    page.type_line("a touch wider").await;
    page.hears(Speaker::Model, "A touch wider.").await;
    assert_eq!(
        results(&front.requests()[7])[0].0["rewriting_to_fit"],
        json!(["guide"])
    );
    let written = writer.requests();
    assert_eq!(written.len(), 3);
    let asked_for = news(&written[2]);
    assert!(
        asked_for.contains("It covers 55% of the screen's width")
            && asked_for.ends_with(&format!(
                "<current_document>\n{GUIDE}\n</current_document>\n\nChange to make:\n{REFIT}"
            )),
        "{asked_for}"
    );
    third.write(FITTED_GUIDE).await;
    third.finish(StopReason::EndTurn).await;
    page.until("the guide to fit", |page| page.shows("guide", FITTED_GUIDE))
        .await;
    settle().await;
    assert_eq!(notices(&front).len(), 2, "only the failure was reported");
}

#[tokio::test]
async fn a_reshape_joins_an_amendment_that_waits_or_has_begun() {
    let front = ScriptedModel::new([
        vec![open_guide("call_1"), finish(StopReason::ToolUse)],
        says_nothing(),
        says_nothing(),
        vec![
            amend("call_2", "Make the heading green."),
            finish(StopReason::ToolUse),
        ],
        says("Making it green."),
        guide_to_the_left("call_3"),
        says("On the left now."),
        vec![
            places("call_4", &[("guide", json!({ "kind": "fullscreen" }))]),
            finish(StopReason::ToolUse),
        ],
        says("The whole screen again."),
        says("Green now."),
    ]);
    let writer = Paced::default();
    let first = writer.response();
    let second = writer.response();
    let third = writer.response();
    let fourth = writer.response();
    let mut stage = Stage::start(front.clone(), writer.clone()).await;
    let page = &mut stage.page;
    guide_written(page, &front, first).await;

    // The surface changes shape before the writer of the amendment has written a word.
    page.type_line("make the heading green").await;
    page.hears(Speaker::Model, "Making it green.").await;
    page.type_line("put it on the left").await;
    page.hears(Speaker::Model, "On the left now.").await;
    second.dropped().await;

    assert!(page.shows("guide", GUIDE), "the document is still whole");
    assert_eq!(
        results(&front.requests()[6])[0].0["rewriting_to_fit"],
        json!(["guide"])
    );
    let green_and_fitted = format!(
        "The surface shows this document now:\n\n<current_document>\n{GUIDE}\n\
         </current_document>\n\nChange to make:\nMake the heading green.\n\n\
         A change asked for afterwards: {REFIT}"
    );
    assert_eq!(
        news(&writer.requests()[2]),
        format!("Surface title: Tea guide\n{IN_THE_LEFT_HALF}\n\n{green_and_fitted}")
    );

    // It changes shape again once that writer's document has begun to arrive.
    third.write(GREEN_GUIDE).await;
    page.until("the green guide to start", |page| {
        page.is_writing("guide", GREEN_GUIDE)
    })
    .await;
    page.type_line("no, the whole screen").await;
    page.hears(Speaker::Model, "The whole screen again.").await;
    third.dropped().await;

    assert!(
        page.shows("guide", GUIDE),
        "the whole document is back on screen until the new one starts to arrive: {:?}",
        page.document("guide")
    );
    // That document was written for the whole screen, which the surface fills again. So the
    // change that was asked for is kept, and nothing is left to fit.
    assert_eq!(
        news(&writer.requests()[3]),
        format!(
            "Surface title: Tea guide\nWhere it sits: the surface fills the whole screen, a \
             television in landscape, most often 16:9.\n\nThe surface shows this document \
             now:\n\n<current_document>\n{GUIDE}\n</current_document>\n\nChange to make:\n\
             Make the heading green."
        )
    );
    let (result, _) = &results(&front.requests()[8])[0];
    assert_eq!(result.get("rewriting_to_fit"), None, "{result}");
    assert_eq!(result["screen"]["back_to_front"][0]["document"], "writing");

    fourth.write(GREEN_GUIDE).await;
    fourth.finish(StopReason::EndTurn).await;
    page.hears(Speaker::Model, "Green now.").await;
    assert!(page.shows("guide", GREEN_GUIDE));
    assert_eq!(writer.requests().len(), 4);
    assert_eq!(
        notices(&front)[1],
        "<notice>The document for surface `guide` is finished and on screen.</notice>",
        "the document holds a change the person asked for, and is reported as that"
    );
}

#[tokio::test]
async fn a_refit_is_never_refused_for_the_changes_that_wait() {
    let front = ScriptedModel::new([
        vec![open_guide("call_1"), finish(StopReason::ToolUse)],
        says_nothing(),
        says_nothing(),
        vec![
            amend("call_2", &longest_change(1)),
            amend("call_3", &longest_change(2)),
            places("call_4", &[("guide", region(0.0, 0.0, 0.5, 1.0))]),
            amend("call_5", &longest_change(3)),
            finish(StopReason::ToolUse),
        ],
        says("Two of those are on their way."),
        says("Done."),
    ]);
    let writer = Paced::answering_every_request();
    let first = writer.response();
    let mut stage = Stage::start(front.clone(), writer.clone()).await;
    let page = &mut stage.page;
    guide_written(page, &front, first).await;

    // As many changes wait as may, and then the surface changes shape.
    page.type_line("two long changes, on the left, and a third")
        .await;
    page.hears(Speaker::Model, "Two of those are on their way.")
        .await;

    let answered = results(&front.requests()[4]);
    assert_eq!(answered[0].0["status"], "writing");
    assert_eq!(answered[1].0["status"], "writing");
    assert!(!answered[2].1, "the arrangement happens");
    assert_eq!(answered[2].0["status"], "done");
    assert_eq!(answered[2].0["rewriting_to_fit"], json!(["guide"]));
    assert_eq!(page.surface("guide").placement, left_half());
    // The refit took no room from what the front model may ask for: a third change is one
    // too many with or without it.
    assert!(answered[3].1);
    let refusal = answered[3].0["error"].as_str().unwrap();
    assert!(
        refusal.contains("come to 24000 characters, and the most is 16000"),
        "{refusal}"
    );

    let both_and_fitted = format!(
        "<current_document>\n{GUIDE}\n</current_document>\n\nChange to make:\n{}\n\n\
         A change asked for afterwards: {}\n\nA change asked for afterwards: {REFIT}",
        longest_change(1),
        longest_change(2)
    );
    let (asked_for, second) = the_writing_left(&writer, 1, &both_and_fitted).await;
    assert!(
        asked_for.starts_with(&format!("Surface title: Tea guide\n{IN_THE_LEFT_HALF}\n")),
        "{}",
        &asked_for[..asked_for.len().min(600)]
    );
    let written = writer.requests().len();
    second.write(GREEN_GUIDE).await;
    second.finish(StopReason::EndTurn).await;
    page.hears(Speaker::Model, "Done.").await;
    assert!(page.shows("guide", GREEN_GUIDE));
    nothing_more_is_written(&writer, written).await;
}

/// A turn that puts the guide back over the whole screen.
fn guide_to_the_whole_screen(call_id: &str) -> Vec<StreamItem> {
    vec![
        places(call_id, &[("guide", json!({ "kind": "fullscreen" }))]),
        finish(StopReason::ToolUse),
    ]
}

#[tokio::test]
async fn a_change_to_a_document_that_does_not_fit_carries_the_fitting_until_one_succeeds() {
    let front = ScriptedModel::new([
        vec![open_guide("call_1"), finish(StopReason::ToolUse)],
        says_nothing(),
        says_nothing(),
        // A new shape and a change, asked for in one turn.
        vec![
            places("call_2", &[("guide", region(0.0, 0.0, 0.5, 1.0))]),
            amend("call_3", "Make the heading green."),
            finish(StopReason::ToolUse),
        ],
        says("On the left, and green."),
        // Told that the change failed, the model asks for it again, as it was told it may.
        vec![
            amend("call_4", "Make the heading green."),
            finish(StopReason::ToolUse),
        ],
        says("Trying that again."),
        says("Green now."),
        vec![
            places("call_5", &[("guide", region(0.0, 0.0, 0.55, 1.0))]),
            finish(StopReason::ToolUse),
        ],
        says("A touch wider."),
        guide_to_the_whole_screen("call_6"),
        says("The whole screen again."),
    ]);
    let writer = Paced::answering_every_request();
    let first = writer.response();
    let mut stage = Stage::start(front.clone(), writer.clone()).await;
    let page = &mut stage.page;
    guide_written(page, &front, first).await;
    let green_and_fitted = format!(
        "Surface title: Tea guide\n{IN_THE_LEFT_HALF}\n\nThe surface shows this document now:\n\n\
         <current_document>\n{GUIDE}\n</current_document>\n\nChange to make:\n\
         Make the heading green.\n\nA change asked for afterwards: {REFIT}"
    );

    page.type_line("on the left, with a green heading").await;
    page.hears(Speaker::Model, "On the left, and green.").await;
    let both = format!("Make the heading green.\n\nA change asked for afterwards: {REFIT}");
    let (asked_for, pen) = the_writing_left(&writer, 1, &both).await;
    assert_eq!(
        asked_for, green_and_fitted,
        "one job makes the change and fits"
    );

    // That job fails once its document has begun to arrive.
    let made = writer.requests().len();
    pen.write("<!doctype html><h1 style").await;
    page.until("the new document to start", |page| {
        page.is_writing("guide", "<!doctype html><h1 style")
    })
    .await;
    pen.fail(ModelError::ConnectionLost(None)).await;
    page.hears(Speaker::Model, "Trying that again.").await;

    assert_eq!(
        notices(&front)[1],
        "<notice>Revising surface `guide` failed: the writing broke off before the end. The \
         surface still shows the document it had before. That document was also to be laid out \
         again for the surface's new shape, and this failed with the change, so it may not sit \
         well there. Tell the person that the change did not happen and that the document may \
         not fit its place well yet. You can try again with revise_surface, which lays the \
         document out to fit as well.</notice>"
    );
    assert!(page.shows("guide", GUIDE), "{:?}", page.document("guide"));
    // The document on screen is still the one laid out for the whole screen, so the change
    // that is asked for again has it fitted again.
    eventually("the writer to be asked again", || {
        writer.requests().len() == made + 1
    })
    .await;
    assert_eq!(news(&writer.requests()[made]), green_and_fitted);
    let pen = writer.pen_of(made);
    pen.write(GREEN_GUIDE).await;
    pen.finish(StopReason::EndTurn).await;
    page.hears(Speaker::Model, "Green now.").await;
    assert!(page.shows("guide", GREEN_GUIDE));

    // Only now is the document laid out for the left half. A touch wider suits it still.
    page.type_line("a touch wider").await;
    page.hears(Speaker::Model, "A touch wider.").await;
    settle().await;
    let (result, _) = &results(&front.requests()[9])[0];
    assert_eq!(result.get("rewriting_to_fit"), None, "{result}");
    assert_eq!(result["screen"]["back_to_front"][0]["document"], "complete");
    assert_eq!(writer.requests().len(), made + 1);

    // The whole screen does not, and it is against the left half that this is judged.
    page.type_line("the whole screen again").await;
    page.hears(Speaker::Model, "The whole screen again.").await;
    let (result, _) = &results(&front.requests()[11])[0];
    assert_eq!(result["rewriting_to_fit"], json!(["guide"]));
    eventually("the writer to be asked to fit the guide", || {
        writer.requests().len() == made + 2
    })
    .await;
    let fitted = news(&writer.requests()[made + 1]);
    assert!(
        fitted.contains("the surface fills the whole screen")
            && fitted.ends_with(&format!(
                "<current_document>\n{GREEN_GUIDE}\n</current_document>\n\n\
                 Change to make:\n{REFIT}"
            )),
        "{fitted}"
    );
}

#[tokio::test]
async fn nudges_add_up_across_a_change_that_keeps_the_layout() {
    let narrower = |call_id: &str, w: f64| {
        vec![
            places(call_id, &[("guide", region(0.0, 0.0, w, 1.0))]),
            finish(StopReason::ToolUse),
        ]
    };
    let front = ScriptedModel::new([
        vec![open_guide("call_1"), finish(StopReason::ToolUse)],
        says_nothing(),
        says_nothing(),
        narrower("call_2", 0.85),
        says("A little narrower."),
        vec![
            amend("call_3", "Make the heading green."),
            finish(StopReason::ToolUse),
        ],
        says("Making it green."),
        says("Green now."),
        narrower("call_4", 0.7),
        says("Narrower still."),
    ]);
    let writer = Paced::default();
    let first = writer.response();
    let second = writer.response();
    let third = writer.response();
    let mut stage = Stage::start(front.clone(), writer.clone()).await;
    let page = &mut stage.page;
    guide_written(page, &front, first).await;

    page.type_line("a little narrower").await;
    page.hears(Speaker::Model, "A little narrower.").await;
    page.type_line("make the heading green").await;
    page.hears(Speaker::Model, "Making it green.").await;

    // The document suits its surface, so the change is made and the layout is kept.
    assert_eq!(writer.requests().len(), 2);
    let asked_for = news(&writer.requests()[1]);
    assert!(
        asked_for.contains("It covers 85% of the screen's width")
            && asked_for.ends_with(&format!(
                "<current_document>\n{GUIDE}\n</current_document>\n\n\
                 Change to make:\nMake the heading green."
            )),
        "{asked_for}"
    );
    second.write(GREEN_GUIDE).await;
    second.finish(StopReason::EndTurn).await;
    page.hears(Speaker::Model, "Green now.").await;

    // Its layout is still the one for the whole screen, which 70% of the width is too far
    // from, although it is not far from 85%.
    page.type_line("narrower still").await;
    page.hears(Speaker::Model, "Narrower still.").await;
    assert_eq!(
        results(&front.requests()[9])[0].0["rewriting_to_fit"],
        json!(["guide"])
    );
    let written = writer.requests();
    assert_eq!(written.len(), 3);
    let asked_for = news(&written[2]);
    assert!(
        asked_for.contains("It covers 70% of the screen's width")
            && asked_for.ends_with(&format!(
                "<current_document>\n{GREEN_GUIDE}\n</current_document>\n\n\
                 Change to make:\n{REFIT}"
            )),
        "{asked_for}"
    );
    drop(third);
}

#[tokio::test]
async fn a_surface_put_back_into_the_shape_its_document_has_keeps_that_document() {
    let front = ScriptedModel::new([
        vec![open_guide("call_1"), finish(StopReason::ToolUse)],
        says_nothing(),
        says_nothing(),
        guide_to_the_left("call_2"),
        says("On the left now."),
        guide_to_the_whole_screen("call_3"),
        says("The whole screen again."),
        guide_to_the_left("call_4"),
        says("On the left after all."),
        guide_to_the_whole_screen("call_5"),
        says("And back."),
    ]);
    let writer = Paced::default();
    let first = writer.response();
    let second = writer.response();
    let third = writer.response();
    let mut stage = Stage::start(front.clone(), writer.clone()).await;
    let page = &mut stage.page;
    guide_written(page, &front, first).await;
    let back_to_whole = json!({
        "status": "done",
        "screen": {
            "back_to_front": [{
                "id": "guide",
                "title": "Tea guide",
                "placement": { "kind": "fullscreen" },
                "document": "complete"
            }]
        }
    });

    // There, and back before the fitted document has begun to arrive.
    page.type_line("put it on the left").await;
    page.hears(Speaker::Model, "On the left now.").await;
    eventually("the writer to be asked to fit the guide", || {
        writer.requests().len() == 2
    })
    .await;
    page.type_line("no, the whole screen").await;
    page.hears(Speaker::Model, "The whole screen again.").await;
    second.dropped().await;

    assert_eq!(
        results(&front.requests()[6]),
        [(back_to_whole.clone(), false)],
        "the document on screen was written for the whole screen, so nothing is written"
    );
    assert!(page.shows("guide", GUIDE));
    assert_eq!(page.count_ops(|op| matches!(op, Op::SetContent { .. })), 0);

    // There, and back once it has.
    page.type_line("on the left after all").await;
    page.hears(Speaker::Model, "On the left after all.").await;
    third.write("<!doctype html><h1>A pot").await;
    page.until("the fitted document to start", |page| {
        page.is_writing("guide", "<!doctype html><h1>A pot")
    })
    .await;
    page.type_line("no, back").await;
    page.hears(Speaker::Model, "And back.").await;
    third.dropped().await;

    assert_eq!(results(&front.requests()[10]), [(back_to_whole, false)]);
    assert!(
        page.shows("guide", GUIDE),
        "the whole document is back on screen: {:?}",
        page.document("guide")
    );
    settle().await;
    assert_eq!(
        writer.requests().len(),
        3,
        "nothing was written for the whole screen"
    );
    assert_eq!(
        front.requests().len(),
        11,
        "a fitting that was called off is not reported: {:#?}",
        notices(&front)
    );
    assert!(matches!(stage.stop().await, Ok(())));
}

#[tokio::test]
async fn a_fitting_that_is_cut_off_leaves_the_document_that_was_there() {
    let front = ScriptedModel::new([
        vec![open_guide("call_1"), finish(StopReason::ToolUse)],
        says_nothing(),
        says_nothing(),
        guide_to_the_left("call_2"),
        says("On the left now."),
        says("It may look cramped for a moment. Shall I tidy it up?"),
        vec![
            call("call_3", "look", json!({})),
            finish(StopReason::ToolUse),
        ],
        says_nothing(),
    ]);
    let writer = Paced::default();
    let first = writer.response();
    let second = writer.response();
    let mut stage = Stage::start(front.clone(), writer.clone()).await;
    let page = &mut stage.page;
    guide_written(page, &front, first).await;

    page.type_line("put it on the left").await;
    page.hears(Speaker::Model, "On the left now.").await;
    second.write("<!doctype html><h1>A pot").await;
    page.until("the fitted document to start", |page| {
        page.is_writing("guide", "<!doctype html><h1>A pot")
    })
    .await;
    second.finish(StopReason::MaxTokens).await;

    page.hears(
        Speaker::Model,
        "It may look cramped for a moment. Shall I tidy it up?",
    )
    .await;
    assert!(
        page.shows("guide", GUIDE),
        "a part of the document must not take the place of the whole one: {:?}",
        page.document("guide")
    );
    assert_eq!(
        news(&front.requests()[5]),
        "<notice>Fitting the document for surface `guide` to the surface's new shape failed: \
         the writer ran into the length limit before the document was finished. The surface \
         still shows the document it had before, laid out for the old shape, so it may not sit \
         well in the new one. The fitting was not something the person asked for. Tell the \
         person in a few words that it may not fit its new place well yet. Do not ask for the \
         same again with mode \"amend\": that writes the whole document again, and would most \
         likely run into the same limit. What would help is to replace it with a shorter one, which you \
         do with revise_surface in mode \"replace\" and a brief that asks for less. Otherwise \
         leave it as it is.</notice>"
    );
    page.type_line("what is on screen?").await;
    asked(&front, 8).await;
    assert_eq!(
        results(&front.requests()[7])[0].0["screen"]["back_to_front"][0]["document"],
        "complete"
    );
}

/// Has `pen` write the start of a document for the guide and then run into its output limit.
async fn cut_off(page: &mut Page, pen: Pen) {
    const PART: &str = "<!doctype html><h1 style";
    pen.write(PART).await;
    page.until("the new document to start", |page| {
        page.is_writing("guide", PART)
    })
    .await;
    pen.finish(StopReason::MaxTokens).await;
}

#[tokio::test]
async fn a_change_that_is_cut_off_leaves_the_document_that_was_there() {
    let front = ScriptedModel::new([
        vec![open_guide("call_1"), finish(StopReason::ToolUse)],
        says_nothing(),
        says_nothing(),
        guide_to_the_left("call_2"),
        says("On the left now."),
        says("It may look cramped."),
        vec![
            amend("call_3", "Make the heading green."),
            finish(StopReason::ToolUse),
        ],
        says("Making it green."),
        says("That did not work."),
        guide_to_the_whole_screen("call_4"),
        says("The whole screen again."),
        vec![
            amend("call_5", "Make the heading green."),
            finish(StopReason::ToolUse),
        ],
        says("Trying it there."),
        says("It is too long to change."),
    ]);
    let writer = Paced::default();
    let first = writer.response();
    let fitting = writer.response();
    let green_and_fitted = writer.response();
    let green = writer.response();
    let mut stage = Stage::start(front.clone(), writer.clone()).await;
    let page = &mut stage.page;
    guide_written(page, &front, first).await;

    // Every writer that starts from the guide runs into its limit at the same place.
    page.type_line("put it on the left").await;
    page.hears(Speaker::Model, "On the left now.").await;
    cut_off(page, fitting).await;
    page.hears(Speaker::Model, "It may look cramped.").await;
    assert!(page.shows("guide", GUIDE), "{:?}", page.document("guide"));

    // A change to the document carries the fitting that is still owed, and ends the same way.
    page.type_line("make the heading green").await;
    page.hears(Speaker::Model, "Making it green.").await;
    let asked_for = news(&writer.requests()[2]);
    assert!(
        asked_for.ends_with(&format!(
            "<current_document>\n{GUIDE}\n</current_document>\n\nChange to make:\n\
             Make the heading green.\n\nA change asked for afterwards: {REFIT}"
        )),
        "{asked_for}"
    );
    cut_off(page, green_and_fitted).await;
    page.hears(Speaker::Model, "That did not work.").await;
    assert!(
        page.shows("guide", GUIDE),
        "a part of the document must not take the place of the whole one: {:?}",
        page.document("guide")
    );
    assert_eq!(
        news(&front.requests()[8]),
        "<notice>Revising surface `guide` failed: the writer ran into the length limit before \
         the document was finished. The surface still shows the document it had before. That \
         document was also to \
         be laid out again for the surface's new shape, and this failed with the change, so it \
         may not sit well there. Tell the person that the change did not happen and that the \
         document may not fit its place well yet. Do not ask for the same again with mode \
         \"amend\": that writes the whole document again, and would most likely run into the same \
         limit. What would help is to replace it with a shorter \
         one, which you do with revise_surface in mode \"replace\" and a brief that asks for \
         less. Otherwise leave it as it is.</notice>"
    );

    // So does a change that has nothing to fit.
    page.type_line("the whole screen again").await;
    page.hears(Speaker::Model, "The whole screen again.").await;
    page.type_line("make the heading green").await;
    page.hears(Speaker::Model, "Trying it there.").await;
    let asked_for = news(&writer.requests()[3]);
    assert!(
        asked_for.ends_with("Change to make:\nMake the heading green."),
        "{asked_for}"
    );
    cut_off(page, green).await;
    page.hears(Speaker::Model, "It is too long to change.")
        .await;
    assert!(page.shows("guide", GUIDE), "{:?}", page.document("guide"));
    assert_eq!(
        news(&front.requests()[13]),
        "<notice>Revising surface `guide` failed: the writer ran into the length limit before \
         the document was finished. The surface still shows the document it had before. Tell the person that the \
         change did not happen. Do not ask for the same again with mode \"amend\": that writes \
         the whole document again, and would most likely run into the same limit. What would help is to replace it with a shorter one, which you do with \
         revise_surface in mode \"replace\" and a brief that asks for less. Otherwise leave it \
         as it is.</notice>"
    );
    settle().await;
    assert_eq!(writer.requests().len(), 4);
}

#[tokio::test]
async fn a_fitting_is_called_off_once_the_whole_document_suits_its_surface() {
    let as_wide_as = |call_id: &str, w: f64| {
        vec![
            places(call_id, &[("guide", region(0.0, 0.0, w, 1.0))]),
            finish(StopReason::ToolUse),
        ]
    };
    let front = ScriptedModel::new([
        vec![open_guide("call_1"), finish(StopReason::ToolUse)],
        says_nothing(),
        says_nothing(),
        as_wide_as("call_2", 0.8),
        says("Narrower."),
        as_wide_as("call_3", 0.9),
        says("A little wider."),
        as_wide_as("call_4", 0.8),
        says("Narrower again."),
        as_wide_as("call_5", 0.9),
        says("And wider."),
    ]);
    let writer = Paced::default();
    let first = writer.response();
    let second = writer.response();
    let third = writer.response();
    let mut stage = Stage::start(front.clone(), writer.clone()).await;
    let page = &mut stage.page;
    guide_written(page, &front, first).await;
    let settled = |request: &Request| {
        let (result, _) = &results(request)[0];
        result.get("rewriting_to_fit").is_none()
            && result["screen"]["back_to_front"][0]["document"] == "complete"
    };

    // A fifth narrower has the guide fitted. Nine tenths of the screen suit the shape that
    // fitting is for, but they suit the document on screen as well, which is the one to keep.
    page.type_line("narrower").await;
    page.hears(Speaker::Model, "Narrower.").await;
    eventually("the writer to be asked to fit the guide", || {
        writer.requests().len() == 2
    })
    .await;
    page.type_line("a little wider").await;
    page.hears(Speaker::Model, "A little wider.").await;

    assert!(
        settled(&front.requests()[6]),
        "{:?}",
        results(&front.requests()[6])
    );
    second.dropped().await;
    assert!(page.shows("guide", GUIDE));
    assert_eq!(page.count_ops(|op| matches!(op, Op::SetContent { .. })), 0);

    // The same once the fitted document has begun to arrive.
    page.type_line("narrower again").await;
    page.hears(Speaker::Model, "Narrower again.").await;
    third.write("<!doctype html><h1>A pot").await;
    page.until("the fitted document to start", |page| {
        page.is_writing("guide", "<!doctype html><h1>A pot")
    })
    .await;
    page.type_line("and wider").await;
    page.hears(Speaker::Model, "And wider.").await;

    assert!(
        settled(&front.requests()[10]),
        "{:?}",
        results(&front.requests()[10])
    );
    third.dropped().await;
    assert!(
        page.shows("guide", GUIDE),
        "the whole document is back on screen: {:?}",
        page.document("guide")
    );
    settle().await;
    assert_eq!(writer.requests().len(), 3);
    assert_eq!(
        front.requests().len(),
        11,
        "a fitting that was called off is not reported: {:#?}",
        notices(&front)
    );
}

#[tokio::test]
async fn a_reshape_starts_a_replacement_over_for_the_new_shape() {
    let front = ScriptedModel::new([
        vec![open_guide("call_1"), finish(StopReason::ToolUse)],
        says_nothing(),
        says_nothing(),
        vec![
            call(
                "call_2",
                "revise_surface",
                json!({ "id": "guide", "mode": "replace", "brief": "A five minute timer." }),
            ),
            finish(StopReason::ToolUse),
        ],
        says("A timer instead."),
        guide_to_the_left("call_3"),
        says("On the left now."),
        guide_to_the_whole_screen("call_4"),
        says("The whole screen again."),
        says("There."),
        vec![
            places("call_5", &[("guide", region(0.0, 0.0, 0.9, 1.0))]),
            finish(StopReason::ToolUse),
        ],
        says("A little narrower."),
    ]);
    let writer = Paced::default();
    let first = writer.response();
    let second = writer.response();
    let third = writer.response();
    let fourth = writer.response();
    let mut stage = Stage::start(front.clone(), writer.clone()).await;
    let page = &mut stage.page;
    guide_written(page, &front, first).await;

    // The surface changes shape before a word of the replacement has arrived.
    page.type_line("a timer instead").await;
    page.hears(Speaker::Model, "A timer instead.").await;
    eventually("the writer to be asked for the timer", || {
        writer.requests().len() == 2
    })
    .await;
    page.type_line("put it on the left").await;
    page.hears(Speaker::Model, "On the left now.").await;
    second.dropped().await;

    let (result, _) = &results(&front.requests()[6])[0];
    assert_eq!(result["rewriting_to_fit"], json!(["guide"]));
    assert_eq!(result["screen"]["back_to_front"][0]["document"], "writing");
    assert!(
        page.shows("guide", GUIDE),
        "the document that is to be replaced stays until its replacement starts to arrive"
    );
    // The replacement is written from its brief alone, for the shape the surface has now.
    assert_eq!(
        news(&writer.requests()[2]),
        format!("Surface title: Tea guide\n{IN_THE_LEFT_HALF}\n\nBrief:\nA five minute timer.")
    );

    // It changes shape again once the replacement has begun to arrive.
    third.write("<!doctype html><title>Timer</title>").await;
    page.until("the timer to start", |page| {
        page.is_writing("guide", "<!doctype html><title>Timer</title>")
    })
    .await;
    page.type_line("no, the whole screen").await;
    page.hears(Speaker::Model, "The whole screen again.").await;
    third.dropped().await;

    assert!(
        page.is_writing("guide", ""),
        "what was written for the left half makes way: {:?}",
        page.document("guide")
    );
    assert_eq!(
        news(&writer.requests()[3]),
        "Surface title: Tea guide\nWhere it sits: the surface fills the whole screen, a \
         television in landscape, most often 16:9.\n\nBrief:\nA five minute timer."
    );
    fourth.write(TIMER).await;
    fourth.finish(StopReason::EndTurn).await;
    page.hears(Speaker::Model, "There.").await;
    assert!(page.shows("guide", TIMER));
    assert_eq!(
        notices(&front)[1],
        "<notice>The document for surface `guide` is finished and on screen.</notice>",
        "it is the document the front model asked for, and is reported as that"
    );

    // The timer is laid out for the whole screen, so a tenth narrower still suits it.
    page.type_line("a little narrower").await;
    page.hears(Speaker::Model, "A little narrower.").await;
    settle().await;
    let (result, _) = &results(&front.requests()[11])[0];
    assert_eq!(result.get("rewriting_to_fit"), None, "{result}");
    assert_eq!(writer.requests().len(), 4);
}

/// A turn that asks for a timer in the place of the guide's document.
fn timer_instead(call_id: &str) -> Vec<StreamItem> {
    vec![
        call(
            call_id,
            "revise_surface",
            json!({ "id": "guide", "mode": "replace", "brief": "A five minute timer." }),
        ),
        finish(StopReason::ToolUse),
    ]
}

#[tokio::test]
async fn a_replacement_that_fails_after_a_reshape_has_the_document_it_puts_back_fitted() {
    let front = ScriptedModel::new([
        vec![open_guide("call_1"), finish(StopReason::ToolUse)],
        says_nothing(),
        says_nothing(),
        timer_instead("call_2"),
        says("A timer instead."),
        guide_to_the_left("call_3"),
        says("On the left now."),
        says("The timer did not work."),
    ]);
    let writer = Paced::default();
    let first = writer.response();
    let second = writer.response();
    let third = writer.response();
    let fourth = writer.response();
    let mut stage = Stage::start(front.clone(), writer.clone()).await;
    let page = &mut stage.page;
    guide_written(page, &front, first).await;

    // The replacement starts over for the left half, and fails once it has begun to arrive.
    page.type_line("a timer instead").await;
    page.hears(Speaker::Model, "A timer instead.").await;
    eventually("the writer to be asked for the timer", || {
        writer.requests().len() == 2
    })
    .await;
    page.type_line("put it on the left").await;
    page.hears(Speaker::Model, "On the left now.").await;
    second.dropped().await;
    assert_eq!(
        results(&front.requests()[6])[0].0["rewriting_to_fit"],
        json!(["guide"])
    );
    third.write("<!doctype html><title>Timer</title>").await;
    page.until("the timer to start", |page| {
        page.is_writing("guide", "<!doctype html><title>Timer</title>")
    })
    .await;
    third.fail(ModelError::ConnectionLost(None)).await;
    page.hears(Speaker::Model, "The timer did not work.").await;

    // The guide is back, laid out for the whole screen, in a surface that is half of it.
    assert!(page.shows("guide", GUIDE), "{:?}", page.document("guide"));
    assert_eq!(
        news(&front.requests()[7]),
        "<notice>Revising surface `guide` failed: the writing broke off before the end. The \
         surface still shows the document it had before. That document is laid out for a shape \
         the surface no longer has, so it is being written again to fit, with the same content. \
         That happens by itself: do not wait for it, and no notice follows unless it fails. \
         Tell the person that the change did not happen. You can try again with \
         revise_surface.</notice>"
    );
    eventually("the writer to be asked to fit the guide", || {
        writer.requests().len() == 4
    })
    .await;
    assert_eq!(news(&writer.requests()[3]), refit_for_the_left_half(GUIDE));

    fourth.write(FITTED_GUIDE).await;
    fourth.finish(StopReason::EndTurn).await;
    page.until("the guide to fit", |page| page.shows("guide", FITTED_GUIDE))
        .await;
    settle().await;
    assert_eq!(writer.requests().len(), 4);
    assert_eq!(
        notices(&front).len(),
        2,
        "the fitting that succeeded is not reported: {:#?}",
        notices(&front)
    );
}

#[tokio::test]
async fn a_fitting_that_follows_a_failed_replacement_is_not_tried_again_when_it_fails() {
    let front = ScriptedModel::new([
        vec![open_guide("call_1"), finish(StopReason::ToolUse)],
        says_nothing(),
        says_nothing(),
        guide_to_the_left("call_2"),
        says("On the left now."),
        timer_instead("call_3"),
        says("A timer instead."),
        says("The timer did not work."),
        says("And the guide may look cramped."),
    ]);
    let writer = Paced::default();
    let first = writer.response();
    let second = writer.response();
    let third = writer.response();
    let fourth = writer.response();
    let mut stage = Stage::start(front.clone(), writer.clone()).await;
    let page = &mut stage.page;
    guide_written(page, &front, first).await;

    // The replacement takes the place of a fitting that had not begun to arrive, and fails
    // before it has written a word.
    page.type_line("put it on the left").await;
    page.hears(Speaker::Model, "On the left now.").await;
    eventually("the writer to be asked to fit the guide", || {
        writer.requests().len() == 2
    })
    .await;
    page.type_line("a timer instead").await;
    page.hears(Speaker::Model, "A timer instead.").await;
    second.dropped().await;
    third.fail(garbled()).await;
    page.hears(Speaker::Model, "The timer did not work.").await;

    // With the replacement gone, the fitting it displaced is owed again.
    let told = news(&front.requests()[7]);
    assert!(
        told.starts_with(
            "<notice>Revising surface `guide` failed: something went wrong while writing. The \
             surface still shows the document it had before. That document is laid out for a \
             shape the surface no longer has, so it is being written again to fit"
        ),
        "{told}"
    );
    eventually("the writer to be asked to fit the guide again", || {
        writer.requests().len() == 4
    })
    .await;
    assert_eq!(news(&writer.requests()[3]), refit_for_the_left_half(GUIDE));

    // That fitting fails as well. It is reported, and the runtime leaves it at that.
    fourth.fail(bad_key()).await;
    page.hears(Speaker::Model, "And the guide may look cramped.")
        .await;
    assert!(
        news(&front.requests()[8]).starts_with(
            "<notice>Fitting the document for surface `guide` to the surface's new shape \
             failed: the request to the writer's model was refused."
        ),
        "{}",
        news(&front.requests()[8])
    );
    settle().await;
    assert_eq!(
        writer.requests().len(),
        4,
        "a writer that keeps failing is not asked over and over"
    );
    assert!(page.shows("guide", GUIDE));
    assert_eq!(page.count_ops(|op| matches!(op, Op::SetContent { .. })), 0);
}

/// A failure of the writer's model that is not worth a retry and refuses nothing.
fn garbled() -> ModelError {
    ModelError::MalformedStream("no event name".to_owned())
}

#[tokio::test]
async fn a_replacement_that_is_refused_has_the_document_it_puts_back_left_as_it_is() {
    let front = ScriptedModel::new([
        vec![open_guide("call_1"), finish(StopReason::ToolUse)],
        says_nothing(),
        says_nothing(),
        guide_to_the_left("call_2"),
        says("On the left now."),
        timer_instead("call_3"),
        says("A timer instead."),
        says("The timer did not work."),
    ]);
    let writer = Paced::default();
    let first = writer.response();
    let second = writer.response();
    let third = writer.response();
    let mut stage = Stage::start(front.clone(), writer.clone()).await;
    let page = &mut stage.page;
    guide_written(page, &front, first).await;

    page.type_line("put it on the left").await;
    page.hears(Speaker::Model, "On the left now.").await;
    eventually("the writer to be asked to fit the guide", || {
        writer.requests().len() == 2
    })
    .await;
    page.type_line("a timer instead").await;
    page.hears(Speaker::Model, "A timer instead.").await;
    second.dropped().await;
    third.fail(bad_key()).await;
    page.hears(Speaker::Model, "The timer did not work.").await;

    assert_eq!(
        news(&front.requests()[7]),
        "<notice>Revising surface `guide` failed: the request to the writer's model was refused. \
         The surface still shows the document it had before. That document is laid out for a \
         shape the surface no longer has and is not being written again to fit, so it may not \
         sit well there. Tell the person that the change did not happen and that the document \
         may not fit its place well. You can try again with revise_surface in mode \"replace\", \
         which has the new document laid out for the shape the surface has now.</notice>"
    );
    // A fitting would be asked for with the same key.
    nothing_more_is_written(&writer, 3).await;
    assert!(page.shows("guide", GUIDE));
}

#[tokio::test]
async fn a_document_whose_fitting_was_cut_off_is_not_fitted_again_until_one_is_finished() {
    let front = ScriptedModel::new([
        vec![open_guide("call_1"), finish(StopReason::ToolUse)],
        says_nothing(),
        says_nothing(),
        guide_to_the_left("call_2"),
        says("On the left now."),
        says("It may look cramped."),
        vec![
            places("call_3", &[("guide", region(0.0, 0.0, 0.55, 1.0))]),
            finish(StopReason::ToolUse),
        ],
        says("A touch wider."),
        timer_instead("call_4"),
        says("A timer instead."),
        says("The timer did not work."),
        vec![
            amend("call_5", "Make the heading green."),
            finish(StopReason::ToolUse),
        ],
        says("Making it green."),
        vec![
            places("call_6", &[("guide", region(0.0, 0.0, 0.3, 1.0))]),
            finish(StopReason::ToolUse),
        ],
        says("Narrower."),
        says("It is green."),
        guide_to_the_whole_screen("call_7"),
        says("The whole screen again."),
    ]);
    let writer = Paced::default();
    let first = writer.response();
    let fitting = writer.response();
    let timer = writer.response();
    let green = writer.response();
    let green_and_narrow = writer.response();
    let _fitting_again = writer.response();
    let mut stage = Stage::start(front.clone(), writer.clone()).await;
    let page = &mut stage.page;
    guide_written(page, &front, first).await;

    // The fitting spends its whole limit before it has written a word.
    page.type_line("put it on the left").await;
    page.hears(Speaker::Model, "On the left now.").await;
    fitting.finish(StopReason::MaxTokens).await;
    page.hears(Speaker::Model, "It may look cramped.").await;
    let told = news(&front.requests()[5]);
    assert!(
        told.starts_with(
            "<notice>Fitting the document for surface `guide` to the surface's new shape \
             failed: the writer ran into the length limit before the document was finished."
        ),
        "{told}"
    );

    // An arrangement that would have it fitted says that it is not.
    page.type_line("a touch wider").await;
    page.hears(Speaker::Model, "A touch wider.").await;
    let result = results(&front.requests()[7])[0].0.clone();
    assert_eq!(result["too_long_to_fit"], json!(["guide"]));
    assert_eq!(result.get("rewriting_to_fit"), None, "{result}");
    assert_eq!(result["screen"]["back_to_front"][0]["document"], "complete");
    nothing_more_is_written(&writer, 2).await;

    // Neither does a replacement that fails and puts the document back.
    page.type_line("a timer instead").await;
    page.hears(Speaker::Model, "A timer instead.").await;
    timer.fail(garbled()).await;
    page.hears(Speaker::Model, "The timer did not work.").await;
    let told = news(&front.requests()[10]);
    assert!(
        told.contains(
            "That document is laid out for a shape the surface no longer has and is not being \
             written again to fit, so it may not sit well there."
        ),
        "{told}"
    );
    nothing_more_is_written(&writer, 3).await;
    assert!(page.shows("guide", GUIDE));

    // A change that was asked for is made all the same, and follows the surface's shape.
    page.type_line("make the heading green").await;
    page.hears(Speaker::Model, "Making it green.").await;
    eventually("the writer to be asked for the change", || {
        writer.requests().len() == 4
    })
    .await;
    page.type_line("narrower").await;
    page.hears(Speaker::Model, "Narrower.").await;
    green.dropped().await;
    let result = results(&front.requests()[14])[0].0.clone();
    assert_eq!(result["rewriting_to_fit"], json!(["guide"]));
    assert_eq!(result.get("too_long_to_fit"), None, "{result}");
    green_and_narrow.write(GREEN_GUIDE).await;
    green_and_narrow.finish(StopReason::EndTurn).await;
    page.hears(Speaker::Model, "It is green.").await;
    assert!(page.shows("guide", GREEN_GUIDE));

    // The document on screen now was written whole, so it can be fitted again.
    page.type_line("the whole screen again").await;
    page.hears(Speaker::Model, "The whole screen again.").await;
    let result = results(&front.requests()[17])[0].0.clone();
    assert_eq!(result["rewriting_to_fit"], json!(["guide"]));
    assert_eq!(result.get("too_long_to_fit"), None, "{result}");
    nothing_more_is_written(&writer, 6).await;
}

#[tokio::test]
async fn a_writer_that_spends_its_limit_before_it_writes_is_reported_as_cut_off() {
    let front = ScriptedModel::new([
        vec![open_guide("call_1"), finish(StopReason::ToolUse)],
        says_nothing(),
        says_nothing(),
        vec![
            amend("call_2", "Make the heading green."),
            finish(StopReason::ToolUse),
        ],
        says_nothing(),
        says("It did not turn green."),
        timer_instead("call_3"),
        says_nothing(),
        says("The timer did not work."),
        vec![
            open("call_4", "timer", "Timer", region(0.0, 0.0, 0.5, 1.0)),
            finish(StopReason::ToolUse),
        ],
        says_nothing(),
        says("Nor did that."),
    ]);
    let writer = Paced::default();
    let first = writer.response();
    let pens = [writer.response(), writer.response(), writer.response()];
    let (shell, runtime) =
        shell_and_runtime(front.clone(), Writer::new(writer).with_retry(NO_DELAY)).await;
    let troubles = Arc::new(Mutex::new(Vec::new()));
    let told = Arc::clone(&troubles);
    let runtime = runtime.on_trouble(move |trouble| told.lock().unwrap().push(trouble));
    let running = tokio::spawn(runtime.run());
    let mut page = Page::connect(shell.local_addr()).await;
    guide_written(&mut page, &front, first).await;

    let asked_for = [
        ("make the heading green", "It did not turn green."),
        ("a timer instead", "The timer did not work."),
        ("a timer next to it", "Nor did that."),
    ];
    for (pen, (line, answer)) in pens.into_iter().zip(asked_for) {
        page.type_line(line).await;
        pen.finish(StopReason::MaxTokens).await;
        page.hears(Speaker::Model, answer).await;
    }

    assert_eq!(
        notices(&front)[1..],
        [
            "<notice>Revising surface `guide` failed: the writer ran into the length limit \
             before the document was finished. The surface still shows the document it had \
             before. Tell the person that the change did not happen. Do not ask for the same \
             again with mode \"amend\": that writes the whole document again, and would most \
             likely run into the same limit. What would help is to replace it with a shorter \
             one, which you do with revise_surface in mode \"replace\" and a brief that asks for \
             less. Otherwise leave it as it is.</notice>",
            "<notice>Revising surface `guide` failed: the writer ran into the length limit \
             before the document was finished. The surface still shows the document it had \
             before. Tell the person that the change did not happen. Do not ask for the same \
             again: it would most likely run into the same limit. What would help is \
             revise_surface in mode \"replace\" with a brief that asks for less.</notice>",
            "<notice>Writing the document for surface `timer` failed: the writer ran into the \
             length limit before the document was finished. The surface now shows only a short \
             note saying that it could not be written. Tell the person that it did not work. Do \
             not ask for the same again: it would most likely run into the same limit. What \
             would help is revise_surface in mode \"replace\" with a brief that asks for less. \
             Otherwise close the surface.</notice>",
        ]
    );
    assert!(page.shows("guide", GUIDE));
    let detail = "the model ran into its output limit before it had written any of the document";
    assert_eq!(
        *troubles.lock().unwrap(),
        ["guide", "guide", "timer"].map(|name| Trouble::WritingFailed {
            surface: id(name),
            detail: detail.to_owned(),
        })
    );
    shell.shutdown().await;
    running.await.unwrap().unwrap();
}

#[tokio::test]
async fn troubles_are_told_to_whoever_runs_the_runtime() {
    let front = ScriptedModel::new([
        vec![open_guide("call_1"), finish(StopReason::ToolUse)].into(),
        says_nothing().into(),
        ScriptedResponse::rejected(bad_key()),
    ]);
    let writer = Paced::default();
    let pen = writer.response();
    let (shell, runtime) = shell_and_runtime(front, Writer::new(writer).with_retry(NO_DELAY)).await;
    let troubles = Arc::new(Mutex::new(Vec::new()));
    let told = Arc::clone(&troubles);
    let runtime = runtime.on_trouble(move |trouble| told.lock().unwrap().push(trouble));
    let running = tokio::spawn(runtime.run());
    let mut page = Page::connect(shell.local_addr()).await;

    page.type_line("show me how to make tea").await;
    page.until("the surface to open", |page| page.is_writing("guide", ""))
        .await;
    pen.write(GUIDE_START).await;
    page.until("the document to start", |page| {
        page.is_writing("guide", GUIDE_START)
    })
    .await;
    pen.fail(overloaded()).await;

    // The writer's failure is told the front model, whose session then fails as well.
    let ended = running.await.unwrap();
    assert!(matches!(ended, Err(RuntimeError::Session(_))), "{ended:?}");
    let troubles = troubles.lock().unwrap().clone();
    assert_eq!(
        troubles,
        [
            Trouble::WritingFailed {
                surface: id("guide"),
                detail: "the model provider is overloaded: busy".to_owned(),
            },
            Trouble::SessionEnded {
                detail: "the session with the front model ended: the live session failed: the \
                         model provider rejected the credentials: invalid x-api-key"
                    .to_owned(),
            },
        ]
    );
    assert_eq!(
        troubles[0].to_string(),
        "writing the document of surface `guide` failed: the model provider is overloaded: busy"
    );
    drop(shell);
}

/// A runtime whose session a test plays by hand: it sends the events and sees every input the
/// moment the runtime sends it.
struct ByHand {
    shell: Shell,
    page: Page,
    events: mpsc::Sender<Result<Event, LiveError>>,
    inputs: mpsc::Receiver<Input>,
    /// Sends into the session as the runtime does, to fill it.
    filler: mpsc::Sender<Input>,
    runtime: JoinHandle<Result<(), RuntimeError>>,
}

impl ByHand {
    /// Starts one whose session has room for a single input that has not been read.
    async fn start(writer: Paced) -> Self {
        let any_port = SocketAddr::from(([127, 0, 0, 1], 0));
        let mut shell = Shell::bind(any_port, ShellConfig { text_mode: true })
            .await
            .unwrap();
        let input = shell.input.take().expect("text mode is on");
        let (filler, inputs) = mpsc::channel(1);
        let (events, received) = mpsc::channel(16);
        let session = Session {
            inputs: filler.clone(),
            events: received,
        };
        let writer = Writer::new(writer).with_retry(NO_DELAY);
        let runtime = Runtime::new(session, shell.handle.clone(), input, writer);
        let runtime = tokio::spawn(runtime.run());
        let page = Page::connect(shell.local_addr()).await;
        Self {
            shell,
            page,
            events,
            inputs,
            filler,
            runtime,
        }
    }

    async fn emit(&self, event: Event) {
        self.events.send(Ok(event)).await.unwrap();
    }

    async fn call_for_a_guide(&self) {
        let StreamItem::ToolCall(call) = open_guide("call_1") else {
            unreachable!("a call is a call");
        };
        self.emit(Event::ToolCall {
            call_id: call.id,
            name: call.name,
            arguments: call.arguments,
        })
        .await;
    }

    /// Cancels the call for the guide, and returns once the runtime has taken that in.
    async fn cancel(&mut self) {
        self.emit(Event::ToolCallCancelled {
            call_id: "call_1".to_owned(),
        })
        .await;
        self.emit(Event::Transcript {
            speaker: tabula_live::Speaker::Model,
            text: "All right.".to_owned(),
            is_final: true,
        })
        .await;
        self.page.hears(Speaker::Model, "All right.").await;
    }

    async fn next_input(&mut self) -> Input {
        tokio::time::timeout(PATIENCE, self.inputs.recv())
            .await
            .expect("the runtime should send an input")
            .expect("the runtime should still be running")
    }

    /// Has the document written to its end, and checks that this is the next thing the
    /// session hears of.
    async fn finish_the_guide(mut self, pen: Pen) {
        pen.write(GUIDE).await;
        pen.finish(StopReason::EndTurn).await;
        self.page
            .until("the guide to be finished", |page| {
                page.shows("guide", GUIDE)
            })
            .await;
        assert_eq!(
            self.next_input().await,
            Input::Notice("The document for surface `guide` is finished and on screen.".to_owned())
        );
        self.shell.shutdown().await;
        self.runtime.await.unwrap().unwrap();
    }
}

#[tokio::test]
async fn the_result_of_a_call_cancelled_before_it_was_sent_is_withheld_and_its_document_written() {
    let writer = Paced::default();
    let pen = writer.response();
    let mut session = ByHand::start(writer).await;
    session.filler.send(Input::Interrupt).await.unwrap();
    session.call_for_a_guide().await;
    session
        .page
        .until("the surface to open", |page| page.is_writing("guide", ""))
        .await;

    session.cancel().await;

    assert_eq!(session.next_input().await, Input::Interrupt);
    session.finish_the_guide(pen).await;
}

#[tokio::test]
async fn a_call_cancelled_after_its_result_was_sent_leaves_its_document_being_written() {
    let writer = Paced::default();
    let pen = writer.response();
    let mut session = ByHand::start(writer).await;
    session.call_for_a_guide().await;
    assert!(matches!(
        session.next_input().await,
        Input::ToolResult { call_id, .. } if call_id == "call_1"
    ));

    session.cancel().await;

    assert!(session.page.is_writing("guide", ""));
    session.finish_the_guide(pen).await;
}

#[tokio::test]
async fn only_the_result_of_the_cancelled_call_is_withheld() {
    let mut session = ByHand::start(Paced::default()).await;
    session.filler.send(Input::Interrupt).await.unwrap();
    for call_id in ["call_1", "call_2"] {
        session
            .emit(Event::ToolCall {
                call_id: call_id.to_owned(),
                name: "look_at_screen".to_owned(),
                arguments: json!({}),
            })
            .await;
    }

    session.cancel().await;

    assert_eq!(session.next_input().await, Input::Interrupt);
    assert!(matches!(
        session.next_input().await,
        Input::ToolResult { call_id, .. } if call_id == "call_2"
    ));
}

#[tokio::test]
async fn a_session_that_lasted_as_long_as_it_may_is_not_called_unreachable() {
    let session = ByHand::start(Paced::default()).await;
    let ByHand {
        mut page,
        events,
        runtime,
        shell,
        ..
    } = session;

    events.send(Err(LiveError::Expired)).await.unwrap();

    page.until("the person to be told", |page| page.standing.is_some())
        .await;
    assert_eq!(
        page.standing.as_deref(),
        Some(
            "I can only stay on for so long at a time, and that time is up. Start me again to \
             begin afresh."
        )
    );
    let ended = runtime.await.unwrap();
    assert!(
        matches!(&ended, Err(RuntimeError::Session(LiveError::Expired))),
        "got {ended:?}"
    );
    drop(shell);
}

/// Everything the library has to say goes to whoever runs it, through a [`Trouble`] or a
/// returned error. Only the binary writes to the terminal.
#[test]
fn only_the_binary_writes_to_the_terminal() {
    let sources = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut checked = 0;
    for entry in std::fs::read_dir(&sources).unwrap() {
        let path = entry.unwrap().path();
        if path.file_name().is_some_and(|name| name == "main.rs") {
            continue;
        }
        let source = std::fs::read_to_string(&path).unwrap();
        // Doc comments may show a caller printing: only code is looked at.
        for (number, line) in source.lines().enumerate() {
            let code = line.trim_start();
            if code.starts_with("//") {
                continue;
            }
            for printing in ["eprintln!", "eprint!", "println!", "print!(", "dbg!"] {
                assert!(
                    !code.contains(printing),
                    "{}:{}: {line}",
                    path.display(),
                    number + 1
                );
            }
        }
        checked += 1;
    }
    assert!(checked >= 8, "only {checked} source files were found");
}

fn drawn(id: u64, kind: ElementKind, label: &str, bounds: (f64, f64, f64, f64)) -> Element {
    let (x, y, w, h) = bounds;
    Element {
        alike: None,
        id,
        kind,
        label: label.to_owned(),
        color: None,
        bounds: Region::new(x, y, w, h).unwrap(),
    }
}

/// What the guide draws on a page: a heading, and a card with two steps in it. The shell numbers
/// them 1 to 4 when they are the first elements it is told of.
fn guide_drawn() -> Vec<Element> {
    vec![
        drawn(
            1,
            ElementKind::Heading,
            "A pot of tea",
            (0.1, 0.1, 0.4, 0.1),
        ),
        drawn(2, ElementKind::Card, "Boil · Warm", (0.1, 0.3, 0.5, 0.5)),
        Element {
            color: Some(Color::Green),
            ..drawn(3, ElementKind::ListItem, "Boil", (0.15, 0.35, 0.4, 0.1))
        },
        drawn(4, ElementKind::ListItem, "Warm", (0.15, 0.55, 0.4, 0.1)),
    ]
}

/// A front model that puts up the guide without a word and then follows `script`.
fn after_the_guide(script: impl IntoIterator<Item = Vec<StreamItem>>) -> ScriptedModel {
    let guide = [
        vec![open_guide("call_1"), finish(StopReason::ToolUse)],
        says_nothing(),
        says_nothing(),
    ];
    ScriptedModel::new(guide.into_iter().chain(script))
}

/// Waits until the shell knows of `count` elements on a surface.
async fn known(shell: &Shell, surface: &str, count: usize) {
    let on_surface = || {
        let view = shell.handle.view();
        let elements = view.surface(&id(surface))?.elements.as_ref()?;
        Some(elements.len())
    };
    eventually(&format!("{count} elements on {surface}"), || {
        on_surface() == Some(count)
    })
    .await;
}

/// Has the guide written and drawn on the page.
async fn guide_on_screen(stage: &mut Stage, front: &ScriptedModel, pen: Pen) {
    guide_written(&mut stage.page, front, pen).await;
    stage.page.report_stage(1600, 900).await;
    stage.page.draws("guide", guide_drawn()).await;
    known(&stage.shell, "guide", 4).await;
}

#[tokio::test]
async fn a_click_goes_with_the_line_after_it_as_one_turn_and_is_no_turn_by_itself() {
    let front = after_the_guide([says("Bigger it is."), says("Bolder too.")]);
    let writer = Paced::default();
    let pen = writer.response();
    let mut stage = Stage::start(front.clone(), writer).await;
    guide_on_screen(&mut stage, &front, pen).await;
    let page = &mut stage.page;
    let captions = page.captions.len();

    page.click(0.3, 0.6).await;

    // The person sees what they hit, and hears nothing about it.
    page.until("the step to be marked", |page| !page.highlights.is_empty())
        .await;
    let (by, surface, bounds) = &page.highlights[0];
    assert_eq!((*by, surface), (Speaker::User, &id("guide")));
    assert_eq!(*bounds, Region::new(0.15, 0.55, 0.4, 0.1).unwrap());
    settle().await;
    assert_eq!(front.requests().len(), 3, "a click asks for nothing");
    assert_eq!(page.captions.len(), captions);

    page.type_line("make this bigger").await;
    page.hears(Speaker::Model, "Bigger it is.").await;
    assert!(
        page.was_said(Speaker::User, "make this bigger"),
        "the caption is what was typed and no more: {:#?}",
        page.captions
    );
    let requests = front.requests();
    assert_eq!(requests.len(), 4);
    assert_eq!(
        requests[3].messages.last().unwrap().content,
        [Block::Text(
            "<pointing>Just before saying this, the person pointed at list item \"Warm\" \
             (element 4 on surface `guide`), at x 0.30, y 0.60 of the screen. It is inside card \
             \"Boil · Warm\" (element 2).</pointing>\nmake this bigger"
                .to_owned()
        )]
    );

    // The next line has it as something from before, for when the first was refused.
    page.type_line("and bolder").await;
    page.hears(Speaker::Model, "Bolder too.").await;
    assert!(page.was_said(Speaker::User, "and bolder"));
    assert_eq!(
        news(&front.requests()[4]),
        "<pointing>Some time before saying this, and before an earlier line, the person pointed \
         at list item \"Warm\" (element 4 on surface `guide`), at x 0.30, y 0.60 of the screen. \
         It is inside card \"Boil · Warm\" (element 2). This line may be about something \
         else.</pointing>\nand bolder"
    );
}

#[tokio::test]
async fn a_line_said_again_after_a_refusal_still_has_what_was_pointed_at() {
    let front = after_the_guide([vec![finish(StopReason::Refusal)], says("Bigger it is.")]);
    let writer = Paced::default();
    let pen = writer.response();
    let mut stage = Stage::start(front.clone(), writer).await;
    guide_on_screen(&mut stage, &front, pen).await;
    let page = &mut stage.page;

    page.click(0.3, 0.6).await;
    page.type_line("make this bigger").await;
    page.hears(Speaker::Model, "I can't help with that.").await;
    page.type_line("give this one larger letters").await;
    page.hears(Speaker::Model, "Bigger it is.").await;

    let request = front.requests().pop().unwrap();
    let told: String = request.messages.iter().map(text_of).collect();
    assert!(!told.contains("make this bigger"), "it was forgotten");
    assert!(
        news(&request).contains("pointed at list item \"Warm\" (element 4 on surface `guide`)"),
        "{}",
        news(&request)
    );
}

#[tokio::test]
async fn a_line_that_comes_back_with_its_passage_is_captioned_as_what_was_said() {
    let mut session = ByHand::start(Paced::default()).await;
    session.page.click(0.3, 0.6).await;
    session.page.type_line("put it here").await;
    let Input::Text(line) = session.next_input().await else {
        panic!("a line is sent as text");
    };
    assert!(line.starts_with("<pointing>"), "{line}");

    // As a provider gives it back that transcribes whatever goes in, a few letters at a time.
    let letters: Vec<char> = line.chars().collect();
    let mut pieces = letters.chunks(7).peekable();
    while let Some(piece) = pieces.next() {
        session
            .emit(Event::Transcript {
                speaker: tabula_live::Speaker::User,
                text: piece.iter().collect(),
                is_final: pieces.peek().is_none(),
            })
            .await;
    }

    session.page.hears(Speaker::User, "put it here").await;
    for caption in &session.page.captions {
        assert!("put it here".starts_with(&caption.text), "{caption:?}");
    }
}

#[tokio::test]
async fn what_was_clicked_is_told_as_gone_when_its_document_has_been_replaced_since() {
    let front = after_the_guide([
        vec![
            call(
                "call_2",
                "revise_surface",
                json!({ "id": "guide", "mode": "replace", "brief": "A timer." }),
            ),
            finish(StopReason::ToolUse),
        ],
        says_nothing(),
        says_nothing(),
        says("Which one?"),
    ]);
    let writer = Paced::default();
    let (guide, timer) = (writer.response(), writer.response());
    let mut stage = Stage::start(front.clone(), writer).await;
    guide_on_screen(&mut stage, &front, guide).await;
    let page = &mut stage.page;
    page.type_line("a timer instead").await;
    asked(&front, 5).await;

    page.click(0.3, 0.6).await;
    page.until("the step to be marked", |page| !page.highlights.is_empty())
        .await;
    timer.write(TIMER).await;
    timer.finish(StopReason::EndTurn).await;
    page.until("the timer", |page| page.shows("guide", TIMER))
        .await;
    asked(&front, 6).await;
    settle().await;
    page.type_line("this one").await;
    page.hears(Speaker::Model, "Which one?").await;

    assert_eq!(
        news(front.requests().last().unwrap()),
        "<pointing>Just before saying this, the person pointed at list item \"Warm\" on surface \
         `guide`, at x 0.30, y 0.60 of the screen. It no longer has the number it had, because \
         its document was put on screen again or changed since. Use look near that place to learn \
         what is there now.</pointing>\nthis one"
    );
}

#[tokio::test]
async fn what_was_clicked_is_told_with_its_new_number_once_a_failed_change_has_put_it_back() {
    let front = after_the_guide([
        vec![amend("call_2", "Add a step."), finish(StopReason::ToolUse)],
        says("A step more."),
        says("That did not work."),
        says("Red it is."),
    ]);
    let writer = Paced::default();
    let (guide, change) = (writer.response(), writer.response());
    let mut stage = Stage::start(front.clone(), writer).await;
    guide_on_screen(&mut stage, &front, guide).await;
    let page = &mut stage.page;
    page.type_line("one step more").await;
    page.hears(Speaker::Model, "A step more.").await;
    change.write(GUIDE_START).await;
    page.until("the change to start", |page| {
        page.is_writing("guide", GUIDE_START)
    })
    .await;
    page.draws("guide", guide_drawn()).await;
    known(&stage.shell, "guide", 4).await;
    page.click(0.3, 0.6).await;
    page.until("the step to be marked", |page| !page.highlights.is_empty())
        .await;

    change.fail(overloaded()).await;
    page.hears(Speaker::Model, "That did not work.").await;
    assert!(page.shows("guide", GUIDE));
    page.draws("guide", guide_drawn()).await;
    known(&stage.shell, "guide", 4).await;
    page.type_line("make this red").await;
    page.hears(Speaker::Model, "Red it is.").await;

    assert_eq!(
        news(front.requests().last().unwrap()),
        "<pointing>Just before saying this, the person pointed at list item \"Warm\" (element 12 \
         on surface `guide`), at x 0.30, y 0.60 of the screen. It is inside card \"Boil · Warm\" \
         (element 10). Its document was put on screen again or changed since they pointed, and \
         this is the one that reads the same at that place now.</pointing>\nmake this red"
    );
}

#[tokio::test]
async fn a_rough_place_is_looked_at_and_the_likeliest_element_there_is_pointed_out() {
    let front = after_the_guide([
        vec![
            call(
                "call_2",
                "look",
                json!({ "near": { "x": 0.3, "y": 0.57, "within": 0.15 } }),
            ),
            call(
                "call_3",
                "look",
                json!({ "near": { "x": 0.95, "y": 0.95 } }),
            ),
            call("call_4", "look", json!({ "id": "guide" })),
            call(
                "call_beside",
                "look",
                json!({ "near": { "x": 0.3, "y": 0.24, "within": 0 } }),
            ),
            finish(StopReason::ToolUse),
        ],
        vec![
            call("call_5", "highlight", json!({ "element": 4 })),
            call("call_6", "highlight", json!({ "element": 99 })),
            finish(StopReason::ToolUse),
        ],
        says("This one?"),
    ]);
    let writer = Paced::default();
    let pen = writer.response();
    let mut stage = Stage::start(front.clone(), writer).await;
    guide_on_screen(&mut stage, &front, pen).await;
    let page = &mut stage.page;

    page.type_line("make that one bigger").await;
    page.hears(Speaker::Model, "This one?").await;

    let looks = results(&front.requests()[4]);
    assert_eq!(
        looks[0].0["likeliest_first"],
        json!([
            "4: list item \"Warm\", middle, on surface `guide`",
            "2: card \"Boil · Warm\", middle, on surface `guide`",
            "3: list item \"Boil\", green, middle, on surface `guide`",
        ])
    );
    assert_eq!(looks[0].0["screen"]["back_to_front"][0]["id"], "guide");
    assert_eq!(
        looks[1].0["likeliest_first"],
        "nothing is there or close to it"
    );
    assert_eq!(looks[2].0["document"]["html"], GUIDE);
    assert_eq!(
        looks[2].0["document"]["elements"],
        json!([
            "1: heading \"A pot of tea\", top left",
            "2: card \"Boil · Warm\", middle",
            "3: list item \"Boil\", green, middle, inside 2",
            "4: list item \"Warm\", middle, inside 2",
        ])
    );

    assert_eq!(
        looks[3].0["likeliest_first"],
        json!([
            "1: heading \"A pot of tea\", top left, on surface `guide`, near that place",
            "2: card \"Boil · Warm\", middle, on surface `guide`, near that place",
            "3: list item \"Boil\", green, middle, on surface `guide`, near that place",
        ])
    );
    for look in &looks {
        assert_eq!(look.0.get("not_known_yet"), None);
    }

    let marked = results(&front.requests()[5]);
    assert_eq!(
        marked[0],
        (
            json!({ "status": "highlighted", "element": "4: list item \"Warm\", middle" }),
            false
        )
    );
    assert_eq!(
        marked[1],
        (
            json!({
                "error": "element: there is no element 99 on the screen. An element goes when its \
                          document is written again or changes by itself, and its number goes with \
                          it. Use look to see what is there now."
            }),
            true
        )
    );
    assert_eq!(
        page.highlights,
        [(
            Speaker::Model,
            id("guide"),
            Region::new(0.15, 0.55, 0.4, 0.1).unwrap()
        )]
    );
}

#[tokio::test]
async fn an_element_under_another_surface_is_not_pointed_out() {
    let front = after_the_guide([
        vec![
            open(
                "call_2",
                "timer",
                "Timer",
                json!({ "kind": "region", "x": 0.1, "y": 0.5, "w": 0.5, "h": 0.5 }),
            ),
            call("call_3", "highlight", json!({ "element": 4 })),
            finish(StopReason::ToolUse),
        ],
        says("It is covered."),
    ]);
    let writer = Paced::default();
    let (guide, _timer) = (writer.response(), writer.response());
    let mut stage = Stage::start(front.clone(), writer).await;
    guide_on_screen(&mut stage, &front, guide).await;
    let page = &mut stage.page;

    page.type_line("which one is next?").await;
    page.hears(Speaker::Model, "It is covered.").await;

    assert_eq!(
        results(&front.requests()[4])[1],
        (
            json!({
                "error": "element: element 4 is on surface `guide`, where surface `timer` covers \
                          it. Raise surface `guide` or move one of the two with arrange, and then \
                          highlight it."
            }),
            true
        )
    );
    assert!(page.highlights.is_empty());
}

/// What the writer is told of the step "Warm" of [`guide_drawn`].
const ABOUT_WARM: &str = "This change is about one thing in the document: the list item \"Warm\", \
    at the middle of the surface. It comes after the list item \"Boil\". It is inside the card \
    \"Boil · Warm\". The words in quotes are as drawn now, so where a script writes them the \
    document itself may say something else. A · stands where one piece of text ends and the next \
    begins. Unless the change says otherwise, change that one alone. The others like it stay as \
    they are, apart from any other change asked for here.";

/// What the writer is told of the step "Boil" of [`guide_drawn`].
const ABOUT_BOIL: &str = "This change is about one thing in the document: the list item \"Boil\", \
    which looks green, at the middle of the surface. It comes after the heading \"A pot of tea\" \
    and before the list item \"Warm\". It is inside the card \"Boil · Warm\". The words in quotes \
    are as drawn now, so where a script writes them the document itself may say something else. A \
    · stands where one piece of text ends and the next begins. Unless the change says otherwise, \
    change that one alone. The others like it stay as they are, apart from any other change asked \
    for here.";

fn amend_element(call_id: &str, change: &str, element: u64) -> StreamItem {
    call(
        call_id,
        "revise_surface",
        json!({ "id": "guide", "mode": "amend", "brief": change, "element": element }),
    )
}

/// The refusal of a change to one element of a guide that has no finished document.
fn nothing_to_change_one_thing_in() -> (Value, bool) {
    (
        json!({
            "error": "element: surface `guide` has no finished document to change one thing in. A \
                      change now has the document written from its brief and what was asked for \
                      since, by a writer that sees nothing of what is on screen. Nothing was \
                      changed. Ask again without element, and name the thing in the brief by what \
                      it says or how it looks."
        }),
        true,
    )
}

#[tokio::test]
async fn an_element_of_a_first_document_that_is_still_being_written_is_refused() {
    let front = ScriptedModel::new([
        vec![open_guide("call_1"), finish(StopReason::ToolUse)],
        says("One moment."),
        vec![
            amend_element("call_2", "Make this one red.", 4),
            finish(StopReason::ToolUse),
        ],
        says("In a moment."),
    ]);
    let writer = Paced::default();
    let pen = writer.response();
    let mut stage = Stage::start(front.clone(), writer.clone()).await;
    let page = &mut stage.page;
    page.type_line("show me how to make tea").await;
    page.hears(Speaker::Model, "One moment.").await;
    pen.write(GUIDE_START).await;
    page.until("the document to start", |page| {
        page.is_writing("guide", GUIDE_START)
    })
    .await;
    page.report_stage(1600, 900).await;
    page.draws("guide", guide_drawn()).await;
    known(&stage.shell, "guide", 4).await;

    page.type_line("make this one red").await;
    page.hears(Speaker::Model, "In a moment.").await;

    assert_eq!(
        results(&front.requests()[3]),
        [nothing_to_change_one_thing_in()]
    );
    nothing_more_is_written(&writer, 1).await;
    assert!(page.is_writing("guide", GUIDE_START), "it is written on");
}

#[tokio::test]
async fn an_element_of_a_document_that_is_being_replaced_is_refused() {
    let front = after_the_guide([
        vec![
            call(
                "call_2",
                "revise_surface",
                json!({ "id": "guide", "mode": "replace", "brief": "A timer." }),
            ),
            finish(StopReason::ToolUse),
        ],
        says("A timer, then."),
        vec![
            amend_element("call_3", "Make this one red.", 4),
            finish(StopReason::ToolUse),
        ],
        says("That is about to go."),
    ]);
    let writer = Paced::default();
    let (guide, _timer) = (writer.response(), writer.response());
    let mut stage = Stage::start(front.clone(), writer.clone()).await;
    guide_on_screen(&mut stage, &front, guide).await;
    let page = &mut stage.page;
    page.type_line("a timer instead").await;
    page.hears(Speaker::Model, "A timer, then.").await;
    eventually("the writer of the timer to be asked", || {
        writer.requests().len() == 2
    })
    .await;

    page.type_line("make this one red").await;
    page.hears(Speaker::Model, "That is about to go.").await;

    assert_eq!(
        results(front.requests().last().unwrap()),
        [nothing_to_change_one_thing_in()]
    );
    nothing_more_is_written(&writer, 2).await;
}

#[tokio::test]
async fn an_element_of_a_failed_surface_is_refused() {
    let front = ScriptedModel::new([
        vec![open_guide("call_1"), finish(StopReason::ToolUse)],
        says_nothing(),
        says("That did not work."),
        vec![
            amend_element("call_2", "Make this one red.", 1),
            finish(StopReason::ToolUse),
        ],
        says("There is nothing to change yet."),
    ]);
    let writer = Paced::default();
    let pen = writer.response();
    let mut stage = Stage::start(front.clone(), writer.clone()).await;
    let page = &mut stage.page;
    page.type_line("show me how to make tea").await;
    pen.write(GUIDE_START).await;
    page.until("the document to start", |page| {
        page.is_writing("guide", GUIDE_START)
    })
    .await;
    pen.fail(overloaded()).await;
    page.hears(Speaker::Model, "That did not work.").await;
    page.report_stage(1600, 900).await;
    let note = "This could not be written.";
    page.draws(
        "guide",
        vec![drawn(1, ElementKind::Text, note, (0.3, 0.45, 0.4, 0.1))],
    )
    .await;
    known(&stage.shell, "guide", 1).await;

    page.type_line("make this one red").await;
    page.hears(Speaker::Model, "There is nothing to change yet.")
        .await;

    assert_eq!(
        results(&front.requests()[4]),
        [nothing_to_change_one_thing_in()]
    );
    nothing_more_is_written(&writer, 1).await;
}

/// Two changes of the longest length there is are as many as may wait, and what the writer is
/// told of the thing each is about takes nothing from that.
#[tokio::test]
async fn two_changes_about_two_elements_reach_one_writer_each_with_what_it_is_about() {
    let front = after_the_guide([
        vec![
            amend_element("call_2", &longest_change(1), 4),
            amend_element("call_3", &longest_change(2), 3),
            finish(StopReason::ToolUse),
        ],
        says("Both are on their way."),
    ]);
    let writer = Paced::answering_every_request();
    let guide = writer.response();
    let mut stage = Stage::start(front.clone(), writer.clone()).await;
    guide_on_screen(&mut stage, &front, guide).await;
    let page = &mut stage.page;

    page.type_line("this one red and that one blue").await;
    page.hears(Speaker::Model, "Both are on their way.").await;

    let answered = results(&front.requests()[4]);
    assert_eq!(answered[0].0["element"], "4: list item \"Warm\", middle");
    assert_eq!(
        answered[1].0["element"],
        "3: list item \"Boil\", green, middle"
    );
    let both = format!(
        "<current_document>\n{GUIDE}\n</current_document>\n\nChange to make:\n{}\n\n\
         {ABOUT_WARM}\n\nA change asked for afterwards: {}\n\n{ABOUT_BOIL}",
        longest_change(1),
        longest_change(2)
    );
    the_writing_left(&writer, 1, &both).await;
}

#[tokio::test]
async fn an_element_that_reads_something_else_by_now_is_told_with_both() {
    let front = after_the_guide([
        vec![
            amend_element("call_2", "Make this one red.", 4),
            finish(StopReason::ToolUse),
        ],
        says("Red it is."),
    ]);
    let writer = Paced::default();
    let (guide, _change) = (writer.response(), writer.response());
    let mut stage = Stage::start(front.clone(), writer).await;
    guide_on_screen(&mut stage, &front, guide).await;
    let page = &mut stage.page;
    page.click(0.3, 0.6).await;
    page.until("the step to be marked", |page| !page.highlights.is_empty())
        .await;

    // The document pages on within the elements it has.
    let mut turned = guide_drawn();
    turned[3].label = "Drink".to_owned();
    page.draws("guide", turned).await;
    let shell = &stage.shell;
    eventually("the page to turn", || {
        let view = shell.handle.view();
        view.element(4).is_some_and(|(_, now)| now.label == "Drink")
    })
    .await;
    page.type_line("make this red").await;
    page.hears(Speaker::Model, "Red it is.").await;

    let told = news(&front.requests()[3]);
    assert!(
        told.contains(
            "pointed at list item \"Warm\" (element 4 on surface `guide`, which now reads \
             \"Drink\"), at x 0.30, y 0.60 of the screen."
        ),
        "{told}"
    );
    assert_eq!(
        results(&front.requests()[4])[0].0["element"],
        "4: list item \"Drink\", middle"
    );
}

#[tokio::test]
async fn what_no_page_has_reported_yet_is_told_as_not_known_and_not_as_empty() {
    const NOT_KNOWN_YET: &str = "not known yet, as this has only just been put on screen or no \
        screen is connected. Look again in a moment.";
    let near = |call_id: &str, x: f64| {
        call(
            call_id,
            "look",
            json!({ "near": { "x": x, "y": 0.6, "within": 0.1 } }),
        )
    };
    let front = after_the_guide([
        vec![
            near("call_2", 0.3),
            open("call_3", "timer", "Timer", region(0.6, 0.0, 0.4, 1.0)),
            near("call_4", 0.65),
            near("call_5", 0.9),
            finish(StopReason::ToolUse),
        ],
        says("Which one?"),
    ]);
    let writer = Paced::default();
    let (guide, _timer) = (writer.response(), writer.response());
    let mut stage = Stage::start(front.clone(), writer).await;
    guide_on_screen(&mut stage, &front, guide).await;
    let page = &mut stage.page;

    page.type_line("a timer on the right").await;
    page.hears(Speaker::Model, "Which one?").await;

    let looks = results(&front.requests()[4]);
    assert_eq!(looks[0].0.get("not_known_yet"), None);
    assert_eq!(
        looks[2].0["likeliest_first"][0],
        "2: card \"Boil · Warm\", middle, on surface `guide`"
    );
    assert_eq!(looks[2].0["not_known_yet"], json!(["timer"]));
    assert_eq!(looks[3].0["likeliest_first"], NOT_KNOWN_YET);
    assert_eq!(looks[3].0["not_known_yet"], json!(["timer"]));
}

#[tokio::test]
async fn a_click_on_a_surface_no_page_has_reported_is_not_told_as_a_click_on_nothing() {
    let front = after_the_guide([says("Which one?")]);
    let writer = Paced::default();
    let pen = writer.response();
    let mut stage = Stage::start(front.clone(), writer).await;
    guide_written(&mut stage.page, &front, pen).await;
    let page = &mut stage.page;
    page.report_stage(1600, 900).await;

    page.click(0.3, 0.6).await;
    page.type_line("make this red").await;
    page.hears(Speaker::Model, "Which one?").await;

    assert_eq!(
        news(&front.requests()[3]),
        "<pointing>Just before saying this, the person pointed at x 0.30, y 0.60 of the screen, \
         on surface `guide`. What is drawn there was not known yet at that moment. Use look near \
         that place to learn what is there now.</pointing>\nmake this red"
    );
}

#[tokio::test]
async fn a_change_about_an_element_tells_the_writer_which_thing_is_meant() {
    let revise = |call_id: &str, surface: &str, element: u64| {
        call(
            call_id,
            "revise_surface",
            json!({ "id": surface, "mode": "amend", "brief": "Make this one red.", "element": element }),
        )
    };
    let front = after_the_guide([
        vec![
            revise("call_2", "timer", 4),
            revise("call_3", "guide", 99),
            open(
                "call_4",
                "timer",
                "Timer",
                json!({ "kind": "region", "x": 0.7, "y": 0, "w": 0.3, "h": 0.3 }),
            ),
            finish(StopReason::ToolUse),
        ],
        vec![
            revise("call_5", "timer", 4),
            revise("call_6", "guide", 4),
            finish(StopReason::ToolUse),
        ],
        says("Red it is."),
    ]);
    let writer = Paced::default();
    let guide = writer.response();
    let _timer = writer.response();
    let _change = writer.response();
    let mut stage = Stage::start(front.clone(), writer.clone()).await;
    guide_on_screen(&mut stage, &front, guide).await;
    let page = &mut stage.page;

    page.type_line("make this one red").await;
    page.hears(Speaker::Model, "Red it is.").await;

    let first = results(&front.requests()[4]);
    let error = |result: &(Value, bool)| {
        assert!(result.1, "{result:?}");
        result.0["error"].as_str().unwrap().to_owned()
    };
    assert_eq!(
        error(&first[0]),
        "id: there is no surface with id `timer`. On screen: `guide`."
    );
    assert!(error(&first[1]).starts_with("element: there is no element 99 on the screen."));
    let second = results(&front.requests()[5]);
    assert_eq!(
        error(&second[0]),
        "element: element 4 is on surface `guide`, not on `timer`. Nothing was changed."
    );
    assert_eq!(second[1].0["status"], "writing");
    assert_eq!(second[1].0["element"], "4: list item \"Warm\", middle");

    eventually("the writer of the change to be asked", || {
        writer.requests().len() == 3
    })
    .await;
    let asked_for = news(&writer.requests()[2]);
    assert!(
        asked_for.ends_with(&format!(
            "Change to make:\nMake this one red.\n\n{ABOUT_WARM}"
        )),
        "{asked_for}"
    );
    assert!(
        asked_for.contains(&format!("<current_document>\n{GUIDE}\n</current_document>")),
        "{asked_for}"
    );
}

#[tokio::test]
async fn a_thing_in_a_half_written_change_is_told_as_seen_in_that_and_not_in_the_whole_document() {
    let rows = |of: u32| -> Vec<Element> {
        (1..=of)
            .map(|nth| Element {
                alike: Some(Alike { nth, of }),
                ..drawn(
                    u64::from(nth),
                    ElementKind::TableRow,
                    "Tea",
                    (0.1, 0.1 * f64::from(nth), 0.8, 0.1),
                )
            })
            .collect()
    };
    let front = after_the_guide([
        vec![
            amend_element("call_2", "Remove this one.", 1),
            finish(StopReason::ToolUse),
        ],
        says("Gone in a moment."),
        vec![
            amend_element("call_3", "Make this one red.", 5),
            finish(StopReason::ToolUse),
        ],
        says("Red it is."),
    ]);
    let writer = Paced::default();
    let (guide, removal, _red) = (writer.response(), writer.response(), writer.response());
    let mut stage = Stage::start(front.clone(), writer.clone()).await;
    let page = &mut stage.page;
    guide_written(page, &front, guide).await;
    page.report_stage(1600, 900).await;
    page.draws("guide", rows(4)).await;
    known(&stage.shell, "guide", 4).await;
    page.type_line("remove this one").await;
    page.hears(Speaker::Model, "Gone in a moment.").await;
    removal.write(GUIDE_START).await;
    page.until("the change to start", |page| {
        page.is_writing("guide", GUIDE_START)
    })
    .await;
    page.draws("guide", rows(3)).await;
    known(&stage.shell, "guide", 3).await;

    page.type_line("make this one red").await;
    page.hears(Speaker::Model, "Red it is.").await;

    eventually("the writer of both changes to be asked", || {
        writer.requests().len() == 3
    })
    .await;
    let asked_for = news(&writer.requests()[2]);
    assert!(
        asked_for.contains(&format!("<current_document>\n{GUIDE}\n</current_document>")),
        "{asked_for}"
    );
    let (first, second) = asked_for
        .split_once("\n\nA change asked for afterwards: Make this one red.")
        .unwrap();
    assert!(
        first.contains(
            "4 table rows that read the same are drawn there now, and this one is number 1"
        ),
        "{first}"
    );
    assert!(
        second.contains(
            "It was seen in a new version of the document that was not finished yet, so more may \
             have followed it there, and it is told here as it was there. That version already had \
             the changes asked for before this one in it, and the document given above does not"
        ) && !second.contains("number"),
        "{second}"
    );
}
