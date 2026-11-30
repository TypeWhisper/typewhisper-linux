//! Microphone gain, as in the macOS app: off, Whisper Mode, an automatic gain
//! control that lifts quiet speech toward a target level, or a fixed boost in
//! decibels. Both raise the samples the app records, not the source's volume
//! on the audio server, and a limiter keeps loud sounds from clipping.

use std::ops::Range;
use std::sync::{Arc, Mutex, PoisonError};

/// How dictation raises the microphone level before the level meter, the
/// silence stop and transcription.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GainMode {
    /// The input passes unchanged.
    #[default]
    Off,
    /// Whisper Mode: lifts quiet speech toward a target level.
    Automatic,
    /// A fixed gain in decibels, like an input volume slider, with peak
    /// protection.
    Manual,
}

impl GainMode {
    /// In the order of the macOS picker.
    pub const ALL: [GainMode; 3] = [GainMode::Off, GainMode::Automatic, GainMode::Manual];

    /// The macOS app's stored value.
    pub fn raw(self) -> &'static str {
        match self {
            GainMode::Off => "off",
            GainMode::Automatic => "automatic",
            GainMode::Manual => "manual",
        }
    }

    pub fn from_raw(raw: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|mode| mode.raw() == raw)
    }
}

/// The manual gain's range and default in decibels, as on macOS.
pub const MIN_MANUAL_GAIN_DB: f64 = 0.0;
pub const MAX_MANUAL_GAIN_DB: f64 = 20.0;
pub const DEFAULT_MANUAL_GAIN_DB: f64 = 6.0;

/// A manual gain in the range; anything that is not a number gives the
/// default.
pub fn clamped_gain_db(gain_db: f64) -> f64 {
    if !gain_db.is_finite() {
        return DEFAULT_MANUAL_GAIN_DB;
    }
    gain_db.clamp(MIN_MANUAL_GAIN_DB, MAX_MANUAL_GAIN_DB)
}

/// The gain as the macOS slider shows it: "0 dB" or "+6 dB".
pub fn gain_db_text(gain_db: f64) -> String {
    let rounded = clamped_gain_db(gain_db).round() as i64;
    if rounded == 0 {
        "0 dB".to_owned()
    } else {
        format!("+{rounded} dB")
    }
}

/// The gain of a recording: a mode and the manual gain.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GainSetting {
    pub mode: GainMode,
    manual_gain_db: f64,
}

impl Default for GainSetting {
    fn default() -> Self {
        Self::new(GainMode::Off, DEFAULT_MANUAL_GAIN_DB)
    }
}

impl GainSetting {
    pub fn new(mode: GainMode, manual_gain_db: f64) -> Self {
        Self {
            mode,
            manual_gain_db: clamped_gain_db(manual_gain_db),
        }
    }

    pub fn manual_gain_db(&self) -> f64 {
        self.manual_gain_db
    }

    /// The linear factor of the manual gain, about 2 for +6 dB and 4 for
    /// +12 dB.
    fn manual_linear_gain(&self) -> f32 {
        10f64.powf(self.manual_gain_db / 20.0) as f32
    }
}

/// The setting a recording reads for each block, so that a change applies at
/// once, as on macOS.
#[derive(Clone, Debug, Default)]
pub struct SharedGain(Arc<Mutex<GainSetting>>);

impl SharedGain {
    pub fn get(&self) -> GainSetting {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn set(&self, setting: GainSetting) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = setting;
    }
}

/// The macOS app sets the gain for each buffer of its microphone tap: 256
/// frames, about 5 ms at 48 kHz, which are 85 samples here. Blocks of about
/// that length keep its attack and release times.
pub const BLOCK: usize = 85;

