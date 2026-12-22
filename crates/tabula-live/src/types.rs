use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Interleaved signed 16-bit PCM.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AudioFrame {
    pub sample_rate: u32,
    pub channels: u16,
    #[serde(with = "base64_pcm16")]
    pub samples: Vec<i16>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PixelFormat {
    Rgb8,
    Rgba8,
}

/// One tightly packed image, rows top to bottom.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VideoFrame {
    pub width: u32,
    pub height: u32,
    pub format: PixelFormat,
    #[serde(with = "base64_bytes")]
    pub data: Vec<u8>,
    /// Capture time in microseconds, measured from an origin that is fixed
    /// for the session.
    pub timestamp_micros: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    /// JSON Schema of the arguments object.
    pub parameters: Value,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SessionConfig {
    pub instructions: String,
    pub tools: Vec<ToolSpec>,
    pub voice: Option<String>,
}

/// What flows into the model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Input {
    Audio(AudioFrame),
    Video(VideoFrame),
    /// A typed line standing in for speech.
    Text(String),
    ToolResult {
        call_id: String,
        output: Value,
    },
    /// Cut the model off mid-speech.
    Interrupt,
}

impl fmt::Display for Input {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Audio(frame) => write!(
                f,
                "an audio frame ({} samples, {} Hz, {} ch)",
                frame.samples.len(),
                frame.sample_rate,
                frame.channels
            ),
            Self::Video(frame) => write!(
                f,
                "a video frame ({}x{} {:?})",
                frame.width, frame.height, frame.format
            ),
            Self::Text(text) => write!(f, "text {text:?}"),
            Self::ToolResult { call_id, output } => {
                write!(f, "a tool result for call {call_id:?} with output {output}")
            }
            Self::Interrupt => f.write_str("an interrupt"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Speaker {
    User,
    Model,
}

/// What flows out of the model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Event {
    SpeechStarted,
    /// A chunk of the model's speech.
    Audio(AudioFrame),
    /// When `interrupted`, the model was cut off and speech audio that has
    /// not been played yet should be discarded.
    SpeechStopped {
        interrupted: bool,
    },
    /// `text` is a fragment to append to the speaker's current utterance;
    /// `is_final` marks the last fragment of that utterance.
    Transcript {
        speaker: Speaker,
        text: String,
        is_final: bool,
    },
    /// Answered with [`Input::ToolResult`] carrying the same `call_id`.
    ToolCall {
        call_id: String,
        name: String,
        arguments: Value,
    },
}

mod base64_bytes {
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD;
    use serde::de::Error as _;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&STANDARD.encode(bytes))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<u8>, D::Error> {
        let encoded = String::deserialize(deserializer)?;
        STANDARD.decode(encoded).map_err(D::Error::custom)
    }
}

mod base64_pcm16 {
    use serde::de::Error as _;
    use serde::{Deserializer, Serializer};

    use super::base64_bytes;

    pub fn serialize<S: Serializer>(samples: &[i16], serializer: S) -> Result<S::Ok, S::Error> {
        let bytes: Vec<u8> = samples
            .iter()
            .flat_map(|sample| sample.to_le_bytes())
            .collect();
        base64_bytes::serialize(&bytes, serializer)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<i16>, D::Error> {
        let bytes = base64_bytes::deserialize(deserializer)?;
        let (pairs, remainder) = bytes.as_chunks::<2>();
        if !remainder.is_empty() {
            return Err(D::Error::custom(format!(
                "16-bit PCM needs an even number of bytes, got {}",
                bytes.len()
            )));
        }
        Ok(pairs.iter().copied().map(i16::from_le_bytes).collect())
    }
}
