//! The Recorder: the microphone and the system audio, mixed or on separate
//! channels, into a WAV file, as on macOS. Linux records the system audio
//! from the monitor of the default output, which PipeWire and PulseAudio
//! offer as a source like a microphone.
//!
//! Each source has a thread that reads its stream; a writer thread mixes
//! what both delivered, each frame in its place by when it came, and writes
//! it as it comes, sealing the file every second. A pause ends the streams,
//! as on Windows, so the microphone is free meanwhile; resuming opens them
//! again and the file goes on without a gap. A source that fails leaves its
//! channel silent while the other goes on; once all have failed, the
//! recording ends by itself.
//!
//! TypeWhisper's own cues, such as those of a dictation meanwhile, are kept
//! out of the system audio, as on macOS (see `cues`).

mod cues;
mod mix;
mod stream;
pub mod wav;

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::audio::LevelMeter;
use crate::i18n::{tr, tr_with};
use cues::{Cues, Heard};
use mix::{Mixer, Placement};
use stream::{DEFAULT_MONITOR, Input};
use wav::{FileId, WavWriter};

/// The rate of the Recorder's files, as on macOS.
pub const RATE: u32 = 48_000;
/// The files are stereo, as on macOS: separate tracks need two channels.
pub const CHANNELS: u16 = 2;
/// The longest recording, a little below what a WAV file can hold at this
/// rate: 6 hours.
pub const LONGEST: Duration = Duration::from_secs(6 * 60 * 60);
/// The longest a source's thread waits for the audio server at a time, so
/// that a pause or a stop ends its stream soon.
const POLL: Duration = Duration::from_millis(50);
/// How often the writer mixes what came.
const TICK: Duration = Duration::from_millis(100);
/// How often the writer puts the sizes in the file's header.
const SEAL_EVERY: Duration = Duration::from_secs(1);
/// How long the end of a segment waits for the audio server to say whether
/// the playback streams that appeared or changed just before are cues, so
/// that another app's sound there is not kept out.
const LOOKUP_WAIT: Duration = Duration::from_millis(250);

/// How the sources share the file's channels. The macOS values.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tracks {
    /// Both sources on both channels.
    #[default]
    Mixed,
    /// The microphone left, the system audio right.
    Separate,
}

impl Tracks {
    pub const ALL: [Tracks; 2] = [Tracks::Mixed, Tracks::Separate];

    pub fn raw(self) -> &'static str {
        match self {
            Tracks::Mixed => "mixed",
            Tracks::Separate => "separate",
        }
    }

    pub fn from_raw(raw: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|t| t.raw() == raw)
    }
}

/// How much echo handling turns the microphone down while the system audio
/// is loud, in mixed recordings. The macOS values.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EchoHandling {
    #[default]
    Aggressive,
    Medium,
    Off,
}

impl EchoHandling {
    pub const ALL: [EchoHandling; 3] = [
        EchoHandling::Aggressive,
        EchoHandling::Medium,
        EchoHandling::Off,
    ];

    pub fn raw(self) -> &'static str {
        match self {
            EchoHandling::Aggressive => "aggressive",
            EchoHandling::Medium => "medium",
            EchoHandling::Off => "off",
        }
    }

    pub fn from_raw(raw: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|e| e.raw() == raw)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Microphone,
    SystemAudio,
}

/// What a recording records.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Options {
    /// The microphone, as a PulseAudio source name or `Some(None)` for the
    /// default input; `None` without the microphone.
    pub microphone: Option<Option<String>>,
    /// The system audio, from the monitor of the default output.
    pub system_audio: bool,
    pub tracks: Tracks,
    pub echo: EchoHandling,
}

/// A recording that was saved.
#[derive(Clone, Debug, PartialEq)]
pub struct Saved {
    pub path: PathBuf,
    pub seconds: f64,
    /// Its file, whatever its name, so that a later file of the same name
    /// is not taken for it.
    pub file: FileId,
}

/// How a recording ended.
#[derive(Debug, Default)]
pub struct Outcome {
    /// The file, unless nothing was recorded; then it was removed.
    pub saved: Option<Saved>,
    /// Why it ended before it was stopped, or what went wrong with its file.
    pub problem: Option<String>,
}

