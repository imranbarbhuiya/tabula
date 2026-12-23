use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Interleaved signed 16-bit PCM.
///
/// The sample rate and the channel count are greater than zero, and there is
/// one sample for every channel at each instant, so the number of samples is
/// a multiple of the channel count. It may be zero.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "AudioFrameRepr")]
pub struct AudioFrame {
    sample_rate: u32,
    channels: u16,
    #[serde(serialize_with = "base64_pcm16::serialize")]
    samples: Vec<i16>,
}

impl AudioFrame {
    pub fn new(
        sample_rate: u32,
        channels: u16,
        samples: Vec<i16>,
    ) -> Result<Self, AudioFrameError> {
        if sample_rate == 0 {
            return Err(AudioFrameError::ZeroSampleRate);
        }
        if channels == 0 {
            return Err(AudioFrameError::ZeroChannels);
        }
        if !samples.len().is_multiple_of(usize::from(channels)) {
            return Err(AudioFrameError::UnevenSamples {
                samples: samples.len(),
                channels,
            });
        }
        Ok(Self {
            sample_rate,
            channels,
            samples,
        })
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn channels(&self) -> u16 {
        self.channels
    }

    pub fn samples(&self) -> &[i16] {
        &self.samples
    }

    pub fn into_samples(self) -> Vec<i16> {
        self.samples
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AudioFrameRepr {
    sample_rate: u32,
    channels: u16,
    #[serde(deserialize_with = "base64_pcm16::deserialize")]
    samples: Vec<i16>,
}

impl TryFrom<AudioFrameRepr> for AudioFrame {
    type Error = AudioFrameError;

    fn try_from(repr: AudioFrameRepr) -> Result<Self, Self::Error> {
        Self::new(repr.sample_rate, repr.channels, repr.samples)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum AudioFrameError {
    #[error("audio sample rate must be greater than zero")]
    ZeroSampleRate,
    #[error("audio channel count must be greater than zero")]
    ZeroChannels,
    #[error("{samples} audio samples do not divide evenly between {channels} channels")]
    UnevenSamples { samples: usize, channels: u16 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PixelFormat {
    Rgb8,
    Rgba8,
}

impl PixelFormat {
    pub const fn bytes_per_pixel(self) -> usize {
        match self {
            Self::Rgb8 => 3,
            Self::Rgba8 => 4,
        }
    }
}

impl fmt::Display for PixelFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Rgb8 => "rgb8",
            Self::Rgba8 => "rgba8",
        })
    }
}

/// One tightly packed image, rows top to bottom.
///
/// The width and the height are greater than zero, and the data holds
/// exactly `width * height * format.bytes_per_pixel()` bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "VideoFrameRepr")]
pub struct VideoFrame {
    width: u32,
    height: u32,
    format: PixelFormat,
    #[serde(serialize_with = "base64_bytes::serialize")]
    data: Vec<u8>,
    timestamp_micros: u64,
}

impl VideoFrame {
    pub fn new(
        width: u32,
        height: u32,
        format: PixelFormat,
        data: Vec<u8>,
        timestamp_micros: u64,
    ) -> Result<Self, VideoFrameError> {
        if width == 0 || height == 0 {
            return Err(VideoFrameError::Empty);
        }
        // Three factors below 2^32, 2^32 and 2^3 cannot overflow 128 bits,
        // and widening a length loses nothing.
        let expected = u128::from(width) * u128::from(height) * format.bytes_per_pixel() as u128;
        if data.len() as u128 != expected {
            return Err(VideoFrameError::DataLength {
                width,
                height,
                format,
                expected,
                actual: data.len(),
            });
        }
        Ok(Self {
            width,
            height,
            format,
            data,
            timestamp_micros,
        })
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    pub fn format(&self) -> PixelFormat {
        self.format
    }

    pub fn data(&self) -> &[u8] {
        &self.data
    }

    pub fn into_data(self) -> Vec<u8> {
        self.data
    }

    /// Capture time in microseconds, measured from an origin that is fixed
    /// for the session.
    pub fn timestamp_micros(&self) -> u64 {
        self.timestamp_micros
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct VideoFrameRepr {
    width: u32,
    height: u32,
    format: PixelFormat,
    #[serde(deserialize_with = "base64_bytes::deserialize")]
    data: Vec<u8>,
    timestamp_micros: u64,
}

impl TryFrom<VideoFrameRepr> for VideoFrame {
    type Error = VideoFrameError;

    fn try_from(repr: VideoFrameRepr) -> Result<Self, Self::Error> {
        Self::new(
            repr.width,
            repr.height,
            repr.format,
            repr.data,
            repr.timestamp_micros,
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum VideoFrameError {
    #[error("video frame width and height must be greater than zero")]
    Empty,
    /// `expected` is wider than a length because the dimensions alone can
    /// call for more bytes than memory can address.
    #[error("a {width}x{height} {format} video frame needs {expected} bytes, got {actual}")]
    DataLength {
        width: u32,
        height: u32,
        format: PixelFormat,
        expected: u128,
        actual: usize,
    },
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
    /// The answer to an [`Event::ToolCall`], which has one at most, and none
    /// once an [`Event::ToolCallCancelled`] for it has been received. A
    /// provider drops a result that crossed that event on its way.
    ToolResult {
        call_id: String,
        output: Value,
    },
    /// Cut the model off mid-speech. Calls it has made still stand.
    Interrupt,
    /// Something the system tells the model that the user did not say and
    /// cannot see: work it started has finished or failed, a device was
    /// plugged in. The model may answer it by speaking or by calling tools,
    /// as it would answer the user.
    Notice(String),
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
            Self::Notice(text) => write!(f, "a notice {text:?}"),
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
    /// not been played yet should be discarded. Calls it has made still stand:
    /// only [`Event::ToolCallCancelled`] takes one back.
    SpeechStopped {
        interrupted: bool,
    },
    /// `text` is a fragment to append to the speaker's current utterance;
    /// `is_final` marks the last fragment of that utterance, and may come
    /// with no text.
    ///
    /// Every utterance of either speaker ends with a final fragment, except
    /// one of the model's that [`Event::SpeechStopped`] reported as
    /// interrupted, and no fragment of an utterance follows its end. A
    /// provider whose service does not mark where an utterance ends has to
    /// decide that itself, or what is said next is appended to it.
    Transcript {
        speaker: Speaker,
        text: String,
        is_final: bool,
    },
    /// Answered with [`Input::ToolResult`] carrying the same `call_id`,
    /// unless the call is cancelled first.
    ToolCall {
        call_id: String,
        name: String,
        arguments: Value,
    },
    /// An earlier call no longer stands, and the model waits for no result.
    ///
    /// From when it receives this, the consumer must not carry the call out
    /// if it has not yet, and must not send its result, whether or not it
    /// has. It need not undo what it has done, nor stop work the call
    /// started: whether that still serves the user is the consumer's to
    /// judge, and an [`Input::Notice`] can tell the model of it. A result
    /// already sent needs nothing more. A `call_id` that is unknown or
    /// already answered is ignored.
    ///
    /// A provider sends this only when the model or its service took the call
    /// back, at most once for each call and never ahead of it. A user who
    /// cuts in does not cancel a call by that alone. Whatever the service
    /// still has to be told about the call is the provider's to say.
    ToolCallCancelled {
        call_id: String,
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
