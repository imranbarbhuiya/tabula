use serde_json::json;
use tabula_live::{AudioFrame, AudioFrameError, PixelFormat, VideoFrame, VideoFrameError};

#[test]
fn an_audio_frame_keeps_what_it_was_built_from() {
    let frame = AudioFrame::new(48_000, 2, vec![1, -1, 2, -2]).unwrap();

    assert_eq!(frame.sample_rate(), 48_000);
    assert_eq!(frame.channels(), 2);
    assert_eq!(frame.samples(), [1, -1, 2, -2]);
    assert_eq!(frame.into_samples(), vec![1, -1, 2, -2]);
}

#[test]
fn an_audio_frame_may_hold_no_samples() {
    assert!(AudioFrame::new(16_000, 2, Vec::new()).is_ok());
}

#[test]
fn an_audio_frame_needs_a_rate_channels_and_a_sample_for_each_channel() {
    assert_eq!(
        AudioFrame::new(0, 1, vec![0]),
        Err(AudioFrameError::ZeroSampleRate)
    );
    assert_eq!(
        AudioFrame::new(16_000, 0, Vec::new()),
        Err(AudioFrameError::ZeroChannels)
    );
    assert_eq!(
        AudioFrame::new(16_000, 2, vec![0; 3]),
        Err(AudioFrameError::UnevenSamples {
            samples: 3,
            channels: 2
        })
    );
}

#[test]
fn an_invalid_audio_frame_does_not_deserialise() {
    for (frame, message) in [
        (
            json!({ "sample_rate": 0, "channels": 1, "samples": "AAA=" }),
            "audio sample rate must be greater than zero",
        ),
        (
            json!({ "sample_rate": 16000, "channels": 0, "samples": "" }),
            "audio channel count must be greater than zero",
        ),
        (
            json!({ "sample_rate": 16000, "channels": 2, "samples": "AAD/fwCA" }),
            "3 audio samples do not divide evenly between 2 channels",
        ),
    ] {
        let error = serde_json::from_value::<AudioFrame>(frame).unwrap_err();
        assert_eq!(error.to_string(), message);
    }
}

#[test]
fn a_video_frame_keeps_what_it_was_built_from() {
    let pixels = vec![255, 0, 0, 0, 255, 0];
    let frame = VideoFrame::new(1, 2, PixelFormat::Rgb8, pixels.clone(), 33_333).unwrap();

    assert_eq!(frame.width(), 1);
    assert_eq!(frame.height(), 2);
    assert_eq!(frame.format(), PixelFormat::Rgb8);
    assert_eq!(frame.timestamp_micros(), 33_333);
    assert_eq!(frame.data(), pixels);
    assert_eq!(frame.into_data(), pixels);
}

#[test]
fn a_video_frame_needs_exactly_the_bytes_of_its_pixels() {
    assert_eq!(PixelFormat::Rgb8.bytes_per_pixel(), 3);
    assert_eq!(PixelFormat::Rgba8.bytes_per_pixel(), 4);

    assert!(VideoFrame::new(2, 3, PixelFormat::Rgba8, vec![0; 24], 0).is_ok());
    for length in [0, 23, 25] {
        assert_eq!(
            VideoFrame::new(2, 3, PixelFormat::Rgba8, vec![0; length], 0),
            Err(VideoFrameError::DataLength {
                width: 2,
                height: 3,
                format: PixelFormat::Rgba8,
                expected: 24,
                actual: length
            })
        );
    }
}

#[test]
fn a_video_frame_has_at_least_one_pixel() {
    for (width, height) in [(0, 1), (1, 0), (0, 0)] {
        assert_eq!(
            VideoFrame::new(width, height, PixelFormat::Rgb8, Vec::new(), 0),
            Err(VideoFrameError::Empty)
        );
    }
}

#[test]
fn a_video_frame_too_large_to_measure_in_a_length_is_rejected_without_overflow() {
    let error = VideoFrame::new(u32::MAX, u32::MAX, PixelFormat::Rgba8, Vec::new(), 0).unwrap_err();

    assert_eq!(
        error.to_string(),
        "a 4294967295x4294967295 rgba8 video frame needs 73786976260478468100 bytes, got 0"
    );
}

#[test]
fn an_invalid_video_frame_does_not_deserialise() {
    for (frame, message) in [
        (
            json!({ "width": 1920, "height": 1080, "format": "rgba8", "data": "AA==", "timestamp_micros": 0 }),
            "a 1920x1080 rgba8 video frame needs 8294400 bytes, got 1",
        ),
        (
            json!({ "width": 4294967295u32, "height": 4294967295u32, "format": "rgba8", "data": "", "timestamp_micros": 0 }),
            "a 4294967295x4294967295 rgba8 video frame needs 73786976260478468100 bytes, got 0",
        ),
        (
            json!({ "width": 0, "height": 0, "format": "rgb8", "data": "", "timestamp_micros": 0 }),
            "video frame width and height must be greater than zero",
        ),
    ] {
        let error = serde_json::from_value::<VideoFrame>(frame).unwrap_err();
        assert_eq!(error.to_string(), message);
    }
}

#[test]
fn a_frame_with_an_unknown_field_does_not_deserialise() {
    let audio = json!({ "sample_rate": 16000, "channels": 1, "samples": "", "gain": 2 });
    assert!(serde_json::from_value::<AudioFrame>(audio).is_err());

    let video = json!({ "width": 1, "height": 1, "format": "rgb8", "data": "AAAA", "timestamp_micros": 0, "stride": 3 });
    assert!(serde_json::from_value::<VideoFrame>(video).is_err());
}