/// What the threads of a recording share.
struct Shared {
    mixer: Mutex<Mixer>,
    microphone_level: LevelMeter,
    system_level: LevelMeter,
    /// The frames in the file.
    frames: AtomicU64,
    paused: AtomicBool,
    /// The recording ended by itself; [`Session::stop`] returns why.
    ended: AtomicBool,
    /// The file was not written for so long that the sources stopped.
    stalled: AtomicBool,
    /// The sources whose stream failed in this segment, and why.
    lost: Mutex<Vec<(Source, String)>>,
}

impl Shared {
    fn new(options: &Options) -> Self {
        Self {
            mixer: Mutex::new(Mixer::new(
                options.microphone.is_some(),
                options.system_audio,
                options.tracks,
                options.echo,
            )),
            microphone_level: LevelMeter::default(),
            system_level: LevelMeter::default(),
            frames: AtomicU64::new(0),
            paused: AtomicBool::new(false),
            ended: AtomicBool::new(false),
            stalled: AtomicBool::new(false),
            lost: Mutex::default(),
        }
    }

    fn mixer(&self) -> MutexGuard<'_, Mixer> {
        self.mixer.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn lost(&self) -> MutexGuard<'_, Vec<(Source, String)>> {
        self.lost.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The stream of `source` failed: its channel is silent from here on
    /// in this segment.
    fn lose(&self, source: Source, error: String) {
        self.mixer().fail(source);
        self.lost().push((source, error));
    }

    fn level(&self, source: Source) -> &LevelMeter {
        match source {
            Source::Microphone => &self.microphone_level,
            Source::SystemAudio => &self.system_level,
        }
    }
}

enum Command {
    Pause,
    Resume,
    Stop,
}

/// A running recording. Dropping it stops it, as [`Session::stop`] does.
pub struct Session {
    shared: Arc<Shared>,
    commands: mpsc::Sender<Command>,
    writer: Option<JoinHandle<Outcome>>,
    /// Ends once the writer is done.
    done: mpsc::Receiver<()>,
    /// The file it writes, whatever it is named later.
    file: Option<FileId>,
}

impl Session {
    /// Creates the file at `path`, which must not exist yet, and starts
    /// recording into it. The sources open on threads of their own; one that
    /// cannot be opened shows in [`Session::lost`].
    pub fn start(path: &Path, options: Options) -> Result<Self, String> {
        if options.microphone.is_none() && !options.system_audio {
            return Err(tr("Turn on the microphone or the system audio to record."));
        }
        let writer = WavWriter::create(path, RATE, CHANNELS).map_err(|e| {
            tr_with(
                "The recording could not be saved: {error}",
                &[("error", &e.to_string())],
            )
        })?;
        let file = writer.id().ok();
        let shared = Arc::new(Shared::new(&options));
        let path = path.to_owned();
        let engine = Arc::clone(&shared);
        let mut session = Self::spawn(shared, move |inbox| {
            write(&engine, inbox, writer, &path, &options)
        })
        .map_err(|error| {
            tr_with(
                "Could not start the recorder: {error}",
                &[("error", &error.to_string())],
            )
        })?;
        session.file = file;
        Ok(session)
    }

    /// The file it writes, also once a file manager renamed it.
    pub fn file(&self) -> Option<FileId> {
        self.file
    }

    /// Runs `writer` on a thread of its own, with the commands for it.
    fn spawn(
        shared: Arc<Shared>,
        writer: impl FnOnce(&mpsc::Receiver<Command>) -> Outcome + Send + 'static,
    ) -> io::Result<Self> {
        let (commands, inbox) = mpsc::channel();
        let (finished, done) = mpsc::channel::<()>();
        let writer = std::thread::Builder::new()
            .name("tw-rec-writer".into())
            .spawn(move || {
                // Ends `done` once the writer returns, or fails.
                let _finished = finished;
                writer(&inbox)
            })?;
        Ok(Self {
            shared,
            commands,
            writer: Some(writer),
            done,
            file: None,
        })
    }

    /// Ends the streams; the microphone is free until [`Session::resume`].
    pub fn pause(&self) {
        let _ = self.commands.send(Command::Pause);
    }

    /// Opens the streams again and goes on where the pause began.
    pub fn resume(&self) {
        let _ = self.commands.send(Command::Resume);
    }

    pub fn paused(&self) -> bool {
        self.shared.paused.load(Ordering::Acquire)
    }

    /// The length of what is in the file.
    pub fn seconds(&self) -> f64 {
        self.shared.frames.load(Ordering::Relaxed) as f64 / f64::from(RATE)
    }

