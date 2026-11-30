//! Microphone capture through the PulseAudio API, which PipeWire serves on every
//! current desktop and which Flatpak allows with `--socket=pulseaudio`.
//!
//! A recording opens a stream of its own, or takes over a microphone that the
//! pre-roll keeps open between dictations, as "Start speaking right away" does
//! on macOS. The capture thread reads the stream; between dictations it keeps
//! only the newest half second in memory, and a recording that takes over
//! begins with that half second and goes on with the next chunk, so nothing is
//! lost or doubled in between.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, mpsc};
use std::time::{Duration, Instant};

use libpulse_binding::def::BufferAttr;
use libpulse_binding::sample::{Format, Spec};
use libpulse_binding::stream::Direction;
use libpulse_simple_binding::Simple;

use crate::gain::{GainProcessor, SharedGain};
use crate::i18n::{tr, tr_with};

/// Sample rate of every buffer TypeWhisper hands to a transcription engine.
pub const SAMPLE_RATE: u32 = 16_000;
/// One read, about 33 ms, so that the level updates 30 times a second as on macOS.
const CHUNK_SAMPLES: usize = SAMPLE_RATE as usize / 30;
/// Chunks read after `Recorder::stop`, for audio that was still on its way:
/// about 200 ms.
const TAIL_CHUNKS: usize = 6;
/// The level meter's range, as in the macOS app: quieter is 0, louder is 1.
const SILENT_DB: f32 = -55.0;
const LOUD_DB: f32 = -18.0;
/// How much audio the pre-roll holds between dictations, as on macOS. Not a
/// user setting there either.
pub const PREROLL: Duration = Duration::from_millis(500);
/// A recording takes over an open microphone only when it delivered audio
/// this recently, as on macOS; otherwise it opens a stream of its own.
const CLAIM_FRESHNESS: Duration = Duration::from_millis(250);

/// Opens `source`, a PulseAudio source name, or the default source. `stream`
/// names the recording in the desktop's sound settings.
fn connect(source: Option<&str>, stream: &str) -> Result<Simple, String> {
    let spec = Spec {
        format: Format::F32le,
        channels: 1,
        rate: SAMPLE_RATE,
    };
    // Without a fragment size, PipeWire delivers recorded audio in 2 s blocks, and
    // whatever the server still holds when the recording stops is lost.
    let attr = BufferAttr {
        maxlength: u32::MAX,
        tlength: u32::MAX,
        prebuf: u32::MAX,
        minreq: u32::MAX,
        fragsize: (CHUNK_SAMPLES * 4) as u32,
    };
    Simple::new(
        None,
        "TypeWhisper",
        Direction::Record,
        source,
        stream,
        &spec,
        None,
        Some(&attr),
    )
    .map_err(|e| {
        tr_with(
            "Could not open the microphone: {error}",
            &[("error", &format!("{e}"))],
        )
    })
}

fn read_chunk(simple: &Simple, bytes: &mut [u8], samples: &mut Vec<f32>) -> Result<(), String> {
    simple
        .read(bytes)
        .map_err(|e| tr_with("Recording failed: {error}", &[("error", &format!("{e}"))]))?;
    let (chunks, _) = bytes.as_chunks::<4>();
    samples.extend(chunks.iter().map(|b| f32::from_le_bytes(*b)));
    Ok(())
}

/// Records `seconds` from the default source as 16 kHz mono f32.
pub fn record(seconds: f32) -> Result<Vec<f32>, String> {
    let simple = connect(None, "Dictation")?;
    let total = (seconds * SAMPLE_RATE as f32) as usize;
    let mut samples = Vec::with_capacity(total + CHUNK_SAMPLES);
    let mut bytes = vec![0u8; CHUNK_SAMPLES * 4];
    while samples.len() < total {
        read_chunk(&simple, &mut bytes, &mut samples)?;
    }
    samples.truncate(total);
    Ok(samples)
}

/// The level of the last chunk of `samples`, from 0 to 1.
fn level_of(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let rms = (samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32).sqrt();
    normalized_level(rms)
}

