//! Plays a recording through GStreamer's `playbin`, which File Transcription
//! already needs: it reads every format GStreamer knows and plays on the
//! desktop's audio server.
//!
//! [`Playback`] runs the player on a thread of its own, as opening the file,
//! a seek and stopping read the file or wait for the thread that reads it,
//! and a file in a network folder that stopped answering would hold up the
//! caller as long. The caller sends what it wants and asks for the position
//! and whether the end came, as often as it shows them.

use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, mpsc};
use std::time::Duration;

use gstreamer as gst;
use gstreamer::prelude::*;

/// How often the player's thread looks at the player while it plays or
/// gets somewhere.
const LOOK_EVERY: Duration = Duration::from_millis(50);

/// What happened since the last look.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Ended,
    /// The file could not be opened or played, and why.
    Failed(String),
}

pub struct Player {
    playbin: gst::Element,
    bus: gst::Bus,
}

impl Player {
    /// Loads the file at `path`, paused at its start. The error says what
    /// went wrong, for the caller to put in its own words.
    pub fn open(path: &Path) -> Result<Self, String> {
        init()?;
        let uri = gst::glib::filename_to_uri(path, None).map_err(|e| e.to_string())?;
        let playbin = gst::ElementFactory::make("playbin")
            .property("uri", uri.as_str())
            .build()
            .map_err(|_| "the GStreamer element playbin is missing".to_owned())?;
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
            .ok_or_else(|| "playbin has no bus".to_owned())?;
        pause_or_stop(&playbin)?;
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

enum Command {
    Play,
    Pause,
    Seek(Duration),
}

/// What the player's thread last saw, and what the caller asked of it.
#[derive(Default)]
struct Shared {
    /// The thread is done opening the file, whether that worked or not.
    opened: bool,
    playing: bool,
    settling: bool,
    position: Option<Duration>,
    duration: Option<Duration>,
    event: Option<Event>,
    /// The commands sent, and those the thread carried out.
    sent: u64,
    done: u64,
    /// What the last Play or Pause asked for, and its number among the
    /// commands sent: it counts until `done` gets there.
    wanted: Option<bool>,
    wanted_at: u64,
    /// The caller let the player go: the thread does nothing more with it.
    closed: bool,
}

/// A [`Player`] on a thread of its own. Dropping it never waits: the thread
/// stops the player once it is free, as after a file that does not answer
/// answers again.
pub struct Playback {
    commands: mpsc::Sender<Command>,
    shared: Arc<Mutex<Shared>>,
}

impl Playback {
    /// Starts loading the file at `path` on a thread of its own, paused at
    /// its start. A file that cannot be played comes as [`Event::Failed`].
    pub fn open(path: &Path) -> std::io::Result<Self> {
        let (commands, inbox) = mpsc::channel();
        let shared = Arc::new(Mutex::new(Shared::default()));
        let path = path.to_owned();
        let theirs = Arc::clone(&shared);
        std::thread::Builder::new()
            .name("tw-player".into())
            .spawn(move || run(&path, &inbox, &theirs))?;
        Ok(Self { commands, shared })
    }

    pub fn play(&self) {
        self.send(Command::Play, Some(true));
    }

    pub fn pause(&self) {
        self.send(Command::Pause, Some(false));
    }

    pub fn seek(&self, to: Duration) {
        self.send(Command::Seek(to), None);
    }

    fn send(&self, command: Command, wanted: Option<bool>) {
        let mut shared = lock(&self.shared);
        shared.sent += 1;
        if wanted.is_some() {
            shared.wanted = wanted;
            shared.wanted_at = shared.sent;
        }
        let _ = self.commands.send(command);
    }

    /// Whether it plays, or is about to: also what the last Play or Pause
    /// asked for, until the thread got to it.
    pub fn playing(&self) -> bool {
        let shared = lock(&self.shared);
        match shared.wanted {
            Some(wanted) if shared.done < shared.wanted_at => wanted,
            _ => shared.playing,
        }
    }

    /// Whether it is still opening the file or getting to a state or a
    /// place it was sent to: its position may not be known until then.
    pub fn settling(&self) -> bool {
        let shared = lock(&self.shared);
        !shared.opened || shared.done < shared.sent || shared.settling
    }

    pub fn position(&self) -> Option<Duration> {
        lock(&self.shared).position
    }

    pub fn duration(&self) -> Option<Duration> {
        lock(&self.shared).duration
    }

    /// The end or a failure, once it came. After the end, playing starts
    /// again from the start.
    pub fn event(&self) -> Option<Event> {
        lock(&self.shared).event.take()
    }

    /// Whether an end or a failure came that [`Playback::event`] has not
    /// taken yet: it may come just after the caller looked, together with
    /// the player stopping.
    pub fn pending(&self) -> bool {
        lock(&self.shared).event.is_some()
    }
}

impl Drop for Playback {
    fn drop(&mut self) {
        lock(&self.shared).closed = true;
    }
}

fn lock(shared: &Mutex<Shared>) -> MutexGuard<'_, Shared> {
    shared.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The player's thread: opens the file, then carries out what the caller
/// sends and tells what the player does, until the caller lets it go.
fn run(path: &Path, inbox: &mpsc::Receiver<Command>, shared: &Mutex<Shared>) {
    let player = match Player::open(path) {
        Ok(player) => player,
        Err(error) => {
            let mut shared = lock(shared);
            shared.opened = true;
            shared.event = Some(Event::Failed(error));
            return;
        }
    };
    lock(shared).opened = true;
    // Looks at the player again only while something can change by itself.
    let mut busy = true;
    loop {
        let first = if busy {
            match inbox.recv_timeout(LOOK_EVERY) {
                Ok(command) => Some(command),
                Err(mpsc::RecvTimeoutError::Timeout) => None,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
        } else {
            match inbox.recv() {
                Ok(command) => Some(command),
                Err(mpsc::RecvError) => break,
            }
        };
        if lock(shared).closed {
            break;
        }
        // Only the last seek counts: on a disk that does not answer, each
        // one waits for the read before it.
        let mut done = 0;
        let mut seek = None;
        let mut wanted = None;
        for command in first.into_iter().chain(inbox.try_iter()) {
            done += 1;
            match command {
                Command::Seek(to) => seek = Some(to),
                Command::Play => wanted = Some(true),
                Command::Pause => wanted = Some(false),
            }
        }
        if let Some(to) = seek {
            player.seek(to);
            // The caller may have let it go while the seek waited.
            if lock(shared).closed {
                break;
            }
        }
        match wanted {
            Some(true) => player.play(),
            Some(false) => player.pause(),
            None => {}
        }
        // Asked before the lock is taken, as the player may take a while.
        let event = player.event();
        let playing = player.playing();
        let settling = player.settling();
        let position = player.position();
        let duration = player.duration();
        let mut shared = lock(shared);
        if shared.closed {
            break;
        }
        if event.is_some() {
            shared.event = event;
        }
        shared.playing = playing;
        shared.settling = settling;
        shared.position = position;
        shared.duration = duration;
        shared.done += done;
        busy = playing || settling;
    }
    // Stopped here, as stopping waits for the thread that reads the file.
    drop(player);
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
    fn a_seek_after_the_end_does_not_bring_back_the_last_play() {
        let (commands, _inbox) = mpsc::channel();
        let shared = Shared {
            opened: true,
            ..Shared::default()
        };
        let playback = Playback {
            commands,
            shared: Arc::new(Mutex::new(shared)),
        };
        playback.play();
        assert!(playback.playing());
        // The thread played the file to its end.
        {
            let mut shared = lock(&playback.shared);
            shared.done = shared.sent;
            shared.playing = false;
        }
        assert!(!playback.playing());
        // A seek the thread has not got to yet is no Play.
        playback.seek(Duration::from_secs(1));
        assert!(!playback.playing());
        playback.play();
        assert!(playback.playing());
        playback.pause();
        assert!(!playback.playing());
    }

    #[test]
    fn an_event_not_taken_yet_is_pending() {
        let (commands, _inbox) = mpsc::channel();
        let playback = Playback {
            commands,
            shared: Arc::new(Mutex::new(Shared::default())),
        };
        assert!(!playback.pending());
        lock(&playback.shared).event = Some(Event::Ended);
        assert!(playback.pending());
        assert!(matches!(playback.event(), Some(Event::Ended)));
        assert!(!playback.pending());
    }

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

    /// Waits at most `limit` for `done`.
    fn within(limit: Duration, mut done: impl FnMut() -> bool) -> bool {
        let deadline = std::time::Instant::now() + limit;
        while std::time::Instant::now() < deadline {
            if done() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        done()
    }

    #[test]
    fn a_file_that_cannot_be_played_comes_as_a_failure() {
        let playback = Playback::open(&std::env::temp_dir()).unwrap();
        let mut event = None;
        assert!(within(Duration::from_secs(10), || {
            event = playback.event();
            event.is_some()
        }));
        assert!(matches!(event, Some(Event::Failed(_))));
        assert!(!playback.settling());
    }

    #[test]
    fn a_file_that_does_not_answer_holds_up_only_the_players_thread() {
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::OpenOptionsExt;

        let dir = std::env::temp_dir().join(format!("tw-playback-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // A pipe without a writer: opening it waits, as a file in a network
        // folder that stopped answering does.
        let fifo = dir.join("recording.wav");
        let c_path = std::ffi::CString::new(fifo.as_os_str().as_bytes()).unwrap();
        // SAFETY: the path is a valid C string for the call.
        assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o644) }, 0);

        let started = std::time::Instant::now();
        let playback = Playback::open(&fifo).unwrap();
        playback.play();
        assert!(playback.playing());
        playback.seek(Duration::from_secs(3));
        playback.pause();
        assert!(!playback.playing());
        assert!(playback.settling());
        assert_eq!(playback.position(), None);
        assert_eq!(playback.event(), None);
        let shared = Arc::clone(&playback.shared);
        drop(playback);
        assert!(started.elapsed() < Duration::from_secs(1));

        // Once the pipe answers, the thread lets the player go. The file
        // source may open it more than once, so a writer comes by until
        // then; each one wakes whoever waits to open the pipe.
        assert!(within(Duration::from_secs(10), || {
            let _ = std::fs::OpenOptions::new()
                .write(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(&fifo);
            Arc::strong_count(&shared) == 1
        }));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