    pub fn level(&self, source: Source) -> f32 {
        self.shared.level(source).level()
    }

    /// The sources whose stream failed since the recording started or
    /// resumed, and why. Their channel is silent meanwhile.
    pub fn lost(&self) -> Vec<(Source, String)> {
        self.shared.lost().clone()
    }

    /// The recording ended by itself, as when every source failed or it
    /// reached [`LONGEST`], or its file was not written for so long that the
    /// sources stopped. [`Session::stop`] says why.
    pub fn ended(&self) -> bool {
        self.shared.ended.load(Ordering::Acquire) || self.shared.stalled.load(Ordering::Acquire)
    }

    /// Stops the recording and closes its file. Waits for the threads, a
    /// moment, and for the file to reach the disk, so call it from a worker
    /// thread.
    pub fn stop(mut self) -> Outcome {
        self.finish()
    }

    /// Stops the recording as [`Session::stop`] does, but waits at most
    /// `limit`: `None` when its file was not closed by then, as when its
    /// disk stopped answering. The writer then closes it on its own, once
    /// the disk lets it.
    pub fn stop_within(mut self, limit: Duration) -> Option<Outcome> {
        let _ = self.commands.send(Command::Stop);
        if self.done.recv_timeout(limit) == Err(mpsc::RecvTimeoutError::Timeout) {
            // Nobody waits for it any more, also not when this is dropped.
            self.writer = None;
            return None;
        }
        Some(self.finish())
    }

    fn finish(&mut self) -> Outcome {
        let _ = self.commands.send(Command::Stop);
        self.writer
            .take()
            .and_then(|writer| writer.join().ok())
            .unwrap_or_else(|| Outcome {
                saved: None,
                problem: Some(tr("The recorder stopped unexpectedly.")),
            })
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if self.writer.is_some() {
            let _ = self.finish();
        }
    }
}

/// The threads that read the sources between a start or resume and the
/// next pause or stop.
struct Segment {
    running: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
}

impl Segment {
    fn start(shared: &Arc<Shared>, options: &Options) -> Self {
        // The segment's timeline begins here, for every source.
        let started = Instant::now();
        let running = Arc::new(AtomicBool::new(true));
        let mut threads = Vec::new();
        let sources = [
            options
                .microphone
                .as_ref()
                .map(|source| (Source::Microphone, source.clone())),
            options
                .system_audio
                .then(|| (Source::SystemAudio, Some(DEFAULT_MONITOR.to_owned()))),
        ];
        for (source, name) in sources.into_iter().flatten() {
            let reader = Arc::clone(shared);
            let flag = Arc::clone(&running);
            let spawned = std::thread::Builder::new()
                .name("tw-rec-source".into())
                .spawn(move || read(&reader, source, name.as_deref(), started, &flag));
            match spawned {
                Ok(thread) => threads.push(thread),
                Err(error) => shared.lose(source, error.to_string()),
            }
        }
        Self { running, threads }
    }

    /// Ends the streams and waits for their threads, which let go of the
    /// audio server within [`POLL`].
    fn end(self) {
        self.running.store(false, Ordering::Release);
        for thread in self.threads {
            let _ = thread.join();
        }
    }
}

