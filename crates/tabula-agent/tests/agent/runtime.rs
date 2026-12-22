//! The runtime from end to end: scripted models in both roles, a real shell on a free port, and
//! a WebSocket client standing in for the page.

use std::net::SocketAddr;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tabula_agent::{
    Runtime, RuntimeError, TextProvider, WRITER_INSTRUCTIONS, Writer, session_config,
};
use tabula_live::{LiveError, Provider};
use tabula_model::{
    Block, Model, ModelError, Request, ScriptedModel, ScriptedResponse, StopReason, StreamItem,
};
use tabula_scene::{Content, Op, Patch, Placement, Region, Scene, Surface, SurfaceId};
use tabula_shell::{Caption, ServerMessage, Shell, ShellConfig, Speaker};
use tokio::net::TcpStream;
use tokio::task::JoinHandle;
use tokio::time::{Instant, timeout_at};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};

use crate::support::{
    Broken, NO_DELAY, PATIENCE, Paced, bad_key, call, eventually, finish, overloaded, settle, text,
    text_of,
};

const BRIEF: &str = "Five steps for making a pot of tea, numbered, with the steeping time.";
const GUIDE_START: &str = "<!doctype html><title>Tea</title><h1>A pot of tea</h1>";
const GUIDE_REST: &str = "<ol><li>Boil fresh water.</li></ol>";
const GUIDE: &str =
    "<!doctype html><title>Tea</title><h1>A pot of tea</h1><ol><li>Boil fresh water.</li></ol>";
const GREEN_GUIDE: &str = "<!doctype html><title>Tea</title><h1 style=\"color:#6ee7b7\">Tea</h1>";
const TIMER: &str = "<!doctype html><title>Timer</title><h1>05:00</h1>";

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
        let any_port = SocketAddr::from(([127, 0, 0, 1], 0));
        let mut shell = Shell::bind(any_port, ShellConfig { text_mode: true })
            .await
            .unwrap();
        let lines = shell.lines.take().expect("text mode is on");
        let session = TextProvider::new(front)
            .with_retry(NO_DELAY)
            .connect(session_config())
            .await
            .unwrap();
        let runtime = Runtime::new(session, shell.handle.clone(), lines, writer);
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

/// Stands in for the page: follows the protocol, keeps the scene it is told about, and
/// remembers every op and caption it was sent.
struct Page {
    socket: WebSocketStream<MaybeTlsStream<TcpStream>>,
    scene: Scene,
    ops: Vec<Op>,
    captions: Vec<Caption>,
}

impl Page {
    async fn connect(addr: SocketAddr) -> Self {
        let (socket, _) = connect_async(format!("ws://{addr}/ws")).await.unwrap();
        let mut page = Self {
            socket,
            scene: Scene::default(),
            ops: Vec::new(),
            captions: Vec::new(),
        };
        let deadline = Instant::now() + PATIENCE;
        assert!(
            matches!(
                page.read(deadline).await,
                ServerMessage::Hello {
                    text_mode: true,
                    ..
                }
            ),
            "the first message must be hello, with text mode on"
        );
        assert!(
            matches!(page.read(deadline).await, ServerMessage::Scene { .. }),
            "the second message must be the scene"
        );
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
        match self.read(deadline).await {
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

    async fn type_line(&mut self, line: &str) {
        let message = json!({ "type": "text", "line": line }).to_string();
        self.socket.send(Message::text(message)).await.unwrap();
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
    assert_eq!(requests[0].tools.len(), 4);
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
            }],
            "focus": null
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
        asked_for.starts_with("Surface title: Tea guide\n"),
        "{asked_for}"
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
                    { "op": "set_title", "id": "guide", "title": "Tea" },
                    { "op": "focus", "id": "timer" }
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
    let mut stage = Stage::start(front.clone(), writer).await;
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
    assert_eq!(page.scene.focus(), Some(&id("timer")));
    assert!(page.shows("guide", GUIDE) && page.shows("timer", TIMER));

    let answered = results(&front.requests()[5]);
    assert_eq!(
        answered[0],
        (
            json!({
                "status": "done",
                "screen": {
                    "back_to_front": [
                        {
                            "id": "timer",
                            "title": "Timer",
                            "placement": { "kind": "region", "x": 0.5, "y": 0.0, "w": 0.5, "h": 1.0 },
                            "document": "complete"
                        },
                        {
                            "id": "guide",
                            "title": "Tea",
                            "placement": { "kind": "region", "x": 0.0, "y": 0.0, "w": 0.5, "h": 1.0 },
                            "document": "complete"
                        }
                    ],
                    "focus": "timer"
                }
            }),
            false
        )
    );
    assert_eq!(
        answered[1].0["document"],
        json!({ "id": "guide", "html": GUIDE, "truncated": false })
    );

    page.type_line("close the timer").await;
    page.hears(Speaker::Model, "Closed.").await;

    assert_eq!(page.scene.surfaces().len(), 1);
    assert!(page.shows("guide", GUIDE));
    assert_eq!(page.scene.focus(), None, "the focused surface was closed");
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

    assert_eq!(
        news(&front.requests()[2]),
        "<notice>Writing the document for surface `guide` failed: the model provider is \
         overloaded: busy. The surface now shows only a short note saying that it could not be \
         written. Tell the person that it did not work. You can try again with revise_surface, \
         or close the surface.</notice>"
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
                    { "op": "place", "id": "guide", "placement": { "kind": "region", "x": 0, "y": 0, "w": 0.5, "h": 1 } },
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
                    { "op": "place", "id": "guide", "placement": { "kind": "region", "x": 0, "y": 0, "w": 0.5, "h": 1 } }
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

    page.type_line("move it to the left").await;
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
            placement: left_half()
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
    let front = ScriptedModel::new([
        vec![open_guide("call_1"), finish(StopReason::ToolUse)],
        says_nothing(),
        says("That did not work."),
    ]);
    let model = Paced::default();
    let pen = model.response();
    let writer = Writer::new(model).with_idle_timeout(Duration::from_millis(200));
    let mut stage = Stage::start_with(front.clone(), writer).await;
    let page = &mut stage.page;

    // Written ahead of the request, so that the silence is certain to come after it.
    pen.write(GUIDE_START).await;
    page.type_line("show me how to make tea").await;

    page.hears(Speaker::Model, "That did not work.").await;
    assert!(matches!(page.document("guide"), Some((_, false))));
    assert!(
        news(&front.requests()[2]).contains("failed: the writer went silent for 0.2 seconds."),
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
        "<notice>Revising surface `guide` failed: the model provider rejected the credentials: \
         invalid x-api-key. The surface still shows the document it had before. Tell the person \
         that the change did not happen. You can try again with revise_surface.</notice>"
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
    assert!(news(&front.requests()[8]).contains("still shows the document it had before"));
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

    page.until("the person to be told", |page| {
        page.captions.iter().any(|caption| {
            caption.speaker == Speaker::Model && caption.text.starts_with("I can't reach the model")
        })
    })
    .await;
    assert!(
        matches!(page.document("guide"), Some((_, false))),
        "the surface must not be left open: {:#?}",
        page.scene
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
        news(&front.requests()[2]).contains("failed: the writer stopped unexpectedly."),
        "{}",
        news(&front.requests()[2])
    );
    assert!(!stage.runtime.is_finished(), "the runtime carries on");
}
