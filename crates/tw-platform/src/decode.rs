//! Reads the audio of audio and video files as 16 kHz mono samples, as the
//! engines take them, through GStreamer.
//!
//! GStreamer is on every Linux desktop and in the GNOME Flatpak runtime, and
//! it reads every container and audio codec its installed plugins know, so
//! the codecs are the distribution's. `uridecodebin` finds the demuxer and
//! the decoder; `audioconvert` and `audioresample` bring the first audio
//! stream to the engines' format. Video and subtitle streams are left
//! undecoded, which spares the work of decoding a film's pictures.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use gstreamer as gst;
use gstreamer::glib;
use gstreamer::prelude::*;

use crate::audio::SAMPLE_RATE;

/// Why a file gave no audio.
#[derive(Debug, Clone, PartialEq)]
pub enum DecodeError {
    /// GStreamer cannot be used, as when it is not installed.
    Unavailable(String),
    /// The file could not be opened or read.
    Unreadable(String),
    /// Not an audio or video file that GStreamer knows.
    NotMedia,
    /// GStreamer has no decoder for the file's audio. Names the codec when
    /// GStreamer does, such as "MPEG-4 AAC decoder".
    MissingCodec(Option<String>),
    /// The file has no audio stream.
    NoAudio,
    Cancelled,
}

impl std::fmt::Display for DecodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DecodeError::Unavailable(e) => write!(f, "GStreamer is not available: {e}"),
            DecodeError::Unreadable(e) => write!(f, "the file could not be read: {e}"),
            DecodeError::NotMedia => write!(f, "not an audio or video file"),
            DecodeError::MissingCodec(Some(codec)) => write!(f, "missing codec: {codec}"),
            DecodeError::MissingCodec(None) => write!(f, "missing codec"),
            DecodeError::NoAudio => write!(f, "the file has no audio"),
            DecodeError::Cancelled => write!(f, "cancelled"),
        }
    }
}

/// How often `decode` reports its progress.
const PROGRESS_INTERVAL: Duration = Duration::from_millis(250);
/// How long `decode` waits for GStreamer before it looks at `cancelled`.
const POLL: Duration = Duration::from_millis(100);
/// `GST_AUTOPLUG_SELECT_TRY` and `GST_AUTOPLUG_SELECT_SKIP` of decodebin.
const AUTOPLUG_TRY: i32 = 0;
const AUTOPLUG_SKIP: i32 = 2;

/// Reads the first audio stream of the file at `path` as 16 kHz mono
/// samples. Blocks until the whole file is read, so call it from a worker
/// thread. It reports the share read so far to `progress`, when the length
/// is known, and stops soon after `cancelled` turns true.
pub fn decode(
    path: &Path,
    cancelled: &AtomicBool,
    mut progress: impl FnMut(f64),
) -> Result<Vec<f32>, DecodeError> {
    init()?;
    let uri = glib::filename_to_uri(path, None)
        .map_err(|e| DecodeError::Unreadable(e.message().to_owned()))?;
    let pipeline = gst::Pipeline::new();
    let source = element("uridecodebin")?;
    source.set_property("uri", uri.as_str());
    let convert = element("audioconvert")?;
    let resample = element("audioresample")?;
    let sink = element("appsink")?;
    let caps = gst::Caps::builder("audio/x-raw")
        .field(
            "format",
            if cfg!(target_endian = "little") {
                "F32LE"
            } else {
                "F32BE"
            },
        )
        .field("rate", SAMPLE_RATE as i32)
        .field("channels", 1i32)
        .field("layout", "interleaved")
        .build();
    sink.set_property("caps", &caps);
    // As fast as the file can be read, not in real time.
    sink.set_property("sync", false);
    sink.set_property("emit-signals", true);
    pipeline
        .add_many([&source, &convert, &resample, &sink])
        .map_err(|e| DecodeError::Unavailable(e.to_string()))?;
    gst::Element::link_many([&convert, &resample, &sink])
        .map_err(|e| DecodeError::Unavailable(e.to_string()))?;

    let samples = Arc::new(Mutex::new(Vec::new()));
    let gathered = Arc::clone(&samples);
    sink.connect("new-sample", false, move |args| {
        let sink = args[0].get::<gst::Element>().ok()?;
        let Some(sample) = sink.emit_by_name::<Option<gst::Sample>>("pull-sample", &[]) else {
            return Some(gst::FlowReturn::Eos.to_value());
        };
        if let Some(buffer) = sample.buffer()
            && let Ok(map) = buffer.map_readable()
        {
            let (frames, _) = map.as_slice().as_chunks::<4>();
            gathered
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .extend(frames.iter().map(|b| f32::from_ne_bytes(*b)));
        }
        Some(gst::FlowReturn::Ok.to_value())
    });

    let linked = Arc::new(AtomicBool::new(false));
    let audio_in = convert
        .static_pad("sink")
        .expect("audioconvert has a sink pad");
    let found = Arc::clone(&linked);
    source.connect_pad_added(move |_, pad| {
        let caps = pad.current_caps().unwrap_or_else(|| pad.query_caps(None));
        // Only the first audio stream; the others stay unlinked.
        if is_raw_audio(&caps) && !audio_in.is_linked() && pad.link(&audio_in).is_ok() {
            found.store(true, Ordering::SeqCst);
        }
    });
    skip_picture_decoders(&source);

    let outcome = run(&pipeline, &linked, cancelled, &mut progress);
    let _ = pipeline.set_state(gst::State::Null);
    outcome?;
    let samples = std::mem::take(&mut *samples.lock().unwrap_or_else(PoisonError::into_inner));
    Ok(samples)
}