/// Maps an RMS value to 0..1 on a decibel scale, like the macOS app's meter.
fn normalized_level(rms: f32) -> f32 {
    if rms <= 0.0 {
        return 0.0;
    }
    let decibels = 20.0 * rms.log10();
    ((decibels - SILENT_DB) / (LOUD_DB - SILENT_DB)).clamp(0.0, 1.0)
}

/// The input level of a running recording, readable from any thread.
#[derive(Clone, Default)]
pub struct LevelMeter(Arc<AtomicU32>);

impl LevelMeter {
    /// The level of the latest chunk, from 0 (silence) to 1; 0 once the
    /// recording has ended.
    pub fn level(&self) -> f32 {
        f32::from_bits(self.0.load(Ordering::Relaxed))
    }

    fn set(&self, level: f32) {
        self.0.store(level.to_bits(), Ordering::Relaxed);
    }
}

/// What a recording gave.
#[derive(Debug)]
pub struct Recorded {
    /// 16 kHz mono, with the microphone gain.
    pub samples: Vec<f32>,
    /// The RMS of its loudest block of about 5 ms before the gain, as the
    /// macOS app measures the peak that tells a recording without speech.
    pub input_peak: f32,
}

/// The newest samples up to a fixed count, in memory only.
struct Ring {
    samples: VecDeque<f32>,
    capacity: usize,
}

impl Ring {
    fn new(capacity: usize) -> Self {
        Self {
            samples: VecDeque::with_capacity(capacity),
            capacity,
        }
    }

    /// Appends `chunk`, dropping the oldest samples beyond the capacity.
    fn push(&mut self, chunk: &[f32]) {
        let newest = &chunk[chunk.len().saturating_sub(self.capacity)..];
        let excess = (self.samples.len() + newest.len()).saturating_sub(self.capacity);
        self.samples.drain(..excess);
        self.samples.extend(newest);
    }

    /// The contents, oldest first, leaving the ring empty.
    fn take(&mut self) -> Vec<f32> {
        self.samples.drain(..).collect()
    }
}

type Tap = Box<dyn FnMut(&[f32]) + Send>;

/// A recording on the capture thread.
struct Take {
    /// The pre-roll, which goes before the first chunk.
    head: Vec<f32>,
    samples: Vec<f32>,
    input_peak: f32,
    gain: SharedGain,
    processor: GainProcessor,
    tap: Tap,
    meter: LevelMeter,
    /// The chunks still to read once the stop was asked for.
    tail: Option<usize>,
    done: mpsc::Sender<Result<Recorded, String>>,
}

impl Take {
    fn new(
        head: Vec<f32>,
        gain: SharedGain,
        tap: Tap,
    ) -> (Self, mpsc::Receiver<Result<Recorded, String>>, LevelMeter) {
        let (done, result) = mpsc::channel();
        let meter = LevelMeter::default();
        let take = Self {
            head,
            samples: Vec::new(),
            input_peak: 0.0,
            gain,
            processor: GainProcessor::default(),
            tap,
            meter: meter.clone(),
            tail: None,
            done,
        };
        (take, result, meter)
    }

    /// Takes in the next chunk. True once the tail after the stop is in.
    fn push(&mut self, chunk: &[f32]) -> bool {
        if !self.head.is_empty() {
            let head = std::mem::take(&mut self.head);
            self.append(&head);
        }
        let level = self.append(chunk);
        match &mut self.tail {
            None => {
                self.meter.set(level);
                false
            }
            Some(0) => true,
            Some(left) => {
                *left -= 1;
                false
            }
        }
    }

    /// Adds `raw` with the gain, hands it to the tap and returns its level.
    fn append(&mut self, raw: &[f32]) -> f32 {
        let start = self.samples.len();
        self.samples.extend_from_slice(raw);
        let added = &mut self.samples[start..];
        let peak = self.processor.process(added, self.gain.get());
        self.input_peak = self.input_peak.max(peak);
        (self.tap)(added);
        level_of(added)
    }

    /// Hands over the recording, or why it failed. The tap goes first.
    fn finish(self, failure: Option<String>) {
        let Take {
            samples,
            input_peak,
            tap,
            meter,
            done,
            ..
        } = self;
        meter.set(0.0);
        drop(tap);
        let _ = done.send(match failure {
            None => Ok(Recorded {
                samples,
                input_peak,
            }),
            Some(error) => Err(error),
        });
    }
}