const TARGET_RMS: f32 = 0.1;
const MAXIMUM_GAIN: f32 = 20.0;
const MINIMUM_GAIN: f32 = 1.0;
/// Quieter blocks keep the gain they find, so that the room noise between
/// words is not pumped up.
const ACTIVATION_RMS: f32 = 0.0015;
const PEAK_CEILING: f32 = 0.96;
const GAIN_ATTACK: f32 = 0.45;
const GAIN_RELEASE: f32 = 0.06;
const PEAK_DECAY: f32 = 0.95;
const LIMITER_KNEE: f32 = 0.8;
const LIMITER_CEILING: f32 = 0.98;

/// The gain of one recording or microphone test, the macOS app's
/// `MicrophoneBoostProcessor`. A new one starts at unity gain.
#[derive(Clone, Debug)]
pub struct GainProcessor {
    gain: f32,
    recent_peak: f32,
    /// The mode the state belongs to, so that switching modes starts clean.
    mode: GainMode,
    /// The manual gain the state was set up for; a new value applies at once.
    manual_target: f32,
}

impl Default for GainProcessor {
    fn default() -> Self {
        Self::with(MINIMUM_GAIN, GainMode::Off, MINIMUM_GAIN)
    }
}

impl GainProcessor {
    fn with(gain: f32, mode: GainMode, manual_target: f32) -> Self {
        Self {
            gain,
            recent_peak: 0.0,
            mode,
            manual_target,
        }
    }

    /// Raises `samples` in place, block by block, and returns the RMS of the
    /// loudest block before the gain.
    pub fn process(&mut self, samples: &mut [f32], setting: GainSetting) -> f32 {
        blocks(samples.len())
            .map(|range| self.process_block(&mut samples[range], setting))
            .fold(0.0, f32::max)
    }

    /// One buffer as the macOS app sees it; returns its RMS before the gain.
    fn process_block(&mut self, block: &mut [f32], setting: GainSetting) -> f32 {
        let input_rms = rms(block);
        let gain = match setting.mode {
            GainMode::Off => {
                *self = Self::default();
                return input_rms;
            }
            GainMode::Automatic => self.automatic_gain(input_rms, peak(block)),
            GainMode::Manual => self.manual_gain(setting.manual_linear_gain(), peak(block)),
        };
        // Automatic gain never drops below 1; a manual boost may, while its
        // limiter lowers a block that is already louder than the ceiling.
        if gain != 1.0 {
            apply_gain(gain, block, setting.mode == GainMode::Automatic);
        }
        input_rms
    }

    fn automatic_gain(&mut self, input_rms: f32, input_peak: f32) -> f32 {
        if self.mode != GainMode::Automatic {
            *self = Self::with(MINIMUM_GAIN, GainMode::Automatic, MINIMUM_GAIN);
        }
        self.recent_peak = input_peak.max(self.recent_peak * PEAK_DECAY);
        // Holds the gain through near-silence instead of normalizing each
        // quiet block on its own.
        if input_rms < ACTIVATION_RMS {
            return self.gain;
        }
        let mut desired = (TARGET_RMS / input_rms).clamp(MINIMUM_GAIN, MAXIMUM_GAIN);
        if self.recent_peak > 0.0 {
            desired = desired.min(PEAK_CEILING / self.recent_peak);
        }
        let smoothing = if desired > self.gain {
            GAIN_ATTACK
        } else {
            GAIN_RELEASE
        };
        self.gain += (desired - self.gain) * smoothing;
        // Peak protection is immediate, even when the release is gentle.
        if input_peak > 0.0 {
            self.gain = self.gain.min(PEAK_CEILING / input_peak);
        }
        self.gain = self.gain.clamp(MINIMUM_GAIN, MAXIMUM_GAIN);
        self.gain
    }

