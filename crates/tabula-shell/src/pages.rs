use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tabula_scene::{Op, Placement, Region, Revision, Scene, SurfaceId};

use crate::feed::Epoch;
use crate::protocol::{Pointing, StageSize};
use crate::view::{Element, Point, SurfaceView, View};

/// The most elements of one surface that are kept. What a page reports past it is left out.
const MAX_ELEMENTS: usize = 64;

/// The most of an element's label that is kept, in characters.
const MAX_LABEL_CHARS: usize = 80;

/// The shape a stage is taken to have until a page has said.
const USUAL_ASPECT: f64 = 16.0 / 9.0;

/// What pages have said of how large their stages are and of what is drawn on them, held
/// against the scene as it is now.
#[derive(Debug)]
pub(crate) struct Pages {
    epoch: Epoch,
    /// Back to front.
    surfaces: Vec<Placed>,
    /// Every connected page that has said how large its stage is. The last is the one that is
    /// believed.
    seen: Vec<Seen>,
    /// The page that was believed when the last one left, until another says how large its
    /// stage is.
    departed: Option<Seen>,
    /// How many pages have connected so far, which numbers the next one.
    connected: u64,
    /// How many elements have been given a number so far.
    numbered: u64,
}

#[derive(Debug)]
struct Placed {
    id: SurfaceId,
    bounds: Region,
    /// The revision that gave the surface the document it has or the place it is in, whichever
    /// came later. What a page saw before that is of another document or another place.
    since: Revision,
}

/// What one page has said.
#[derive(Debug)]
struct Seen {
    page: u64,
    stage: StageSize,
    drawn: HashMap<SurfaceId, Vec<Drawn>>,
}

#[derive(Debug)]
struct Drawn {
    /// The number the document gave the element, which the page's next report may give again.
    own: u64,
    element: Element,
}

impl Pages {
    pub(crate) fn new(epoch: Epoch) -> Self {
        Self {
            epoch,
            surfaces: Vec::new(),
            seen: Vec::new(),
            departed: None,
            connected: 0,
            numbered: 0,
        }
    }

    /// Takes in that the scene has changed. `ops` led to `scene`, unless its epoch is a new one.
    pub(crate) fn follow(&mut self, epoch: Epoch, ops: &[Op], scene: &Scene) {
        let moved = |op: &Op| {
            matches!(
                op,
                Op::Open { .. }
                    | Op::Close { .. }
                    | Op::SetContent { .. }
                    | Op::Place { .. }
                    | Op::Raise { .. }
            )
        };
        let fresh = epoch != self.epoch;
        if !fresh && !ops.iter().any(moved) {
            return;
        }
        self.epoch = epoch;

        let mut changed: HashSet<&SurfaceId> = HashSet::new();
        for op in ops {
            match op {
                Op::Open { surface } => {
                    changed.insert(&surface.id);
                }
                Op::SetContent { id, .. } | Op::Close { id } => {
                    changed.insert(id);
                }
                _ => {}
            }
        }
        let before = std::mem::take(&mut self.surfaces);
        for surface in scene.surfaces() {
            let bounds = bounds_of(&surface.placement);
            let same_document = !fresh && !changed.contains(&surface.id);
            let was = before
                .iter()
                .find(|was| was.id == surface.id)
                .filter(|_| same_document);
            if let Some(was) = was
                && was.bounds != bounds
            {
                self.carry(&surface.id, &was.bounds, &bounds);
            }
            self.surfaces.push(Placed {
                id: surface.id.clone(),
                bounds,
                since: was
                    .filter(|was| was.bounds == bounds)
                    .map_or(scene.revision(), |was| was.since),
            });
        }
        let kept = |id: &SurfaceId| !fresh && !changed.contains(id);
        for seen in self.seen.iter_mut().chain(&mut self.departed) {
            seen.drawn.retain(|id, _| kept(id));
        }
    }

    /// Takes the elements of a surface along to its new place. A document that is merely moved
    /// is drawn just as it was, and one whose surface changed size is measured again soon.
    fn carry(&mut self, surface: &SurfaceId, from: &Region, to: &Region) {
        for seen in self.seen.iter_mut().chain(&mut self.departed) {
            let Some(drawn) = seen.drawn.get_mut(surface) else {
                continue;
            };
            drawn.retain_mut(|drawn| {
                let bounds = &drawn.element.bounds;
                let carried = clipped(
                    to.x() + (bounds.x() - from.x()) / from.w() * to.w(),
                    to.y() + (bounds.y() - from.y()) / from.h() * to.h(),
                    bounds.w() / from.w() * to.w(),
                    bounds.h() / from.h() * to.h(),
                    to,
                );
                carried.is_some_and(|carried| {
                    drawn.element.bounds = carried;
                    true
                })
            });
        }
    }

    /// The page whose word counts.
    fn believed(&self) -> Option<&Seen> {
        self.seen.last().or(self.departed.as_ref())
    }

    pub(crate) fn stage_size(&self) -> Option<StageSize> {
        self.believed().map(|seen| seen.stage)
    }

    pub(crate) fn view(&self) -> View {
        let believed = self.believed();
        View {
            aspect: believed.map_or(USUAL_ASPECT, |seen| seen.stage.aspect()),
            surfaces: self
                .surfaces
                .iter()
                .map(|placed| SurfaceView {
                    id: placed.id.clone(),
                    bounds: placed.bounds,
                    elements: believed
                        .and_then(|seen| seen.drawn.get(&placed.id))
                        .map(|drawn| drawn.iter().map(|drawn| drawn.element.clone()).collect()),
                })
                .collect(),
        }
    }

