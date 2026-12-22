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
}

/// What a page sends to the server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ClientMessage {
    /// A line typed into the input. Refused when text mode is off.
    Text { line: String },
}