/// What the capture thread does with the chunks it reads.
enum Holder {
    /// Between dictations: the newest chunks, in memory only.
    Ring(Ring),
    /// A recording takes them.
    Take(Box<Take>),
}

/// What the capture thread and its owners share.
struct Capture {
    holder: Mutex<Holder>,
    /// The ring's capacity, 0 for a stream that keeps nothing.
    capacity: usize,
    /// False once the stream is to close: the thread ends after the current
    /// chunk, or after the recording that has taken it over.
    open: AtomicBool,
    started: Instant,
    /// When the last chunk came, in milliseconds after `started`, or
    /// `NO_CHUNK` before the first.
    last_chunk: AtomicU64,
    failure: Mutex<Option<String>>,
}

const NO_CHUNK: u64 = u64::MAX;

/// What the capture thread does after a chunk.
#[derive(Debug, PartialEq, Eq)]
enum Flow {
    Continue,
    End,
}

impl Capture {
    fn new(capacity: usize, holder: Holder, open: bool) -> Arc<Self> {
        Arc::new(Self {
            holder: Mutex::new(holder),
            capacity,
            open: AtomicBool::new(open),
            started: Instant::now(),
            last_chunk: AtomicU64::new(NO_CHUNK),
            failure: Mutex::new(None),
        })
    }

    fn holder(&self) -> MutexGuard<'_, Holder> {
        self.holder.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn since_start(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }

    /// How long ago the last chunk came, or the opening before the first.
    fn quiet_for(&self) -> Duration {
        let last = match self.last_chunk.load(Ordering::Relaxed) {
            NO_CHUNK => 0,
            last => last,
        };
        Duration::from_millis(self.since_start().saturating_sub(last))
    }

    /// Passes one chunk to the ring or the recording.
    fn deliver(&self, chunk: &[f32]) -> Flow {
        let mut holder = self.holder();
        // Under the lock, so that a claim sees the time and the ring as one.
        self.last_chunk.store(self.since_start(), Ordering::Relaxed);
        let finished = match &mut *holder {
            Holder::Ring(ring) => {
                if !self.open.load(Ordering::Acquire) {
                    return Flow::End;
                }
                ring.push(chunk);
                return Flow::Continue;
            }
            Holder::Take(take) => {
                if !take.push(chunk) {
                    return Flow::Continue;
                }
                std::mem::replace(&mut *holder, Holder::Ring(Ring::new(self.capacity)))
            }
        };
        drop(holder);
        if let Holder::Take(take) = finished {
            take.finish(None);
        }
        if self.open.load(Ordering::Acquire) {
            Flow::Continue
        } else {
            Flow::End
        }
    }

    /// Nothing wants the stream any more: it was closed, and no recording
    /// has it. A recorder's own stream starts closed but with its recording,
    /// so it reads until that recording has ended.
    fn unwanted(&self) -> bool {
        !self.open.load(Ordering::Acquire) && matches!(*self.holder(), Holder::Ring(_))
    }

    /// The stream failed: a recording that has it ends with the error.
    fn fail(&self, error: String) {
        *self.failure.lock().unwrap_or_else(PoisonError::into_inner) = Some(error.clone());
        self.open.store(false, Ordering::Release);
        let taken = std::mem::replace(&mut *self.holder(), Holder::Ring(Ring::new(0)));
        if let Holder::Take(take) = taken {
            take.finish(Some(error));
        }
    }

