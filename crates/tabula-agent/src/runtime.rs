use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::future;

use serde_json::{Value, json};
use tabula_live::{Event, Input, LiveError, Session};
use tabula_scene::{Content, Op, OpError, Patch, PatchError, Scene, Surface, SurfaceId};
use tabula_shell::ShellHandle;
use tokio::sync::mpsc;
use tokio::task::{AbortHandle, Id, JoinError, JoinSet};

use crate::captions::Captions;
use crate::tools::{self, Command, MAX_BRIEF_CHARS, MAX_LOOK_CHARS, MAX_SURFACES, Mode};
use crate::with_causes;
use crate::writer::{Chunk, Commission, Failure, Outcome, Writer};

/// How many inputs may wait for the session before typed lines are left with the shell, which
/// then keeps the page that sent them waiting.
const MAX_WAITING_INPUTS: usize = 64;

/// Pieces of documents that have been written and not yet put on screen. A writer that gets
/// ahead of the screen waits for room here, and reads no more of its response until it has it.
const CHUNK_CAPACITY: usize = 32;

/// The most that the changes to one document may come to, in characters: two of the longest a
/// call can ask for. It bounds both the changes kept for a document and the changes one
/// writer is asked to make to it.
const MAX_KEPT_CHANGE_CHARS: usize = 2 * MAX_BRIEF_CHARS;

/// What joins a change to what was asked for before it.
const AFTERWARDS: &str = "\n\nA change asked for afterwards: ";

/// What a surface shows when its first document could not be written.
const FAILURE_NOTE: &str = "<!doctype html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n\
    <title>Not written</title>\n<style>\n  html, body { height: 100%; margin: 0; }\n  \
    body { display: grid; place-content: center; background: #0b0c0f; color: #9aa3ad; \
    font: 500 4.5vmin/1.3 system-ui, sans-serif; text-align: center; }\n</style>\n</head>\n\
    <body>\n<p>This could not be written.</p>\n</body>\n</html>\n";

/// What the person is told when the session with the front model fails.
const SESSION_LOST: &str =
    "I can't reach the model I think with, so I can't answer. Start me again once that is fixed.";

#[derive(Debug, thiserror::Error)]
pub enum RuntimeError {
    #[error("the session with the front model failed")]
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
    /// The session with the front model failed, which ends the runtime. `detail` is the
    /// failure with everything that led to it. [`Runtime::run`] returns the failure as well,
    /// but someone who waits to stop the system only learns of it here.
    SessionFailed { detail: String },
}

impl fmt::Display for Trouble {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::WritingFailed { surface, detail } => write!(
                f,
                "writing the document of surface `{surface}` failed: {detail}"
            ),
            Self::SessionFailed { detail } => f.write_str(detail),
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
/// A document that fails never stays open. One that was to replace a complete document leaves
/// that document on screen, or puts it back if the new one had started to arrive. One that
/// was a surface's first becomes a short note saying that it could not be written.
///
/// A writer is told the shape of the screen as a page last reported it to the shell, and a
/// screen of 16:9 until one has.
///
/// Every patch is written against the scene's current revision and applied by the one task
/// that runs [`Runtime::run`], so none is ever stale.
#[derive(Debug)]
pub struct Runtime {
    scene: Scene,
    shell: ShellHandle,
    inputs: mpsc::Sender<Input>,
    events: mpsc::Receiver<Result<Event, LiveError>>,
    lines: mpsc::Receiver<String>,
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
    state: State,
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
    changes: VecDeque<String>,
}

impl Asked {
    fn new(brief: String) -> Self {
        Self {
            brief,
            changes: VecDeque::new(),
        }
    }