/// Plays the pipeline to its end, or until it fails or is cancelled.
fn run(
    pipeline: &gst::Pipeline,
    linked: &AtomicBool,
    cancelled: &AtomicBool,
    progress: &mut impl FnMut(f64),
) -> Result<(), DecodeError> {
    pipeline
        .set_state(gst::State::Playing)
        .map_err(|_| first_error(pipeline).unwrap_or(DecodeError::NotMedia))?;
    let bus = pipeline.bus().expect("a pipeline has a bus");
    // The audio codec GStreamer said it lacks, if any.
    let mut missing: Option<Option<String>> = None;
    let mut reported = Instant::now();
    loop {
        if cancelled.load(Ordering::SeqCst) {
            return Err(DecodeError::Cancelled);
        }
        if reported.elapsed() >= PROGRESS_INTERVAL {
            reported = Instant::now();
            let position = pipeline.query_position::<gst::ClockTime>();
            let duration = pipeline.query_duration::<gst::ClockTime>();
            if let (Some(position), Some(duration)) = (position, duration)
                && duration.nseconds() > 0
            {
                progress((position.nseconds() as f64 / duration.nseconds() as f64).clamp(0.0, 1.0));
            }
        }
        let Some(message) = bus.timed_pop(gst::ClockTime::from_mseconds(POLL.as_millis() as u64))
        else {
            continue;
        };
        match message.view() {
            gst::MessageView::Eos(_) => {
                return if linked.load(Ordering::SeqCst) {
                    Ok(())
                } else {
                    Err(missing.map_or(DecodeError::NoAudio, DecodeError::MissingCodec))
                };
            }
            gst::MessageView::Error(error) => {
                return Err(classify(
                    &error.error(),
                    missing,
                    linked.load(Ordering::SeqCst),
                ));
            }
            gst::MessageView::Element(element) => {
                if let Some(codec) = missing_audio_codec(element.structure()) {
                    missing = Some(codec);
                }
            }
            _ => {}
        }
    }
}

/// The error a pipeline that would not start posted on its bus.
fn first_error(pipeline: &gst::Pipeline) -> Option<DecodeError> {
    let bus = pipeline.bus()?;
    let message = bus.pop_filtered(&[gst::MessageType::Error])?;
    match message.view() {
        gst::MessageView::Error(error) => Some(classify(&error.error(), None, false)),
        _ => None,
    }
}

