use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::future;
use std::mem;

use serde_json::{Value, json};
use tabula_live::{Event, Input, LiveError, Session};
use tabula_scene::{Content, Op, OpError, Patch, PatchError, Placement, Scene, Surface, SurfaceId};
use tabula_shell::{Element, PersonInput, ShellHandle, SurfaceView, View};
use tokio::sync::mpsc;
use tokio::task::{AbortHandle, Id, JoinError, JoinSet};

use crate::captions::Captions;
use crate::pointing::{self, Pointed, SeenIn};
use crate::tools::{
    self, Command, Look, MAX_BRIEF_CHARS, MAX_LOOK_CHARS, MAX_SURFACES, MIN_REFIT_PERCENT, Mode,
};
use crate::with_causes;
use crate::writer::{Chunk, Commission, Failure, Outcome, Writer, percent};

/// How many inputs may wait for the session before what the person does is left with the shell,
/// which then keeps the page they do it on waiting.
const MAX_WAITING_INPUTS: usize = 64;

/// Pieces of documents that have been written and not yet put on screen. A writer that gets
/// ahead of the screen waits for room here, and reads no more of its response until it has it.
const CHUNK_CAPACITY: usize = 32;

/// The most that the changes to one document may come to, in characters: two of the longest a
/// call can ask for. It bounds both the changes kept for a document and the changes one
/// writer is asked to make to it. What counts is what the front model wrote, which it can make
/// shorter, and not the few sentences added here about the one thing a change is meant for.
const MAX_KEPT_CHANGE_CHARS: usize = 2 * MAX_BRIEF_CHARS;

/// What joins a change to what was asked for before it.
const AFTERWARDS: &str = "\n\nA change asked for afterwards: ";

/// The change a writer is asked to make when its surface has a shape that does not suit the
/// one the document is laid out for. The shape itself is in what every writer is told of where
/// its surface sits.
const REFIT: &str = "The surface has been given a new shape, which is the one described above. \
    Lay the same content out again so that it fits that shape and reads well in it, and change \
    nothing but the layout.";

/// What a surface shows when its first document could not be written.
const FAILURE_NOTE: &str = "<!doctype html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n\
    <title>Not written</title>\n<style>\n  html, body { height: 100%; margin: 0; }\n  \
    body { display: grid; place-content: center; background: #0b0c0f; color: #9aa3ad; \
    font: 500 4.5vmin/1.3 system-ui, sans-serif; text-align: center; }\n</style>\n</head>\n\
    <body>\n<p>This could not be written.</p>\n</body>\n</html>\n";

/// What stands in for the elements of a surface while no page has said what is drawn on it.
const NOT_KNOWN_YET: &str = "not known yet, as this has only just been put on screen or no screen is \
    connected. Look again in a moment.";

/// What stands in for the elements at a place when there are none.
const NOTHING_THERE: &str = "nothing is there or close to it";

/// What the person is told when the session with the front model fails.
const SESSION_LOST: &str =
    "I can't reach the model I think with, so I can't answer. Start me again once that is fixed.";

/// What the person is told when the session has lasted as long as one can.
const SESSION_EXPIRED: &str = "I can only stay on for so long at a time, and that time is up. Start me again to begin afresh.";

#[derive(Debug, thiserror::Error)]
pub enum RuntimeError {
    #[error("the session with the front model ended")]
    Session(#[source] LiveError),
}

/// Something that went wrong, told in full to whoever runs the system and to no one else. The
/// person and the models are told what they need in words of the runtime's own, and a
/// provider's words can be long and are nothing to read out.
///
/// The runtime writes nowhere by itself. What it has to tell goes to the function given to
/// [`Runtime::on_trouble`], and is dropped when none was given.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Trouble {
    /// A surface's document could not be written.
    WritingFailed { surface: SurfaceId, detail: String },
    /// The session with the front model failed or reached the longest it may last, which ends
    /// the runtime. `detail` is why, with everything that led to it. [`Runtime::run`] returns it
    /// as well, but someone who waits to stop the system only learns of it here.
    SessionEnded { detail: String },
}

impl fmt::Display for Trouble {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::WritingFailed { surface, detail } => write!(
                f,
                "writing the document of surface `{surface}` failed: {detail}"
            ),
            Self::SessionEnded { detail } => f.write_str(detail),
        }
    }
}

/// Where the runtime's troubles go.
struct Tell(Box<dyn Fn(Trouble) + Send + Sync>);

impl fmt::Debug for Tell {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Tell").finish_non_exhaustive()
    }
}

/// The agent runtime: it owns the scene, and everything that changes the scene goes through it.
///
/// It passes typed lines to the live session, shows transcripts as captions, and carries out
/// the session's tool calls, which are the tools of [`tools`](crate::tools()). A call for a
/// document returns at once. A [`Writer`] then writes the document, each piece of it is
/// applied to the scene as it arrives, and the session is sent an [`Input::Notice`] when the
/// document is finished or has failed.
///
/// A call is carried out as soon as it arrives. One that is cancelled later has its result
/// withheld if that is still waiting to be sent, and what it did stands. A document it asked for
/// is written to its end and reported like any other: a surface that turns out unwanted is
/// closed with one call, while one wiped at a passing "wait" would have to be written all over
/// again. The front model is not told what a cancelled call did: it learns of a document from
/// the notice, and of anything else from the next result that shows it the screen.
///
/// A document that fails never stays open. One that was to replace a complete document leaves
/// that document on screen, or puts it back if the new one had started to arrive. One that
/// was a surface's first becomes a short note saying that it could not be written. A writer
/// that runs into its output limit while it changes a complete document has failed like any
/// other, because a part must not take the place of the whole. A document written from a brief
/// keeps what was written of it, and the front model is told that its end is missing. When
/// nothing was, that has failed as well.
///
/// A writer is told the shape of the screen as the shell has it from the pages that are
/// connected, and a screen of 16:9 until a page has reported one.
///
/// A document is laid out for the shape its surface had when a writer was last told that shape,
/// asked to lay the document out for it, and finished: its first writing, a replacement, or a
/// fitting. A change that keeps the rest of a document keeps its layout as well, and so does a
/// writing that fails or is called off. When an arrangement changes a surface's size, and the
/// width or the height then differs from the one the document is laid out for by a fifth of the
/// larger of the two or more, the runtime has the document written again to fit, with the same
/// content, as an amendment that nobody asked for. A change the front model asks for while a
/// document does not suit its surface carries that fitting with it. So does the failure of a
/// writing that was not to fit the document it puts back: the runtime then fits that document
/// itself, unless the writer's request was refused, as the next one would be too. A fitting by
/// itself that succeeds is not reported to the session, and one that fails is, and is not tried
/// again. One that ran into the output limit shows that the document is too long to be written
/// again whole, so the runtime starts no other for that document: the session is told that it
/// may not suit its surface. A screen that changes size itself has nothing written again.
///
/// What the person points at is kept until they say something, and goes to the session in the
/// same [`Input::Text`] as the line that follows, ahead of it, wrapped in `<pointing>` tags and
/// ended by a line break. A provider may give that back as what the person said: the passage is
/// left out of the caption here, so that no provider has to know of it. The passage goes with
/// every line for half a minute or until they point again, told as from before when it is not
/// the first, so that it is still known what "this" is when a line was refused and forgotten.
/// A click by itself asks for nothing and means little until something is said about it, so it
/// makes the front model neither speak nor think, and a pointing is forgotten after half a
/// minute whether or not a line has followed it. An [`Input::Notice`] would not do, as the front
/// model answers one of those as it arrives. The person sees what they hit from the shell, which
/// marks it at once.
///
/// Every patch is written against the scene's current revision and applied by the one task
/// that runs [`Runtime::run`], so none is ever stale.
#[derive(Debug)]
pub struct Runtime {
    scene: Scene,
    shell: ShellHandle,
    inputs: mpsc::Sender<Input>,
    events: mpsc::Receiver<Result<Event, LiveError>>,
    person: mpsc::Receiver<PersonInput>,
    /// What the person has pointed at of late.
    pointed: Pointed,
    /// What the session has not had room for yet, oldest first.
    waiting: VecDeque<Input>,
    captions: Captions,
    writer: Writer,
    /// One entry for every surface on screen, all of whose documents this runtime writes.
    documents: HashMap<SurfaceId, Document>,
    writing: JoinSet<Outcome>,
    chunks: mpsc::Receiver<Chunk>,
    chunk_sender: mpsc::Sender<Chunk>,
    next_serial: u64,
    tell: Tell,
}

