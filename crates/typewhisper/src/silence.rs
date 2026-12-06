//! The silence stop of a toggle dictation, as in the macOS app: once the user
//! has spoken, a recording ends after the chosen stretch of silence, and the
//! indicator counts down before it does.
//!
//! The detector reads only recorded samples, so its time is audio time: an
//! input that stalls delivers no frames and never counts as silence.

use tw_platform::audio::SAMPLE_RATE;
use tw_platform::i18n::{tr, tr_with};

/// 100 ms frames.
const FRAMES_PER_SECOND: u32 = 10;
pub(crate) const FRAME_SAMPLES: usize = (SAMPLE_RATE / FRAMES_PER_SECOND) as usize;
/// Frames at or above this RMS count as speech, the macOS app's floor.
const SPEECH_RMS_FLOOR: f32 = 0.004;

/// The silence durations the settings offer, in seconds.
pub const MIN_DURATION: f64 = 1.0;
pub const MAX_DURATION: f64 = 10.0;
pub const DEFAULT_DURATION: f64 = 3.0;
/// Speech needed before silence can end the recording, so that a key click
/// or a short noise at the start cannot arm the stop.
const MIN_SPEECH_SECONDS: f64 = 0.3;
/// The countdown runs for the last two seconds at most, and for at most half
/// the silence duration, so that a short pause does not bring it up.
const MAX_WARNING_SECONDS: f64 = 2.0;

/// A stored duration in the offered range, in tenths of a second. Anything
/// that is not a number gives the default.
pub fn clamped_duration(value: Option<f64>) -> f64 {
    match value {
        Some(value) if value.is_finite() => {
            ((value * 10.0).round() / 10.0).clamp(MIN_DURATION, MAX_DURATION)
        }
        _ => DEFAULT_DURATION,
    }
}

/// The duration as the settings show it: "3" or "2.5", with the decimal
/// separator of `decimal`, as the macOS app shows at most one decimal.
pub fn duration_text(seconds: f64, decimal: char) -> String {
    let tenths = (seconds * 10.0).round() as i64;
    if tenths % 10 == 0 {
        (tenths / 10).to_string()
    } else {
        format!("{}{decimal}{}", tenths / 10, tenths % 10)
    }
}

/// The duration typed into the settings, with "." or "," before the
/// decimal; `None` when the text holds no number.
pub fn parse_duration(text: &str) -> Option<f64> {
    let number: String = text
        .trim()
        .chars()
        .map(|c| if c == ',' { '.' } else { c })
        .collect();
    number
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite())
        .map(|v| clamped_duration(Some(v)))
}

/// Whether a frame of about 100 ms holds speech, by its loudness, as on
/// macOS. The live text's preview uses it too.
pub(crate) fn frame_contains_speech(frame: &[f32]) -> bool {
    if frame.is_empty() {
        return false;
    }
    let rms = (frame.iter().map(|s| s * s).sum::<f32>() / frame.len() as f32).sqrt();
    rms >= SPEECH_RMS_FLOOR
}

/// Below this peak, a recording has no speech, however short.
const QUIET_PEAK_FLOOR: f32 = 0.003;
/// Below this peak, a recording of a second or more has no speech, or of 8
/// seconds or more while short quiet clips are transcribed.
const PEAK_FLOOR: f32 = 0.006;
const LONG_QUIET_SECONDS: f64 = 8.0;

/// Whether a dictation's recording has no speech, so that it does not go to
/// the engine, as the macOS app decides. `peak` is the loudest moment of the
/// input before the microphone gain, as the macOS app measures it: the RMS of
/// a block of about 5 ms, see `tw_platform::gain::peak_rms`. Exact zeros,
/// which a muted or dead input delivers, never have speech. With `aggressive`,
/// the macOS default of transcribing short and quiet clips more
/// aggressively, anything shorter than a second with a sound in it is
/// transcribed, and a longer recording has no speech when its loudest moment
/// stays below 0.003 RMS, or below 0.006 from 8 seconds on. Without it, the
/// loudest moment has to reach 0.003 below a second and 0.006 from a second
/// on.
pub fn no_speech(samples: &[f32], peak: f32, aggressive: bool) -> bool {
    if samples.iter().all(|s| *s == 0.0) {
        return true;
    }
    let seconds = samples.len() as f64 / f64::from(SAMPLE_RATE);
    if seconds < 1.0 {
        return !aggressive && peak < QUIET_PEAK_FLOOR;
    }
    let long = !aggressive || seconds >= LONG_QUIET_SECONDS;
    peak < QUIET_PEAK_FLOOR || (peak < PEAK_FLOOR && long)
}