    /// Makes a recording of the ring's contents and what follows, unless
    /// the stream closes, failed, or has not delivered audio for a moment.
    fn claim<T: FnMut(&[f32]) + Send + 'static>(
        self: &Arc<Self>,
        gain: SharedGain,
        tap: T,
    ) -> Result<Recorder, T> {
        let mut holder = self.holder();
        let usable = self.open.load(Ordering::Acquire)
            && self.failure().is_none()
            && self.last_chunk.load(Ordering::Relaxed) != NO_CHUNK
            && self.quiet_for() <= CLAIM_FRESHNESS;
        let Holder::Ring(ring) = &mut *holder else {
            return Err(tap);
        };
        if !usable {
            return Err(tap);
        }
        let (take, done, meter) = Take::new(ring.take(), gain, Box::new(tap));
        *holder = Holder::Take(Box::new(take));
        Ok(Recorder {
            capture: Arc::clone(self),
            meter,
            done: Some(done),
        })
    }

    /// Asks the recording that has the stream to end after the tail.
    fn stop_take(&self) {
        if let Holder::Take(take) = &mut *self.holder()
            && take.tail.is_none()
        {
            take.tail = Some(TAIL_CHUNKS);
        }
    }

    fn failure(&self) -> Option<String> {
        self.failure
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

/// Opens `source` on a thread of its own, so that the caller's main loop
/// does not wait for the audio server, and reads it until `capture` says
/// to end.
fn spawn(capture: &Arc<Capture>, source: Option<&str>) -> Result<(), String> {
    let source = source.map(str::to_owned);
    let capture = Arc::clone(capture);
    std::thread::Builder::new()
        .name("tw-recorder".into())
        .spawn(move || run(&capture, source.as_deref()))
        .map(drop)
        .map_err(|e| {
            tr_with(
                "Could not start the recorder: {error}",
                &[("error", &format!("{e}"))],
            )
        })
}

/// Reads `source` into `capture` until nothing wants it any more. A
/// microphone closed before its thread got to open it stays closed, and one
/// closed while it connected reads nothing.
fn run(capture: &Capture, source: Option<&str>) {
    let read = (|| {
        if capture.unwanted() {
            return Ok(());
        }
        let simple = connect(source, "Dictation")?;
        let mut bytes = vec![0u8; CHUNK_SAMPLES * 4];
        let mut chunk = Vec::with_capacity(CHUNK_SAMPLES);
        while !capture.unwanted() {
            chunk.clear();
            read_chunk(&simple, &mut bytes, &mut chunk)?;
            if capture.deliver(&chunk) == Flow::End {
                break;
            }
        }
        Ok(())
    })();
    if let Err(error) = read {
        capture.fail(error);
    }
}

/// A running recording. PulseAudio resamples and mixes down, so the samples
/// are already 16 kHz mono.
pub struct Recorder {
    /// Its own stream, or the open microphone it took over.
    capture: Arc<Capture>,
    meter: LevelMeter,
    done: Option<mpsc::Receiver<Result<Recorded, String>>>,
}

impl Recorder {
    /// Starts recording from `source`, a PulseAudio source name, or from the
    /// default source, on a background thread. The thread opens the
    /// microphone, so the caller's main loop does not wait for the audio server;
    /// a failure to open it is reported by [`Recorder::stop`].
    pub fn start(source: Option<&str>) -> Result<Self, String> {
        Self::start_with(source, SharedGain::default(), |_| {})
    }

    /// Like [`Recorder::start`], with `gain` on the samples, and hands each
    /// chunk to `tap` as it arrives, on the recording thread, the tail after
    /// the stop included. The tap is dropped before [`Recorder::stop`]
    /// returns.
    pub fn start_with(
        source: Option<&str>,
        gain: SharedGain,
        tap: impl FnMut(&[f32]) + Send + 'static,
    ) -> Result<Self, String> {
        let (take, done, meter) = Take::new(Vec::new(), gain, Box::new(tap));
        let capture = Capture::new(0, Holder::Take(Box::new(take)), false);
        spawn(&capture, source)?;
        Ok(Self {
            capture,
            meter,
            done: Some(done),
        })
    }

    /// The input level while the recording runs.
    pub fn level_meter(&self) -> LevelMeter {
        self.meter.clone()
    }

    /// Stops after the current chunk plus a short tail and returns everything
    /// recorded. An open microphone it took over goes back to the pre-roll.
    pub fn stop(mut self) -> Result<Recorded, String> {
        self.finish()
    }

    fn finish(&mut self) -> Result<Recorded, String> {
        let Some(done) = self.done.take() else {
            return Err(tr("The recorder stopped unexpectedly."));
        };
        self.capture.stop_take();
        done.recv()
            .unwrap_or_else(|_| Err(tr("The recorder stopped unexpectedly.")))
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        if self.done.is_some() {
            let _ = self.finish();
        }
    }
}

/// A microphone kept open between dictations, as with "Start speaking right
/// away" on macOS: it holds the newest `keep` of audio in memory only, and the
/// next recording that takes it over begins with that. The desktop shows the
/// microphone in use meanwhile. Dropping it closes the stream once a
/// recording that took it over has ended.
pub struct OpenMicrophone {
    capture: Arc<Capture>,
}

impl OpenMicrophone {
    /// Opens `source`, a PulseAudio source name, or the default source, on a
    /// thread of its own. A failure to open it shows in
    /// [`OpenMicrophone::failure`].
    pub fn open(source: Option<&str>, keep: Duration) -> Result<Self, String> {
        let capacity = (keep.as_secs_f64() * f64::from(SAMPLE_RATE)).round() as usize;
        let capture = Capture::new(capacity, Holder::Ring(Ring::new(capacity)), true);
        spawn(&capture, source)?;
        Ok(Self { capture })
    }

    /// A recording of what the microphone holds and what follows, with
    /// `gain` and `tap` as for [`Recorder::start_with`]. Gives the tap back
    /// when the stream failed, closes, is taken, or delivered nothing for a
    /// moment, so that the caller can open a stream of its own.
    pub fn record<T: FnMut(&[f32]) + Send + 'static>(
        &self,
        gain: SharedGain,
        tap: T,
    ) -> Result<Recorder, T> {
        self.capture.claim(gain, tap)
    }

    /// Why the stream ended, once it has.
    pub fn failure(&self) -> Option<String> {
        self.capture.failure()
    }

    /// Whether the stream has delivered nothing for `limit`, counted from its
    /// opening when it never did.
    pub fn stalled(&self, limit: Duration) -> bool {
        self.capture.quiet_for() > limit
    }
}