#[derive(Debug)]
struct Document {
    asked: Asked,
    /// The shape the surface's whole document is laid out for: where the surface sat when a
    /// writer that was told to lay the document out for its shape was started and went on to
    /// finish. Only the end of such a writing changes it. It says nothing while no document of
    /// the surface has been whole, and is not looked at then.
    laid_out_for: Placement,
    /// Whether a fitting of the whole document ran into the output limit, which one after it
    /// would most likely do as well. A change that was cut off does not say so, since it may have been the
    /// change that was too long. Any writing that is finished clears it.
    too_long_to_fit: bool,
    state: State,
}

impl Document {
    /// Whether the whole document, as it is laid out, suits a surface that sits at `placement`.
    fn suits(&self, placement: &Placement) -> bool {
        Size::of(&self.laid_out_for).suits(Size::of(placement))
    }
}

/// What a document was asked to be: the brief it was first written from, and the changes asked
/// for since.
///
/// A document is written from this again only while nothing written from its brief has been
/// whole: the first writing failed, or is still under way when a change is asked for. Every
/// change counts then, so one that would take them past [`MAX_KEPT_CHANGE_CHARS`] is refused
/// before it gets here. Once a document has been whole, a change is made to that document,
/// which shows every change before it, and the oldest are forgotten here to make room.
#[derive(Debug, Clone)]
struct Asked {
    brief: String,
    changes: VecDeque<Change>,
}

/// A change to a document.
#[derive(Debug, Clone)]
struct Change {
    /// What the front model asked for.
    brief: String,
    /// Which one thing in the document it is meant for, in words for the writer, when it is
    /// meant for one.
    about: Option<String>,
}

impl Change {
    /// The change as a writer is told it.
    fn told(&self) -> String {
        match &self.about {
            Some(about) => format!("{}\n\n{about}", self.brief),
            None => self.brief.clone(),
        }
    }
}

impl Asked {
    fn new(brief: String) -> Self {
        Self {
            brief,
            changes: VecDeque::new(),
        }
    }

    fn amend(&mut self, change: Change) {
        self.changes.push_back(change);
        while self.chars_of_changes() > MAX_KEPT_CHANGE_CHARS {
            self.changes.pop_front();
        }
    }

    /// How long the changes are together, in characters.
    fn chars_of_changes(&self) -> usize {
        chars_of(&self.changes)
    }

    /// The brief to write the document from when there is none to start from.
    fn brief(&self) -> String {
        self.changes
            .iter()
            .fold(self.brief.clone(), |brief, change| {
                brief + AFTERWARDS + &change.told()
            })
    }
}

#[derive(Debug)]
enum State {
    Complete,
    /// The surface shows [`FAILURE_NOTE`].
    Failed,
    Writing(Job),
}

#[derive(Debug)]
struct Job {
    serial: u64,
    task: AbortHandle,
    /// Whether the scene holds this job's document. Until its first piece arrives, a job that
    /// replaces a complete document leaves that document on screen.
    begun: bool,
    /// The changes this job makes to the complete document that was on screen when it
    /// started. `None` when it writes its document from a brief alone.
    changes: Option<Changes>,
    /// The shape the document is laid out for once this job has finished it. That is where
    /// the surface sat when the job started, if its writer lays the document out: one that
    /// writes from a brief alone, or that fits. A job that only makes changes keeps the layout
    /// of the document it changes, and this is the shape that one is laid out for.
    laid_out_for: Placement,
    fallback: Fallback,
}

/// What a job changes in the complete document it starts from.
#[derive(Debug, Clone, Default)]
struct Changes {
    /// What the front model asked for, oldest first.
    asked: Vec<Change>,
    /// Whether the document is laid out again as well, in the words of [`REFIT`], because it
    /// is laid out for a shape that does not suit the one its surface has now. Nobody asks
    /// for this: it follows from the two shapes whenever a job is started. So it is not kept
    /// in [`Asked`], it does not count towards [`MAX_KEPT_CHANGE_CHARS`], and nothing is ever
    /// refused for it.
    refit: bool,
}

impl Changes {
    /// The changes as a writer is told them. A refit is told once and last, however often
    /// the surface changed shape meanwhile: the shape the writer is told is the latest.
    fn brief(&self) -> String {
        let refit = self.refit.then(|| REFIT.to_owned());
        let changes: Vec<String> = self.asked.iter().map(Change::told).chain(refit).collect();
        changes.join(AFTERWARDS)
    }

    /// Whether the refit is all there is, so that the finished document holds nothing the
    /// person asked for or has not seen.
    fn only_refit(&self) -> bool {
        self.refit && self.asked.is_empty()
    }
}

/// A surface's complete document, as the start of a job that changes it and keeps the rest.
struct Amendment {
    whole: String,
    /// What to change. As [`Runtime::whole`] gives it, this is what the front model asked for
    /// and a job that is under way was still to change.
    changes: Changes,
    /// Whether that job had taken the complete document off the screen, where it goes back
    /// until the new one starts to arrive.
    put_back: bool,
}

/// What became of the document of a surface whose size changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fit {
    /// The document suits the surface, or there is none to fit.
    Unneeded,
    /// A writer was started that lays the document out for the shape the surface has now.
    Started,
    /// The document does not suit the surface and is [too long](Document::too_long_to_fit) to
    /// be fitted, so it stays as it is.
    TooLong,
}