/// Reads `source` into the mixer until the segment ends or its stream fails.
/// Each frame goes to its place on the timeline of the segment, which began
/// at `started`. The system audio passes through [`Cues`] on its way.
fn read(
    shared: &Shared,
    source: Source,
    name: Option<&str>,
    started: Instant,
    running: &AtomicBool,
) {
    let wanted = || running.load(Ordering::Acquire) && !shared.stalled.load(Ordering::Acquire);
    let stream_name = match source {
        Source::Microphone => "Recorder Microphone",
        Source::SystemAudio => "Recorder System Audio",
    };
    let channels = mix::channels(source);
    let width = usize::from(channels);
    let mut placement = Placement::new(started);
    // The frames given to the mixer so far, and those after them that wait
    // until their place is known.
    let mut delivered = 0u64;
    let mut held = Vec::new();
    let mut deliver = |samples: &[f32], placement: &mut Placement| {
        if !samples.is_empty() {
            shared.level(source).set(crate::audio::level_of(samples));
            held.extend_from_slice(samples);
        }
        let known = placement.known().saturating_sub(delivered);
        let frames = (held.len() / width).min(usize::try_from(known).unwrap_or(usize::MAX));
        if frames == 0 {
            return;
        }
        let mut mixer = shared.mixer();
        for run in placement.runs(delivered, frames as u64) {
            let part = &held[run.skip * width..(run.skip + run.frames) * width];
            if !mixer.push(source, run.place, part) {
                // The file has not been written for a minute: the sources
                // stop rather than fill the memory.
                shared.stalled.store(true, Ordering::Release);
            }
        }
        drop(mixer);
        held.drain(..frames * width);
        delivered += frames as u64;
    };
    let mut cues = None;
    let result = (|| {
        let Some(mut input) = Input::open(name, stream_name, channels, &wanted)? else {
            return Ok(());
        };
        if source == Source::SystemAudio {
            match input.watch_cues(&wanted) {
                Ok(true) => cues = Some(Cues::new(width)),
                Ok(false) => return Ok(()),
                // Better the cues in the recording than no system audio.
                Err(error) => eprintln!("typewhisper: recorder: the cues stay in: {error}"),
            }
        }
        let mut samples = Vec::with_capacity(4096);
        let mut released = Vec::with_capacity(4096);
        while wanted() {
            samples.clear();
            input.read(&mut samples)?;
            placement.read((samples.len() / width) as u64, Instant::now());
            match cues.as_mut() {
                Some(cues) => {
                    for heard in input.heard() {
                        cues.hear(heard);
                    }
                    cues.push(&samples);
                    released.clear();
                    cues.release(&mut released);
                    deliver(&released, &mut placement);
                }
                None => deliver(&samples, &mut placement),
            }
        }
        // Streams that appeared just before the end are looked up first, so
        // that only cues are kept out there.
        if let Some(cues) = cues.as_mut() {
            settle(cues, LOOKUP_WAIT, || {
                input.listen().ok()?;
                Some(input.heard())
            });
        }
        Ok::<(), String>(())
    })();
    // What was held back comes before the end of the stream, or its failure.
    placement.finish();
    let mut rest = Vec::new();
    if let Some(mut cues) = cues {
        cues.flush(&mut rest);
    }
    deliver(&rest, &mut placement);
    shared.level(source).set(0.0);
    if let Err(error) = result {
        shared.lose(source, error);
    }
}

/// Hears what `poll` brings until every playback stream that appeared or
/// changed is known to be a cue or not, for at most `limit`, or until the
/// stream ends, which `poll` says with `None`. Those still not known count
/// as cues when the rest goes out.
fn settle(cues: &mut Cues, limit: Duration, mut poll: impl FnMut() -> Option<Vec<Heard>>) {
    let deadline = Instant::now() + limit;
    while cues.undecided() && Instant::now() < deadline {
        let Some(heard) = poll() else {
            return;
        };
        for heard in heard {
            cues.hear(heard);
        }
    }
}

/// Why a source's channel is silent.
pub fn lost_text(source: Source, error: &str) -> String {
    match source {
        Source::Microphone => tr_with("The microphone stopped: {error}", &[("error", error)]),
        Source::SystemAudio => tr_with("The system audio stopped: {error}", &[("error", error)]),
    }
}

/// Why a recording ended before it was stopped.
enum Ending {
    /// Every source failed.
    Lost(Vec<(Source, String)>),
    TooLong,
    /// The file could not be written.
    Unwritable(String),
    /// The file was not written for so long that the sources stopped.
    Stalled,
}

impl Ending {
    fn text(&self) -> String {
        match self {
            Ending::Lost(lost) => lost
                .iter()
                .map(|(source, error)| lost_text(*source, error))
                .collect::<Vec<_>>()
                .join(" "),
            Ending::TooLong => tr("The recording reached 6 hours and stopped."),
            Ending::Unwritable(error) => tr_with(
                "The recording could not be saved: {error}",
                &[("error", error)],
            ),
            Ending::Stalled => {
                tr("The recording stopped because its file could not be written for a minute.")
            }
        }
    }
}

/// What a recording that ended says: why it ended before it was stopped,
/// and why its file could not be closed, if it could not.
fn problem(ending: Option<Ending>, closing: Option<io::Error>) -> Option<String> {
    let unwritable = closing.map(|error| Ending::Unwritable(error.to_string()));
    match (ending, unwritable) {
        // The file failed before; closing it says no more.
        (Some(ending @ Ending::Unwritable(_)), _) => Some(ending.text()),
        (Some(ending), Some(unwritable)) => {
            Some(format!("{} {}", ending.text(), unwritable.text()))
        }
        (ending, unwritable) => ending.or(unwritable).map(|ending| ending.text()),
    }
}

