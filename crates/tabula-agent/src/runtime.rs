use std::collections::{HashMap, VecDeque};
use std::mem;

use serde_json::{Value, json};
use tabula_live::{Event, Input, LiveError, Session, Speaker};
use tabula_scene::{Content, Op, OpError, Patch, PatchError, Scene, Surface, SurfaceId};
use tabula_shell::{Caption, ShellHandle};
use tokio::sync::mpsc;
use tokio::task::{AbortHandle, Id, JoinError, JoinSet};

use crate::captions::Captions;
use crate::tools::{self, Command, Mode};
use crate::writer::{Chunk, Commission, Outcome, Writer};

/// As many as a screen read from across a room can hold, and as many documents as are ever
/// written at once.
const MAX_SURFACES: usize = 8;

/// How many inputs may wait for the session before typed lines are left with the shell, which
/// then keeps the page that sent them waiting.
const MAX_WAITING_INPUTS: usize = 64;

/// Pieces of documents that have been written and not yet put on screen. A writer that gets
/// ahead of the screen waits, with its next piece growing meanwhile.
const CHUNK_CAPACITY: usize = 32;

/// The most of a document that `look` gives the front model, in characters.
const MAX_LOOK_CHARS: usize = 24_000;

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
}

#[derive(Debug)]
struct Document {
    /// What the document was asked to be, with every change asked for since.
    brief: String,
    state: State,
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
    fallback: Fallback,
}