/// What a surface goes back to when the writing of its new document fails or is called off.
#[derive(Debug, Default)]
struct Fallback {
    /// The complete document that the new one took the place of on screen. `None` while that
    /// document is still on screen, and when there never was one.
    html: Option<String>,
    /// What that document was asked to be.
    asked: Option<Asked>,
}

impl Runtime {
    /// A runtime with an empty scene.
    ///
    /// `session` is a live session connected with [`session_config`](crate::session_config),
    /// `person` the [`input`](tabula_shell::Shell::input) of the shell that `shell` belongs to.
    pub fn new(
        session: Session,
        shell: ShellHandle,
        person: mpsc::Receiver<PersonInput>,
        writer: Writer,
    ) -> Self {
        let (chunk_sender, chunks) = mpsc::channel(CHUNK_CAPACITY);
        Self {
            scene: Scene::default(),
            shell,
            inputs: session.inputs,
            events: session.events,
            person,
            pointed: Pointed::default(),
            waiting: VecDeque::new(),
            captions: Captions::default(),
            writer,
            documents: HashMap::new(),
            writing: JoinSet::new(),
            chunks,
            chunk_sender,
            next_serial: 0,
            tell: Tell(Box::new(|_| {})),
        }
    }

    /// Has `tell` called with every [`Trouble`] as it happens. It is called on the task that
    /// runs the runtime, so it should return soon.
    pub fn on_trouble(mut self, tell: impl Fn(Trouble) + Send + Sync + 'static) -> Self {
        self.tell = Tell(Box::new(tell));
        self
    }

    /// Runs until the shell stops sending what the person does or the session ends. A session
    /// that failed or reached the longest it may last is an error. Before this returns, the
    /// person is told in a message that stands on every page until the shell stops, and that a
    /// page opened later is shown too. However it ends, no document is left open: a surface
    /// whose document was still being written goes back to the document it had, or shows the
    /// note that it could not be written.
    ///
    /// The runtime takes the shell's input with it when it ends, which makes the shell take the
    /// text line off every page: a line typed after that would reach no one.
    ///
    /// Dropping the future stops the runtime where it stands, and every document that is
    /// being written with it, so those stay open on screen. To stop it and leave the screen
    /// settled, use [`run_until`](Self::run_until).
    pub async fn run(self) -> Result<(), RuntimeError> {
        self.run_until(future::pending()).await
    }

    /// Runs like [`run`](Self::run), and also ends, without an error, once `stop` resolves.
    pub async fn run_until(mut self, stop: impl Future<Output = ()>) -> Result<(), RuntimeError> {
        // A handle of its own, so that room in the session is not borrowed from `self`.
        let inputs = self.inputs.clone();
        tokio::pin!(stop);
        let ended = loop {
            tokio::select! {
                () = &mut stop => break Ok(()),
                input = self.person.recv(), if self.waiting.len() < MAX_WAITING_INPUTS => {
                    match input {
                        Some(PersonInput::Line(line)) => {
                            let line = self.pointed.go_with(line, &self.shell.view());
                            self.waiting.push_back(Input::Text(line));
                        }
                        Some(PersonInput::Pointing(pointing)) => {
                            self.pointed.add(pointing, &self.shell.view());
                        }
                        None => break Ok(()),
                    }
                }
                event = self.events.recv() => match event {
                    Some(Ok(event)) => self.on_event(event),
                    Some(Err(error)) => break Err(error),
                    None => break Ok(()),
                },
                Some(chunk) = self.chunks.recv() => self.show(chunk),
                Some(ended) = self.writing.join_next_with_id() => self.on_written(ended),
                room = inputs.reserve(), if !self.waiting.is_empty() => match room {
                    Ok(room) => {
                        if let Some(input) = self.waiting.pop_front() {
                            room.send(input);
                        }
                    }
                    // The session takes no more input. Its events say why.
                    Err(_) => self.waiting.clear(),
                },
            }
        };
        self.abandon_writing();
        ended.map_err(|error| {
            let told = match &error {
                LiveError::Expired => SESSION_EXPIRED,
                _ => SESSION_LOST,
            };
            self.shell.standing(Some(told.to_owned()));
            let error = RuntimeError::Session(error);
            (self.tell.0)(Trouble::SessionEnded {
                detail: with_causes(&error),
            });
            error
        })
    }

    fn on_event(&mut self, event: Event) {
        match event {
            Event::Transcript {
                speaker,
                text,
                is_final,
            } => {
                if let Some(caption) = self.captions.hear(speaker, &text, is_final) {
                    self.shell.caption(caption);
                }
            }
            Event::SpeechStopped { interrupted: true } => {
                if let Some(caption) = self.captions.cut_off() {
                    self.shell.caption(caption);
                }
            }
            Event::SpeechStarted
            | Event::SpeechStopped { interrupted: false }
            | Event::Audio(_) => {}
            Event::ToolCall {
                call_id,
                name,
                arguments,
            } => {
                let output = tools::parse(&name, arguments)
                    .and_then(|command| self.carry_out(command))
                    .unwrap_or_else(|refusal| json!({ "error": refusal }));
                self.waiting
                    .push_back(Input::ToolResult { call_id, output });
            }
            Event::ToolCallCancelled { call_id: cancelled } => {
                self.waiting.retain(|input| {
                    !matches!(input, Input::ToolResult { call_id, .. } if *call_id == cancelled)
                });
            }
        }
    }