impl Drop for OpenMicrophone {
    fn drop(&mut self) {
        self.capture.open.store(false, Ordering::Release);
    }
}

/// Reads a source only for its level, as the microphone test does. Nothing
/// it hears is kept.
pub struct LevelMonitor {
    running: Arc<AtomicBool>,
    meter: LevelMeter,
    failure: Arc<Mutex<Option<String>>>,
}

impl LevelMonitor {
    /// Starts reading `source`, a PulseAudio source name, or the default
    /// source, on a background thread, with `gain` on the level as for a
    /// dictation; a failure shows in [`LevelMonitor::failure`].
    pub fn start(source: Option<&str>, gain: SharedGain) -> Result<Self, String> {
        let source = source.map(str::to_owned);
        let running = Arc::new(AtomicBool::new(true));
        let flag = Arc::clone(&running);
        let meter = LevelMeter::default();
        let levels = meter.clone();
        let failure = Arc::new(Mutex::new(None));
        let failed = Arc::clone(&failure);
        std::thread::Builder::new()
            .name("tw-level".into())
            .spawn(move || {
                let read = (|| {
                    let simple = connect(source.as_deref(), "Microphone Test")?;
                    let mut samples = Vec::with_capacity(CHUNK_SAMPLES);
                    let mut bytes = vec![0u8; CHUNK_SAMPLES * 4];
                    let mut processor = GainProcessor::default();
                    while flag.load(Ordering::Acquire) {
                        samples.clear();
                        read_chunk(&simple, &mut bytes, &mut samples)?;
                        processor.process(&mut samples, gain.get());
                        levels.set(level_of(&samples));
                    }
                    Ok(())
                })();
                levels.set(0.0);
                if let Err(error) = read
                    && let Ok(mut failure) = failed.lock()
                {
                    *failure = Some(error);
                }
            })
            .map_err(|e| {
                tr_with(
                    "Could not start the recorder: {error}",
                    &[("error", &format!("{e}"))],
                )
            })?;
        Ok(Self {
            running,
            meter,
            failure,
        })
    }

    pub fn level_meter(&self) -> LevelMeter {
        self.meter.clone()
    }

    /// Why the source could not be read, once reading has stopped for it.
    pub fn failure(&self) -> Option<String> {
        self.failure.lock().ok().and_then(|f| f.clone())
    }
}

