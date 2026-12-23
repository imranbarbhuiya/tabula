use std::collections::{HashMap, HashSet};
use std::fmt;

use serde::{Deserialize, Serialize};
use tabula_scene::{Region, SurfaceId};

/// How many elements a place on the screen comes to at most, the likeliest first.
const MAX_FOUND: usize = 5;

/// How far from a place an element may lie and still be meant by it, as a share of the
/// stage's height.
const REACH: f64 = 0.15;

/// What an element counts for that only lies near a place, beside one that lies there.
const NEAR: f64 = 0.1;

/// What an element counts for that encloses another one at the same place, beside that one.
const ENCLOSING: f64 = 0.25;

/// What an element counts for that holds others, beside one that holds none. Between two steps
/// on a card lies the card, and someone who points there roughly most likely means a step.
const HOLDER: f64 = 0.4;

/// A rough place is tried out at this many steps each way from its middle.
const STEPS: i32 = 10;

/// An element of which less than this share is left uncovered is hidden.
const SEEN: f64 = 0.2;

/// Far enough inside a box to be in it, and too little to see.
const INSIDE: f64 = 1e-9;

/// A place on the stage in shares of its width and height, `(0.0, 0.0)` being the top-left
/// corner and `(1.0, 1.0)` the bottom-right.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

impl Point {
    /// Whether both shares are finite and between 0 and 1.
    pub fn is_on_stage(self) -> bool {
        (0.0..=1.0).contains(&self.x) && (0.0..=1.0).contains(&self.y)
    }
}

/// What sort of thing an element is, in the words a person has for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ElementKind {
    Heading,
    /// Text that stands by itself.
    Text,
    ListItem,
    TableRow,
    TableCell,
    Image,
    Drawing,
    /// One part of a drawing.
    Shape,
    /// A block that is set apart by its background, its border or its shadow.
    Card,
}

impl fmt::Display for ElementKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Heading => "heading",
            Self::Text => "text",
            Self::ListItem => "list item",
            Self::TableRow => "table row",
            Self::TableCell => "table cell",
            Self::Image => "image",
            Self::Drawing => "drawing",
            Self::Shape => "shape",
            Self::Card => "card",
        })
    }
}

/// A colour as someone names it who tells one thing from another by it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Color {
    Red,
    Orange,
    Yellow,
    Green,
    Teal,
    Blue,
    Purple,
    Pink,
    Brown,
    Black,
    Grey,
    White,
}

impl fmt::Display for Color {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Red => "red",
            Self::Orange => "orange",
            Self::Yellow => "yellow",
            Self::Green => "green",
            Self::Teal => "teal",
            Self::Blue => "blue",
            Self::Purple => "purple",
            Self::Pink => "pink",
            Self::Brown => "brown",
            Self::Black => "black",
            Self::Grey => "grey",
            Self::White => "white",
        })
    }
}

/// Something drawn on a surface that a person could mean when they point.
///
/// All of it is the word of the surface's document, which can say what it likes about itself.
/// It is no more than that: where the element lies is held to the surface it is on.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Element {
    /// In a page's report, a number of the document's own that tells its elements apart. From
    /// the shell, a number that no other element has had since the shell started, so one that
    /// has gone is never taken for another.
    pub id: u64,
    pub kind: ElementKind,
    /// What it reads, a ` · ` standing between two pieces of text, or a word for what it is
    /// when it holds no text.
    pub label: String,
    /// The colour that sets it apart, when it has one worth naming.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<Color>,
    /// Which one it is of the things of its kind that read the same, when there are others.
    /// Absent as well when the document is too large for all of them to have been counted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alike: Option<Alike>,
    /// The part of it that can be seen, in shares of the stage.
    pub bounds: Region,
}

/// A place among things that read the same, counted from the start of the document. Those that
/// can be seen are counted whether or not they are reported.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Alike {
    /// From 1.
    pub nth: u32,
    pub of: u32,
}

impl Element {
    /// Whether `other` is smaller than this element and lies in it.
    pub fn holds(&self, other: &Self) -> bool {
        holds(&self.bounds, &other.bounds)
    }
}

/// An element that a place on the stage may stand for.
#[derive(Debug, Clone, PartialEq)]
pub struct Found {
    pub surface: SurfaceId,
    pub element: Element,
    /// Whether the element lies at the place, or only near it.
    pub hit: bool,
}

/// One surface as it is drawn.
#[derive(Debug, Clone, PartialEq)]
pub struct SurfaceView {
    pub id: SurfaceId,
    pub bounds: Region,
    /// What is drawn on it, in the order of its document. `None` while no page has said, which
    /// is also how it stays for a surface that shows a program's window.
    pub elements: Option<Vec<Element>>,
}

/// What is drawn on the stage at one moment, and what a place on it stands for.
///
/// A surface hides whatever lies beneath it, elements or not, so a place never stands for
/// something that cannot be seen there.
#[derive(Debug, Clone, PartialEq)]
pub struct View {
    /// How many times as wide as it is tall the stage is.
    pub aspect: f64,
    /// Back to front.
    pub surfaces: Vec<SurfaceView>,
}