    /// Does what a call asks for and gives its result, or says why it cannot be done. Nothing
    /// has changed when it cannot.
    fn carry_out(&mut self, command: Command) -> Result<Value, String> {
        match command {
            Command::Open {
                id,
                title,
                brief,
                placement,
            } => {
                if self.scene.surface(&id).is_some() {
                    return Err(format!(
                        "id: a surface with id `{id}` is already on screen. To change what it \
                         shows use {}, or choose another id.",
                        tools::REVISE_SURFACE
                    ));
                }
                if self.scene.surfaces().len() >= MAX_SURFACES {
                    return Err(format!(
                        "the screen already holds {MAX_SURFACES} surfaces, which is as many as \
                         it takes. Close one first."
                    ));
                }
                let commission = Commission {
                    title: title.clone(),
                    placement,
                    stage: self.shell.stage_size(),
                    brief: brief.clone(),
                    current: None,
                };
                self.apply(vec![Op::Open {
                    surface: Surface {
                        id: id.clone(),
                        title,
                        content: unfinished(""),
                        placement,
                    },
                }])
                .map_err(|error| error.to_string())?;
                let job = Job {
                    begun: true,
                    ..self.start_writing(&id, commission)
                };
                self.documents.insert(
                    id.clone(),
                    Document {
                        asked: Asked::new(brief),
                        laid_out_for: placement,
                        too_long_to_fit: false,
                        state: State::Writing(job),
                    },
                );
                Ok(json!({ "status": "writing", "id": id, "screen": self.screen() }))
            }
            Command::Revise {
                id,
                mode,
                brief,
                element,
            } => {
                let (about, element) = element
                    .map(|element| self.meant(&id, element))
                    .transpose()?
                    .unzip();
                self.revise(&id, mode, Change { brief, about })?;
                let mut result = json!({ "status": "writing", "id": id, "screen": self.screen() });
                if let Some(element) = element {
                    result["element"] = json!(element);
                }
                Ok(result)
            }
            Command::Arrange { ops } => {
                let closed: Vec<SurfaceId> = ops
                    .iter()
                    .filter_map(|op| match op {
                        Op::Close { id } => Some(id.clone()),
                        _ => None,
                    })
                    .collect();
                let sizes: HashMap<SurfaceId, Size> = self
                    .scene
                    .surfaces()
                    .iter()
                    .map(|surface| (surface.id.clone(), Size::of(&surface.placement)))
                    .collect();
                self.apply(ops).map_err(|error| self.explain(&error))?;
                for id in closed {
                    if let Some(Document {
                        state: State::Writing(job),
                        ..
                    }) = self.documents.remove(&id)
                    {
                        job.task.abort();
                    }
                }
                let mut rewriting = Vec::new();
                let mut too_long = Vec::new();
                for id in self.resized(&sizes) {
                    match self.fit(&id) {
                        Fit::Unneeded => {}
                        Fit::Started => rewriting.push(id),
                        Fit::TooLong => too_long.push(id),
                    }
                }
                let mut result = json!({ "status": "done", "screen": self.screen() });
                if !rewriting.is_empty() {
                    result["rewriting_to_fit"] = json!(rewriting);
                }
                if !too_long.is_empty() {
                    result["too_long_to_fit"] = json!(too_long);
                }
                Ok(result)
            }
            Command::Look(Look::Screen) => Ok(json!({ "screen": self.screen() })),
            Command::Look(Look::Document(id)) => {
                let (_, html) = self.shown(&id)?;
                let shown: String = html.chars().take(MAX_LOOK_CHARS).collect();
                let truncated = shown.len() < html.len();
                let view = self.shell.view();
                let elements = view.surface(&id).and_then(pointing::listed);
                Ok(json!({
                    "screen": self.screen(),
                    "document": {
                        "id": id,
                        "html": shown,
                        "truncated": truncated,
                        "elements": elements.map_or_else(|| json!(NOT_KNOWN_YET), Value::from),
                    },
                }))
            }
            Command::Look(Look::Near { place, within }) => {
                let view = self.shell.view();
                let unreported = pointing::unreported_near(&view, place, within);
                let likeliest: Vec<String> = view
                    .around(place, within)
                    .iter()
                    .map(|found| {
                        let only_near = if found.hit { "" } else { ", near that place" };
                        let line = pointing::in_a_line(&found.element);
                        format!("{line}, on surface `{}`{only_near}", found.surface)
                    })
                    .collect();
                let likeliest = match (likeliest.is_empty(), unreported.is_empty()) {
                    (false, _) => json!(likeliest),
                    (true, true) => json!(NOTHING_THERE),
                    (true, false) => json!(NOT_KNOWN_YET),
                };
                let mut result = json!({ "screen": self.screen(), "likeliest_first": likeliest });
                if !unreported.is_empty() {
                    result["not_known_yet"] = json!(unreported);
                }
                Ok(result)
            }
            Command::Highlight { element } => {
                let view = self.shell.view();
                let (surface, element) = self.known(&view, element)?;
                if let Some(above) = view.hidden_by(element.id) {
                    return Err(format!(
                        "element: element {} is on surface `{}`, where surface `{above}` covers \
                         it. Raise surface `{}` or move one of the two with {}, and then \
                         highlight it.",
                        element.id,
                        surface.id,
                        surface.id,
                        tools::ARRANGE
                    ));
                }
                self.shell.highlight(surface.id.clone(), element.bounds);
                Ok(json!({
                    "status": "highlighted",
                    "element": pointing::in_a_line(element),
                }))
            }
        }
    }