impl Drop for LevelMonitor {
    /// The thread ends after its current chunk, without anyone waiting for it.
    fn drop(&mut self) {
        self.running.store(false, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gain::{GainMode, GainSetting};

    #[test]
    fn levels_follow_the_macos_meter() {
        assert_eq!(normalized_level(0.0), 0.0);
        // -60 dB is below the range, -18 dB its top, -36.5 dB its middle.
        assert_eq!(normalized_level(0.001), 0.0);
        assert!((normalized_level(10f32.powf(-18.0 / 20.0)) - 1.0).abs() < 1e-4);
        assert!((normalized_level(10f32.powf(-36.5 / 20.0)) - 0.5).abs() < 1e-4);
        assert_eq!(normalized_level(1.0), 1.0);
    }

    #[test]
    fn level_is_the_rms_of_the_chunk() {
        assert_eq!(level_of(&[]), 0.0);
        let loud = vec![0.5f32; CHUNK_SAMPLES];
        assert_eq!(level_of(&loud), 1.0);
        let quiet = vec![0.0f32; CHUNK_SAMPLES];
        assert_eq!(level_of(&quiet), 0.0);
    }

    /// Numbers the samples, so that a gap or a doubled sample shows.
    struct Counter(u32);

    impl Counter {
        fn chunk(&mut self) -> Vec<f32> {
            let chunk = (self.0..self.0 + CHUNK_SAMPLES as u32)
                .map(|n| n as f32)
                .collect();
            self.0 += CHUNK_SAMPLES as u32;
            chunk
        }
    }

    /// What `recorder` hands over, once its capture has finished it.
    fn result(mut recorder: Recorder) -> Result<Recorded, String> {
        recorder.done.take().unwrap().recv().unwrap()
    }

    fn preroll_capacity() -> usize {
        (PREROLL.as_secs_f64() * f64::from(SAMPLE_RATE)) as usize
    }

    #[test]
    fn the_ring_holds_the_newest_half_second() {
        assert_eq!(preroll_capacity(), 8000);
        let mut ring = Ring::new(preroll_capacity());
        let mut counter = Counter(0);
        for _ in 0..40 {
            ring.push(&counter.chunk());
        }
        let held = ring.take();
        assert_eq!(held.len(), 8000);
        let end = counter.0 as f32;
        assert_eq!(held.first(), Some(&(end - 8000.0)));
        assert_eq!(held.last(), Some(&(end - 1.0)));
        assert!(ring.take().is_empty());
        // A chunk larger than the ring leaves its newest samples.
        let mut small = Ring::new(100);
        small.push(&(0..250).map(|n| n as f32).collect::<Vec<_>>());
        assert_eq!(
            small.take(),
            (150..250).map(|n| n as f32).collect::<Vec<_>>()
        );
        // A ring of nothing, for a microphone that keeps no audio.
        let mut none = Ring::new(0);
        none.push(&counter.chunk());
        assert!(none.take().is_empty());
    }

    /// A stream as the pre-roll opens it, without the audio server.
    fn open_capture() -> Arc<Capture> {
        Capture::new(
            preroll_capacity(),
            Holder::Ring(Ring::new(preroll_capacity())),
            true,
        )
    }

    #[test]
    fn a_recording_continues_the_preroll_without_a_gap() {
        let capture = open_capture();
        let mut counter = Counter(0);
        for _ in 0..20 {
            assert_eq!(capture.deliver(&counter.chunk()), Flow::Continue);
        }
        let pressed = counter.0;
        let tapped = Arc::new(Mutex::new(Vec::new()));
        let into = Arc::clone(&tapped);
        let Ok(recorder) = capture.claim(SharedGain::default(), move |s: &[f32]| {
            into.lock().unwrap().extend_from_slice(s)
        }) else {
            panic!("the open stream is fresh");
        };
        // A second recording cannot take it meanwhile.
        assert!(
            capture
                .claim(SharedGain::default(), |_: &[f32]| {})
                .is_err()
        );
        for _ in 0..10 {
            capture.deliver(&counter.chunk());
        }
        capture.stop_take();
        for _ in 0..=TAIL_CHUNKS {
            capture.deliver(&counter.chunk());
        }
        let recorded = result(recorder).unwrap();
        let start = pressed - 8000;
        let expected: Vec<f32> = (start..counter.0).map(|n| n as f32).collect();
        assert_eq!(recorded.samples, expected);
        assert_eq!(*tapped.lock().unwrap(), expected);

        // The stream goes back to the ring, which starts empty, and the next
        // recording takes it over again.
        for _ in 0..3 {
            capture.deliver(&counter.chunk());
        }
        let after = counter.0;
        let Ok(next) = capture.claim(SharedGain::default(), |_: &[f32]| {}) else {
            panic!("the stream is free again");
        };
        capture.stop_take();
        for _ in 0..=TAIL_CHUNKS {
            capture.deliver(&counter.chunk());
        }
        let samples = result(next).unwrap().samples;
        let held = 3 * CHUNK_SAMPLES as u32;
        assert_eq!(samples.first(), Some(&((after - held) as f32)));
        assert_eq!(
            samples.len(),
            held as usize + (TAIL_CHUNKS + 1) * CHUNK_SAMPLES
        );
    }

    #[test]
    fn the_preroll_gets_the_gain_of_the_recording() {
        let capture = open_capture();
        for _ in 0..20 {
            capture.deliver(&vec![0.01; CHUNK_SAMPLES]);
        }
        let gain = SharedGain::default();
        gain.set(GainSetting::new(GainMode::Manual, 20.0));
        let Ok(recorder) = capture.claim(gain, |_: &[f32]| {}) else {
            panic!("the open stream is fresh");
        };
        capture.stop_take();
        for _ in 0..=TAIL_CHUNKS {
            capture.deliver(&vec![0.01; CHUNK_SAMPLES]);
        }
        let recorded = result(recorder).unwrap();
        assert!(recorded.samples.iter().all(|s| (s - 0.1).abs() < 1e-4));
        // The peak that tells speech is the one before the gain.
        assert!((recorded.input_peak - 0.01).abs() < 1e-6);
    }

    #[test]
    fn a_closed_stream_ends_after_the_recording_that_has_it() {
        let capture = open_capture();
        let mut counter = Counter(0);
        capture.deliver(&counter.chunk());
        let Ok(recorder) = capture.claim(SharedGain::default(), |_: &[f32]| {}) else {
            panic!("the open stream is fresh");
        };
        capture.open.store(false, Ordering::Release);
        assert_eq!(capture.deliver(&counter.chunk()), Flow::Continue);
        capture.stop_take();
        let flows: Vec<Flow> = (0..=TAIL_CHUNKS)
            .map(|_| capture.deliver(&counter.chunk()))
            .collect();
        assert_eq!(flows.last(), Some(&Flow::End));
        assert!(result(recorder).is_ok());
        // Nobody can take over a closing stream.
        assert!(
            capture
                .claim(SharedGain::default(), |_: &[f32]| {})
                .is_err()
        );
    }

    #[test]
    fn a_microphone_closed_before_it_opened_stays_closed() {
        let capture = open_capture();
        assert!(!capture.unwanted());
        capture.open.store(false, Ordering::Release);
        assert!(capture.unwanted());
        // Opening it would fail without an audio server and leave a failure.
        run(&capture, Some("tw-no-such-source"));
        assert_eq!(capture.failure(), None);
        // A recorder's own stream starts closed but is wanted by its recording.
        let (take, _done, _meter) =
            Take::new(Vec::new(), SharedGain::default(), Box::new(|_: &[f32]| {}));
        let recorder = Capture::new(0, Holder::Take(Box::new(take)), false);
        assert!(!recorder.unwanted());
    }

    #[test]
    fn a_stale_or_failed_stream_is_not_taken_over() {
        // Before its first chunk.
        let capture = open_capture();
        assert!(
            capture
                .claim(SharedGain::default(), |_: &[f32]| {})
                .is_err()
        );
        // A failure ends the recording that has the stream with the error.
        let capture = open_capture();
        capture.deliver(&[0.0; CHUNK_SAMPLES]);
        let Ok(recorder) = capture.claim(SharedGain::default(), |_: &[f32]| {}) else {
            panic!("the open stream is fresh");
        };
        capture.fail("gone".into());
        assert_eq!(result(recorder).unwrap_err(), "gone");
        assert!(
            capture
                .claim(SharedGain::default(), |_: &[f32]| {})
                .is_err()
        );
    }
}