/// What a GStreamer error means for the user. `missing` is the audio codec
/// GStreamer said it lacks; without one, a missing plugin is the one for a
/// picture stream that was skipped on purpose, so the file has no audio.
fn classify(error: &glib::Error, missing: Option<Option<String>>, linked: bool) -> DecodeError {
    if let Some(codec) = missing {
        return DecodeError::MissingCodec(codec);
    }
    if error.kind::<gst::ResourceError>().is_some() {
        return DecodeError::Unreadable(error.message().to_owned());
    }
    if let Some(kind) = error.kind::<gst::StreamError>() {
        return match kind {
            gst::StreamError::TypeNotFound | gst::StreamError::WrongType => DecodeError::NotMedia,
            gst::StreamError::CodecNotFound if !linked => DecodeError::NoAudio,
            gst::StreamError::CodecNotFound => DecodeError::MissingCodec(None),
            _ => DecodeError::Unreadable(error.message().to_owned()),
        };
    }
    if error.kind::<gst::CoreError>() == Some(gst::CoreError::MissingPlugin) {
        return if linked {
            DecodeError::MissingCodec(None)
        } else {
            DecodeError::NoAudio
        };
    }
    DecodeError::Unreadable(error.message().to_owned())
}

/// The codec named in a `missing-plugin` message about an audio decoder:
/// `Some(name)`, with `None` for a name GStreamer does not know.
fn missing_audio_codec(structure: Option<&gst::StructureRef>) -> Option<Option<String>> {
    let structure = structure.filter(|s| s.name() == "missing-plugin")?;
    let caps = structure.get::<gst::Caps>("detail").ok()?;
    let audio = caps
        .structure(0)
        .is_some_and(|s| s.name().starts_with("audio/"));
    audio.then(|| structure.get::<String>("name").ok())
}

fn is_raw_audio(caps: &gst::CapsRef) -> bool {
    caps.structure(0)
        .is_some_and(|s| s.name().as_str() == "audio/x-raw")
}

/// Has `uridecodebin` leave video, image and subtitle streams encoded, as
/// nothing reads them.
fn skip_picture_decoders(source: &gst::Element) {
    // decodebin registers its result type with its class.
    let Some(results) = glib::Type::from_name("GstAutoplugSelectResult") else {
        return;
    };
    source.connect("autoplug-select", false, move |args| {
        let factory = args.get(3)?.get::<gst::ElementFactory>().ok()?;
        let class = factory
            .metadata(gst::ELEMENT_METADATA_KLASS)
            .unwrap_or_default();
        let picture = ["Video", "Image", "Subtitle"]
            .iter()
            .any(|kind| class.contains(kind));
        let result = if class.contains("Decoder") && picture {
            AUTOPLUG_SKIP
        } else {
            AUTOPLUG_TRY
        };
        glib::EnumClass::with_type(results)?.to_value(result)
    });
}

fn element(name: &str) -> Result<gst::Element, DecodeError> {
    gst::ElementFactory::make(name)
        .build()
        .map_err(|_| DecodeError::Unavailable(format!("the GStreamer element {name} is missing")))
}