    /// The element with this number, which has to be on screen.
    fn known<'a>(
        &self,
        view: &'a View,
        element: u64,
    ) -> Result<(&'a SurfaceView, &'a Element), String> {
        view.element(element).ok_or_else(|| {
            format!(
                "element: there is no element {element} on the screen. An element goes when its \
                 document is written again or changes by itself, and its number goes with it. \
                 Use {} to see what is there now.",
                tools::LOOK
            )
        })
    }

    /// Which thing in its document a change to a surface is about, in words for the writer, and
    /// as it is now in a line for the front model.
    ///
    /// Only a complete document has a thing in it to be about. Without one the writer is given
    /// none, and words about a thing in it would leave it to guess at what it cannot see.
    fn meant(&self, id: &SurfaceId, element: u64) -> Result<(String, String), String> {
        self.shown(id)?;
        let view = self.shell.view();
        if let Some((surface, _)) = view.element(element)
            && surface.id != *id
        {
            return Err(format!(
                "element: element {element} is on surface `{}`, not on `{id}`. Nothing was \
                 changed.",
                surface.id
            ));
        }
        let Some(amendment) = self.whole(id) else {
            return Err(format!(
                "element: surface `{id}` has no finished document to change one thing in. A \
                 change now has the document written from its brief and what was asked for \
                 since, by a writer that sees nothing of what is on screen. Nothing was changed. \
                 Ask again without element, and name the thing in the brief by what it says or \
                 how it looks."
            ));
        };
        let (surface, element) = self.known(&view, element)?;
        let seen_in = if amendment.put_back {
            SeenIn::Rewrite {
                changed: !amendment.changes.asked.is_empty(),
            }
        } else {
            SeenIn::Given
        };
        Ok((
            pointing::about(surface, element, seen_in),
            pointing::in_a_line(element),
        ))
    }

    /// The surface with this id and the document it shows, as far as that has come.
    fn shown(&self, id: &SurfaceId) -> Result<(&Surface, &str), String> {
        match self.scene.surface(id) {
            Some(
                surface @ Surface {
                    content: Content::Web { html, .. },
                    ..
                },
            ) => Ok((surface, html)),
            // Every surface of this scene was opened here, and so shows a document.
            _ => Err(self.unknown(id)),
        }
    }

    /// The surfaces whose size an arrangement changed, from back to front. `before` holds the
    /// size every surface had ahead of it. A surface that was only moved is none of them, and
    /// neither is one that the arrangement left alone.
    fn resized(&self, before: &HashMap<SurfaceId, Size>) -> Vec<SurfaceId> {
        let resized = |surface: &&Surface| {
            let now = Size::of(&surface.placement);
            before.get(&surface.id).is_some_and(|before| *before != now)
        };
        let surfaces = self.scene.surfaces().iter().filter(resized);
        surfaces.map(|surface| surface.id.clone()).collect()
    }

    /// Sees to the document of a surface whose size an arrangement changed.
    ///
    /// What counts is the shape the surface is left with a document for: the one its complete
    /// document is laid out for, or the one the job under way will have laid its document out
    /// for. While that suits the surface, nothing happens, with one exception: a job that only
    /// fits is looked at again whenever the complete document suits the surface, because that
    /// document is then the one to keep. Otherwise:
    ///
    /// - A complete document is fitted, as an amendment that changes nothing else, unless it
    ///   is known to be too long for that.
    /// - A job that writes from a brief alone starts over from that brief, where its writer
    ///   is told the new shape like any other.
    /// - A job that changes a complete document starts over from that document, with what
    ///   the front model asked for and, if the document does not suit the surface, a fitting.
    ///   When the document suits the surface again and nothing was asked for, the job has
    ///   nothing left to do: it is called off and the document stands, without a word to
    ///   anyone.
    ///
    /// A surface that shows the note of a failed document is left alone. Nothing of its
    /// document exists to be fitted, the note sits well at any size, and writing it from its
    /// brief would be trying again, which is the front model's to decide.
    fn fit(&mut self, id: &SurfaceId) -> Fit {
        let (Some(surface), Some(document)) = (self.scene.surface(id), self.documents.get(id))
        else {
            return Fit::Unneeded;
        };
        let now = Size::of(&surface.placement);
        let whole_suits = document.suits(&surface.placement);
        let settled = match &document.state {
            State::Failed => true,
            State::Complete => whole_suits,
            State::Writing(job) => {
                let only_fits = job.changes.as_ref().is_some_and(Changes::only_refit);
                !(only_fits && whole_suits) && Size::of(&job.laid_out_for).suits(now)
            }
        };
        if settled {
            return Fit::Unneeded;
        }
        let too_long = document.too_long_to_fit;
        let asked = document.asked.clone();
        match self.whole(id) {
            Some(amendment) if whole_suits && amendment.changes.asked.is_empty() => {
                self.call_off(id);
                Fit::Unneeded
            }
            Some(amendment) if too_long && amendment.changes.asked.is_empty() => Fit::TooLong,
            Some(mut amendment) => {
                amendment.changes.refit = !whole_suits;
                self.write(id, asked, Some(amendment));
                if whole_suits {
                    Fit::Unneeded
                } else {
                    Fit::Started
                }
            }
            None => {
                self.write(id, asked, None);
                Fit::Started
            }
        }
    }

    /// The complete document of a surface, for a change to be made to, along with the changes
    /// that a job under way was still to make to it at the front model's asking. That document
    /// is on screen, or the job took it off when its own began to arrive.
    ///
    /// `None` when there is no such document to change: nothing written for the surface has
    /// been whole, or a job is writing it a new one from a brief alone.
    fn whole(&self, id: &SurfaceId) -> Option<Amendment> {
        let (_, on_screen) = self.shown(id).ok()?;
        let (whole, waiting, put_back) = match &self.documents.get(id)?.state {
            State::Complete => (on_screen, None, false),
            State::Writing(Job {
                begun: false,
                changes: Some(waiting),
                ..
            }) => (on_screen, Some(waiting), false),
            State::Writing(Job {
                begun: true,
                changes: Some(begun),
                fallback:
                    Fallback {
                        html: Some(put_aside),
                        ..
                    },
                ..
            }) => (put_aside.as_str(), Some(begun), true),
            State::Failed | State::Writing(_) => return None,
        };
        Some(Amendment {
            whole: whole.to_owned(),
            changes: Changes {
                asked: waiting
                    .map(|waiting| waiting.asked.clone())
                    .unwrap_or_default(),
                refit: false,
            },
            put_back,
        })
    }

    /// Has a surface's document written again as the front model asked, or says why not, and
    /// then nothing has changed.
    ///
    /// An amendment is made to the surface's complete document, along with what a job called
    /// off now was still to change in it, and with a fitting if that document is laid out for
    /// a shape that does not suit the surface. Without a complete document, the amendment
    /// joins what was asked for so far and the document is written from all of it.
    fn revise(&mut self, id: &SurfaceId, mode: Mode, change: Change) -> Result<(), String> {
        let (surface, _) = self.shown(id)?;
        let Some(document) = self.documents.get(id) else {
            return Err(self.unknown(id));
        };
        if mode == Mode::Replace {
            self.write(id, Asked::new(change.brief), None);
            return Ok(());
        }

        let refit = !document.suits(&surface.placement);
        let mut asked = document.asked.clone();
        let amendment = self.whole(id).map(|mut amendment| {
            amendment.changes.asked.push(change.clone());
            amendment.changes.refit = refit;
            amendment
        });
        match &amendment {
            Some(amendment) => {
                let length = chars_of(&amendment.changes.asked);
                if length > MAX_KEPT_CHANGE_CHARS {
                    return Err(format!(
                        "brief: with this one, the changes waiting to be made to surface `{id}` \
                         come to {length} characters, and the most is {MAX_KEPT_CHANGE_CHARS}. \
                         Nothing was changed. Wait for the notice that its document is finished \
                         and ask for this change then, or use mode \"replace\" with a brief that \
                         says everything the document should show."
                    ));
                }
            }
            // The document is written from everything that was asked for so far, and none of
            // that may go missing.
            None => {
                let length = asked.chars_of_changes() + change.brief.chars().count();
                if length > MAX_KEPT_CHANGE_CHARS {
                    return Err(format!(
                        "brief: surface `{id}` has no finished document to make a change to, so \
                         it would be written again from its brief and every change asked for \
                         since. With this one those changes come to {length} characters, and \
                         the most is {MAX_KEPT_CHANGE_CHARS}. Nothing was changed. Use mode \
                         \"replace\" with a brief that says everything the document should show."
                    ));
                }
            }
        }
        asked.amend(change);
        self.write(id, asked, amendment);
        Ok(())
    }

    /// Starts a writer on the document of a surface that is on screen, in place of the job
    /// that was writing it, if there was one. Nothing can refuse this.
    ///
    /// With an `amendment`, the writer changes the surface's complete document. Without one,
    /// it writes a new document from `asked` alone. Either way `asked` is what the document
    /// is then asked to be.
    fn write(&mut self, id: &SurfaceId, asked: Asked, amendment: Option<Amendment>) {
        let Some(surface) = self.scene.surface(id) else {
            return;
        };
        let title = surface.title.clone();
        let placement = surface.placement;
        let Some(Document {
            asked: earlier,
            laid_out_for,
            too_long_to_fit,
            state,
        }) = self.documents.remove(id)
        else {
            return;
        };

        // A complete document stays on screen until the new one starts to arrive. A failure
        // note or a half-written document is cleared now, for the new one to fill.
        let stays = match &state {
            State::Complete => true,
            State::Writing(job) => !job.begun,
            State::Failed => false,
        };
        let put_back = amendment
            .as_ref()
            .is_some_and(|amendment| amendment.put_back);
        let shown = match &amendment {
            Some(amendment) if put_back => Some(Content::Web {
                html: amendment.whole.clone(),
                streaming: false,
            }),
            _ if stays => None,
            _ => Some(unfinished("")),
        };
        if let Some(content) = shown {
            // The surface is on screen, which is all a scene asks of this.
            let _ = self.apply(vec![Op::SetContent {
                id: id.clone(),
                content,
            }]);
        }

        let fallback = match state {
            State::Complete => Fallback {
                html: None,
                asked: Some(earlier),
            },
            State::Failed => Fallback::default(),
            State::Writing(job) => {
                job.task.abort();
                Fallback {
                    // Put back, the document is on screen and no longer held here.
                    html: job.fallback.html.filter(|_| !put_back),
                    asked: job.fallback.asked,
                }
            }
        };

        let (current, changes) = match amendment {
            Some(amendment) => (Some(amendment.whole), Some(amendment.changes)),
            None => (None, None),
        };
        let lays_out = changes.as_ref().is_none_or(|changes| changes.refit);
        let commission = Commission {
            title,
            placement,
            stage: self.shell.stage_size(),
            // The writer of an amendment is given the document, so the changes are all it
            // needs.
            brief: match &changes {
                Some(changes) => changes.brief(),
                None => asked.brief(),
            },
            current,
        };
        let job = Job {
            begun: !(stays || put_back),
            changes,
            laid_out_for: if lays_out { placement } else { laid_out_for },
            fallback,
            ..self.start_writing(id, commission)
        };
        self.documents.insert(
            id.clone(),
            Document {
                asked,
                laid_out_for,
                too_long_to_fit,
                state: State::Writing(job),
            },
        );
    }

    /// Starts a writer on a surface's document. The job it gives is one that writes from a
    /// brief alone, has put nothing on screen and has nothing to go back to.
    fn start_writing(&mut self, id: &SurfaceId, commission: Commission) -> Job {
        let serial = self.next_serial;
        self.next_serial += 1;
        let laid_out_for = commission.placement;
        let task = self.writing.spawn(self.writer.clone().write(
            commission,
            id.clone(),
            serial,
            self.chunk_sender.clone(),
        ));
        Job {
            serial,
            task,
            begun: false,
            changes: None,
            laid_out_for,
            fallback: Fallback::default(),
        }
    }

    /// Puts the next piece of a document on screen, unless its writing was called off.
    fn show(&mut self, chunk: Chunk) {
        let Chunk {
            surface,
            serial,
            html,
        } = chunk;
        let Some(Document {
            state: State::Writing(job),
            ..
        }) = self.documents.get_mut(&surface)
        else {
            return;
        };
        if job.serial != serial {
            return;
        }
        let op = if job.begun {
            Op::AppendHtml {
                id: surface.clone(),
                chunk: html,
            }
        } else {
            job.begun = true;
            if let Some(Content::Web {
                html,
                streaming: false,
            }) = self.scene.surface(&surface).map(|shown| &shown.content)
            {
                job.fallback.html = Some(html.clone());
            }
            Op::SetContent {
                id: surface.clone(),
                content: unfinished(&html),
            }
        };
        if let Err(error) = self.apply(vec![op]) {
            let outcome = Outcome::Failed {
                failure: Failure::Other,
                raw: error.to_string(),
            };
            self.conclude(&surface, outcome);
        }
    }

    fn on_written(&mut self, ended: Result<(Id, Outcome), JoinError>) {
        let (task, outcome) = match ended {
            Ok(ended) => ended,
            // Called off by this runtime, which has already dealt with its surface.
            Err(error) if error.is_cancelled() => return,
            Err(error) => (
                error.id(),
                Outcome::Failed {
                    failure: Failure::Other,
                    raw: format!("the writer stopped unexpectedly: {error}"),
                },
            ),
        };
        // The task is over, so every piece it sent is waiting here, and belongs on screen
        // before its ending is acted on.
        while let Ok(chunk) = self.chunks.try_recv() {
            self.show(chunk);
        }
        let surface = self.documents.iter().find_map(|(id, document)| {
            matches!(&document.state, State::Writing(job) if job.task.id() == task)
                .then(|| id.clone())
        });
        if let Some(surface) = surface {
            self.conclude(&surface, outcome);
        }
    }

    /// Settles a surface whose writing has ended, and tells the front model how.
    fn conclude(&mut self, surface: &SurfaceId, outcome: Outcome) {
        let Some(mut job) = self.take_job(surface) else {
            return;
        };
        job.task.abort();

        let changes = job.changes.take();
        let only_refit = changes.as_ref().is_some_and(Changes::only_refit);
        let cut_off = matches!(outcome, Outcome::CutOff);
        let failure = match outcome {
            Outcome::Failed { failure, raw } => Some((failure, raw)),
            Outcome::Finished | Outcome::CutOff if !job.begun => Some((
                Failure::Empty,
                "the writer ended without a piece of the document".to_owned(),
            )),
            // A job that changes a complete document writes all of it again. One that stops
            // short would put a part of the document in the place of the whole one.
            Outcome::CutOff if changes.is_some() => Some((
                Failure::CutOff,
                "the writer ran into its output limit while writing the document again".to_owned(),
            )),
            Outcome::Finished | Outcome::CutOff => self
                .apply(vec![Op::FinishHtml {
                    id: surface.clone(),
                }])
                .err()
                .map(|error| (Failure::Other, error.to_string())),
        };
        let notice = match failure {
            None => {
                if let Some(document) = self.documents.get_mut(surface) {
                    document.laid_out_for = job.laid_out_for;
                    document.too_long_to_fit = false;
                }
                if cut_off {
                    format!(
                        "The document for surface `{surface}` ran into the length limit and was \
                         cut off. What was written is on screen, but its end is missing. If \
                         that matters, revise it with a brief that asks for less."
                    )
                } else if only_refit {
                    // Nobody asked for a fitting and nothing in its document is new, so it
                    // is not worth a turn of the front model's. Whatever that is told of the
                    // screen from now on shows the document as complete.
                    return;
                } else {
                    format!("The document for surface `{surface}` is finished and on screen.")
                }
            }
            Some((failure, raw)) => {
                // The front model is told the kind of failure in a fixed phrase, which it may
                // say aloud. What the provider said is for whoever runs the system.
                (self.tell.0)(Trouble::WritingFailed {
                    surface: surface.clone(),
                    detail: raw,
                });
                if self.take_back(surface, job) {
                    if only_refit
                        && failure == Failure::CutOff
                        && let Some(document) = self.documents.get_mut(surface)
                    {
                        document.too_long_to_fit = true;
                    }
                    self.restored(surface, failure, changes.as_ref())
                } else {
                    let revise = tools::REVISE_SURFACE;
                    let again = if failure == Failure::CutOff {
                        format!("{} Otherwise close the surface.", ask_for_less())
                    } else {
                        format!("You can try again with {revise}, or close the surface.")
                    };
                    format!(
                        "Writing the document for surface `{surface}` failed: {}. The surface \
                         now shows only a short note saying that it could not be written. Tell \
                         the person that it did not work. {again}",
                        failure.phrase(),
                    )
                }
            }
        };
        self.captions.new_subject();
        self.waiting.push_back(Input::Notice(notice));
    }

    /// Sees to a surface that a failed job has left with the complete document it had before,
    /// and gives what the front model is told. `changes` is what that job was to change in the
    /// document, and `None` when it was to replace it.
    ///
    /// Whether the document suits the surface is judged now, from the shape it is laid out for
    /// and the place the surface has, and not from what the job was started to do: a
    /// replacement is never started to fit, and puts back a document that may not. Such a
    /// document is fitted at once, as one is after an arrangement, rather than left for the
    /// front model to ask for, which would leave the screen wrong for as long as that took.
    /// Only a job that was not itself to fit is followed by a fitting, and a fitting is a job
    /// that was, so a writer that keeps failing is asked once more and no further. One whose
    /// request was refused is not asked even that: a bad key or a spend limit would have the
    /// fitting refused too.
    fn restored(
        &mut self,
        surface: &SurfaceId,
        failure: Failure,
        changes: Option<&Changes>,
    ) -> String {
        let refit = changes.is_some_and(|changes| changes.refit);
        let only_refit = changes.is_some_and(Changes::only_refit);
        let suits = match (self.scene.surface(surface), self.documents.get(surface)) {
            (Some(shown), Some(document)) => document.suits(&shown.placement),
            _ => true,
        };
        let fitting =
            !suits && !refit && failure != Failure::Refused && self.fit(surface) == Fit::Started;
        let reason = failure.phrase();
        let revise = tools::REVISE_SURFACE;
        let (happened, tell, again) = if only_refit {
            (
                format!(
                    "Fitting the document for surface `{surface}` to the surface's new shape \
                     failed: {reason}. The surface still shows the document it had before, laid \
                     out for the old shape, so it may not sit well in the new one. The fitting \
                     was not something the person asked for."
                ),
                "Tell the person in a few words that it may not fit its new place well yet.",
                format!(
                    "Offer to try again, which you do with {revise} in mode \"amend\", asking \
                     for the same content laid out to fit."
                ),
            )
        } else if fitting {
            (
                format!(
                    "Revising surface `{surface}` failed: {reason}. The surface still shows the \
                     document it had before. That document is laid out for a shape the surface \
                     no longer has, so it is being written again to fit, with the same content. \
                     That happens by itself: do not wait for it, and no notice follows unless \
                     it fails."
                ),
                "Tell the person that the change did not happen.",
                format!("You can try again with {revise}."),
            )
        } else if suits {
            (
                format!(
                    "Revising surface `{surface}` failed: {reason}. The surface still shows the \
                     document it had before."
                ),
                "Tell the person that the change did not happen.",
                format!("You can try again with {revise}."),
            )
        } else if !refit {
            (
                format!(
                    "Revising surface `{surface}` failed: {reason}. The surface still shows the \
                     document it had before. That document is laid out for a shape the surface \
                     no longer has and is not being written again to fit, so it may not sit well \
                     there."
                ),
                "Tell the person that the change did not happen and that the document may not \
                 fit its place well.",
                format!(
                    "You can try again with {revise} in mode \"replace\", which has the new \
                     document laid out for the shape the surface has now."
                ),
            )
        } else {
            (
                format!(
                    "Revising surface `{surface}` failed: {reason}. The surface still shows the \
                     document it had before. That document was also to be laid out again for \
                     the surface's new shape, and this failed with the change, so it may not \
                     sit well there."
                ),
                "Tell the person that the change did not happen and that the document may not \
                 fit its place well yet.",
                format!(
                    "You can try again with {revise}, which lays the document out to fit as well."
                ),
            )
        };
        let again = match (failure, changes) {
            (Failure::CutOff, Some(_)) => format!(
                "Do not ask for the same again with mode \"amend\": that writes the whole \
                 document again, and would most likely run into the same limit. What would help \
                 is to replace it with a shorter one, which you do with {revise} in mode \
                 \"replace\" and a brief that asks for less. Otherwise leave it as it is."
            ),
            (Failure::CutOff, None) => ask_for_less(),
            _ => again,
        };
        format!("{happened} {tell} {again}")
    }

    /// Calls off the job that is writing a surface's document and leaves the surface with the
    /// complete document it had, as if the job had never been started. No one is told.
    fn call_off(&mut self, surface: &SurfaceId) {
        if let Some(job) = self.take_job(surface) {
            job.task.abort();
            self.take_back(surface, job);
        }
    }

    /// Takes the job of a document that is being written, which leaves the document complete.
    /// A document in any other state is left as it is.
    fn take_job(&mut self, surface: &SurfaceId) -> Option<Job> {
        let document = self.documents.get_mut(surface)?;
        match mem::replace(&mut document.state, State::Complete) {
            State::Writing(job) => Some(job),
            settled => {
                document.state = settled;
                None
            }
        }
    }

    /// Takes the unfinished document of a job that failed or was called off from the screen,
    /// and with it what the job was asked for. Returns whether the surface shows the complete
    /// document it had before, rather than the failure note.
    fn take_back(&mut self, surface: &SurfaceId, job: Job) -> bool {
        let Fallback { html, asked } = job.fallback;
        let restored = !job.begun || html.is_some();
        if job.begun {
            // This fails only for a surface that is no longer on screen, and then no document
            // of its is left open either.
            let _ = self.apply(vec![Op::SetContent {
                id: surface.clone(),
                content: Content::Web {
                    html: html.unwrap_or_else(|| FAILURE_NOTE.to_owned()),
                    streaming: false,
                },
            }]);
        }
        if let Some(document) = self.documents.get_mut(surface) {
            if !restored {
                document.state = State::Failed;
            } else if let Some(asked) = asked {
                document.asked = asked;
            }
        }
        restored
    }

    /// Stops every writer and leaves no document open, for when the runtime itself stops.
    fn abandon_writing(&mut self) {
        self.writing.abort_all();
        let unfinished: Vec<SurfaceId> = self
            .documents
            .iter()
            .filter(|(_, document)| matches!(document.state, State::Writing(_)))
            .map(|(id, _)| id.clone())
            .collect();
        for surface in unfinished {
            if let Some(job) = self.take_job(&surface) {
                self.take_back(&surface, job);
            }
        }
    }

    /// The one place the scene changes: applies `ops` as a patch against the current revision
    /// and tells the shell.
    fn apply(&mut self, ops: Vec<Op>) -> Result<(), PatchError> {
        let patch = Patch {
            base: self.scene.revision(),
            ops,
        };
        self.scene.apply(&patch)?;
        self.shell.applied(&patch.ops, &self.scene);
        Ok(())
    }

    /// The screen as the front model is told about it.
    fn screen(&self) -> Value {
        let surfaces: Vec<Value> = self
            .scene
            .surfaces()
            .iter()
            .map(|surface| {
                let state = self.documents.get(&surface.id);
                let document = match state.map(|document| &document.state) {
                    Some(State::Writing(_)) => "writing",
                    Some(State::Failed) => "failed",
                    Some(State::Complete) | None => "complete",
                };
                json!({
                    "id": surface.id,
                    "title": surface.title,
                    "placement": surface.placement,
                    "document": document,
                })
            })
            .collect();
        json!({ "back_to_front": surfaces })
    }

    /// Why an arrangement was refused, with what the model needs to put it right.
    fn explain(&self, error: &PatchError) -> String {
        match error {
            PatchError::Op {
                index,
                error: OpError::UnknownSurface(id),
            } => format!("ops[{index}]: {} Nothing was changed.", self.unknown(id)),
            PatchError::Op { index, error } => {
                format!("ops[{index}]: {error}. Nothing was changed.")
            }
            other => format!("{other}. Nothing was changed."),
        }
    }

    fn unknown(&self, id: &SurfaceId) -> String {
        let ids: Vec<String> = self
            .scene
            .surfaces()
            .iter()
            .map(|surface| format!("`{}`", surface.id))
            .collect();
        if ids.is_empty() {
            format!("id: there is no surface with id `{id}`. The screen is empty.")
        } else {
            format!(
                "id: there is no surface with id `{id}`. On screen: {}.",
                ids.join(", ")
            )
        }
    }
}

