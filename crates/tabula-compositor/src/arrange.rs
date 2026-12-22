//! Deciding where client windows go: a [`Layout`], the size of the output and the windows that
//! exist go in, and a [`Plan`] comes out.
//!
//! - A window is shown by the `client` surface that names its app id, in the pixels that
//!   surface's placement covers. A window no surface names is not shown.
//! - Shown windows stack in the order of their surfaces.
//! - The window of the focused surface is the focused one. If the focused surface is a web
//!   surface, or its program has no window yet, no window is focused.
//! - Each surface shows one window and each window is shown by one surface. When several windows
//!   share an app id, the oldest that is not shown elsewhere takes the surface, and keeps it
//!   until the window closes or the layout drops the surface; the others wait their turn hidden.
//!   When several surfaces name the same app id, the windows fill them from the back of the
//!   stack forwards.
//!
//! Which window a surface shows is remembered between plans so that a pairing, once made, does
//! not move when the stacking order changes or when an older window of the same app id frees up.
//! As long as app ids are unique the plan depends only on the three inputs.

use std::collections::HashMap;

use tabula_scene::{Layout, LayoutContent, Placement, Region, SurfaceId};

use crate::control::WindowId;

/// A size in logical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Size {
    pub w: i32,
    pub h: i32,
}

impl Size {
    pub fn is_empty(self) -> bool {
        self.w <= 0 || self.h <= 0
    }
}

/// A rectangle in logical pixels, relative to the top-left corner of the output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

/// The pixels of an output of size `output` that `placement` covers, or `None` if the output
/// has no pixels.
///
/// The rectangle is never empty and never leaves the output, so a region that overshoots the
/// unit square by up to [`Region::EPSILON`] ends exactly at the edge. Each edge is rounded on its
/// own, so two regions that meet at the same coordinate share a pixel boundary: they neither
/// overlap nor leave a gap.
pub fn placement_rect(placement: Placement, output: Size) -> Option<Rect> {
    if output.is_empty() {
        return None;
    }
    Some(match placement {
        Placement::Fullscreen => Rect {
            x: 0,
            y: 0,
            w: output.w,
            h: output.h,
        },
        Placement::Region(region) => region_rect(region, output),
    })
}

fn region_rect(region: Region, output: Size) -> Rect {
    let (x, w) = span(region.x(), region.w(), output.w);
    let (y, h) = span(region.y(), region.h(), output.h);
    Rect { x, y, w, h }
}

/// The start and length in pixels of a normalised span along an axis `pixels` long.
fn span(start: f64, length: f64, pixels: i32) -> (i32, i32) {
    let scale = f64::from(pixels);
    let edge = |fraction: f64| (fraction * scale).round().clamp(0.0, scale) as i32;

    let near = edge(start);
    let far = edge(start + length);
    if far > near {
        (near, far - near)
    } else {
        (near.min(pixels - 1), 1)
    }
}

/// A window that could be shown: one that has told the compositor its app id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowInfo<'a> {
    pub id: WindowId,
    pub app_id: &'a str,
}

/// A window on screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shown {
    pub window: WindowId,
    pub surface: SurfaceId,
    pub rect: Rect,
    pub fullscreen: bool,
    pub focused: bool,
}

/// Where every window goes. A window the plan does not mention is hidden.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan {
    shown: Vec<Shown>,
}

impl Plan {
    /// The windows on screen, back to front.
    pub fn shown(&self) -> &[Shown] {
        &self.shown
    }

    pub fn get(&self, window: WindowId) -> Option<&Shown> {
        self.shown.iter().find(|shown| shown.window == window)
    }

    pub fn focused(&self) -> Option<WindowId> {
        self.shown
            .iter()
            .find(|shown| shown.focused)
            .map(|shown| shown.window)
    }
}

/// Makes plans, remembering which window each surface shows.
#[derive(Debug, Default)]
pub struct Arranger {
    showing: HashMap<SurfaceId, WindowId>,
}

impl Arranger {
    pub fn plan(&mut self, layout: &Layout, output: Size, windows: &[WindowInfo<'_>]) -> Plan {
        self.showing.retain(|surface, window| {
            let wanted = layout.surface(surface).map(|surface| &surface.content);
            let offered = windows.iter().find(|info| info.id == *window);
            matches!(
                (wanted, offered),
                (Some(LayoutContent::Client { app_id }), Some(info))
                    if app_id.as_str() == info.app_id
            )
        });

        let mut waiting: Vec<&WindowInfo<'_>> = windows
            .iter()
            .filter(|info| !self.showing.values().any(|window| *window == info.id))
            .collect();
        waiting.sort_by_key(|info| info.id);

        for surface in layout.surfaces() {
            let LayoutContent::Client { app_id } = &surface.content else {
                continue;
            };
            if self.showing.contains_key(&surface.id) {
                continue;
            }
            if let Some(oldest) = waiting
                .iter()
                .position(|info| info.app_id == app_id.as_str())
            {
                self.showing
                    .insert(surface.id.clone(), waiting.remove(oldest).id);
            }
        }

        let shown = layout
            .surfaces()
            .iter()
            .filter_map(|surface| {
                Some(Shown {
                    window: *self.showing.get(&surface.id)?,
                    surface: surface.id.clone(),
                    rect: placement_rect(surface.placement, output)?,
                    fullscreen: surface.placement == Placement::Fullscreen,
                    focused: layout.focus() == Some(&surface.id),
                })
            })
            .collect();
        Plan { shown }
    }
}