impl View {
    pub fn surface(&self, id: &SurfaceId) -> Option<&SurfaceView> {
        self.surfaces.iter().find(|surface| surface.id == *id)
    }

    /// The topmost surface at `point`.
    pub fn surface_at(&self, point: Point) -> Option<&SurfaceView> {
        self.top(point).map(|index| &self.surfaces[index])
    }

    /// The element with this id and the surface it is on.
    pub fn element(&self, id: u64) -> Option<(&SurfaceView, &Element)> {
        self.surfaces.iter().find_map(|surface| {
            let mut elements = surface.elements.iter().flatten();
            Some((surface, elements.find(|element| element.id == id)?))
        })
    }

    /// The surface that hides the element with this id from view, if so much of the element lies
    /// under other surfaces that what is left of it says nothing. When several lie over it, the
    /// one that covers the most of it.
    pub fn hidden_by(&self, id: u64) -> Option<&SurfaceId> {
        let (surface, element) = self.element(id)?;
        let above = self.surfaces.iter().rev();
        let covers: Vec<(&SurfaceId, Cut)> = above
            .take_while(|other| other.id != surface.id)
            .filter_map(|other| Some((&other.id, cut(&element.bounds, &other.bounds)?)))
            .collect();
        let seen = 1.0 - covered(&covers) / (element.bounds.w() * element.bounds.h());
        if seen >= SEEN {
            return None;
        }
        // The last of two that cover as much is taken, which is the upper one.
        let (most, _) = covers
            .iter()
            .rev()
            .max_by(|(_, a), (_, b)| a.area().total_cmp(&b.area()))?;
        Some(most)
    }

    /// What `point` stands for, the likeliest first: the smallest element there and then those
    /// that enclose it, or the nearest few when there is none.
    pub fn at(&self, point: Point) -> Vec<Found> {
        self.around(point, 0.0)
    }

    /// What a rough place stands for, the likeliest first. `spread` is how far off `point` may
    /// be, as a share of the stage's width across and of its height down.
    ///
    /// Every place within the spread is tried, those near its middle counting for more, and an
    /// element is the likelier the more of them stand for it. So the one that lies in the middle
    /// comes first, unless it is small beside another that fills most of the spread. One that
    /// holds others counts for less than they do, or a card would always come before the lines
    /// on it, which are smaller than anyone can be followed to.
    pub fn around(&self, point: Point, spread: f64) -> Vec<Found> {
        let mut scores: HashMap<(usize, usize), (f64, bool)> = HashMap::new();
        for (place, weight) in places(point, spread) {
            self.score(place, weight, &mut scores);
        }
        let holders = self.holders();
        for (at, (score, _)) in &mut scores {
            if holders.contains(at) {
                *score *= HOLDER;
            }
        }
        let mut ranked: Vec<((usize, usize), (f64, bool))> = scores.into_iter().collect();
        ranked.sort_by(|(a, (a_score, _)), (b, (b_score, _))| {
            b_score.total_cmp(a_score).then_with(|| a.cmp(b))
        });
        ranked
            .into_iter()
            .take(MAX_FOUND)
            .filter_map(|((surface, element), (_, hit))| {
                let surface = &self.surfaces[surface];
                Some(Found {
                    surface: surface.id.clone(),
                    element: surface.elements.as_ref()?.get(element)?.clone(),
                    hit,
                })
            })
            .collect()
    }

    /// Adds what one exact place stands for to `scores`, by the positions of the surface and
    /// the element.
    fn score(&self, place: Point, weight: f64, scores: &mut HashMap<(usize, usize), (f64, bool)>) {
        let mut add = |at: (usize, usize), score: f64, hit: bool| {
            let entry = scores.entry(at).or_insert((0.0, false));
            entry.0 += score;
            entry.1 |= hit;
        };

        let mut there: Vec<(usize, usize, f64)> = self
            .top(place)
            .into_iter()
            .flat_map(|top| {
                let elements = self.surfaces[top].elements.iter().flatten().enumerate();
                elements.map(move |(index, element)| (top, index, element.bounds))
            })
            .filter(|(_, _, bounds)| contains(bounds, place))
            .map(|(surface, index, bounds)| (surface, index, bounds.w() * bounds.h()))
            .collect();
        if !there.is_empty() {
            // Of two boxes of one size, the later in the document is the inner one.
            there.sort_by(|a, b| a.2.total_cmp(&b.2).then_with(|| b.1.cmp(&a.1)));
            let mut share = weight;
            for (surface, index, _) in there {
                add((surface, index), share, true);
                share *= ENCLOSING;
            }
            return;
        }

        for (surface, drawn) in self.surfaces.iter().enumerate() {
            for (index, element) in drawn.elements.iter().flatten().enumerate() {
                let edge = nearest(&element.bounds, place);
                let distance = ((edge.x - place.x) * self.aspect).hypot(edge.y - place.y);
                if distance < REACH && self.top(edge) == Some(surface) {
                    let closeness = 1.0 - distance / REACH;
                    add(
                        (surface, index),
                        weight * NEAR * closeness * closeness,
                        false,
                    );
                }
            }
        }
    }