/// What the front model can do about a document whose writer spent the whole output limit
/// before it had written any of it.
fn ask_for_less() -> String {
    format!(
        "Do not ask for the same again: it would most likely run into the same limit. What would \
         help is {} in mode \"replace\" with a brief that asks for less.",
        tools::REVISE_SURFACE
    )
}

/// How long changes are together, in characters, as the front model wrote them.
fn chars_of<'a>(changes: impl IntoIterator<Item = &'a Change>) -> usize {
    changes
        .into_iter()
        .map(|change| change.brief.chars().count())
        .sum()
}

/// How wide and how tall a surface is, in whole percents of the screen: as finely as a writer
/// is told them, and exact for the round numbers a model places surfaces by.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Size {
    width: f64,
    height: f64,
}

impl Size {
    fn of(placement: &Placement) -> Self {
        match placement {
            Placement::Fullscreen => Self {
                width: 100.0,
                height: 100.0,
            },
            Placement::Region(region) => Self {
                width: percent(region.w()),
                height: percent(region.h()),
            },
        }
    }

    /// Whether a document laid out for this size still suits a surface of size `now`: neither
    /// side differs by [`MIN_REFIT_PERCENT`] of the longer of its two lengths or more.
    fn suits(self, now: Self) -> bool {
        let differs = |was: f64, is: f64| {
            let (shorter, longer) = if was < is { (was, is) } else { (is, was) };
            (longer - shorter) * 100.0 >= longer * f64::from(MIN_REFIT_PERCENT)
        };
        !differs(self.width, now.width) && !differs(self.height, now.height)
    }
}