    /// A fixed gain with a peak limiter: a loud block lowers the gain at once
    /// so that it stays below the ceiling, and the gain then recovers gently.
    fn manual_gain(&mut self, target: f32, input_peak: f32) -> f32 {
        let target = target.clamp(MINIMUM_GAIN, MAXIMUM_GAIN);
        // 0 dB passes the input unchanged. The limiter's state goes, so that
        // a later boost starts at its full value.
        if target <= MINIMUM_GAIN {
            *self = Self::default();
            return MINIMUM_GAIN;
        }
        if self.mode != GainMode::Manual || self.manual_target != target {
            *self = Self::with(target, GainMode::Manual, target);
        }
        let mut allowed = target;
        if input_peak > 0.0 {
            allowed = allowed.min(PEAK_CEILING / input_peak);
        }
        if allowed < self.gain {
            self.gain = allowed;
        } else {
            self.gain += (allowed - self.gain) * GAIN_RELEASE;
        }
        self.gain = self.gain.clamp(0.0, target);
        self.gain
    }
}

/// Splits `len` samples into blocks of about `BLOCK` samples, at least one.
fn blocks(len: usize) -> impl Iterator<Item = Range<usize>> {
    let count = ((len + BLOCK / 2) / BLOCK).max(1);
    (0..count).map(move |i| i * len / count..(i + 1) * len / count)
}

/// The RMS of the loudest block, as the macOS app measures the peak of a
/// recording before its gain.
pub fn peak_rms(samples: &[f32]) -> f32 {
    blocks(samples.len())
        .map(|range| rms(&samples[range]))
        .fold(0.0, f32::max)
}

fn rms(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    (samples.iter().map(|s| s * s).sum::<f32>() / samples.len() as f32).sqrt()
}

fn peak(samples: &[f32]) -> f32 {
    samples.iter().fold(0.0, |peak, s| peak.max(s.abs()))
}

/// Multiplies `samples` by `gain` and bends what then passes the knee
/// toward the ceiling. With `only_raise`, as for Whisper Mode, the limiter
/// takes no sample below its level before the gain: a loud block that gets
/// a gain just above 1 would otherwise come out quieter than it went in.
fn apply_gain(gain: f32, samples: &mut [f32], only_raise: bool) {
    let loudest = samples
        .iter()
        .fold(0f32, |loudest, sample| loudest.max((sample * gain).abs()));
    let limit = loudest > LIMITER_KNEE;
    for sample in samples.iter_mut() {
        let raw = *sample;
        let mut out = raw * gain;
        if limit {
            out = soft_limited(out);
        }
        if only_raise && out.abs() < raw.abs() {
            out = raw;
        }
        *sample = out;
    }
}