fn init() -> Result<(), DecodeError> {
    static INIT: OnceLock<Result<(), String>> = OnceLock::new();
    INIT.get_or_init(|| gst::init().map_err(|e| e.to_string()))
        .clone()
        .map_err(DecodeError::Unavailable)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tw-decode-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A 16-bit PCM WAV file with a sine in every channel.
    fn write_wav(path: &Path, rate: u32, channels: u16, seconds: f64) {
        let frames = (f64::from(rate) * seconds) as u32;
        let data_len = frames * u32::from(channels) * 2;
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&(36 + data_len).to_le_bytes());
        bytes.extend_from_slice(b"WAVEfmt ");
        bytes.extend_from_slice(&16u32.to_le_bytes());
        bytes.extend_from_slice(&1u16.to_le_bytes());
        bytes.extend_from_slice(&channels.to_le_bytes());
        bytes.extend_from_slice(&rate.to_le_bytes());
        bytes.extend_from_slice(&(rate * u32::from(channels) * 2).to_le_bytes());
        bytes.extend_from_slice(&(channels * 2).to_le_bytes());
        bytes.extend_from_slice(&16u16.to_le_bytes());
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&data_len.to_le_bytes());
        for frame in 0..frames {
            let t = f64::from(frame) / f64::from(rate);
            let value = ((t * 440.0 * std::f64::consts::TAU).sin() * 0.5 * 32767.0) as i16;
            for _ in 0..channels {
                bytes.extend_from_slice(&value.to_le_bytes());
            }
        }
        std::fs::write(path, bytes).unwrap();
    }

    #[test]
    fn reads_a_stereo_file_as_16_khz_mono() {
        let dir = temp_dir("stereo");
        let path = dir.join("tone 1 & 2.wav");
        write_wav(&path, 48_000, 2, 1.5);
        let mut reports = Vec::new();
        let samples = decode(&path, &AtomicBool::new(false), |p| reports.push(p)).unwrap();
        let expected = (SAMPLE_RATE as f64 * 1.5) as usize;
        assert!(samples.len().abs_diff(expected) < 200, "{}", samples.len());
        let peak = samples.iter().fold(0.0f32, |m, s| m.max(s.abs()));
        assert!((0.4..0.6).contains(&peak), "{peak}");
        assert!(reports.iter().all(|p| (0.0..=1.0).contains(p)));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn explains_files_it_cannot_read() {
        let dir = temp_dir("errors");
        let missing = decode(&dir.join("gone.wav"), &AtomicBool::new(false), |_| {});
        assert!(
            matches!(missing, Err(DecodeError::Unreadable(_))),
            "{missing:?}"
        );
        let text = dir.join("notes.mp3");
        std::fs::write(
            &text,
            "These are no sounds, only words in a file.\n".repeat(50),
        )
        .unwrap();
        let not_media = decode(&text, &AtomicBool::new(false), |_| {});
        assert_eq!(not_media, Err(DecodeError::NotMedia));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Encodes a second and a half of a 440 Hz tone at half scale, stereo at
    /// 44.1 kHz, with the GStreamer elements in `encoder`.
    fn encode(path: &Path, encoder: &str) {
        init().unwrap();
        let description = format!(
            "audiotestsrc num-buffers=15 samplesperbuffer=4410 freq=440 volume=0.5 \
             ! audio/x-raw,rate=44100,channels=2 ! audioconvert ! audioresample \
             ! {encoder} ! filesink location={}",
            path.display()
        );
        let pipeline = gst::parse::launch(&description).expect(encoder);
        pipeline.set_state(gst::State::Playing).unwrap();
        let end = pipeline.bus().unwrap().timed_pop_filtered(
            gst::ClockTime::from_seconds(30),
            &[gst::MessageType::Eos, gst::MessageType::Error],
        );
        pipeline.set_state(gst::State::Null).unwrap();
        assert_eq!(
            end.map(|m| m.type_()),
            Some(gst::MessageType::Eos),
            "{encoder}"
        );
    }

    #[test]
    fn reads_the_compressed_formats_that_libsndfile_read() {
        let dir = temp_dir("compressed");
        for (name, encoder) in [
            ("tone.flac", "flacenc"),
            ("tone.ogg", "vorbisenc ! oggmux"),
            ("tone.opus", "opusenc ! oggmux"),
            ("tone.mp3", "lamemp3enc"),
        ] {
            let path = dir.join(name);
            encode(&path, encoder);
            let samples = decode(&path, &AtomicBool::new(false), |_| {}).unwrap();
            let expected = (SAMPLE_RATE as f64 * 1.5) as usize;
            // Lossy codecs add a frame or two at the edges.
            assert!(
                samples.len().abs_diff(expected) < 1600,
                "{name}: {}",
                samples.len()
            );
            let peak = samples.iter().fold(0.0f32, |m, s| m.max(s.abs()));
            assert!((0.4..0.6).contains(&peak), "{name}: {peak}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn stops_when_cancelled() {
        let dir = temp_dir("cancel");
        let path = dir.join("long.wav");
        write_wav(&path, 16_000, 1, 2.0);
        let cancelled = decode(&path, &AtomicBool::new(true), |_| {});
        assert_eq!(cancelled, Err(DecodeError::Cancelled));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn hears_a_missing_audio_codec_but_not_a_skipped_video_one() {
        let message = |detail: &str| {
            gst::Structure::builder("missing-plugin")
                .field("type", "decoder")
                .field("detail", gst::Caps::new_empty_simple(detail))
                .field("name", "Some decoder")
                .build()
        };
        init().unwrap();
        let audio = message("audio/mpeg");
        assert_eq!(
            missing_audio_codec(Some(&*audio)),
            Some(Some("Some decoder".into()))
        );
        let video = message("video/x-h264");
        assert_eq!(missing_audio_codec(Some(&*video)), None);
        let other = gst::Structure::new_empty("progress");
        assert_eq!(missing_audio_codec(Some(&*other)), None);
    }
}
