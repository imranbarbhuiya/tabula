use std::fmt;

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// The name of a surface, chosen by the agent and stable across patches. Never empty.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub struct SurfaceId(String);

impl SurfaceId {
    pub fn new(id: impl Into<String>) -> Result<Self, EmptySurfaceId> {
        let id = id.into();
        if id.is_empty() {
            Err(EmptySurfaceId)
        } else {
            Ok(Self(id))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for SurfaceId {
    type Error = EmptySurfaceId;

    fn try_from(id: String) -> Result<Self, Self::Error> {
        Self::new(id)
    }
}

impl fmt::Display for SurfaceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("surface id must not be empty")]
pub struct EmptySurfaceId;

/// A rectangle in normalised screen coordinates: `(0.0, 0.0)` is the top-left corner of the
/// screen and `(1.0, 1.0)` the bottom-right.
///
/// All four values are finite, `w` and `h` are greater than zero, and the rectangle lies within
/// the unit square, give or take [`Region::EPSILON`].
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "RegionRepr")]
pub struct Region {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

impl Region {
    /// How far a region may overshoot the unit square, so that rounding in `x + w` or `y + h`
    /// does not reject a region that was meant to touch an edge.
    pub const EPSILON: f32 = 1e-6;

    pub fn new(x: f32, y: f32, w: f32, h: f32) -> Result<Self, RegionError> {
        if ![x, y, w, h].into_iter().all(f32::is_finite) {
            return Err(RegionError::NotFinite);
        }
        if w <= 0.0 || h <= 0.0 {
            return Err(RegionError::Empty);
        }
        let min = -Self::EPSILON;
        let max = 1.0 + Self::EPSILON;
        if x < min || y < min || x + w > max || y + h > max {
            return Err(RegionError::OutOfBounds);
        }
        Ok(Self { x, y, w, h })
    }

    pub fn x(&self) -> f32 {
        self.x
    }

    pub fn y(&self) -> f32 {
        self.y
    }

    pub fn w(&self) -> f32 {
        self.w
    }

    pub fn h(&self) -> f32 {
        self.h
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RegionRepr {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

impl TryFrom<RegionRepr> for Region {
    type Error = RegionError;

    fn try_from(repr: RegionRepr) -> Result<Self, Self::Error> {
        Self::new(repr.x, repr.y, repr.w, repr.h)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum RegionError {
    #[error("region x, y, w and h must all be finite")]
    NotFinite,
    #[error("region w and h must be greater than zero")]
    Empty,
    #[error("region must lie within the screen: x, y, x + w and y + h must all be between 0 and 1")]
    OutOfBounds,
}

/// Where a surface sits on the screen.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", from = "PlacementRepr")]
pub enum Placement {
    Fullscreen,
    Region(Region),
}

// A unit variant of an internally tagged enum accepts stray fields even under
// `deny_unknown_fields`; an empty struct variant rejects them. Deserialising through this twin
// keeps `{"kind": "fullscreen", "x": ...}` an error without changing the public enum.
#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum PlacementRepr {
    Fullscreen {},
    Region(Region),
}

impl From<PlacementRepr> for Placement {
    fn from(repr: PlacementRepr) -> Self {
        match repr {
            PlacementRepr::Fullscreen {} => Self::Fullscreen,
            PlacementRepr::Region(region) => Self::Region(region),
        }
    }
}

/// What a surface shows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Content {
    /// A document written by the agent and rendered by a web engine.
    Web { html: String },
    /// An existing Wayland program, shown as a surface.
    Client { app_id: String },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Surface {
    pub id: SurfaceId,
    pub title: String,
    pub content: Content,
    pub placement: Placement,
}
