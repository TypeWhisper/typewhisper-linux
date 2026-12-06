//! Brings the microphone and the system audio together into the Recorder's
//! stereo frames, as the macOS app mixes its two files: mixed puts both on
//! both channels, separate puts the microphone left and the system audio
//! right. Echo handling turns the microphone down while the system audio is
//! loud, so that what the speakers play into the microphone is not doubled;
//! its settings are those of the macOS app.

use std::collections::VecDeque;

use super::{EchoHandling, RATE, Source, Tracks};

/// One source loses its place only when it lags this far behind the other:
/// then the frames it misses count as silence. Streams deliver every 33 ms,
/// so only a source that stopped delivering lags this far.
const MAX_LAG: usize = 2 * RATE as usize;
/// What stays queued of the source ahead once a lag is filled.
const LAG_KEPT: usize = RATE as usize / 2;

/// The samples a source has delivered and not yet been mixed.
struct Lane {
    channels: usize,
    queue: VecDeque<f32>,
    /// The stream failed: the lane is silent until the next segment.
    failed: bool,
}

impl Lane {
    fn new(channels: usize) -> Self {
        Self {
            channels,
            queue: VecDeque::new(),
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

    pub fn push(&mut self, source: Source, samples: &[f32]) {
        if let Some(lane) = self.lane(source)
            && !lane.failed
        {
            lane.queue.extend(samples);
        }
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

    /// A new segment after a pause: the sources open again.
    pub fn restart(&mut self) {
        for lane in self.microphone.iter_mut().chain(self.system.iter_mut()) {
            lane.failed = false;
            lane.queue.clear();
        }
    }

    /// Mixes the frames that every source has delivered into `out`, as
    /// interleaved stereo. With `flush`, as when the sources have stopped,
    /// it mixes everything, and the sources with less are silent at the end.
    /// Returns the frames mixed.
    pub fn take(&mut self, out: &mut Vec<i16>, flush: bool) -> usize {
        let longest = self.lanes().map(Lane::frames).max().unwrap_or(0);
        let frames = if flush {
            longest
        } else {
            let waiting = self
                .lanes()
                .filter(|lane| !lane.failed)
                .map(Lane::frames)
                .min();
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
        frames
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

    #[test]
    fn a_single_source_fills_both_channels() {
        let mut only_mic = mixer(true, false, Tracks::Mixed);
        only_mic.push(Source::Microphone, &[0.5, -0.5]);
        assert_eq!(take(&mut only_mic, false), [HALF, HALF, -HALF, -HALF]);
        let mut only_system = mixer(false, true, Tracks::Separate);
        only_system.push(Source::SystemAudio, &[0.5, -0.5]);
        assert_eq!(take(&mut only_system, false), [HALF, -HALF]);
    }

    #[test]
    fn mixed_adds_both_and_separate_keeps_them_apart() {
        let mut mixed = mixer(true, true, Tracks::Mixed);
        mixed.push(Source::Microphone, &[0.25, 0.25]);
        mixed.push(Source::SystemAudio, &[0.25, -0.25, 0.9, 0.9]);
        assert_eq!(take(&mut mixed, false), [HALF, 0, 32767, 32767]);
        let mut separate = mixer(true, true, Tracks::Separate);
        separate.push(Source::Microphone, &[0.5]);
        separate.push(Source::SystemAudio, &[0.25, 0.75]);
        assert_eq!(take(&mut separate, false), [HALF, HALF]);
    }

    #[test]
    fn frames_wait_for_the_slower_source_until_a_flush() {
        let mut mixer = mixer(true, true, Tracks::Separate);
        mixer.push(Source::Microphone, &[0.5; 10]);
        mixer.push(Source::SystemAudio, &[0.5; 8]);
        assert_eq!(take(&mut mixer, false).len(), 8);
        // The rest goes out at a flush, the system audio silent there.
        let rest = take(&mut mixer, true);
        assert_eq!(rest, [HALF, 0, HALF, 0, HALF, 0, HALF, 0, HALF, 0, HALF, 0]);
        assert!(take(&mut mixer, true).is_empty());
    }

    #[test]
    fn a_source_that_stops_delivering_is_filled_with_silence() {
        let mut mixer = mixer(true, true, Tracks::Separate);
        mixer.push(Source::Microphone, &vec![0.5; MAX_LAG]);
        assert!(take(&mut mixer, false).is_empty());
        mixer.push(Source::Microphone, &[0.5]);
        let out = take(&mut mixer, false);
        assert_eq!(out.len(), 2 * (MAX_LAG + 1 - LAG_KEPT));
        assert_eq!(&out[..2], [HALF, 0]);
    }

    #[test]
    fn a_failed_source_is_silent_and_the_other_goes_on() {
        let mut mixer = mixer(true, true, Tracks::Separate);
        mixer.push(Source::SystemAudio, &[0.5, 0.5]);
        mixer.fail(Source::Microphone);
        assert!(!mixer.all_failed());
        assert_eq!(take(&mut mixer, false), [0, HALF]);
        mixer.push(Source::Microphone, &[0.5]);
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
        ducked.push(Source::Microphone, &vec![0.5; frames]);
        ducked.push(Source::SystemAudio, &vec![0.0; 2 * frames]);
        let quiet = take(&mut ducked, false);
        assert_eq!(quiet.last(), Some(&HALF));
        ducked.push(Source::Microphone, &vec![0.5; frames]);
        let loud: Vec<f32> = (0..2 * frames)
            .map(|i| if (i / 2) % 2 == 0 { 0.3 } else { -0.3 })
            .collect();
        ducked.push(Source::SystemAudio, &loud);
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
}
