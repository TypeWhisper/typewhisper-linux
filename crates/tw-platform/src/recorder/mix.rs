//! Brings the microphone and the system audio together into the Recorder's
//! stereo frames, as the macOS app mixes its two files: mixed puts both on
//! both channels, separate puts the microphone left and the system audio
//! right. Echo handling turns the microphone down while the system audio is
//! loud, so that what the speakers play into the microphone is not doubled;
//! its settings are those of the macOS app.
//!
//! The sources open one after the other and may stall, so their frames do
//! not line up by themselves. Each frame has its place on a timeline that
//! begins when the sources were opened, going by when its stream delivered
//! it (see [`Placement`]); a source with nothing for a place is silent
//! there.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use super::{EchoHandling, RATE, Source, Tracks};

/// One source loses its place only when it lags this far behind the other:
/// then the frames it misses count as silence. Streams deliver every 33 ms,
/// so only a source that stopped delivering lags this far.
const MAX_LAG: usize = 2 * RATE as usize;
/// What stays queued of the source ahead once a lag is filled.
const LAG_KEPT: usize = RATE as usize / 2;
/// The most a source may have queued: a minute. Only a file that cannot be
/// written for that long, as on a network folder that stopped answering,
/// leaves this much; then the recording stops, rather than fill the memory.
const MAX_QUEUED: usize = 60 * RATE as usize;
/// How far a stream's count of frames may come apart from the time it
/// delivers them in before its frames are put back in place. A stream
/// delivers every 33 ms, a little late at times, and on a busy system the
/// server may lose a few of its frames, for both sources alike; putting
/// those back would only cut gaps into both. A stream that stalled comes
/// apart further.
const STRAY: i64 = RATE as i64 / 5;
/// How long a stream must deliver late before it counts as having come
/// apart: once a time it delivered on time is this long ago.
const SETTLE: Duration = Duration::from_millis(500);
/// How fast a device's clock may run ahead or behind, without a frame put
/// elsewhere: a thousandth, far more than any does.
const DRIFT: f64 = 0.001;
/// How long a stream must stay apart before its frames move. A thread that
/// was held up gets what the server kept meanwhile in pieces, a few
/// milliseconds apart: the first piece seems late, the others take that
/// back.
const CONFIRM: Duration = Duration::from_millis(100);

/// The samples a source has delivered and not yet been mixed.
struct Lane {
    channels: usize,
    queue: VecDeque<f32>,
    /// The place of its first frame in this segment, once it delivered.
    start: Option<u64>,
    /// The stream failed: the lane is silent until the next segment.
    failed: bool,
}

impl Lane {
    fn new(channels: usize) -> Self {
        Self {
            channels,
            queue: VecDeque::new(),
            start: None,
            failed: false,
        }
    }

    fn frames(&self) -> usize {
        self.queue.len() / self.channels
    }

    /// The next frame as its mono and its left and right sample, or silence.
    fn next(&mut self) -> (f32, f32, f32) {
        if self.queue.len() < self.channels {
            self.queue.clear();
            return (0.0, 0.0, 0.0);
        }
        if self.channels == 1 {
            let sample = self.queue.pop_front().unwrap_or(0.0);
            return (sample, sample, sample);
        }
        let left = self.queue.pop_front().unwrap_or(0.0);
        let right = self.queue.pop_front().unwrap_or(0.0);
        for _ in 2..self.channels {
            self.queue.pop_front();
        }
        ((left + right) * 0.5, left, right)
    }
}

/// Where a stream's frames go on the timeline of a segment, which begins
/// when its sources were opened. The place of a frame is its number in the
/// stream plus an offset: when the stream delivered it, less the frames it
/// delivered before. A stream delivers late at times, never early, so the
/// lowest offset of the last [`SETTLE`] is the one that tells. A device's
/// clock that runs a little ahead or behind moves it slowly, as it does for
/// the other source of the same server; the offset stays as it is then. A
/// stream that stalled and came back, or that delivered its first frames
/// late, moves it by more than [`STRAY`] at once, and its frames from where
/// that showed on take the new place, once it stayed so for [`CONFIRM`].
/// Frames that came that late wait from the first of them on until it is
/// clear whether they keep their place or take the new one (see
/// [`Placement::known`]): a stream that was only held up delivers on time
/// again within [`SETTLE`].
pub struct Placement {
    started: Instant,
    /// The frames read from the stream.
    read: u64,
    /// The deliveries of the last [`SETTLE`]: when, the first frame, and
    /// the offset it showed.
    seen: VecDeque<(Instant, u64, i64)>,
    /// The lowest offset as far as it has moved slowly, and when it was
    /// last looked at.
    settled: f64,
    settled_at: Instant,
    /// From which frame of the stream on which offset holds, in order.
    offsets: VecDeque<(u64, i64)>,
    /// The frame from which on the stream seems to have come apart, and
    /// since when.
    apart: Option<(u64, Instant)>,
}

