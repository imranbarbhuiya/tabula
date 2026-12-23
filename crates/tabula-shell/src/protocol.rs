use std::borrow::Cow;

use serde::{Deserialize, Serialize};
use tabula_live::Speaker;
use tabula_scene::{Op, Region, Revision, Scene, SurfaceId};

use crate::view::{Element, Found, Point};

/// A line of subtitles.
///
/// `text` is everything the speaker's line should read, not a fragment to append. It replaces
/// the line that speaker already has on screen, and `is_final` marks the last update of an
/// utterance. A line fades some time after its last update.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Caption {
    pub speaker: Speaker,
    pub text: String,
    pub is_final: bool,
}

/// How large a page's stage is, in CSS pixels. The stage is the part of the page that surfaces
/// are placed in: the whole viewport, less the band the text input takes when it is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StageSize {
    pub width: u32,
    pub height: u32,
}

impl StageSize {
    /// How many times as wide as it is tall the stage is.
    pub fn aspect(self) -> f64 {
        f64::from(self.width) / f64::from(self.height)
    }
}

/// Something the person did on a page in text mode.
#[derive(Debug, Clone, PartialEq)]
pub enum PersonInput {
    /// A line they typed.
    Line(String),
    /// A place on the stage they clicked or tapped, which stands in for pointing at it.
    Pointing(Pointing),
}

/// A place on the stage that the person pointed at, and what it stood for on the page they were
/// looking at when they did.
#[derive(Debug, Clone, PartialEq)]
pub struct Pointing {
    pub at: Point,
    /// The topmost surface there.
    pub surface: Option<SurfaceId>,
    /// As [`View::at`](crate::View::at) gives it, the likeliest first.
    pub found: Vec<Found>,
}

/// What the server sends to a page.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ServerMessage<'a> {
    /// Always the first message on a connection.
    Hello {
        /// Whether the page should offer the single-line input.
        text_mode: bool,
        /// The largest message, in bytes of UTF-8, that the server reads from a page. A page
        /// that sends a larger one is disconnected, so it must refuse to send it.
        max_message_bytes: usize,
        /// The longest side of a stage, in CSS pixels, that the server believes. A page that
        /// reports a stage with a longer one is disconnected, so it must not report it.
        max_stage_side: u32,
    },
    /// The whole scene.
    ///
    /// Revisions count up within an epoch and say nothing across epochs. A page that already
    /// shows a scene of this epoch at this revision or a later one has everything in it and
    /// keeps what it shows. Any other page drops what it holds and renders this.
    Scene {
        epoch: Cow<'a, str>,
        scene: Cow<'a, Scene>,
    },
    /// The ops of one applied patch, in the epoch of the last `scene` on the connection.
    /// `revision` is the scene's revision after them. A page already at that revision or past
    /// it has applied them and skips them.
    Ops {
        revision: Revision,
        ops: Cow<'a, [Op]>,
    },
    Caption(Caption),
    /// A message that stays on the page, where a caption would fade: for something that holds
    /// until further notice. It replaces the standing message before it, and a `text` of null
    /// takes it away. A page that connects later is sent the last one.
    Standing {
        // Without this a message that leaves `text` out would read as one that takes the
        // standing message away.
        #[serde(deserialize_with = "Option::deserialize")]
        text: Option<String>,
    },
    /// Draws attention to a part of a surface for a moment. The page draws it on top of the
    /// surface's document, which has no part in it, and lets it fade. It goes with the surface
    /// and with the document it was drawn over, and a surface that lies on top hides it. A page
    /// that connects later is not sent it.
    Highlight {
        /// Who is pointing. What the person pointed at themselves is marked briefly, and what
        /// the model points out stays for as long as it takes to say a sentence about it.
        by: Speaker,
        surface: SurfaceId,
        /// In shares of the stage.
        bounds: Region,
    },
    /// Text mode has ended, so the page takes its single-line input away. Sent when that
    /// happens after `hello`, and it does not start again. A page that connects later is told
    /// in its `hello`.
    // A unit variant would take stray fields in spite of `deny_unknown_fields`.
    TextModeEnded {},
}

/// What a page sends to the server.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ClientMessage {
    /// A line typed into the input. Refused when text mode is off.
    Text { line: String },
    /// The size of the page's stage. A page sends it when it has been greeted and whenever the
    /// size changes. One that is not at least a pixel each way is refused, and so is one with
    /// a side longer than the `max_stage_side` of the greeting.
    Stage(StageSize),
    /// Everything on one surface that a person could mean when they point, in the order of its
    /// document. It replaces what the page said of that surface before.
    ///
    /// `epoch` and `revision` are those of the scene the page was showing. A report of a
    /// document or a place that the surface no longer has is dropped, and so is one of a surface
    /// that has gone: the page may have sent it before it could know. What goes past the limits
    /// of a report is left out of it.
    Elements {
        epoch: String,
        revision: Revision,
        surface: SurfaceId,
        elements: Vec<Element>,
    },
    /// The person clicked or tapped the stage. Refused when text mode is off, and when the
    /// place is not on the stage.
    Point(Point),
}