fn frames(seconds: f64) -> u32 {
    (seconds * f64::from(FRAMES_PER_SECOND)).round() as u32
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// No speech yet. A recording never stops on its own before the user
    /// speaks.
    WaitingForSpeech,
    /// The user speaks, or pauses for less than the warning window.
    Listening,
    /// The trailing silence is about to reach the limit, in this many 100 ms
    /// frames; the indicator counts down.
    Stopping { frames_left: u32 },
    /// The trailing silence reached the chosen duration.
    EndpointReached,
}

impl Phase {
    /// The whole seconds the countdown shows, rounded up, while it runs.
    pub fn countdown(self) -> Option<u32> {
        match self {
            Phase::Stopping { frames_left } => Some(frames_left.div_ceil(FRAMES_PER_SECOND).max(1)),
            _ => None,
        }
    }
}

/// The countdown in the indicator. It says that the recording is about to
/// stop and how to keep it going.
pub fn countdown_text(seconds: u32) -> String {
    if seconds == 1 {
        tr("Stopping in 1 second. Keep talking to continue.")
    } else {
        tr_with(
            "Stopping in {seconds} seconds. Keep talking to continue.",
            &[("seconds", &seconds.to_string())],
        )
    }
}

/// Decides when trailing silence ends a recording.
#[derive(Debug)]
pub struct Detector {
    required_speech: u32,
    required_silence: u32,
    warning: u32,
    /// Samples short of a whole frame, for the next call.
    pending: Vec<f32>,
    /// Speech frames in a row; a silent frame starts the count again.
    speech_run: u32,
    /// Set once one continuous run of speech reached the minimum.
    heard_speech: bool,
    trailing_silence: u32,
    phase: Phase,
}

impl Detector {
    pub fn new(seconds: f64) -> Self {
        let seconds = clamped_duration(Some(seconds));
        Self {
            required_speech: frames(MIN_SPEECH_SECONDS),
            required_silence: frames(seconds).max(1),
            warning: frames(MAX_WARNING_SECONDS.min(seconds / 2.0)),
            pending: Vec::with_capacity(FRAME_SAMPLES),
            speech_run: 0,
            heard_speech: false,
            trailing_silence: 0,
            phase: Phase::WaitingForSpeech,
        }
    }

    pub fn phase(&self) -> Phase {
        self.phase
    }

    /// Judges newly recorded samples in whole frames; a shorter rest waits
    /// for the next call. Once the endpoint is reached, the phase stays.
    pub fn append(&mut self, samples: &[f32]) -> Phase {
        if self.phase == Phase::EndpointReached {
            return self.phase;
        }
        self.pending.extend_from_slice(samples);
        let mut offset = 0;
        while self.pending.len() - offset >= FRAME_SAMPLES {
            let frame = &self.pending[offset..offset + FRAME_SAMPLES];
            offset += FRAME_SAMPLES;
            if frame_contains_speech(frame) {
                self.speech_run += 1;
                if self.speech_run >= self.required_speech {
                    self.heard_speech = true;
                }
                self.trailing_silence = 0;
            } else {
                // Separate noise bursts, a click or a cough, never add up to
                // speech.
                self.speech_run = 0;
                self.trailing_silence += 1;
            }
            // The first frame that completes the silence ends the recording,
            // even when the same samples go on with speech.
            if self.heard_speech && self.trailing_silence >= self.required_silence {
                break;
            }
        }
        self.pending.drain(..offset);
        self.phase = self.current_phase();
        if self.phase == Phase::EndpointReached {
            self.pending.clear();
        }
        self.phase
    }

