//! The contract between the system and a live model: a full-duplex session
//! where audio, video, typed text, tool results and notices from the system
//! flow in while speech, transcripts and tool calls flow out, with no fixed
//! turn-taking.
//!
//! [`Provider::connect`] opens a [`Session`]. [`ScriptedProvider`] is a
//! deterministic provider that plays a [`Script`] and needs no network.
//!
//! Every data type serialises to JSON. Enums are externally tagged in
//! `snake_case`, and frame payloads are base64 strings (standard alphabet,
//! padded): raw bytes for video, little-endian 16-bit samples for audio.

mod error;
mod scripted;
mod session;
mod types;

pub use error::LiveError;
pub use scripted::{Matcher, Media, Script, ScriptedProvider, Step};
pub use session::{Provider, ProviderFuture, Session};
pub use types::{
    AudioFrame, AudioFrameError, Event, Input, PixelFormat, SessionConfig, Speaker, ToolSpec,
    VideoFrame, VideoFrameError,
};
