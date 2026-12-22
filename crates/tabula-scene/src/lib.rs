//! The scene document: one value that describes everything on screen.
//!
//! A [`Scene`] holds the surfaces in back-to-front stacking order and the focused surface. It
//! changes only through [`Scene::apply`], which takes a [`Patch`]: a list of [`Op`]s written
//! against a known [`Revision`].
//!
//! - A patch applies atomically. If any op fails, the scene is left exactly as it was.
//! - A patch whose `base` is not the scene's current revision is rejected as
//!   [`PatchError::Stale`], so a writer that lost a race finds out and can rebase.
//! - A patch with no ops is rejected as [`PatchError::Empty`].
//! - A successful patch advances the revision by exactly one, however many ops it holds.
//!
//! A web surface's document is given whole, or written piece by piece: content that says it is
//! `streaming` takes [`Op::AppendHtml`] until [`Op::FinishHtml`] completes it. The scene says
//! which documents are unfinished, so one left open is there to see, and a complete document
//! refuses further html.
//!
//! Every type serialises to flat JSON with snake_case tags, the form a language model emits as
//! tool-call arguments. Unknown fields and invalid values are rejected on deserialisation.
//!
//! [`Scene::layout`] gives the [`Layout`]: where every surface goes and which one has focus,
//! without what the surfaces show. It is what a compositor arranges the screen from.

mod layout;
mod patch;
mod scene;
mod surface;

pub use layout::{Layout, LayoutContent, LayoutError, LayoutSurface};
pub use patch::{Op, OpError, Patch, PatchError};
pub use scene::{Revision, Scene};
pub use surface::{
    AppId, Content, EmptyAppId, EmptySurfaceId, Placement, Region, RegionError, Surface, SurfaceId,
};