/// A document that is still being written, as far as it has come.
fn unfinished(html: &str) -> Content {
    Content::Web {
        html: html.to_owned(),
        streaming: true,
    }
}

#[cfg(test)]
mod tests {
    use tabula_scene::Region;

    use super::*;

    fn change(brief: impl Into<String>) -> Change {
        Change {
            brief: brief.into(),
            about: None,
        }
    }

    fn sized(w: f64, h: f64) -> Size {
        Size::of(&Placement::Region(Region::new(0.0, 0.0, w, h).unwrap()))
    }

    #[test]
    fn a_document_suits_its_surface_until_a_side_is_a_fifth_off() {
        let full = Size::of(&Placement::Fullscreen);

        assert_eq!(full, sized(1.0, 1.0));
        assert!(full.suits(sized(0.81, 1.0)) && full.suits(sized(1.0, 0.81)));
        assert!(!full.suits(sized(0.8, 1.0)) && !full.suits(sized(1.0, 0.8)));
        // It is the same whichever of the two the document was laid out for.
        assert!(sized(0.81, 1.0).suits(full) && !sized(0.8, 1.0).suits(full));
        assert!(sized(0.5, 1.0).suits(sized(0.6, 1.0)) && sized(0.6, 1.0).suits(sized(0.5, 1.0)));
        assert!(!sized(0.75, 0.5).suits(sized(0.6, 0.5)));
        assert!(!sized(0.5, 0.5).suits(sized(0.5, 0.4)));
        assert!(!sized(0.1, 0.1).suits(sized(0.12, 0.13)));

        let elsewhere = Placement::Region(Region::new(0.5, 0.25, 0.5, 0.5).unwrap());
        assert_eq!(sized(0.5, 0.5), Size::of(&elsewhere));
    }