    fn amend(&mut self, change: String) {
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
                brief + AFTERWARDS + change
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
    /// started, oldest first. `None` when it writes its document from a brief alone.
    changes: Option<Vec<String>>,
    fallback: Fallback,
}

/// A revision that changes a surface's complete document and keeps the rest of it.
struct Amendment {
    whole: String,
    /// What to change, oldest first: what a job that is called off was still to change, and
    /// then what is asked for now.
    changes: Vec<String>,
    /// Whether that job had taken the complete document off the screen, where it goes back
    /// until the new one starts to arrive.
    put_back: bool,
}

/// What a surface goes back to when the writing of its new document fails.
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
    /// `lines` the typed lines of the shell that `shell` belongs to.
    pub fn new(
        session: Session,
        shell: ShellHandle,
        lines: mpsc::Receiver<String>,
        writer: Writer,
    ) -> Self {
        let (chunk_sender, chunks) = mpsc::channel(CHUNK_CAPACITY);
        Self {
            scene: Scene::default(),
            shell,
            inputs: session.inputs,
            events: session.events,
            lines,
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

    /// Runs until the shell stops sending lines or the session ends. A session that failed is
    /// an error. Before this returns, the person is told in a message that stands on every
    /// page until the shell stops, and that a page opened later is shown too. However it ends,
    /// no document is left open: a surface whose document was still being written goes back
    /// to the document it had, or shows the note that it could not be written.
    ///
    /// The runtime takes the typed lines with it when it ends, which makes the shell take the
    /// input off every page: a line typed after that would reach no one.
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
                line = self.lines.recv(), if self.waiting.len() < MAX_WAITING_INPUTS => {
                    match line {
                        Some(line) => self.waiting.push_back(Input::Text(line)),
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
            let error = RuntimeError::Session(error);
            self.shell.standing(Some(SESSION_LOST.to_owned()));
            (self.tell.0)(Trouble::SessionFailed {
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
                    changes: None,
                    fallback: Fallback::default(),
                    ..self.start_writing(&id, commission)
                };
                self.documents.insert(
                    id.clone(),
                    Document {
                        asked: Asked::new(brief),
                        state: State::Writing(job),
                    },
                );
                Ok(json!({ "status": "writing", "id": id, "screen": self.screen() }))
            }
            Command::Revise { id, mode, brief } => {
                self.revise(&id, mode, brief)?;
                Ok(json!({ "status": "writing", "id": id, "screen": self.screen() }))
            }
            Command::Arrange { ops } => {
                let closed: Vec<SurfaceId> = ops
                    .iter()
                    .filter_map(|op| match op {
                        Op::Close { id } => Some(id.clone()),
                        _ => None,
                    })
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
                Ok(json!({ "status": "done", "screen": self.screen() }))
            }
            Command::Look { id: None } => Ok(json!({ "screen": self.screen() })),
            Command::Look { id: Some(id) } => {
                let (_, html) = self.shown(&id)?;
                let shown: String = html.chars().take(MAX_LOOK_CHARS).collect();
                let truncated = shown.len() < html.len();
                Ok(json!({
                    "screen": self.screen(),
                    "document": { "id": id, "html": shown, "truncated": truncated },
                }))
            }
        }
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

    fn revise(&mut self, id: &SurfaceId, mode: Mode, brief: String) -> Result<(), String> {
        let (surface, html) = self.shown(id)?;
        let title = surface.title.clone();
        let placement = surface.placement;

        let document = self.documents.get(id);
        let state = document.map(|document| &document.state);
        // An amendment is made to the surface's complete document, along with the changes that
        // a job called off now was still to make to it. That document is on screen, or an
        // amendment that had begun to arrive took it off, and then it goes back there.
        let whole = match (mode, state) {
            (Mode::Replace, _) | (Mode::Amend, Some(State::Failed)) => None,
            (Mode::Amend, Some(State::Complete) | None) => Some((html, &[][..], false)),
            (Mode::Amend, Some(State::Writing(job))) => match job {
                Job {
                    begun: false,
                    changes: Some(waiting),
                    ..
                } => Some((html, &waiting[..], false)),
                Job {
                    begun: true,
                    changes: Some(begun),
                    fallback:
                        Fallback {
                            html: Some(put_aside),
                            ..
                        },
                    ..
                } => Some((put_aside.as_str(), &begun[..], true)),
                // It writes from a brief alone, so there is nothing whole that it changes.
                _ => None,
            },
        };
        let amendment = match whole {
            Some((whole, earlier, put_back)) => {
                let mut changes = earlier.to_vec();
                changes.push(brief.clone());
                let length = chars_of(&changes);
                if length > MAX_KEPT_CHANGE_CHARS {
                    return Err(format!(
                        "brief: with this one, the changes waiting to be made to surface `{id}` \
                         come to {length} characters, and the most is {MAX_KEPT_CHANGE_CHARS}. \
                         Nothing was changed. Wait for the notice that its document is \
                         finished and ask for this change then, or use mode \"replace\" with a \
                         brief that says everything the document should show."
                    ));
                }
                Some(Amendment {
                    whole: whole.to_owned(),
                    changes,
                    put_back,
                })
            }
            None => None,
        };
        // Without a complete document, an amendment is written from everything that was asked
        // for so far, and none of that may go missing.
        if let (Mode::Amend, None, Some(document)) = (mode, &amendment, document) {
            let length = document.asked.chars_of_changes() + brief.chars().count();
            if length > MAX_KEPT_CHANGE_CHARS {
                return Err(format!(
                    "brief: surface `{id}` has no finished document to make a change to, so it \
                     would be written again from its brief and every change asked for since. \
                     With this one those changes come to {length} characters, and the most is \
                     {MAX_KEPT_CHANGE_CHARS}. Nothing was changed. Use mode \"replace\" with a \
                     brief that says everything the document should show."
                ));
            }
        }

        // A complete document stays on screen until the new one starts to arrive. A failure
        // note or a half-written document is cleared now, for the new one to fill.
        let stays = match state {
            Some(State::Complete) | None => true,
            Some(State::Writing(job)) => !job.begun,
            Some(State::Failed) => false,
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
            self.apply(vec![Op::SetContent {
                id: id.clone(),
                content,
            }])
            .map_err(|error| error.to_string())?;
        }

        let (earlier, state) = match self.documents.remove(id) {
            Some(document) => (Some(document.asked), document.state),
            None => (None, State::Complete),
        };
        let fallback = match state {
            State::Complete => Fallback {
                html: None,
                asked: earlier.clone(),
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
        let asked = match (mode, earlier) {
            (Mode::Amend, Some(mut asked)) => {
                asked.amend(brief);
                asked
            }
            (Mode::Amend, None) | (Mode::Replace, _) => Asked::new(brief),
        };

        let (current, changes) = match amendment {
            Some(amendment) => (Some(amendment.whole), Some(amendment.changes)),
            None => (None, None),
        };
        let commission = Commission {
            title,
            placement,
            stage: self.shell.stage_size(),
            // The writer of an amendment is given the document, so the changes are all it
            // needs.
            brief: match &changes {
                Some(changes) => changes.join(AFTERWARDS),
                None => asked.brief(),
            },
            current,
        };
        let job = Job {
            begun: !(stays || put_back),
            changes,
            fallback,
            ..self.start_writing(id, commission)
        };
        self.documents.insert(
            id.clone(),
            Document {
                asked,
                state: State::Writing(job),
            },
        );
        Ok(())
    }

    /// Starts a writer on a surface's document. The job it gives is one that has put nothing
    /// on screen and has nothing to go back to.
    fn start_writing(&mut self, id: &SurfaceId, commission: Commission) -> Job {
        let serial = self.next_serial;
        self.next_serial += 1;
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
        let Some(job) = self.take_job(surface) else {
            return;
        };
        job.task.abort();

        let cut_off = matches!(outcome, Outcome::CutOff);
        let failure = match outcome {
            Outcome::Failed { failure, raw } => Some((failure, raw)),
            Outcome::Finished | Outcome::CutOff if !job.begun => Some((
                Failure::Empty,
                "the writer ended without a piece of the document".to_owned(),
            )),
            Outcome::Finished | Outcome::CutOff => self
                .apply(vec![Op::FinishHtml {
                    id: surface.clone(),
                }])
                .err()
                .map(|error| (Failure::Other, error.to_string())),
        };
        let notice = match failure {
            None if cut_off => format!(
                "The document for surface `{surface}` ran into the length limit and was cut \
                 off. What was written is on screen, but its end is missing. If that matters, \
                 revise it with a brief that asks for less."
            ),
            None => format!("The document for surface `{surface}` is finished and on screen."),
            Some((failure, raw)) => {
                // The front model is told the kind of failure in a fixed phrase, which it may
                // say aloud. What the provider said is for whoever runs the system.
                (self.tell.0)(Trouble::WritingFailed {
                    surface: surface.clone(),
                    detail: raw,
                });
                let reason = failure.phrase();
                if self.settle_failed(surface, job) {
                    format!(
                        "Revising surface `{surface}` failed: {reason}. The surface still shows \
                         the document it had before. Tell the person that the change did not \
                         happen. You can try again with {}.",
                        tools::REVISE_SURFACE
                    )
                } else {
                    format!(
                        "Writing the document for surface `{surface}` failed: {reason}. The \
                         surface now shows only a short note saying that it could not be \
                         written. Tell the person that it did not work. You can try again with \
                         {}, or close the surface.",
                        tools::REVISE_SURFACE
                    )
                }
            }
        };
        self.captions.new_subject();
        self.waiting.push_back(Input::Notice(notice));
    }

    /// Takes the job of a document that is being written, which leaves the document complete.
    /// A document in any other state is left as it is.
    fn take_job(&mut self, surface: &SurfaceId) -> Option<Job> {
        let Document { asked, state } = self.documents.remove(surface)?;
        let (state, job) = match state {
            State::Writing(job) => (State::Complete, Some(job)),
            settled => (settled, None),
        };
        self.documents
            .insert(surface.clone(), Document { asked, state });
        job
    }

    /// Takes a failed job's unfinished document off the screen. Returns whether the surface
    /// shows the complete document it had before, rather than the failure note.
    fn settle_failed(&mut self, surface: &SurfaceId, job: Job) -> bool {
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
                self.settle_failed(&surface, job);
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

/// How long changes are together, in characters.
fn chars_of<'a>(changes: impl IntoIterator<Item = &'a String>) -> usize {
    changes
        .into_iter()
        .map(|change| change.chars().count())
        .sum()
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
    use super::*;

    #[test]
    fn what_was_asked_for_is_the_brief_and_then_every_change_in_order() {
        let mut asked = Asked::new("Five steps for a pot of tea.".to_owned());
        asked.amend("Make the heading green.".to_owned());
        asked.amend("Add a sixth step.".to_owned());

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
            asked.amend(format!(
                "Change {number}: {}",
                "x".repeat(MAX_BRIEF_CHARS - 20)
            ));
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
