use std::borrow::Cow;
use std::collections::hash_map::RandomState;
use std::fmt;
use std::hash::{BuildHasher, Hasher};
use std::sync::{Mutex, MutexGuard, PoisonError};

use axum::extract::ws::Utf8Bytes;
use tabula_live::Speaker;
use tabula_scene::{Op, Region, Revision, Scene, SurfaceId};
use tokio::sync::broadcast;

use crate::protocol::{Caption, ServerMessage};

/// How many frames a connection may fall behind before it is started again from a full scene.
const LIVE_CAPACITY: usize = 1024;

/// The backlog is folded into a fresh snapshot once it outweighs the snapshot, but never while
/// it is smaller than this, so a small scene is not serialised again for every op.
const MIN_BACKLOG_BYTES: usize = 64 * 1024;

/// A run of revisions that follow from one another by the ops pages were sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Epoch {
    /// Tells this server's epochs from those of any other, such as the one it was restarted
    /// from.
    server: u64,
    /// Counts the scenes that did not follow from the one before.
    run: u64,
}

impl fmt::Display for Epoch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:016x}-{}", self.server, self.run)
    }
}

/// What pages are sent, already encoded: a snapshot of the scene, the ops applied since it was
/// taken, what stands beside the scene until it is changed, and the live stream.
///
/// The scene is serialised only when a snapshot is taken, never per patch, so streaming a
/// document in small chunks costs each chunk its own size.
pub(crate) struct Feed {
    state: Mutex<State>,
    live: broadcast::Sender<Utf8Bytes>,
}

struct State {
    epoch: Epoch,
    revision: Revision,
    snapshot: Utf8Bytes,
    backlog: Vec<Utf8Bytes>,
    backlog_bytes: usize,
    /// The last `standing` message, once there has been one.
    standing: Option<Utf8Bytes>,
    /// The `text_mode_ended` message, once text mode has ended.
    text_mode_ended: Option<Utf8Bytes>,
}

/// Everything a page needs to reach the current scene and what stands beside it, then stay
/// on them.
pub(crate) struct Subscription {
    pub(crate) catch_up: Vec<Utf8Bytes>,
    pub(crate) live: broadcast::Receiver<Utf8Bytes>,
}

impl Feed {
    pub(crate) fn new() -> Self {
        let scene = Scene::default();
        // The standard library seeds every `RandomState` from the system's randomness, which
        // is all an epoch needs: to differ from the last server's, not to be kept secret.
        let epoch = Epoch {
            server: RandomState::new().build_hasher().finish(),
            run: 0,
        };
        Self {
            state: Mutex::new(State {
                epoch,
                revision: scene.revision(),
                snapshot: encode_scene(epoch, &scene),
                backlog: Vec::new(),
                backlog_bytes: 0,
                standing: None,
                text_mode_ended: None,
            }),
            live: broadcast::Sender::new(LIVE_CAPACITY),
        }
    }

    pub(crate) fn epoch(&self) -> Epoch {
        self.lock().epoch
    }

    /// Gives the epoch the scene is in.
    pub(crate) fn applied(&self, ops: &[Op], scene: &Scene) -> Epoch {
        let mut state = self.lock();
        let revision = scene.revision();
        if state.revision.0.checked_add(1) != Some(revision.0) {
            return self.replace(&mut state, scene);
        }

        let frame = encode(&ServerMessage::Ops {
            revision,
            ops: Cow::Borrowed(ops),
        });
        state.revision = revision;
        state.backlog_bytes += frame.len();
        state.backlog.push(frame.clone());
        if state.backlog_bytes > state.snapshot.len().max(MIN_BACKLOG_BYTES) {
            state.snapshot = encode_scene(state.epoch, scene);
            state.backlog.clear();
            state.backlog_bytes = 0;
        }
        self.broadcast(frame);
        state.epoch
    }

    /// Gives the epoch that starts with the scene.
    pub(crate) fn set_scene(&self, scene: &Scene) -> Epoch {
        self.replace(&mut self.lock(), scene)
    }

    pub(crate) fn caption(&self, caption: Caption) {
        self.broadcast(encode(&ServerMessage::Caption(caption)));
    }

    pub(crate) fn highlight(&self, by: Speaker, surface: SurfaceId, bounds: Region) {
        self.broadcast(encode(&ServerMessage::Highlight {
            by,
            surface,
            bounds,
        }));
    }

    /// Replaces the standing message on every page, and for pages that connect later.
    pub(crate) fn standing(&self, text: Option<String>) {
        let frame = encode(&ServerMessage::Standing { text });
        let mut state = self.lock();
        state.standing = Some(frame.clone());
        self.broadcast(frame);
    }

    /// Tells every page that text mode has ended. A page that connects later is told in its
    /// greeting, and one that is started again from a scene is told here.
    pub(crate) fn text_mode_ended(&self) {
        let frame = encode(&ServerMessage::TextModeEnded {});
        let mut state = self.lock();
        state.text_mode_ended = Some(frame.clone());
        self.broadcast(frame);
    }

    // Subscribing and publishing both hold the lock, so a subscriber's catch-up ends exactly
    // where its live stream begins.
    pub(crate) fn subscribe(&self) -> Subscription {
        let state = self.lock();
        let mut catch_up = Vec::with_capacity(3 + state.backlog.len());
        catch_up.push(state.snapshot.clone());
        catch_up.extend(state.backlog.iter().cloned());
        // A page that fell behind may have missed either of these, so it is sent them again.
        catch_up.extend(state.standing.clone());
        catch_up.extend(state.text_mode_ended.clone());
        Subscription {
            catch_up,
            live: self.live.subscribe(),
        }
    }

    /// Starts a new epoch at `scene`, which every page takes whole whatever it held.
    fn replace(&self, state: &mut State, scene: &Scene) -> Epoch {
        state.epoch.run += 1;
        state.revision = scene.revision();
        state.snapshot = encode_scene(state.epoch, scene);
        state.backlog.clear();
        state.backlog_bytes = 0;
        self.broadcast(state.snapshot.clone());
        state.epoch
    }

    fn broadcast(&self, frame: Utf8Bytes) {
        // An error only says that no page is connected.
        let _ = self.live.send(frame);
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

pub(crate) fn encode(message: &ServerMessage<'_>) -> Utf8Bytes {
    serde_json::to_string(message)
        .expect("a server message has only string keys and serialises without failing")
        .into()
}

fn encode_scene(epoch: Epoch, scene: &Scene) -> Utf8Bytes {
    encode(&ServerMessage::Scene {
        epoch: Cow::Owned(epoch.to_string()),
        scene: Cow::Borrowed(scene),
    })
}
