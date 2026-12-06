//! Plays a recording through GStreamer's `playbin`, which File Transcription
//! already needs: it reads every format GStreamer knows and plays on the
//! desktop's audio server. The caller asks for the position and whether the
//! end came, as often as it shows them.

use std::path::Path;
use std::sync::OnceLock;
use std::time::Duration;

use gstreamer as gst;
use gstreamer::prelude::*;

use crate::i18n::tr_with;

/// What happened since the last look.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Ended,
    Failed(String),
}

pub struct Player {
    playbin: gst::Element,
    bus: gst::Bus,
}

impl Player {
    /// Loads the file at `path`, paused at its start.
    pub fn open(path: &Path) -> Result<Self, String> {
        let failed = |error: String| {
            tr_with(
                "The recording could not be played: {error}",
                &[("error", &error)],
            )
        };
        init().map_err(failed)?;
        let uri = gst::glib::filename_to_uri(path, None).map_err(|e| failed(e.to_string()))?;
        let playbin = gst::ElementFactory::make("playbin")
            .property("uri", uri.as_str())
            .build()
            .map_err(|_| failed("the GStreamer element playbin is missing".into()))?;
        // Audio only: a recording has no pictures, and nothing should open a
        // video window for a file that has some.
        playbin.set_property_from_str("flags", "audio+soft-volume");
        // The stream carries the mark of TypeWhisper's own sound, as in
        // History, so that a dictation's ducking leaves it as it is. The
        // sinks of PulseAudio and PipeWire take it as a stream property.
        playbin.connect("element-setup", false, |values| {
            let element = values.get(1).and_then(|v| v.get::<gst::Element>().ok());
            if let Some(element) = element
                && element
                    .find_property("stream-properties")
                    .is_some_and(|p| p.value_type() == gst::Structure::static_type())
            {
                let properties = gst::Structure::builder("properties")
                    .field(crate::sound::STREAM_MARKER, "1")
                    .build();
                element.set_property("stream-properties", properties);
            }
            None
        });
        let bus = playbin
            .bus()
            .ok_or_else(|| failed("playbin has no bus".into()))?;
        pause_or_stop(&playbin).map_err(failed)?;
        Ok(Self { playbin, bus })
    }

    pub fn play(&self) {
        let _ = self.playbin.set_state(gst::State::Playing);
    }

    pub fn pause(&self) {
        let _ = self.playbin.set_state(gst::State::Paused);
    }

    /// Whether it plays, or is about to.
    pub fn playing(&self) -> bool {
        let (_, current, pending) = self.playbin.state(gst::ClockTime::ZERO);
        pending == gst::State::Playing
            || (current == gst::State::Playing && pending == gst::State::VoidPending)
    }

    /// Whether it is still getting to a state or a place it was sent to, as
    /// after a seek: its position may not be known until then.
    pub fn settling(&self) -> bool {
        let (result, _, pending) = self.playbin.state(gst::ClockTime::ZERO);
        result == Ok(gst::StateChangeSuccess::Async) || pending != gst::State::VoidPending
    }

    pub fn position(&self) -> Option<Duration> {
        self.playbin
            .query_position::<gst::ClockTime>()
            .map(|t| Duration::from_nanos(t.nseconds()))
    }

    pub fn duration(&self) -> Option<Duration> {
        self.playbin
            .query_duration::<gst::ClockTime>()
            .map(|t| Duration::from_nanos(t.nseconds()))
    }

    pub fn seek(&self, to: Duration) {
        let to = gst::ClockTime::from_nseconds(to.as_nanos() as u64);
        let _ = self
            .playbin
            .seek_simple(gst::SeekFlags::FLUSH | gst::SeekFlags::KEY_UNIT, to);
    }

    /// The end or an error, once it came. After the end, playing starts
    /// again from the start.
    pub fn event(&self) -> Option<Event> {
        let message = self
            .bus
            .pop_filtered(&[gst::MessageType::Eos, gst::MessageType::Error])?;
        match message.view() {
            gst::MessageView::Eos(_) => {
                self.pause();
                self.seek(Duration::ZERO);
                Some(Event::Ended)
            }
            gst::MessageView::Error(error) => {
                let _ = self.playbin.set_state(gst::State::Null);
                Some(Event::Failed(error.error().to_string()))
            }
            _ => None,
        }
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        let _ = self.playbin.set_state(gst::State::Null);
    }
}

/// Pauses `playbin` at its start. When that fails, it would stay as far as
/// it got, with the file open; it is stopped then.
fn pause_or_stop(playbin: &gst::Element) -> Result<(), String> {
    playbin
        .set_state(gst::State::Paused)
        .map(drop)
        .map_err(|error| {
            let _ = playbin.set_state(gst::State::Null);
            error.to_string()
        })
}

fn init() -> Result<(), String> {
    static INIT: OnceLock<Result<(), String>> = OnceLock::new();
    INIT.get_or_init(|| gst::init().map_err(|e| e.to_string()))
        .clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_that_cannot_be_played_is_let_go() {
        init().unwrap();
        // A folder: the file source refuses it as it starts.
        let folder = std::env::temp_dir();
        let uri = gst::glib::filename_to_uri(&folder, None).unwrap();
        let playbin = gst::ElementFactory::make("playbin")
            .property("uri", uri.as_str())
            .build()
            .unwrap();
        assert!(pause_or_stop(&playbin).is_err());
        assert_eq!(playbin.current_state(), gst::State::Null);
        assert!(Player::open(&folder).is_err());
    }
}