    fn take_out(&mut self, page: u64) -> Option<Seen> {
        let index = self.seen.iter().position(|seen| seen.page == page)?;
        Some(self.seen.remove(index))
    }
}

/// One connected page among those that are heard. What it said is forgotten when it is dropped,
/// which is when the page's connection ends, however it ends.
pub(crate) struct Seat {
    pages: Arc<Mutex<Pages>>,
    page: u64,
}

impl Seat {
    pub(crate) fn take(pages: &Arc<Mutex<Pages>>) -> Self {
        let mut known = lock(pages);
        known.connected += 1;
        Self {
            pages: Arc::clone(pages),
            page: known.connected,
        }
    }

    /// Takes in the size this page says its stage has. It is the page that is believed from now
    /// on.
    pub(crate) fn report_stage(&self, stage: StageSize) {
        let mut pages = lock(&self.pages);
        let drawn = pages
            .take_out(self.page)
            .map(|seen| seen.drawn)
            .unwrap_or_default();
        pages.departed = None;
        pages.seen.push(Seen {
            page: self.page,
            stage,
            drawn,
        });
    }

    /// Takes in what this page says is drawn on one surface, which it saw at `revision` of the
    /// scene of `epoch`. Nothing is taken in that is of a surface that has gone, of a document
    /// that has been replaced or of a place the surface has left, nor from a page that has not
    /// said how large its stage is.
    pub(crate) fn report_elements(
        &self,
        epoch: &str,
        revision: Revision,
        surface: SurfaceId,
        reported: Vec<Element>,
    ) {
        let mut pages = lock(&self.pages);
        let Pages {
            epoch: current,
            surfaces,
            seen,
            numbered,
            ..
        } = &mut *pages;
        let placed = surfaces.iter().find(|placed| placed.id == surface);
        let seen = seen.iter_mut().find(|seen| seen.page == self.page);
        let (Some(placed), Some(seen)) = (placed, seen) else {
            return;
        };
        if revision < placed.since || current.to_string() != epoch {
            return;
        }

        let before: HashMap<u64, u64> = seen
            .drawn
            .get(&surface)
            .into_iter()
            .flatten()
            .map(|drawn| (drawn.own, drawn.element.id))
            .collect();
        let mut taken = HashSet::new();
        let drawn = reported
            .into_iter()
            .take(MAX_ELEMENTS)
            .filter_map(|element| {
                let bounds = &element.bounds;
                let (x, y, w, h) = (bounds.x(), bounds.y(), bounds.w(), bounds.h());
                let bounds = clipped(x, y, w, h, &placed.bounds)?;
                let own = element.id;
                if !taken.insert(own) {
                    return None;
                }
                let id = before.get(&own).copied().unwrap_or_else(|| {
                    *numbered += 1;
                    *numbered
                });
                Some(Drawn {
                    own,
                    element: Element {
                        id,
                        label: tidy(&element.label),
                        alike: element
                            .alike
                            .filter(|alike| (1..=alike.of).contains(&alike.nth)),
                        bounds,
                        ..element
                    },
                })
            })
            .collect();
        seen.drawn.insert(surface, drawn);
    }

    /// Finds what the person pointed at on this page. A page they point at is the one they are
    /// looking at, so it is the page that is believed from now on.
    pub(crate) fn point(&self, at: Point) -> Pointing {
        let mut pages = lock(&self.pages);
        if let Some(seen) = pages.take_out(self.page) {
            pages.seen.push(seen);
        }
        let view = pages.view();
        Pointing {
            at,
            surface: view.surface_at(at).map(|surface| surface.id.clone()),
            found: view.at(at),
        }
    }
}

impl Drop for Seat {
    fn drop(&mut self) {
        let mut pages = lock(&self.pages);
        let left = pages.take_out(self.page);
        if left.is_some() && pages.seen.is_empty() {
            pages.departed = left;
        }
    }
}

pub(crate) fn lock(pages: &Mutex<Pages>) -> MutexGuard<'_, Pages> {
    pages.lock().unwrap_or_else(PoisonError::into_inner)
}

fn bounds_of(placement: &Placement) -> Region {
    match placement {
        Placement::Fullscreen => {
            Region::new(0.0, 0.0, 1.0, 1.0).expect("the whole screen is a region of it")
        }
        Placement::Region(region) => *region,
    }
}

/// The part of a box that lies within `outer`, if any of it does.
fn clipped(x: f64, y: f64, w: f64, h: f64, outer: &Region) -> Option<Region> {
    let left = x.max(outer.x());
    let top = y.max(outer.y());
    let (right, bottom) = (outer.x() + outer.w(), outer.y() + outer.h());
    // A side that fits is kept to the last digit.
    let along = |from: f64, start: f64, length: f64, end: f64| {
        if start == from && from + length <= end {
            length
        } else {
            (from + length).min(end) - start
        }
    };
    Region::new(
        left,
        top,
        along(x, left, w, right),
        along(y, top, h, bottom),
    )
    .ok()
}

/// A label as one line of plain text within its limit.
fn tidy(label: &str) -> String {
    let words = label
        .split(|character: char| character.is_whitespace() || character.is_control())
        .filter(|word| !word.is_empty());
    let line = words.collect::<Vec<_>>().join(" ");
    if line.chars().count() <= MAX_LABEL_CHARS {
        return line;
    }
    let start: String = line.chars().take(MAX_LABEL_CHARS - 1).collect();
    format!("{}…", start.trim_end())
}
