use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::scene::Revision;
use crate::surface::{Content, Placement, Surface, SurfaceId};

/// One change to a scene. Ops in a patch run in order, each seeing the effect of those before it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Op {
    /// Adds a surface on top of the stack. Does not change focus.
    Open {
        surface: Surface,
    },
    /// Removes a surface. If it was focused, nothing is focused afterwards.
    Close {
        id: SurfaceId,
    },
    /// Replaces what a surface shows, whatever it showed before. Web content that is `streaming`
    /// starts a new document to write into.
    SetContent {
        id: SurfaceId,
        content: Content,
    },
    /// Continues the document of a surface whose [`Content::Web`] is `streaming`.
    AppendHtml {
        id: SurfaceId,
        chunk: String,
    },
    /// Completes the document of a surface whose [`Content::Web`] is `streaming`. It takes no
    /// more html afterwards.
    FinishHtml {
        id: SurfaceId,
    },
    SetTitle {
        id: SurfaceId,
        title: String,
    },
    Place {
        id: SurfaceId,
        placement: Placement,
    },
    /// Moves a surface to the top of the stack. Does not change focus.
    Raise {
        id: SurfaceId,
    },
    /// Gives focus to a surface, or to none. Does not change the stacking order.
    Focus {
        // Without this the field could be omitted, and a forgotten `id` would silently clear
        // focus. Clearing takes an explicit `null`.
        #[serde(deserialize_with = "Option::deserialize")]
        id: Option<SurfaceId>,
    },
}

/// A list of ops to apply together to the scene at revision `base`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Patch {
    pub base: Revision,
    pub ops: Vec<Op>,
}

/// Why a patch was rejected. The scene is unchanged in every case.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum PatchError {
    /// The patch was written against a revision the scene is no longer at. `expected` is the
    /// scene's current revision and `found` is the patch's `base`.
    #[error("stale patch: base is revision {found} but the scene is at revision {expected}")]
    Stale { expected: Revision, found: Revision },
    #[error("patch has no ops")]
    Empty,
    /// The op at `index` (zero-based) could not be applied.
    #[error("op at index {index} failed: {error}")]
    Op { index: usize, error: OpError },
    #[error("the scene is at the last representable revision")]
    RevisionExhausted,
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum OpError {
    #[error("no surface with id `{0}`")]
    UnknownSurface(SurfaceId),
    #[error("a surface with id `{0}` already exists")]
    DuplicateSurface(SurfaceId),
    #[error("surface `{0}` does not have web content")]
    NotWeb(SurfaceId),
    /// The surface's document is complete, so there is nothing to append to or to finish.
    #[error(
        "surface `{0}` is not streaming: its document is complete and can only be replaced, with set_content"
    )]
    NotStreaming(SurfaceId),
}