    #[test]
    fn the_front_model_is_told_the_shares_at_which_a_document_stops_suiting_its_surface() {
        let arrange = tools::tools()
            .into_iter()
            .find(|tool| tool.name == tools::ARRANGE)
            .unwrap();
        assert!(
            arrange
                .description
                .contains("at 80% or less, or at 125% or more, of the width or height"),
            "{}",
            arrange.description
        );

        // Four fifths of a length, and five fourths of it, are where it stops. A fifth wider
        // than half the screen is neither.
        assert!(!sized(1.0, 1.0).suits(sized(0.8, 1.0)) && sized(1.0, 1.0).suits(sized(0.81, 1.0)));
        assert!(!sized(0.4, 1.0).suits(sized(0.5, 1.0)) && sized(0.4, 1.0).suits(sized(0.49, 1.0)));
        assert!(sized(0.5, 1.0).suits(sized(0.6, 1.0)));
    }

    #[test]
    fn a_refit_is_told_once_and_after_what_was_asked_for() {
        let mut changes = Changes {
            asked: vec![change("Make the heading green.")],
            refit: true,
        };

        assert!(!changes.only_refit());
        assert_eq!(
            changes.brief(),
            format!("Make the heading green.{AFTERWARDS}{REFIT}")
        );
        changes.asked.clear();
        assert!(changes.only_refit());
        assert_eq!(changes.brief(), REFIT);
        assert!(!Changes::default().only_refit());
    }

    #[test]
    fn what_was_asked_for_is_the_brief_and_then_every_change_in_order() {
        let mut asked = Asked::new("Five steps for a pot of tea.".to_owned());
        asked.amend(change("Make the heading green."));
        asked.amend(change("Add a sixth step."));

        assert_eq!(
            asked.brief(),
            "Five steps for a pot of tea.\n\n\
             A change asked for afterwards: Make the heading green.\n\n\
             A change asked for afterwards: Add a sixth step."
        );
    }

    #[test]
    fn the_oldest_changes_are_forgotten_once_they_outgrow_what_is_kept() {
        let mut asked = Asked::new("Five steps for a pot of tea.".to_owned());
        for number in 0..100 {
            asked.amend(change(format!(
                "Change {number}: {}",
                "x".repeat(MAX_BRIEF_CHARS - 20)
            )));
        }

        let brief = asked.brief();
        assert!(
            brief.chars().count() <= 3 * MAX_BRIEF_CHARS + 2 * AFTERWARDS.len(),
            "{} characters are kept",
            brief.chars().count()
        );
        assert!(brief.starts_with("Five steps for a pot of tea."));
        assert!(brief.contains("Change 98:") && brief.contains("Change 99:"));
        assert!(!brief.contains("Change 97:"));
    }
}