impl Placement {
    pub fn new(started: Instant) -> Self {
        Self {
            started,
            read: 0,
            seen: VecDeque::new(),
            settled: 0.0,
            settled_at: started,
            offsets: VecDeque::new(),
            apart: None,
        }
    }

    /// The frames whose place is known: those before where the stream
    /// seems to have come apart or came late, else all that were read.
    pub fn known(&self) -> u64 {
        let apart = self.apart.map(|(from, _)| from);
        apart
            .into_iter()
            .chain(self.late())
            .min()
            .unwrap_or(self.read)
    }

    /// The first frame of the deliveries since the last one on time, if
    /// those came later than the settled offset allows. Once no delivery on
    /// time is left of the last [`SETTLE`], the stream counts as apart from
    /// there on.
    fn late(&self) -> Option<u64> {
        let mut late = None;
        for &(_, first, offset) in &self.seen {
            if offset as f64 - self.settled > STRAY as f64 {
                late.get_or_insert(first);
            } else {
                late = None;
            }
        }
        late
    }

    /// The deliveries from frame `from` on: the lowest offset they showed,
    /// and for how long they came.
    fn since(&self, from: u64) -> Option<(i64, Duration)> {
        let mut deliveries = self.seen.iter().filter(|&&(_, first, _)| first >= from);
        let &(first_at, _, offset) = deliveries.next()?;
        let (last_at, lowest) = deliveries
            .fold((first_at, offset), |(_, lowest), &(at, _, seen)| {
                (at, lowest.min(seen))
            });
        Some((lowest, last_at.saturating_duration_since(first_at)))
    }

    /// The stream ended: frames that wait take the place the stream showed
    /// last, if it showed that for [`CONFIRM`] or showed an earlier one.
    /// Frames that came late only for a moment keep the place it had, as
    /// from a thread that was held up and stopped before it took all the
    /// server kept meanwhile.
    pub fn finish(&mut self) {
        let apart = self.apart.take().map(|(from, _)| from);
        let waiting = apart.into_iter().chain(self.late()).min();
        if let Some(from) = waiting
            && let Some((lowest, kept)) = self.since(from)
            && (kept >= CONFIRM || (lowest as f64) < self.settled)
        {
            self.part(from, lowest);
        }
        self.seen.clear();
    }

    /// `frames` more were read from the stream, delivered at `arrived`.
    pub fn read(&mut self, frames: u64, arrived: Instant) {
        if frames == 0 {
            return;
        }
        let first = self.read;
        self.read += frames;
        let since = arrived.saturating_duration_since(self.started);
        // The place the next frame would have, were it captured now.
        let next = (since.as_secs_f64() * f64::from(RATE)).round() as i64;
        let offset = next - self.read as i64;
        while self
            .seen
            .front()
            .is_some_and(|&(at, _, _)| arrived.saturating_duration_since(at) > SETTLE)
        {
            self.seen.pop_front();
        }
        self.seen.push_back((arrived, first, offset));
        let lowest = self
            .seen
            .iter()
            .map(|&(_, _, seen)| seen)
            .min()
            .unwrap_or(offset);
        let gone = arrived.saturating_duration_since(self.settled_at);
        self.settled_at = arrived;
        let Some(&(start, _)) = self.offsets.back() else {
            self.offsets.push_back((first, offset));
            self.settled = lowest as f64;
            return;
        };
        let moved = lowest as f64 - self.settled;
        match self.apart {
            Some((from, since)) => {
                if arrived.saturating_duration_since(since) < CONFIRM {
                    return;
                }
                self.apart = None;
                self.part(from, lowest);
            }
            None if moved.abs() <= STRAY as f64 => {
                let creep = gone.as_secs_f64() * f64::from(RATE) * DRIFT;
                self.settled += moved.clamp(-creep, creep);
            }
            None => {
                // From the first delivery that showed it.
                let from = self
                    .seen
                    .iter()
                    .find(|&&(_, _, seen)| {
                        (seen as f64 - self.settled) * moved.signum() > STRAY as f64
                    })
                    .map_or(first, |&(_, from, _)| from);
                self.apart = Some((from.max(start), arrived));
            }
        }
    }

    /// The frames from `from` on take the offset `lowest`, the lowest the
    /// stream shows, unless that is back where it was: then the stream was
    /// only held up.
    fn part(&mut self, from: u64, lowest: i64) {
        let Some(&(start, held)) = self.offsets.back() else {
            return;
        };
        let moved = lowest - self.settled.round() as i64;
        if moved.abs() <= STRAY {
            return;
        }
        self.settled = lowest as f64;
        let from = from.max(start);
        if from == start {
            self.offsets.pop_back();
        }
        self.offsets.push_back((from, held + moved));
    }