/// The writer: mixes what the sources delivered, writes it and seals the
/// file, and carries out the commands, until a stop or until it ends by
/// itself.
fn write(
    shared: &Arc<Shared>,
    commands: &mpsc::Receiver<Command>,
    mut file: WavWriter,
    path: &Path,
    options: &Options,
) -> Outcome {
    let longest = LONGEST.as_secs() * u64::from(RATE);
    let mut segment = Some(Segment::start(shared, options));
    let mut frames = Vec::new();
    let mut sealed = Instant::now();
    // Mixes and writes, a second at a time; `flush` takes what only some
    // sources delivered.
    let mut drain = |file: &mut WavWriter, flush: bool| -> Result<(), Ending> {
        loop {
            frames.clear();
            let taken = shared.mixer().take(&mut frames, flush);
            let room = (longest - file.frames().min(longest)) as usize * usize::from(CHANNELS);
            frames.truncate(room);
            file.write(&frames)
                .map_err(|e| Ending::Unwritable(e.to_string()))?;
            shared.frames.store(file.frames(), Ordering::Relaxed);
            if taken < mix::TAKE_AT_MOST || file.frames() >= longest {
                return Ok(());
            }
        }
    };
    let ending = loop {
        let command = match commands.recv_timeout(TICK) {
            Ok(command) => Some(command),
            Err(mpsc::RecvTimeoutError::Timeout) => None,
            Err(mpsc::RecvTimeoutError::Disconnected) => Some(Command::Stop),
        };
        let stop = matches!(command, Some(Command::Stop));
        if (stop || matches!(command, Some(Command::Pause)))
            && let Some(running) = segment.take()
        {
            running.end();
            if let Err(ending) = drain(&mut file, true) {
                break Some(ending);
            }
            shared.paused.store(!stop, Ordering::Release);
        }
        if stop {
            break None;
        }
        if matches!(command, Some(Command::Resume)) && segment.is_none() {
            shared.mixer().restart();
            shared.lost().clear();
            segment = Some(Segment::start(shared, options));
            shared.paused.store(false, Ordering::Release);
        }
        if segment.is_some() {
            let all_failed = shared.mixer().all_failed();
            let stalled = shared.stalled.load(Ordering::Acquire);
            if let Err(ending) = drain(&mut file, all_failed || stalled) {
                break Some(ending);
            }
            if stalled {
                break Some(Ending::Stalled);
            }
            if all_failed {
                break Some(Ending::Lost(shared.lost().clone()));
            }
            if file.frames() >= longest {
                break Some(Ending::TooLong);
            }
        }
        if sealed.elapsed() >= SEAL_EVERY {
            if let Err(error) = file.seal() {
                break Some(Ending::Unwritable(error.to_string()));
            }
            sealed = Instant::now();
        }
    };
    if let Some(running) = segment.take() {
        running.end();
    }
    // A stop that came after the sources stalled does not change why it
    // ended.
    let ending = ending.or_else(|| {
        shared
            .stalled
            .load(Ordering::Acquire)
            .then_some(Ending::Stalled)
    });
    let (outcome, recorded) = close(file, path, ending);
    shared.frames.store(recorded, Ordering::Relaxed);
    shared.ended.store(true, Ordering::Release);
    outcome
}

/// Closes the file that was created at `path`, and says how the recording
/// ended and how many frames it has. The file may have been renamed or
/// moved meanwhile, as in a file manager, also while it was closed, and
/// another one may have taken its name: the outcome has the file where it
/// is now, or none, when the system cannot tell where that is.
fn close(file: WavWriter, path: &Path, ending: Option<Ending>) -> (Outcome, u64) {
    close_then(file, path, ending, || {})
}

