use std::fmt;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::patch::{Op, OpError, Patch, PatchError};
use crate::surface::{Content, Surface, SurfaceId};

/// Counts the patches applied to a scene.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
pub struct Revision(pub u64);

impl fmt::Display for Revision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// Everything on screen. Surface ids are unique, and the focused id, if any, names one of the
/// surfaces. The default scene is empty at revision 0.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "SceneRepr")]
pub struct Scene {
    revision: Revision,
    surfaces: Vec<Surface>,
    focus: Option<SurfaceId>,
}

impl Scene {
    pub fn revision(&self) -> Revision {
        self.revision
    }

    /// The surfaces in stacking order, back to front.
    pub fn surfaces(&self) -> &[Surface] {
        &self.surfaces
    }

    pub fn surface(&self, id: &SurfaceId) -> Option<&Surface> {
        self.surfaces.iter().find(|surface| surface.id == *id)
    }

    pub fn focus(&self) -> Option<&SurfaceId> {
        self.focus.as_ref()
    }

    /// Applies every op in `patch`, in order, and returns the new revision, which is the old one
    /// plus one. On any error the scene is left exactly as it was.
    pub fn apply(&mut self, patch: &Patch) -> Result<Revision, PatchError> {
        if patch.ops.is_empty() {
            return Err(PatchError::Empty);
        }
        if patch.base != self.revision {
            return Err(PatchError::Stale {
                expected: self.revision,
                found: patch.base,
            });
        }
        let next = self
            .revision
            .0
            .checked_add(1)
            .map(Revision)
            .ok_or(PatchError::RevisionExhausted)?;

        let mut draft = self.clone();
        for (index, op) in patch.ops.iter().enumerate() {
            draft
                .apply_op(op)
                .map_err(|error| PatchError::Op { index, error })?;
        }
        draft.revision = next;
        *self = draft;
        Ok(next)
    }

    fn apply_op(&mut self, op: &Op) -> Result<(), OpError> {
        match op {
            Op::Open { surface } => {
                if self.surface(&surface.id).is_some() {
                    return Err(OpError::DuplicateSurface(surface.id.clone()));
                }
                self.surfaces.push(surface.clone());
            }
            Op::Close { id } => {
                let index = self.index_of(id)?;
                self.surfaces.remove(index);
                if self.focus.as_ref() == Some(id) {
                    self.focus = None;
                }
            }
            Op::SetContent { id, content } => {
                self.surface_mut(id)?.content.clone_from(content);
            }
            Op::AppendHtml { id, chunk } => self.stream_mut(id)?.0.push_str(chunk),
            Op::FinishHtml { id } => *self.stream_mut(id)?.1 = false,
            Op::SetTitle { id, title } => {
                self.surface_mut(id)?.title.clone_from(title);
            }
            Op::Place { id, placement } => {
                self.surface_mut(id)?.placement = *placement;
            }
            Op::Raise { id } => {
                let index = self.index_of(id)?;
                self.surfaces[index..].rotate_left(1);
            }
            Op::Focus { id } => {
                if let Some(id) = id {
                    self.index_of(id)?;
                }
                self.focus.clone_from(id);
            }
        }
        Ok(())
    }

    fn index_of(&self, id: &SurfaceId) -> Result<usize, OpError> {
        self.surfaces
            .iter()
            .position(|surface| surface.id == *id)
            .ok_or_else(|| OpError::UnknownSurface(id.clone()))
    }

    fn surface_mut(&mut self, id: &SurfaceId) -> Result<&mut Surface, OpError> {
        let index = self.index_of(id)?;
        Ok(&mut self.surfaces[index])
    }

    /// The html written so far to a surface's unfinished document, and its `streaming` flag.
    fn stream_mut(&mut self, id: &SurfaceId) -> Result<(&mut String, &mut bool), OpError> {
        match &mut self.surface_mut(id)?.content {
            Content::Web {
                html,
                streaming: streaming @ true,
            } => Ok((html, streaming)),
            Content::Web { .. } => Err(OpError::NotStreaming(id.clone())),
            Content::Client { .. } => Err(OpError::NotWeb(id.clone())),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SceneRepr {
    revision: Revision,
    surfaces: Vec<Surface>,
    focus: Option<SurfaceId>,
}

#[derive(Debug, Error)]
enum InvalidScene {
    #[error("scene has more than one surface with id `{0}`")]
    DuplicateSurface(SurfaceId),
    #[error("scene focus names `{0}`, which is not one of its surfaces")]
    UnknownFocus(SurfaceId),
}

impl TryFrom<SceneRepr> for Scene {
    type Error = InvalidScene;

    fn try_from(repr: SceneRepr) -> Result<Self, Self::Error> {
        let SceneRepr {
            revision,
            surfaces,
            focus,
        } = repr;
        for (index, surface) in surfaces.iter().enumerate() {
            if surfaces[..index].iter().any(|below| below.id == surface.id) {
                return Err(InvalidScene::DuplicateSurface(surface.id.clone()));
            }
        }
        if let Some(id) = &focus
            && !surfaces.iter().any(|surface| surface.id == *id)
        {
            return Err(InvalidScene::UnknownFocus(id.clone()));
        }
        Ok(Self {
            revision,
            surfaces,
            focus,
        })
    }
}