    /// The runs of `count` frames from frame `from` of the stream on that
    /// keep one offset: where each run goes on the timeline, how many frames
    /// of it come before the timeline begins and are left out, and how many
    /// frames it has. The frames are those read, in order.
    pub fn runs(&mut self, from: u64, count: u64) -> Vec<Run> {
        // Offsets that only frames before `from` had are not needed again.
        while self.offsets.get(1).is_some_and(|&(next, _)| next <= from) {
            self.offsets.pop_front();
        }
        let end = from + count;
        let mut runs = Vec::new();
        let mut at = from;
        for (i, &(_, offset)) in self.offsets.iter().enumerate() {
            let until = self
                .offsets
                .get(i + 1)
                .map_or(end, |&(next, _)| next.clamp(at, end));
            if until > at {
                let place = at as i64 + offset;
                let early = (-place).clamp(0, (until - at) as i64) as u64;
                runs.push(Run {
                    place: (place + early as i64) as u64,
                    skip: (at - from + early) as usize,
                    frames: (until - at - early) as usize,
                });
                at = until;
            }
        }
        runs.retain(|run| run.frames > 0);
        runs
    }
}

/// A run of frames that keep one offset, see [`Placement::runs`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Run {
    /// Where its first frame goes on the timeline.
    pub place: u64,
    /// The frames before it in what was delivered.
    pub skip: usize,
    pub frames: usize,
}

/// The channels each source is read with: the microphone mono, the system
/// audio stereo.
pub fn channels(source: Source) -> u8 {
    match source {
        Source::Microphone => 1,
        Source::SystemAudio => 2,
    }
}

pub struct Mixer {
    microphone: Option<Lane>,
    system: Option<Lane>,
    tracks: Tracks,
    ducking: Option<Ducking>,
    /// The frames of the segment's timeline mixed so far: each lane holds
    /// the frames from this place on.
    mixed: u64,
    /// The first frames of the segment went out.
    begun: bool,
}

impl Mixer {
    pub fn new(microphone: bool, system: bool, tracks: Tracks, echo: EchoHandling) -> Self {
        let lane = |source| Lane::new(channels(source).into());
        let both = microphone && system;
        Self {
            microphone: microphone.then(|| lane(Source::Microphone)),
            system: system.then(|| lane(Source::SystemAudio)),
            tracks,
            ducking: (both && tracks == Tracks::Mixed)
                .then(|| Ducking::new(echo))
                .flatten(),
            mixed: 0,
            begun: false,
        }
    }

    fn lane(&mut self, source: Source) -> Option<&mut Lane> {
        match source {
            Source::Microphone => self.microphone.as_mut(),
            Source::SystemAudio => self.system.as_mut(),
        }
    }

    fn lanes(&self) -> impl Iterator<Item = &Lane> {
        self.microphone.iter().chain(self.system.iter())
    }

    fn lanes_mut(&mut self) -> impl Iterator<Item = &mut Lane> {
        self.microphone.iter_mut().chain(self.system.iter_mut())
    }

    /// Puts frames of `source` on the timeline from `place` on: a place it
    /// has not reached yet is silent until there, and frames for places it
    /// already filled are left out. `false` when the source has a minute
    /// queued already, as when the file has not been written for that long;
    /// the frames are dropped then.
    pub fn push(&mut self, source: Source, place: u64, samples: &[f32]) -> bool {
        let mixed = self.mixed;
        let Some(lane) = self.lane(source) else {
            return true;
        };
        if lane.failed {
            return true;
        }
        if lane.frames() >= MAX_QUEUED {
            return false;
        }
        let frames = samples.len() / lane.channels;
        let end = mixed + lane.frames() as u64;
        lane.start.get_or_insert(place);
        let gap = place.saturating_sub(end).min(MAX_QUEUED as u64) as usize;
        let filled = end.saturating_sub(place).min(frames as u64) as usize;
        lane.queue
            .extend(std::iter::repeat_n(0.0, gap * lane.channels));
        lane.queue
            .extend(&samples[filled * lane.channels..frames * lane.channels]);
        true
    }

    /// The stream of `source` failed: its lane is silent from what it has
    /// delivered on.
    pub fn fail(&mut self, source: Source) {
        if let Some(lane) = self.lane(source) {
            lane.failed = true;
        }
    }

    /// Whether every source failed, so that nothing more will come.
    pub fn all_failed(&self) -> bool {
        self.lanes().all(|lane| lane.failed)
    }

    /// A new segment after a pause: the sources open again, on a timeline of
    /// their own.
    pub fn restart(&mut self) {
        for lane in self.lanes_mut() {
            lane.failed = false;
            lane.start = None;
            lane.queue.clear();
        }
        self.mixed = 0;
        self.begun = false;
    }

