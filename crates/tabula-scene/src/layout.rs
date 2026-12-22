use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::scene::Scene;
use crate::surface::{AppId, Content, Placement, SurfaceId};

/// What a compositor needs to know about a surface's content: its kind, and for a client the
/// program whose window it shows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", from = "LayoutContentRepr")]
pub enum LayoutContent {
    Web,
    Client { app_id: AppId },
}

// A unit variant of an internally tagged enum accepts stray fields even under
// `deny_unknown_fields`; an empty struct variant rejects them.
#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum LayoutContentRepr {
    Web {},
    Client { app_id: AppId },
}

impl From<LayoutContentRepr> for LayoutContent {
    fn from(repr: LayoutContentRepr) -> Self {
        match repr {
            LayoutContentRepr::Web {} => Self::Web,
            LayoutContentRepr::Client { app_id } => Self::Client { app_id },
        }
    }
}

impl From<&Content> for LayoutContent {
    fn from(content: &Content) -> Self {
        match content {
            Content::Web { .. } => Self::Web,
            Content::Client { app_id } => Self::Client {
                app_id: app_id.clone(),
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LayoutSurface {
    pub id: SurfaceId,
    pub content: LayoutContent,
    pub placement: Placement,
}

/// Where everything in a scene goes, without what it shows: the surfaces in back-to-front
/// stacking order, each with its kind and placement, and the focused surface.
///
/// Two layouts compare equal exactly when a compositor would arrange the screen the same way, so
/// a patch that only rewrites html or a title leaves [`Scene::layout`] unchanged.
///
/// Surface ids are unique, and the focused id, if any, names one of the surfaces. The default
/// layout is empty.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "LayoutRepr")]
pub struct Layout {
    surfaces: Vec<LayoutSurface>,
    focus: Option<SurfaceId>,
}

impl Layout {
    /// A layout of `surfaces`, first at the back.
    pub fn new(
        surfaces: Vec<LayoutSurface>,
        focus: Option<SurfaceId>,
    ) -> Result<Self, LayoutError> {
        let mut seen = HashSet::with_capacity(surfaces.len());
        for surface in &surfaces {
            if !seen.insert(&surface.id) {
                return Err(LayoutError::DuplicateSurface(surface.id.clone()));
            }
        }
        if let Some(id) = &focus
            && !surfaces.iter().any(|surface| surface.id == *id)
        {
            return Err(LayoutError::UnknownFocus(id.clone()));
        }
        Ok(Self { surfaces, focus })
    }

    /// The surfaces in stacking order, back to front.
    pub fn surfaces(&self) -> &[LayoutSurface] {
        &self.surfaces
    }

    pub fn surface(&self, id: &SurfaceId) -> Option<&LayoutSurface> {
        self.surfaces.iter().find(|surface| surface.id == *id)
    }

    pub fn focus(&self) -> Option<&SurfaceId> {
        self.focus.as_ref()
    }
}

impl Scene {
    /// The layout of this scene.
    pub fn layout(&self) -> Layout {
        Layout {
            surfaces: self
                .surfaces()
                .iter()
                .map(|surface| LayoutSurface {
                    id: surface.id.clone(),
                    content: LayoutContent::from(&surface.content),
                    placement: surface.placement,
                })
                .collect(),
            focus: self.focus().cloned(),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LayoutRepr {
    surfaces: Vec<LayoutSurface>,
    focus: Option<SurfaceId>,
}

impl TryFrom<LayoutRepr> for Layout {
    type Error = LayoutError;

    fn try_from(repr: LayoutRepr) -> Result<Self, Self::Error> {
        Self::new(repr.surfaces, repr.focus)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum LayoutError {
    #[error("layout has more than one surface with id `{0}`")]
    DuplicateSurface(SurfaceId),
    #[error("layout focus names `{0}`, which is not one of its surfaces")]
    UnknownFocus(SurfaceId),
}