/// [`close`], with `closed` run once the file is on the disk, for the
/// tests.
fn close_then(
    file: WavWriter,
    path: &Path,
    ending: Option<Ending>,
    closed: impl FnOnce(),
) -> (Outcome, u64) {
    // Open until it is known where the file is, should it have moved.
    let handle = file.handle().ok();
    // Which file it is, also when that second handle could not be had.
    let ours = file.id().ok();
    // What a player finds in the file, also when closing it failed.
    let (recorded, closing) = file.finish();
    closed();
    let problem = problem(ending, closing.err());
    let at = ours.and_then(|id| {
        let ours_at = |at: &Path| FileId::at(at) == Some(id);
        let at = if ours_at(path) {
            Some(path.to_owned())
        } else {
            handle
                .as_ref()
                .and_then(wav::location)
                .filter(|moved| ours_at(moved))
        };
        at.map(|at| (at, id))
    });
    drop(handle);
    if recorded == 0 {
        // Only the recording's own file goes; another one that took its
        // name meanwhile stays.
        if let Some((at, _)) = at {
            let _ = std::fs::remove_file(at);
        }
        let outcome = Outcome {
            saved: None,
            problem: problem.or_else(|| Some(tr("Nothing was recorded."))),
        };
        return (outcome, 0);
    }
    let Some((at, id)) = at else {
        let moved = tr(
            "The recording's file was moved or deleted while it was recorded, so TypeWhisper cannot tell where it is.",
        );
        let problem = Some(match problem {
            Some(problem) => format!("{problem} {moved}"),
            None => moved,
        });
        return (
            Outcome {
                saved: None,
                problem,
            },
            recorded,
        );
    };
    let outcome = Outcome {
        saved: Some(Saved {
            path: at,
            seconds: recorded as f64 / f64::from(RATE),
            file: id,
        }),
        problem,
    };
    (outcome, recorded)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A session whose writer waits for the stop, then for `release` to
    /// end, as on a disk that stopped answering until then.
    fn hanging(release: mpsc::Receiver<()>) -> Session {
        let options = Options {
            microphone: Some(None),
            ..Options::default()
        };
        Session::spawn(Arc::new(Shared::new(&options)), move |inbox| {
            let _ = inbox.recv();
            let _ = release.recv();
            Outcome::default()
        })
        .unwrap()
    }

    #[test]
    fn a_stop_waits_only_so_long_for_a_file_that_cannot_be_closed() {
        let (release, hold) = mpsc::channel();
        let session = hanging(hold);
        let asked = Instant::now();
        assert!(session.stop_within(Duration::from_millis(200)).is_none());
        let waited = asked.elapsed();
        assert!(waited >= Duration::from_millis(200), "{waited:?}");
        assert!(waited < Duration::from_secs(5), "{waited:?}");
        drop(release);
        // A file that is closed in time is waited for.
        let (release, hold) = mpsc::channel();
        let session = hanging(hold);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            drop(release);
        });
        let outcome = session.stop_within(Duration::from_secs(30));
        assert!(outcome.is_some_and(|o| o.saved.is_none() && o.problem.is_none()));
    }

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tw-rec-close-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Runs `polls` through [`settle`]: each poll brings the next of them,
    /// `None` ends the stream. Returns the audio of a stream that appeared
    /// at frame 1,000 of 2,000 and how many polls were made.
    fn settled(polls: Vec<Option<Vec<Heard>>>, limit: Duration) -> (Vec<f32>, usize) {
        let mut cues = Cues::new(1);
        cues.push(&vec![1.0; 1_000]);
        cues.hear(Heard::Appeared {
            index: 7,
            at: 1_000,
        });
        cues.push(&vec![1.0; 1_000]);
        let mut polls = polls.into_iter();
        let mut made = 0;
        settle(&mut cues, limit, || {
            made += 1;
            polls.next().unwrap_or_else(|| Some(Vec::new()))
        });
        let mut out = Vec::new();
        cues.flush(&mut out);
        (out, made)
    }

    #[test]
    fn a_stream_that_appeared_just_before_the_end_is_looked_up_first() {
        let other = Heard::Identified {
            index: 7,
            cue: false,
        };
        // The answer comes with the third look: another app's sound stays.
        let (out, made) = settled(
            vec![Some(Vec::new()), Some(Vec::new()), Some(vec![other])],
            Duration::from_secs(5),
        );
        assert_eq!(made, 3);
        assert_eq!(out, vec![1.0; 2_000]);
        // Without an answer in time it counts as a cue, as before.
        let asked = Instant::now();
        let (out, _) = settled(Vec::new(), Duration::from_millis(50));
        assert!(asked.elapsed() < Duration::from_secs(5));
        assert!(out[1_000..].iter().all(|&s| s == 0.0));
        // Nor once the stream ended.
        let (out, made) = settled(vec![Some(Vec::new()), None], Duration::from_secs(5));
        assert_eq!(made, 2);
        assert!(out[1_000..].iter().all(|&s| s == 0.0));
    }

    /// A file with a second of audio at `path`.
    fn recorded(path: &Path) -> WavWriter {
        let mut file = WavWriter::create(path, RATE, CHANNELS).unwrap();
        file.write(&vec![0; RATE as usize * usize::from(CHANNELS)])
            .unwrap();
        file
    }

    #[test]
    fn a_recording_that_was_moved_is_saved_where_it_is_now() {
        let dir = temp("moved");
        let path = dir.join("take.wav");
        let file = recorded(&path);
        // A file manager renames it and puts another file at its name.
        let renamed = dir.join("call.wav");
        std::fs::rename(&path, &renamed).unwrap();
        std::fs::write(&path, b"another").unwrap();
        let (outcome, frames) = close(file, &path, None);
        assert_eq!(frames, u64::from(RATE));
        let saved = outcome.saved.unwrap();
        assert_eq!(saved.path, renamed);
        assert_eq!(saved.seconds, 1.0);
        assert_eq!(outcome.problem, None);
        assert_eq!(std::fs::read(&path).unwrap(), b"another");
        // One that stays where it was is saved there.
        let file = recorded(&dir.join("stays.wav"));
        let (outcome, _) = close(file, &dir.join("stays.wav"), None);
        assert_eq!(outcome.saved.unwrap().path, dir.join("stays.wav"));
    }

    #[test]
    fn a_recording_renamed_while_its_file_is_closed_is_saved_where_it_is_now() {
        let dir = temp("closing");
        let path = dir.join("take.wav");
        let file = recorded(&path);
        let id = file.id().unwrap();
        let renamed = dir.join("call.wav");
        // A file manager renames it once it is on the disk, before the
        // recorder looks where it is.
        let (outcome, frames) = close_then(file, &path, None, || {
            std::fs::rename(&path, &renamed).unwrap();
        });
        assert_eq!(frames, u64::from(RATE));
        assert_eq!(outcome.problem, None);
        let saved = outcome.saved.unwrap();
        assert_eq!(saved.path, renamed);
        assert_eq!(saved.file, id);
    }

    #[test]
    fn a_recording_whose_file_went_is_not_handed_on() {
        let dir = temp("gone");
        let path = dir.join("take.wav");
        let file = recorded(&path);
        std::fs::remove_file(&path).unwrap();
        std::fs::write(&path, b"another").unwrap();
        let (outcome, frames) = close(file, &path, None);
        assert_eq!(frames, u64::from(RATE));
        assert!(outcome.saved.is_none());
        assert!(outcome.problem.is_some());
        // The other file stays.
        assert_eq!(std::fs::read(&path).unwrap(), b"another");
    }

    #[test]
    fn an_empty_recording_goes_where_it_is_now() {
        let dir = temp("empty");
        let path = dir.join("take.wav");
        let file = WavWriter::create(&path, RATE, CHANNELS).unwrap();
        let renamed = dir.join("call.wav");
        std::fs::rename(&path, &renamed).unwrap();
        std::fs::write(&path, b"another").unwrap();
        let (outcome, frames) = close(file, &path, None);
        assert_eq!(frames, 0);
        assert!(outcome.saved.is_none());
        assert!(!renamed.exists());
        assert_eq!(std::fs::read(&path).unwrap(), b"another");
    }

    #[test]
    fn a_recording_says_why_it_ended_and_why_its_file_failed() {
        let full = || Some(io::Error::from(io::ErrorKind::StorageFull));
        let too_long = tr("The recording reached 6 hours and stopped.");
        let unwritable =
            Ending::Unwritable(io::Error::from(io::ErrorKind::StorageFull).to_string());
        assert_eq!(problem(Some(Ending::TooLong), None), Some(too_long.clone()));
        assert_eq!(
            problem(Some(Ending::TooLong), full()),
            Some(format!("{too_long} {}", unwritable.text()))
        );
        assert_eq!(problem(None, full()), Some(unwritable.text()));
        // A file that failed before is not reported twice.
        assert_eq!(
            problem(Some(Ending::Unwritable("broken".into())), full()),
            Some(Ending::Unwritable("broken".into()).text())
        );
        assert_eq!(problem(None, None), None);
    }
}