    fn current_phase(&self) -> Phase {
        if !self.heard_speech {
            return Phase::WaitingForSpeech;
        }
        let left = self.required_silence.saturating_sub(self.trailing_silence);
        if left == 0 {
            Phase::EndpointReached
        } else if left <= self.warning {
            Phase::Stopping { frames_left: left }
        } else {
            Phase::Listening
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tw_platform::gain::peak_rms;

    /// Judges `samples` as they come without gain.
    fn judge(samples: &[f32], aggressive: bool) -> bool {
        no_speech(samples, peak_rms(samples), aggressive)
    }

    /// 100 ms frames of speech (RMS 0.1) or silence.
    fn speech(seconds: f64) -> Vec<f32> {
        vec![0.1; (seconds * f64::from(SAMPLE_RATE)).round() as usize]
    }

    fn silence(seconds: f64) -> Vec<f32> {
        vec![0.0; (seconds * f64::from(SAMPLE_RATE)).round() as usize]
    }

    /// Feeds `samples` in chunks of the recorder's size, 1/30 s, and returns
    /// every phase change with the frame count at which it happened.
    fn phases(detector: &mut Detector, samples: &[f32]) -> Vec<Phase> {
        let mut seen = Vec::new();
        for chunk in samples.chunks(SAMPLE_RATE as usize / 30) {
            let before = detector.phase();
            let after = detector.append(chunk);
            if after != before {
                seen.push(after);
            }
        }
        seen
    }

    #[test]
    fn stops_after_the_silence_with_a_countdown() {
        let mut detector = Detector::new(3.0);
        assert_eq!(
            phases(&mut detector, &speech(1.0)),
            [Phase::Listening],
            "0.3 s of speech arms the stop"
        );
        let seen = phases(&mut detector, &silence(3.5));
        // The countdown starts at half the duration, 1.5 s before the stop.
        assert_eq!(seen.first(), Some(&Phase::Stopping { frames_left: 15 }));
        assert_eq!(seen.last(), Some(&Phase::EndpointReached));
        // The countdown shows 2, then 1, rounded up, never 0.
        let shown: Vec<u32> = seen.iter().filter_map(|p| p.countdown()).collect();
        assert_eq!(shown.first(), Some(&2));
        assert_eq!(shown.last(), Some(&1));
        assert!(shown.windows(2).all(|w| w[0] >= w[1]));
    }

    #[test]
    fn ends_at_the_frame_that_completes_the_silence() {
        let mut detector = Detector::new(1.0);
        detector.append(&speech(0.5));
        assert_eq!(
            detector.append(&silence(0.9)),
            Phase::Stopping { frames_left: 1 }
        );
        // The same samples go on with speech, but the silence was complete.
        let mut rest = silence(0.1);
        rest.extend(speech(1.0));
        assert_eq!(detector.append(&rest), Phase::EndpointReached);
        assert_eq!(detector.append(&speech(1.0)), Phase::EndpointReached);
    }

    #[test]
    fn never_stops_before_speech() {
        let mut detector = Detector::new(1.0);
        assert!(phases(&mut detector, &silence(20.0)).is_empty());
        assert_eq!(detector.phase(), Phase::WaitingForSpeech);
    }

    #[test]
    fn short_noises_do_not_arm_the_stop() {
        let mut detector = Detector::new(1.0);
        // Clicks of 0.2 s with pauses between them never make 0.3 s of speech.
        for _ in 0..10 {
            detector.append(&speech(0.2));
            detector.append(&silence(0.5));
        }
        assert_eq!(detector.phase(), Phase::WaitingForSpeech);
        detector.append(&speech(0.3));
        assert_eq!(detector.phase(), Phase::Listening);
    }

    #[test]
    fn talking_again_ends_the_countdown() {
        let mut detector = Detector::new(3.0);
        detector.append(&speech(1.0));
        assert!(detector.append(&silence(2.0)).countdown().is_some());
        assert_eq!(detector.append(&speech(0.1)), Phase::Listening);
        // The silence counts from the last speech again.
        assert_eq!(detector.append(&silence(0.9)), Phase::Listening);
        assert_eq!(detector.append(&silence(2.1)), Phase::EndpointReached);
    }

    #[test]
    fn a_short_duration_counts_down_for_half_of_it() {
        let mut detector = Detector::new(1.0);
        detector.append(&speech(0.5));
        assert_eq!(detector.append(&silence(0.4)), Phase::Listening);
        assert_eq!(
            detector.append(&silence(0.1)),
            Phase::Stopping { frames_left: 5 }
        );
    }

    #[test]
    fn waits_for_whole_frames() {
        let mut detector = Detector::new(1.0);
        detector.append(&speech(0.3));
        // One sample short of a second of silence is nine frames.
        let almost = vec![0.0; 10 * FRAME_SAMPLES - 1];
        for chunk in almost.chunks(700) {
            detector.append(chunk);
        }
        assert_eq!(detector.phase(), Phase::Stopping { frames_left: 1 });
        assert_eq!(detector.append(&[0.0]), Phase::EndpointReached);
    }

    #[test]
    fn quiet_frames_below_the_floor_are_silence() {
        assert!(!frame_contains_speech(&[]));
        assert!(!frame_contains_speech(&vec![0.003; FRAME_SAMPLES]));
        assert!(frame_contains_speech(&vec![0.004; FRAME_SAMPLES]));
        assert!(frame_contains_speech(&vec![-0.5; FRAME_SAMPLES]));
    }

    #[test]
    fn finds_recordings_without_speech_like_the_mac() {
        // Exact zeros, however short.
        assert!(judge(&silence(0.5), true));
        assert!(judge(&silence(3.0), true));
        assert!(judge(&[], true));
        // Short quiet clips are transcribed, as on macOS.
        assert!(!judge(&vec![0.001; 8000], true));
        // From a second on, a peak below 0.003 is silence.
        assert!(judge(&vec![0.002; 32_000], true));
        let mut quiet = vec![0.004; 32_000];
        assert!(!judge(&quiet, true));
        // From 8 seconds on, the floor is 0.006, but one loud moment is enough.
        quiet.resize(16_000 * 9, 0.004);
        assert!(judge(&quiet, true));
        quiet.extend(speech(0.1));
        assert!(!judge(&quiet, true));
    }

    #[test]
    fn without_the_aggressive_setting_quiet_clips_are_no_speech() {
        // Exact zeros stay no speech.
        assert!(judge(&silence(0.5), false));
        assert!(judge(&[], false));
        // Below a second, the peak needs 0.003; any sound is no longer enough.
        assert!(judge(&vec![0.001; 8000], false));
        assert!(!judge(&vec![0.004; 8000], false));
        // From a second on, it needs 0.006 at once, not only from 8 seconds.
        let quiet = vec![0.004; 32_000];
        assert!(judge(&quiet, false));
        assert!(!judge(&quiet, true));
        assert!(!judge(&vec![0.006; 32_000], false));
        let mut long = vec![0.004; 16_000 * 9];
        assert!(judge(&long, false));
        long.extend(speech(0.1));
        assert!(!judge(&long, false));
    }

    #[test]
    fn a_short_sound_counts_as_the_peak() {
        // 10 ms at 0.008 in 3 s of 0.001: averaged over 100 ms it would stay
        // below the floor, but the macOS app's 5 ms buffers catch it.
        let mut clip = vec![0.001; 48_000];
        clip[16_000..16_160].fill(0.008);
        assert!(peak_rms(&clip) >= QUIET_PEAK_FLOOR);
        assert!(!judge(&clip, true));
        clip[16_000..16_160].fill(0.001);
        assert!(judge(&clip, true));
    }

    #[test]
    fn the_gain_does_not_turn_room_noise_into_speech() {
        // As on macOS, the peak before the microphone gain decides: noise
        // that a boost lifts above the floor is still no speech.
        let boosted = vec![0.02; 48_000];
        assert!(no_speech(&boosted, 0.002, true));
        assert!(!no_speech(&boosted, 0.004, true));
    }

    #[test]
    fn durations_stay_in_range_in_tenths() {
        assert_eq!(clamped_duration(None), DEFAULT_DURATION);
        assert_eq!(clamped_duration(Some(f64::NAN)), DEFAULT_DURATION);
        assert_eq!(clamped_duration(Some(0.2)), 1.0);
        assert_eq!(clamped_duration(Some(25.0)), 10.0);
        assert_eq!(clamped_duration(Some(2.46)), 2.5);
        assert_eq!(Detector::new(0.0).required_silence, 10);
        assert_eq!(Detector::new(99.0).required_silence, 100);
    }

    #[test]
    fn shows_and_reads_durations_like_the_mac() {
        assert_eq!(duration_text(3.0, '.'), "3");
        assert_eq!(duration_text(2.5, ','), "2,5");
        assert_eq!(duration_text(10.0, '.'), "10");
        assert_eq!(parse_duration("2,5"), Some(2.5));
        assert_eq!(parse_duration(" 7.25 "), Some(7.3));
        assert_eq!(parse_duration("12"), Some(10.0));
        assert_eq!(parse_duration("abc"), None);
        assert_eq!(parse_duration(""), None);
    }
}