    /// Mixes the frames that every source has delivered into `out`, as
    /// interleaved stereo. With `flush`, as when the sources have stopped,
    /// it mixes everything, and the sources with less are silent at the end.
    /// Returns the frames mixed.
    pub fn take(&mut self, out: &mut Vec<i16>, flush: bool) -> usize {
        if !self.begun {
            let started = self.lanes().all(|lane| lane.failed || lane.start.is_some());
            let longest = self.lanes().map(Lane::frames).max().unwrap_or(0);
            if !(started || flush || longest > MAX_LAG) {
                return 0;
            }
            self.begin();
        }
        let longest = self.lanes().map(Lane::frames).max().unwrap_or(0);
        let waiting = self
            .lanes()
            .filter(|lane| !lane.failed)
            .map(Lane::frames)
            .min();
        let frames = if flush {
            longest
        } else {
            match waiting {
                None => longest,
                Some(shortest) if longest > MAX_LAG => shortest.max(longest - LAG_KEPT),
                Some(shortest) => shortest,
            }
        };
        out.reserve(frames * 2);
        for _ in 0..frames {
            let microphone = self.microphone.as_mut().map(Lane::next);
            let system = self.system.as_mut().map(Lane::next);
            let (left, right) = match (microphone, system) {
                (Some((mic, _, _)), None) => (mic, mic),
                (None, Some((_, left, right))) => (left, right),
                (Some((mic, _, _)), Some((mono, left, right))) => match self.tracks {
                    Tracks::Separate => (mic, mono),
                    Tracks::Mixed => {
                        let gain = self.ducking.as_mut().map_or(1.0, |d| d.gain(mono));
                        (mic * gain + left, mic * gain + right)
                    }
                },
                (None, None) => (0.0, 0.0),
            };
            out.push(to_i16(left));
            out.push(to_i16(right));
        }
        self.mixed += frames as u64;
        frames
    }

    /// The segment's first frames go out: the timeline begins with the
    /// first frame any source captured, so that a recording does not start
    /// with the moment its sources took to open, nor a resume with a gap.
    fn begin(&mut self) {
        self.begun = true;
        let Some(first) = self.lanes().filter_map(|lane| lane.start).min() else {
            return;
        };
        for lane in self.lanes_mut() {
            // Silence before its own first frame, for every lane that has
            // one; the others have nothing queued.
            let silent = (first as usize * lane.channels).min(lane.queue.len());
            lane.queue.drain(..silent);
        }
        self.mixed = first;
    }
}

/// A sample as 16 bits, clamped.
fn to_i16(sample: f32) -> i16 {
    (sample.clamp(-1.0, 1.0) * f32::from(i16::MAX)) as i16
}

/// The macOS app's echo handling for one recording.
struct Ducking {
    minimum_gain: f32,
    low: f32,
    high: f32,
    hold_samples: u32,
    envelope_attack: f32,
    envelope_release: f32,
    gain_attack: f32,
    gain_release: f32,
    envelope: f32,
    gain: f32,
    hold: u32,
}

impl Ducking {
    /// `None` for no echo handling.
    fn new(echo: EchoHandling) -> Option<Self> {
        // Minimum gain, thresholds, then the times in seconds: hold, the
        // envelope's attack and release, the gain's attack and release.
        let (minimum_gain, low, high, hold, env_attack, env_release, attack, release) = match echo {
            EchoHandling::Aggressive => (0.18, 0.006, 0.025, 0.12, 0.008, 0.06, 0.02, 0.28),
            EchoHandling::Medium => (0.42, 0.01, 0.04, 0.08, 0.012, 0.08, 0.035, 0.2),
            EchoHandling::Off => return None,
        };
        let rate = f64::from(RATE);
        let coefficient = |seconds: f64| (-1.0 / (seconds * rate)).exp() as f32;
        Some(Self {
            minimum_gain,
            low,
            high,
            hold_samples: ((rate * hold) as u32).max(1),
            envelope_attack: coefficient(env_attack),
            envelope_release: coefficient(env_release),
            gain_attack: coefficient(attack),
            gain_release: coefficient(release),
            envelope: 0.0,
            gain: 1.0,
            hold: 0,
        })
    }