/// What a surface goes back to when the writing of its new document fails.
#[derive(Debug, Default)]
struct Fallback {
    /// The complete document that the new one took the place of on screen. `None` while that
    /// document is still on screen, and when there never was one.
    html: Option<String>,
    /// The brief of that document.
    brief: Option<String>,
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
        }
    }

    /// Runs until the shell stops sending lines or the session ends. A session that failed is
    /// an error, and the person is told with a caption before this returns.
    ///
    /// Dropping the future stops the runtime where it stands, and every document that is
    /// being written with it.
    pub async fn run(mut self) -> Result<(), RuntimeError> {
        // A handle of its own, so that room in the session is not borrowed from `self`.
        let inputs = self.inputs.clone();
        let ended = loop {
            tokio::select! {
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
            self.shell.caption(Caption {
                speaker: Speaker::Model,
                text: SESSION_LOST.to_owned(),
                is_final: true,
            });
            RuntimeError::Session(error)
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
                self.commission(&id, brief, commission, true, Fallback::default());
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
                let surface = self.scene.surface(&id).ok_or_else(|| self.unknown(&id))?;
                let document = match &surface.content {
                    Content::Web { html, .. } => {
                        let shown: String = html.chars().take(MAX_LOOK_CHARS).collect();
                        let truncated = shown.len() < html.len();
                        json!({ "id": id, "html": shown, "truncated": truncated })
                    }
                    Content::Client { app_id } => json!({ "id": id, "program": app_id }),
                };
                Ok(json!({ "screen": self.screen(), "document": document }))
            }
        }
    }

    fn revise(&mut self, id: &SurfaceId, mode: Mode, brief: String) -> Result<(), String> {
        let surface = self.scene.surface(id).ok_or_else(|| self.unknown(id))?;
        let Content::Web { html, .. } = &surface.content else {
            return Err(format!(
                "id: surface `{id}` shows a program, not a document, so there is nothing to \
                 write again"
            ));
        };
        let title = surface.title.clone();
        let placement = surface.placement;

        let state = self.documents.get(id).map(|document| &document.state);
        let whole = matches!(state, Some(State::Complete) | None);
        // A complete document stays on screen until the new one starts to arrive. A failure
        // note or a half-written document is cleared now, for the new one to fill.
        let stays_on_screen = whole || matches!(state, Some(State::Writing(job)) if !job.begun);
        // An amendment starts from the document on screen when that is whole, and otherwise
        // from everything that was asked for so far.
        let current = (whole && mode == Mode::Amend).then(|| html.clone());
        if !stays_on_screen {
            self.apply(vec![Op::SetContent {
                id: id.clone(),
                content: unfinished(""),
            }])
            .map_err(|error| error.to_string())?;
        }

        let (brief_so_far, state) = match self.documents.remove(id) {
            Some(document) => (Some(document.brief), document.state),
            None => (None, State::Complete),
        };
        let fallback = match state {
            State::Complete => Fallback {
                html: None,
                brief: brief_so_far.clone(),
            },
            State::Failed => Fallback::default(),
            State::Writing(job) => {
                job.task.abort();
                job.fallback
            }
        };

        let kept_brief = match (mode, brief_so_far) {
            (Mode::Amend, Some(earlier)) => {
                format!("{earlier}\n\nA change asked for afterwards: {brief}")
            }
            (Mode::Amend, None) | (Mode::Replace, _) => brief.clone(),
        };
        let commission = Commission {
            title,
            placement,
            // The writer of an amendment is given the document, so the change is all it needs.
            brief: if current.is_some() {
                brief
            } else {
                kept_brief.clone()
            },
            current,
        };
        self.commission(id, kept_brief, commission, !stays_on_screen, fallback);
        Ok(())
    }

    /// Starts the writing of a surface's document.
    fn commission(
        &mut self,
        id: &SurfaceId,
        brief: String,
        commission: Commission,
        begun: bool,
        fallback: Fallback,
    ) {
        let serial = self.next_serial;
        self.next_serial += 1;
        let task = self.writing.spawn(self.writer.clone().write(
            commission,
            id.clone(),
            serial,
            self.chunk_sender.clone(),
        ));
        self.documents.insert(
            id.clone(),
            Document {
                brief,
                state: State::Writing(Job {
                    serial,
                    task,
                    begun,
                    fallback,
                }),
            },
        );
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
            self.conclude(&surface, Outcome::Failed(error.to_string()));
        }
    }

    fn on_written(&mut self, ended: Result<(Id, Outcome), JoinError>) {
        let (task, outcome) = match ended {
            Ok(ended) => ended,
            // Called off by this runtime, which has already dealt with its surface.
            Err(error) if error.is_cancelled() => return,
            Err(error) => (
                error.id(),
                Outcome::Failed("the writer stopped unexpectedly".to_owned()),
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
        let Some(document) = self.documents.get_mut(surface) else {
            return;
        };
        let State::Writing(job) = mem::replace(&mut document.state, State::Complete) else {
            return;
        };
        job.task.abort();

        let cut_off = matches!(outcome, Outcome::CutOff);
        let failure = match outcome {
            Outcome::Failed(reason) => Some(reason),
            Outcome::Finished | Outcome::CutOff if !job.begun => {
                Some("the writer wrote nothing".to_owned())
            }
            Outcome::Finished | Outcome::CutOff => self
                .apply(vec![Op::FinishHtml {
                    id: surface.clone(),
                }])
                .err()
                .map(|error| error.to_string()),
        };
        let notice = match failure {
            None if cut_off => format!(
                "The document for surface `{surface}` ran into the length limit and was cut \
                 off. What was written is on screen, but its end is missing. If that matters, \
                 revise it with a brief that asks for less."
            ),
            None => format!("The document for surface `{surface}` is finished and on screen."),
            Some(reason) => {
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

    /// Takes a failed job's unfinished document off the screen. Returns whether the surface
    /// shows the complete document it had before, rather than the failure note.
    fn settle_failed(&mut self, surface: &SurfaceId, job: Job) -> bool {
        let Fallback { html, brief } = job.fallback;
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
            } else if let Some(brief) = brief {
                document.brief = brief;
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
            let Some(document) = self.documents.get_mut(&surface) else {
                continue;
            };
            if let State::Writing(job) = mem::replace(&mut document.state, State::Complete) {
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
                let document = match (&surface.content, self.documents.get(&surface.id)) {
                    (Content::Client { .. }, _) => "program",
                    (
                        _,
                        Some(Document {
                            state: State::Writing(_),
                            ..
                        }),
                    ) => "writing",
                    (
                        _,
                        Some(Document {
                            state: State::Failed,
                            ..
                        }),
                    ) => "failed",
                    (Content::Web { .. }, _) => "complete",
                };
                json!({
                    "id": surface.id,
                    "title": surface.title,
                    "placement": surface.placement,
                    "document": document,
                })
            })
            .collect();
        json!({ "back_to_front": surfaces, "focus": self.scene.focus() })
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

/// A document that is still being written, as far as it has come.
fn unfinished(html: &str) -> Content {
    Content::Web {
        html: html.to_owned(),
        streaming: true,
    }
}