/// Above the knee, the level bends smoothly toward the ceiling.
fn soft_limited(sample: f32) -> f32 {
    let magnitude = sample.abs();
    if magnitude <= LIMITER_KNEE {
        return sample;
    }
    let excess = (magnitude - LIMITER_KNEE) / (LIMITER_CEILING - LIMITER_KNEE);
    let limited = LIMITER_KNEE + (LIMITER_CEILING - LIMITER_KNEE) * excess.tanh();
    limited.copysign(sample)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 200 Hz tone at `amplitude`, `seconds` long, at 16 kHz.
    fn tone(amplitude: f32, seconds: f32) -> Vec<f32> {
        (0..(seconds * 16_000.0) as usize)
            .map(|i| amplitude * (i as f32 * 2.0 * std::f32::consts::PI * 200.0 / 16_000.0).sin())
            .collect()
    }

    /// Runs `samples` through a new processor in chunks of 533 samples, as
    /// the recorder reads them.
    fn processed(samples: &[f32], setting: GainSetting) -> Vec<f32> {
        let mut processor = GainProcessor::default();
        let mut out = samples.to_vec();
        for chunk in out.chunks_mut(533) {
            processor.process(chunk, setting);
        }
        out
    }

    #[test]
    fn stores_the_macos_values() {
        for mode in GainMode::ALL {
            assert_eq!(GainMode::from_raw(mode.raw()), Some(mode));
        }
        assert_eq!(GainMode::from_raw("whisper"), None);
        assert_eq!(GainMode::Automatic.raw(), "automatic");
    }

    #[test]
    fn manual_gain_stays_in_range_and_reads_like_the_mac() {
        assert_eq!(clamped_gain_db(-3.0), 0.0);
        assert_eq!(clamped_gain_db(25.0), 20.0);
        assert_eq!(clamped_gain_db(f64::NAN), 6.0);
        assert_eq!(GainSetting::default().manual_gain_db(), 6.0);
        assert_eq!(
            GainSetting::new(GainMode::Manual, 40.0).manual_gain_db(),
            20.0
        );
        assert_eq!(gain_db_text(0.2), "0 dB");
        assert_eq!(gain_db_text(6.0), "+6 dB");
        assert_eq!(gain_db_text(11.6), "+12 dB");
    }

    #[test]
    fn blocks_cover_every_sample_once() {
        for len in [0, 1, 23, 85, 86, 127, 128, 533, 8000] {
            let ranges: Vec<_> = blocks(len).collect();
            assert_eq!(ranges.first().map(|r| r.start), Some(0));
            assert_eq!(ranges.last().map(|r| r.end), Some(len));
            assert!(ranges.windows(2).all(|w| w[0].end == w[1].start));
            if len >= BLOCK {
                assert!(ranges.iter().all(|r| r.len() >= 64 && r.len() <= 128));
            }
        }
        // A read of 533 samples gives six blocks of about 89.
        assert_eq!(blocks(533).count(), 6);
    }

    #[test]
    fn off_passes_the_input_unchanged() {
        let input = tone(0.01, 0.5);
        assert_eq!(processed(&input, GainSetting::default()), input);
        // So does a manual gain of 0 dB.
        assert_eq!(
            processed(&input, GainSetting::new(GainMode::Manual, 0.0)),
            input
        );
    }

    #[test]
    fn a_manual_boost_multiplies_quiet_input() {
        let input = tone(0.05, 0.5);
        let output = processed(&input, GainSetting::new(GainMode::Manual, 6.0));
        let factor = 10f32.powf(6.0 / 20.0);
        for (raw, boosted) in input.iter().zip(&output) {
            assert!((boosted - raw * factor).abs() < 1e-5);
        }
    }

    #[test]
    fn the_limiter_keeps_loud_input_below_the_ceiling() {
        let input = tone(0.6, 0.5);
        let output = processed(&input, GainSetting::new(GainMode::Manual, 20.0));
        assert!(output.iter().all(|s| s.abs() <= LIMITER_CEILING));
        // The gain drops at once for the loud block: no sample is louder
        // than the peak ceiling allows before the soft limiter.
        assert!(peak(&output) <= PEAK_CEILING + 1e-4);
        // A sample past the knee bends toward the ceiling.
        assert!((soft_limited(0.9) - 0.9).abs() > 0.0);
        assert!(soft_limited(2.0) < LIMITER_CEILING);
        assert_eq!(soft_limited(-2.0), -soft_limited(2.0));
        assert_eq!(soft_limited(0.5), 0.5);
    }

    #[test]
    fn after_a_loud_sound_the_manual_gain_recovers_gently() {
        let mut processor = GainProcessor::default();
        let setting = GainSetting::new(GainMode::Manual, 12.0);
        let target = setting.manual_linear_gain();
        processor.process(&mut tone(0.9, 0.05), setting);
        let lowered = processor.gain;
        assert!(lowered < 1.1);
        processor.process(&mut tone(0.01, 0.05), setting);
        assert!(processor.gain > lowered && processor.gain < target);
        processor.process(&mut tone(0.01, 2.0), setting);
        assert!((processor.gain - target).abs() < 0.01);
    }

    #[test]
    fn whisper_mode_lifts_quiet_speech_toward_the_target() {
        let input = tone(0.01, 1.0);
        let output = processed(&input, GainSetting::new(GainMode::Automatic, 6.0));
        let last = &output[output.len() - 1600..];
        // About 0.1 RMS once it has settled: a gain of about 14 for a tone of
        // 0.007 RMS.
        assert!((rms(last) - TARGET_RMS).abs() < 0.01, "{}", rms(last));
        // The attack is quick: a tenth of a second already lifts it most of
        // the way.
        assert!(rms(&output[1600..3200]) > 0.08);
    }

    #[test]
    fn whisper_mode_never_lowers_and_stops_at_twenty() {
        let loud = tone(0.5, 0.5);
        assert_eq!(
            processed(&loud, GainSetting::new(GainMode::Automatic, 6.0)),
            loud
        );
        let mut processor = GainProcessor::default();
        processor.process(
            &mut tone(0.0025, 2.0),
            GainSetting::new(GainMode::Automatic, 6.0),
        );
        assert!(processor.gain <= MAXIMUM_GAIN && processor.gain > MAXIMUM_GAIN - 1e-3);
    }

    #[test]
    fn whisper_mode_holds_its_gain_through_near_silence() {
        let setting = GainSetting::new(GainMode::Automatic, 6.0);
        let mut processor = GainProcessor::default();
        processor.process(&mut tone(0.02, 1.0), setting);
        let speaking = processor.gain;
        assert!(speaking > 4.0);
        // Room noise below the activation level neither raises nor drops it.
        processor.process(&mut tone(0.001, 1.0), setting);
        assert_eq!(processor.gain, speaking);
    }

    #[test]
    fn whisper_mode_protects_peaks_at_once() {
        let setting = GainSetting::new(GainMode::Automatic, 6.0);
        let mut processor = GainProcessor::default();
        processor.process(&mut tone(0.01, 1.0), setting);
        assert!(processor.gain > 10.0);
        let mut shout = tone(0.5, 0.01);
        processor.process(&mut shout, setting);
        assert!(processor.gain <= PEAK_CEILING / 0.49);
        assert!(shout.iter().all(|s| s.abs() <= LIMITER_CEILING));
    }

    #[test]
    fn whisper_mode_never_makes_a_loud_block_quieter() {
        let setting = GainSetting::new(GainMode::Automatic, 6.0);
        let mut processor = GainProcessor::default();
        processor.process(&mut tone(0.01, 1.0), setting);
        assert!(processor.gain > 10.0);
        // Right after quiet speech, a block near full scale gets a gain just
        // above 1; the limiter must not take it below what came in.
        let input = tone(0.95, 0.02);
        let mut output = input.clone();
        processor.process(&mut output, setting);
        assert!(processor.gain >= MINIMUM_GAIN && processor.gain <= PEAK_CEILING / 0.94);
        for (raw, out) in input.iter().zip(&output) {
            assert!(out.abs() >= raw.abs() - 1e-6, "{raw} became {out}");
            assert!(out.abs() <= raw.abs().max(LIMITER_CEILING));
            assert!(out.signum() == raw.signum() || *raw == 0.0);
        }
        // A manual boost still lowers such a block, as on macOS.
        let mut manual = input.clone();
        GainProcessor::default().process(&mut manual, GainSetting::new(GainMode::Manual, 12.0));
        assert!(peak(&manual) < peak(&input));
    }

    #[test]
    fn switching_modes_starts_from_a_clean_state() {
        let mut processor = GainProcessor::default();
        processor.process(
            &mut tone(0.01, 1.0),
            GainSetting::new(GainMode::Automatic, 6.0),
        );
        let mut quiet = tone(0.01, 0.01);
        let input = quiet.clone();
        processor.process(&mut quiet, GainSetting::new(GainMode::Manual, 6.0));
        let factor = 10f32.powf(6.0 / 20.0);
        assert!((peak(&quiet) - peak(&input) * factor).abs() < 1e-4);
    }

    #[test]
    fn reports_the_loudest_block_before_the_gain() {
        let mut samples = vec![0.0f32; 1000];
        samples[500..585].fill(0.01);
        let input_peak = GainProcessor::default()
            .process(&mut samples, GainSetting::new(GainMode::Manual, 20.0));
        assert!(input_peak > 0.009 && input_peak <= 0.01);
        assert!((peak_rms(&vec![0.02; 4000]) - 0.02).abs() < 1e-6);
        assert_eq!(peak_rms(&[]), 0.0);
    }
}
