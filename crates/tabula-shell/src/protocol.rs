use std::borrow::Cow;

use serde::{Deserialize, Serialize};
use tabula_live::Speaker;
use tabula_scene::{Op, Revision, Scene};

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
    /// Text mode has ended, so the page takes its single-line input away. Sent when that
    /// happens after `hello`, and it does not start again. A page that connects later is told
    /// in its `hello`.
    // A unit variant would take stray fields in spite of `deny_unknown_fields`.
    TextModeEnded {},
}

/// What a page sends to the server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ClientMessage {
    /// A line typed into the input. Refused when text mode is off.
    Text { line: String },
    /// The size of the page's stage. A page sends it when it has been greeted and whenever the
    /// size changes. One that is not at least a pixel each way is refused, and so is one with
    /// a side longer than the `max_stage_side` of the greeting.
    Stage(StageSize),
}