    /// The microphone's gain for this frame of system audio.
    fn gain(&mut self, system: f32) -> f32 {
        let magnitude = system.abs();
        let coefficient = if magnitude > self.envelope {
            self.envelope_attack
        } else {
            self.envelope_release
        };
        self.envelope = magnitude + coefficient * (self.envelope - magnitude);
        let target = if self.envelope >= self.high {
            self.hold = self.hold_samples;
            self.minimum_gain
        } else if self.envelope <= self.low {
            if self.hold > 0 {
                self.hold -= 1;
                self.minimum_gain
            } else {
                1.0
            }
        } else {
            let progress = (self.envelope - self.low) / (self.high - self.low);
            1.0 - progress * (1.0 - self.minimum_gain)
        };
        let coefficient = if target < self.gain {
            self.gain_attack
        } else {
            self.gain_release
        };
        self.gain = target + coefficient * (self.gain - target);
        self.gain
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HALF: i16 = 16383;

    fn mixer(microphone: bool, system: bool, tracks: Tracks) -> Mixer {
        Mixer::new(microphone, system, tracks, EchoHandling::Off)
    }

    fn take(mixer: &mut Mixer, flush: bool) -> Vec<i16> {
        let mut out = Vec::new();
        mixer.take(&mut out, flush);
        out
    }

    /// The left and right samples of interleaved stereo.
    fn channels(out: &[i16]) -> (Vec<i16>, Vec<i16>) {
        (
            out.iter().step_by(2).copied().collect(),
            out.iter().skip(1).step_by(2).copied().collect(),
        )
    }

    #[test]
    fn a_single_source_fills_both_channels() {
        let mut only_mic = mixer(true, false, Tracks::Mixed);
        only_mic.push(Source::Microphone, 0, &[0.5, -0.5]);
        assert_eq!(take(&mut only_mic, false), [HALF, HALF, -HALF, -HALF]);
        let mut only_system = mixer(false, true, Tracks::Separate);
        only_system.push(Source::SystemAudio, 0, &[0.5, -0.5]);
        assert_eq!(take(&mut only_system, false), [HALF, -HALF]);
    }

    #[test]
    fn mixed_adds_both_and_separate_keeps_them_apart() {
        let mut mixed = mixer(true, true, Tracks::Mixed);
        mixed.push(Source::Microphone, 0, &[0.25, 0.25]);
        mixed.push(Source::SystemAudio, 0, &[0.25, -0.25, 0.9, 0.9]);
        assert_eq!(take(&mut mixed, false), [HALF, 0, 32767, 32767]);
        let mut separate = mixer(true, true, Tracks::Separate);
        separate.push(Source::Microphone, 0, &[0.5]);
        separate.push(Source::SystemAudio, 0, &[0.25, 0.75]);
        assert_eq!(take(&mut separate, false), [HALF, HALF]);
    }

    #[test]
    fn frames_wait_for_the_slower_source_until_a_flush() {
        let mut mixer = mixer(true, true, Tracks::Separate);
        mixer.push(Source::Microphone, 0, &[0.5; 10]);
        // Nothing goes out before both sources have delivered.
        assert!(take(&mut mixer, false).is_empty());
        mixer.push(Source::SystemAudio, 0, &[0.5; 8]);
        assert_eq!(take(&mut mixer, false).len(), 8);
        // The rest goes out at a flush, the system audio silent there.
        let rest = take(&mut mixer, true);
        assert_eq!(rest, [HALF, 0, HALF, 0, HALF, 0, HALF, 0, HALF, 0, HALF, 0]);
        assert!(take(&mut mixer, true).is_empty());
    }

    #[test]
    fn sources_that_open_apart_line_up_by_their_places() {
        // The microphone's first frame goes 100 frames into the segment,
        // the system audio's 300 frames in; the timeline begins with the
        // microphone's.
        let mut mixer = mixer(true, true, Tracks::Separate);
        mixer.push(Source::Microphone, 100, &[0.5; 400]);
        mixer.push(Source::SystemAudio, 300, &[0.5; 400]);
        let (left, right) = channels(&take(&mut mixer, false));
        assert_eq!(left.len(), 400);
        assert!(left.iter().all(|&s| s == HALF));
        assert!(right[..200].iter().all(|&s| s == 0));
        assert!(right[200..].iter().all(|&s| s == HALF));
    }

    #[test]
    fn a_source_that_stalls_comes_back_in_its_place() {
        let mut mixer = mixer(true, true, Tracks::Separate);
        let rate = RATE as usize;
        mixer.push(Source::Microphone, 0, &vec![0.25; rate]);
        mixer.push(Source::SystemAudio, 0, &vec![0.25; 2 * rate]);
        let mut out = take(&mut mixer, false);
        // The microphone stalls for two seconds while the system audio goes
        // on: its silence fills in once it lags too far.
        let mut place = rate as u64;
        for _ in 0..30 {
            mixer.push(Source::SystemAudio, place, &vec![0.25; 2 * rate / 10]);
            place += rate as u64 / 10;
            out.extend(take(&mut mixer, false));
        }
        // It comes back with a marker at the place the system audio has
        // one too.
        let mut back = vec![0.25; rate / 2];
        back[100] = 1.0;
        let mut system = vec![0.25; rate];
        system[200] = 1.0;
        system[201] = 1.0;
        mixer.push(Source::Microphone, place, &back);
        mixer.push(Source::SystemAudio, place, &system);
        out.extend(take(&mut mixer, true));
        let (left, right) = channels(&out);
        let marker = |channel: &[i16]| channel.iter().position(|&s| s == i16::MAX);
        assert_eq!(marker(&left), Some(place as usize + 100));
        assert_eq!(marker(&right), Some(place as usize + 100));
        // The stall is silent on the left.
        assert!(left[rate..place as usize].iter().all(|&s| s == 0));
    }

    #[test]
    fn frames_for_places_already_filled_are_left_out() {
        let mut mixer = mixer(true, false, Tracks::Mixed);
        mixer.push(Source::Microphone, 0, &[0.5; 10]);
        mixer.push(Source::Microphone, 6, &[1.0; 6]);
        let (left, _) = channels(&take(&mut mixer, false));
        assert_eq!(left.len(), 12);
        assert!(left[..10].iter().all(|&s| s == HALF));
        assert!(left[10..].iter().all(|&s| s == i16::MAX));
    }

    #[test]
    fn a_resume_goes_on_without_a_gap() {
        let mut mixer = mixer(true, true, Tracks::Separate);
        mixer.push(Source::Microphone, 50, &[0.5; 10]);
        mixer.push(Source::SystemAudio, 50, &[0.5; 20]);
        assert_eq!(take(&mut mixer, true).len(), 20);
        // The next segment's sources open 4,000 frames into it.
        mixer.restart();
        mixer.push(Source::Microphone, 4_000, &[0.5; 10]);
        mixer.push(Source::SystemAudio, 4_010, &[0.5; 20]);
        let (left, right) = channels(&take(&mut mixer, true));
        assert_eq!(left[..10], [HALF; 10]);
        assert_eq!(left[10..], [0; 10]);
        assert_eq!(right[..10], [0; 10]);
        assert_eq!(right[10..], [HALF; 10]);
    }

    #[test]
    fn a_source_with_a_minute_queued_takes_no_more() {
        let mut mixer = mixer(true, true, Tracks::Separate);
        assert!(mixer.push(Source::Microphone, 0, &vec![0.5; MAX_QUEUED]));
        assert!(!mixer.push(Source::Microphone, MAX_QUEUED as u64, &[0.5]));
        // Once the file takes them, it takes more again.
        take(&mut mixer, true);
        assert!(mixer.push(Source::Microphone, MAX_QUEUED as u64, &[0.5]));
    }

    #[test]
    fn a_source_that_stops_delivering_is_filled_with_silence() {
        let mut mixer = mixer(true, true, Tracks::Separate);
        mixer.push(Source::Microphone, 0, &vec![0.5; MAX_LAG]);
        assert!(take(&mut mixer, false).is_empty());
        mixer.push(Source::Microphone, MAX_LAG as u64, &[0.5]);
        let out = take(&mut mixer, false);
        assert_eq!(out.len(), 2 * (MAX_LAG + 1 - LAG_KEPT));
        assert_eq!(&out[..2], [HALF, 0]);
    }

    #[test]
    fn a_failed_source_is_silent_and_the_other_goes_on() {
        let mut mixer = mixer(true, true, Tracks::Separate);
        mixer.push(Source::SystemAudio, 0, &[0.5, 0.5]);
        mixer.fail(Source::Microphone);
        assert!(!mixer.all_failed());
        assert_eq!(take(&mut mixer, false), [0, HALF]);
        mixer.push(Source::Microphone, 1, &[0.5]);
        assert!(take(&mut mixer, false).is_empty());
        mixer.fail(Source::SystemAudio);
        assert!(mixer.all_failed());
        // The next segment opens both again.
        mixer.restart();
        assert!(!mixer.all_failed());
    }

    #[test]
    fn echo_handling_turns_the_microphone_down_while_the_system_is_loud() {
        let mut ducked = Mixer::new(true, true, Tracks::Mixed, EchoHandling::Aggressive);
        let frames = RATE as usize / 2;
        ducked.push(Source::Microphone, 0, &vec![0.5; frames]);
        ducked.push(Source::SystemAudio, 0, &vec![0.0; 2 * frames]);
        let quiet = take(&mut ducked, false);
        assert_eq!(quiet.last(), Some(&HALF));
        ducked.push(Source::Microphone, frames as u64, &vec![0.5; frames]);
        let loud: Vec<f32> = (0..2 * frames)
            .map(|i| if (i / 2) % 2 == 0 { 0.3 } else { -0.3 })
            .collect();
        ducked.push(Source::SystemAudio, frames as u64, &loud);
        let out = take(&mut ducked, false);
        // The microphone ends near its minimum gain under the loud system,
        // whose last frame is -0.3.
        let last = f32::from(out[out.len() - 2]) / 32767.0;
        assert!((last - (0.5 * 0.18 - 0.3)).abs() < 0.01, "{last}");
        // Separate tracks are never ducked.
        assert!(
            Mixer::new(true, true, Tracks::Separate, EchoHandling::Aggressive)
                .ducking
                .is_none()
        );
        assert!(
            Mixer::new(true, true, Tracks::Mixed, EchoHandling::Off)
                .ducking
                .is_none()
        );
    }

    fn at(placement: &Placement, ms: u64) -> Instant {
        placement.started + Duration::from_millis(ms)
    }

    const MS: u64 = RATE as u64 / 1000;
    /// The frames of a 33 ms fragment.
    const FRAGMENT: u64 = 33 * MS;

    /// Delivers as the Recorder's reader does: after every read, the frames
    /// whose place is known go out, and those keep the place they went to.
    struct Reader {
        placement: Placement,
        delivered: u64,
        /// The offsets of the places the frames went to: from which frame of
        /// the stream on, which offset.
        offsets: Vec<(u64, i64)>,
    }

    impl Reader {
        fn new() -> Self {
            Self {
                placement: Placement::new(Instant::now()),
                delivered: 0,
                offsets: Vec::new(),
            }
        }

        fn at(&self, ms: u64) -> Instant {
            at(&self.placement, ms)
        }

        fn read(&mut self, frames: u64, arrived: Instant) {
            self.placement.read(frames, arrived);
            self.deliver();
        }

        fn finish(&mut self) {
            self.placement.finish();
            self.deliver();
        }

        fn deliver(&mut self) {
            let known = self.placement.known();
            assert!(known >= self.delivered, "frames that went out moved");
            for run in self.placement.runs(self.delivered, known - self.delivered) {
                let frame = self.delivered + run.skip as u64;
                let offset = run.place as i64 - frame as i64;
                if self.offsets.last().is_none_or(|&(_, last)| last != offset) {
                    self.offsets.push((frame, offset));
                }
            }
            self.delivered = known;
        }
    }

    #[test]
    fn a_stream_that_delivers_late_at_times_keeps_its_place() {
        let mut placement = Placement::new(Instant::now());
        // The first frame was captured 80 ms in; each fragment comes when
        // its last frame was captured, up to 30 ms late, and one 70 ms late.
        for i in 1..=60u64 {
            let late = if i == 40 { 70 } else { i * 7 % 31 };
            placement.read(FRAGMENT, at(&placement, 80 + i * 33 + late));
        }
        let runs = placement.runs(0, 60 * FRAGMENT);
        assert_eq!(runs.len(), 1);
        // The first fragment came 7 ms late.
        assert_eq!(runs[0].place, 87 * MS);
        assert_eq!((runs[0].skip, runs[0].frames), (0, 60 * FRAGMENT as usize));
    }

    #[test]
    fn a_device_clock_that_runs_ahead_or_behind_moves_no_frame() {
        // A clock 0.02 % off, for ten minutes: 120 ms more or less than the
        // time that passed.
        for every in [32_993_400, 33_006_600] {
            let mut placement = Placement::new(Instant::now());
            for i in 1..=18_000u64 {
                let arrived = placement.started + Duration::from_nanos(i * every);
                placement.read(FRAGMENT, arrived);
            }
            assert_eq!(placement.runs(0, 18_000 * FRAGMENT).len(), 1);
        }
    }

    #[test]
    fn a_stream_that_stalled_goes_on_where_it_was_captured() {
        let mut reader = Reader::new();
        for i in 1..=10u64 {
            reader.read(FRAGMENT, reader.at(i * 33));
        }
        // Nothing for a second, then the stream goes on; its first fragment
        // after comes 5 ms late.
        reader.read(FRAGMENT, reader.at(1_363 + 5));
        // Its frames wait until the stream stayed apart for a while.
        assert_eq!(reader.delivered, 10 * FRAGMENT);
        for i in 12..=15u64 {
            reader.read(FRAGMENT, reader.at(i * 33 + 1_000));
        }
        assert_eq!(reader.delivered, 15 * FRAGMENT);
        // From the stall on, where the fragments on time after it say.
        assert_eq!(reader.offsets, [(0, 0), (10 * FRAGMENT, 1_000 * MS as i64)]);
        // Later frames keep the new place; the old one is not needed.
        reader.read(FRAGMENT, reader.at(16 * 33 + 1_000));
        assert_eq!(reader.offsets.len(), 2);
        assert_eq!(reader.placement.offsets.len(), 1);
    }

    #[test]
    fn frames_the_server_kept_while_the_thread_was_held_up_keep_their_place() {
        let mut reader = Reader::new();
        for i in 1..=10u64 {
            reader.read(FRAGMENT, reader.at(i * 33));
        }
        // The thread is held up until 4.3 s; then the server hands over what
        // it kept, in pieces half a millisecond apart.
        let piece = 233 * MS;
        for k in 0..17u64 {
            let arrived = reader.placement.started + Duration::from_micros(4_300_000 + k * 500);
            reader.read(piece, arrived);
        }
        assert_eq!(reader.delivered, 10 * FRAGMENT);
        // Then the stream goes on as before.
        let kept = 10 * FRAGMENT + 17 * piece;
        for j in 2..=8u64 {
            reader.read(FRAGMENT, reader.at((kept + j * FRAGMENT) / MS));
        }
        assert_eq!(reader.delivered, kept + 7 * FRAGMENT);
        assert_eq!(reader.offsets, [(0, 0)]);
    }

    #[test]
    fn a_short_stall_shows_once_the_times_before_it_are_settled() {
        let mut reader = Reader::new();
        for i in 1..=10u64 {
            reader.read(FRAGMENT, reader.at(i * 33));
        }
        // 300 ms without frames: the fragments after it come late until no
        // time before the stall is left to compare with. They wait
        // meanwhile, so that none goes out in the place before the stall.
        for i in 11..=30u64 {
            reader.read(FRAGMENT, reader.at(i * 33 + 300));
            // Apart once the last fragment before it is more than 500 ms
            // ago; moved 100 ms after.
            let delivered = if i < 21 { 10 } else { i };
            assert_eq!(reader.delivered, delivered * FRAGMENT, "{i}");
        }
        // From the first fragment after the stall on.
        assert_eq!(reader.offsets, [(0, 0), (10 * FRAGMENT, 300 * MS as i64)]);
    }

    #[test]
    fn a_stall_right_before_the_end_shows_there_too() {
        let mut reader = Reader::new();
        for i in 1..=10u64 {
            reader.read(FRAGMENT, reader.at(i * 33));
        }
        // The stream ends 200 ms after a stall of 300 ms, before it could
        // count as apart; it came late for longer than a held-up thread.
        for i in 11..=16u64 {
            reader.read(FRAGMENT, reader.at(i * 33 + 300));
        }
        assert_eq!(reader.delivered, 10 * FRAGMENT);
        reader.finish();
        assert_eq!(reader.delivered, 16 * FRAGMENT);
        assert_eq!(reader.offsets, [(0, 0), (10 * FRAGMENT, 300 * MS as i64)]);
    }

    #[test]
    fn a_thread_held_up_until_the_end_keeps_its_place() {
        // Held up for 4 s, the stream ends with what it got first after it:
        // what the server kept and the stream did not take is lost.
        for pieces in [1, 3] {
            let mut reader = Reader::new();
            for i in 1..=10u64 {
                reader.read(FRAGMENT, reader.at(i * 33));
            }
            for k in 0..pieces {
                let arrived = reader.placement.started + Duration::from_micros(4_300_000 + k * 500);
                reader.read(233 * MS, arrived);
            }
            assert_eq!(reader.delivered, 10 * FRAGMENT);
            reader.finish();
            assert_eq!(reader.delivered, 10 * FRAGMENT + pieces * 233 * MS);
            assert_eq!(reader.offsets, [(0, 0)], "{pieces}");
        }
    }

    #[test]
    fn frames_a_busy_server_lost_move_nothing() {
        let mut placement = Placement::new(Instant::now());
        // Twice 50 ms of frames go missing, as when the server could not
        // keep up for a moment; the other source lost them too.
        for i in 1..=60u64 {
            let lost = match i {
                ..=20 => 0,
                21..=40 => 50,
                _ => 100,
            };
            placement.read(FRAGMENT, at(&placement, i * 33 + lost));
        }
        assert_eq!(placement.runs(0, 60 * FRAGMENT).len(), 1);
    }

    #[test]
    fn a_stream_whose_first_frames_came_late_moves_back_once() {
        let mut reader = Reader::new();
        // The first fragment comes 300 ms late, the nine after it at once
        // right after; then they come on time.
        reader.read(FRAGMENT, reader.at(333));
        reader.read(9 * FRAGMENT, reader.at(336));
        for i in 11..=20u64 {
            reader.read(FRAGMENT, reader.at(i * 33));
        }
        assert_eq!(reader.delivered, 20 * FRAGMENT);
        // The first fragment where it came; from the second read on, where
        // the fragments on time say.
        assert_eq!(reader.offsets, [(0, 300 * MS as i64), (FRAGMENT, 0)]);
    }

    #[test]
    fn frames_captured_before_the_timeline_begins_are_left_out() {
        let mut placement = Placement::new(Instant::now());
        // The first fragment comes at once: its frames were captured before
        // the segment.
        placement.read(100, placement.started);
        let runs = placement.runs(0, 100);
        assert!(runs.is_empty());
        placement.read(FRAGMENT, at(&placement, 33));
        let runs = placement.runs(100, FRAGMENT);
        assert_eq!(runs.len(), 1);
        assert_eq!((runs[0].place, runs[0].skip), (0, 0));
    }
}