    /// The elements that others lie in, by the positions of the surface and the element.
    fn holders(&self) -> HashSet<(usize, usize)> {
        let mut holders = HashSet::new();
        for (surface, drawn) in self.surfaces.iter().enumerate() {
            let elements = drawn.elements.as_deref().unwrap_or_default();
            for (index, outer) in elements.iter().enumerate() {
                if elements.iter().any(|inner| outer.holds(inner)) {
                    holders.insert((surface, index));
                }
            }
        }
        holders
    }

    fn top(&self, point: Point) -> Option<usize> {
        self.surfaces
            .iter()
            .rposition(|surface| contains(&surface.bounds, point))
    }
}

/// The places to try for a rough one, each with what it counts for.
fn places(middle: Point, spread: f64) -> Vec<(Point, f64)> {
    if spread <= 0.0 {
        return vec![(middle, 1.0)];
    }
    let steps = -STEPS..=STEPS;
    steps
        .clone()
        .flat_map(|down| steps.clone().map(move |across| (across, down)))
        .filter_map(|(across, down)| {
            let (across, down) = (
                f64::from(across) / f64::from(STEPS),
                f64::from(down) / f64::from(STEPS),
            );
            let off = across.hypot(down);
            let place = Point {
                x: middle.x + across * spread,
                y: middle.y + down * spread,
            };
            (off <= 1.0 && place.is_on_stage()).then_some((place, 1.0 - 0.75 * off * off))
        })
        .collect()
}

/// Whether a box holds a point. Of two boxes that share an edge only one holds the points on
/// it, and the last edges of the stage belong to the boxes that end there.
fn contains(bounds: &Region, point: Point) -> bool {
    let along = |at: f64, from: f64, length: f64| {
        let to = from + length;
        at >= from && (at < to || (at >= 1.0 && to >= 1.0 - Region::EPSILON))
    };
    along(point.x, bounds.x(), bounds.w()) && along(point.y, bounds.y(), bounds.h())
}

/// Whether a smaller box lies in a larger one, give or take what rounding and a border make of
/// it.
fn holds(outer: &Region, inner: &Region) -> bool {
    const SLACK: f64 = 0.004;
    outer.w() * outer.h() > inner.w() * inner.h()
        && inner.x() >= outer.x() - SLACK
        && inner.y() >= outer.y() - SLACK
        && inner.x() + inner.w() <= outer.x() + outer.w() + SLACK
        && inner.y() + inner.h() <= outer.y() + outer.h() + SLACK
}

/// A part of an element that something lies over.
#[derive(Debug, Clone, Copy)]
struct Cut {
    left: f64,
    top: f64,
    right: f64,
    bottom: f64,
}

impl Cut {
    fn area(self) -> f64 {
        (self.right - self.left) * (self.bottom - self.top)
    }
}

/// The part that two boxes share, if there is any.
fn cut(a: &Region, b: &Region) -> Option<Cut> {
    let shared = Cut {
        left: a.x().max(b.x()),
        top: a.y().max(b.y()),
        right: (a.x() + a.w()).min(b.x() + b.w()),
        bottom: (a.y() + a.h()).min(b.y() + b.h()),
    };
    (shared.right > shared.left && shared.bottom > shared.top).then_some(shared)
}

/// The area that parts of an element cover together, what several cover counting once.
fn covered(covers: &[(&SurfaceId, Cut)]) -> f64 {
    let mut edges: Vec<f64> = covers
        .iter()
        .flat_map(|(_, cut)| [cut.left, cut.right])
        .collect();
    edges.sort_by(f64::total_cmp);
    // Between two edges that follow each other every part is as high as anywhere.
    let strips = edges.windows(2).map(|strip| {
        let (from, to) = (strip[0], strip[1]);
        let mut spans: Vec<(f64, f64)> = covers
            .iter()
            .filter(|(_, cut)| cut.left <= from && cut.right >= to)
            .map(|(_, cut)| (cut.top, cut.bottom))
            .collect();
        spans.sort_by(|a, b| a.0.total_cmp(&b.0));
        let mut height = 0.0;
        let mut reached = f64::NEG_INFINITY;
        for (top, bottom) in spans {
            height += (bottom - top.max(reached)).max(0.0);
            reached = reached.max(bottom);
        }
        (to - from) * height
    });
    strips.sum()
}

/// The point of a box that is nearest to `point`.
fn nearest(bounds: &Region, point: Point) -> Point {
    let along = |at: f64, from: f64, length: f64| at.min(from + length - INSIDE).max(from);
    Point {
        x: along(point.x, bounds.x(), bounds.w()),
        y: along(point.y, bounds.y(), bounds.h()),
    }
}
