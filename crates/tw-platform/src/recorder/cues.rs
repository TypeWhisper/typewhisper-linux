//! Keeps TypeWhisper's own cues out of the system audio, as the macOS app
//! keeps out everything it plays itself. The monitor of the default output
//! carries all that the output plays, and the audio server has no source
//! that leaves out one stream, so the system audio is silent while a cue
//! plays. Other apps' sound is lost meanwhile: for one of the app's own
//! cues, which last 30 to 100 ms, about a quarter of a second. Recording
//! each other stream on its own would keep everything, but such a stream
//! delivers nothing while its app pauses and stops without a word when the
//! app's stream ends, so the streams could not be put together in time.
//!
//! The stream that records the system audio hears from the server when a
//! playback stream appears and when it goes. Those messages come in order
//! with the audio, so each is a place in what was recorded: the frame the
//! recording had reached. The audio is held back a moment before it goes
//! on, so that the silence can begin a little before that place, and while
//! the server is asked whether a new stream is a cue, the audio from where
//! it appeared waits for the answer.
//!
//! Only the cues and their previews are kept out. A recording played back
//! meanwhile, in History or on Recorder, stays in: the other apps' sound
//! would be lost for as long as it plays.

use std::collections::{HashMap, VecDeque};

use super::RATE;

/// What the stream that records the system audio heard about the playback
/// streams of the output.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Heard {
    /// A playback stream appeared when the recording had reached `at`.
    Appeared { index: u32, at: u64 },
    /// Whether the stream is one of TypeWhisper's cues.
    Identified { index: u32, cue: bool },
    /// The stream may play on another output from `at` on, or the output
    /// whose monitor is recorded changed there: whether it is a cue is
    /// asked again, and the answer counts from `at` on.
    Changed { index: u32, at: u64 },
    /// The stream went when the recording had reached `at`.
    Gone { index: u32, at: u64 },
}

/// Frames in `ms` milliseconds.
const fn frames(ms: u64) -> u64 {
    RATE as u64 * ms / 1000
}

/// The silence begins this long before the place where a cue's stream
/// appeared. The server reports the stream before it plays, so this only
/// covers a report that comes late.
const BEFORE: u64 = frames(30);
/// The silence ends this long after the place where a cue's stream went:
/// the server sends what it recorded in fragments, and the last of the cue
/// may still be on its way.
const AFTER: u64 = frames(100);
/// The other apps' sound fades out and in over this long, so that the
/// silence does not click.
const FADE: u64 = frames(10);
/// The longest the audio waits for the server to say whether a new stream
/// is a cue. It answers within milliseconds; a stream it has not answered
/// for by then counts as another app's, so that the audio does not wait for
/// ever.
const WAIT_LONGEST: u64 = frames(500);
/// The longest a cue's silence lasts. A cue plays for 10 s at most and
/// gives up after 15 s, so a longer one only means that its end was missed.
const LONGEST: u64 = frames(20_000);

/// Where a stream appeared and went, as frames of the recording.
#[derive(Clone, Copy, Debug)]
struct Span {
    start: u64,
    end: Option<u64>,
}

impl Span {
    /// The frames that are silent for it: from a little before it appeared
    /// to a little after it went, without the fades.
    fn silent(self) -> (u64, u64) {
        let longest = self.start.saturating_add(LONGEST);
        let end = self.end.map_or(longest, |end| end.min(longest));
        (self.start.saturating_sub(BEFORE), end.saturating_add(AFTER))
    }

    /// The share of the system audio that frame `at` keeps.
    fn gain(self, at: u64) -> f32 {
        let (from, until) = self.silent();
        if at < from {
            let ahead = from - at;
            if ahead >= FADE {
                1.0
            } else {
                ahead as f32 / FADE as f32
            }
        } else if at < until {
            0.0
        } else {
            let after = at - until;
            if after >= FADE {
                1.0
            } else {
                after as f32 / FADE as f32
            }
        }
    }
}

/// The system audio on its way from the stream to the mixer.
pub struct Cues {
    channels: usize,
    /// Streams that appeared and are not known yet to be cues or not.
    unknown: HashMap<u32, Span>,
    /// The cues that play, by stream.
    playing: HashMap<u32, Span>,
    /// The cues that went.
    ended: Vec<Span>,
    /// What came and is held back, as interleaved samples.
    held: VecDeque<f32>,
    /// The frame of the first held sample.
    first: u64,
}

impl Cues {
    pub fn new(channels: usize) -> Self {
        Self {
            channels: channels.max(1),
            unknown: HashMap::new(),
            playing: HashMap::new(),
            ended: Vec::new(),
            held: VecDeque::new(),
            first: 0,
        }
    }

    /// The frames that came so far.
    fn received(&self) -> u64 {
        self.first + (self.held.len() / self.channels) as u64
    }

    pub fn hear(&mut self, heard: Heard) {
        match heard {
            Heard::Appeared { index, at } => {
                // A stream that is listed while it is also reported keeps the
                // earlier place.
                let span = self.unknown.entry(index).or_insert(Span {
                    start: at,
                    end: None,
                });
                span.start = span.start.min(at);
            }
            Heard::Identified { index, cue } => {
                if let Some(span) = self.unknown.remove(&index)
                    && cue
                {
                    match span.end {
                        Some(_) => self.ended.push(span),
                        None => {
                            self.playing.insert(index, span);
                        }
                    }
                }
            }
            Heard::Changed { index, at } => {
                if let Some(mut span) = self.playing.remove(&index) {
                    span.end = Some(at);
                    self.ended.push(span);
                }
                // One still asked about keeps its place.
                self.unknown.entry(index).or_insert(Span {
                    start: at,
                    end: None,
                });
            }
            Heard::Gone { index, at } => {
                if let Some(mut span) = self.playing.remove(&index) {
                    span.end = Some(at);
                    self.ended.push(span);
                } else if let Some(span) = self.unknown.get_mut(&index) {
                    span.end = Some(at);
                }
            }
        }
    }

    /// Whether a stream is not known yet to be a cue or not.
    pub fn undecided(&self) -> bool {
        !self.unknown.is_empty()
    }

    /// Takes the next samples of the system audio.
    pub fn push(&mut self, samples: &[f32]) {
        self.held.extend(samples);
    }

    /// Moves what no later message can silence any more to `out`, with the
    /// cues' silence in it.
    pub fn release(&mut self, out: &mut Vec<f32>) {
        let received = self.received();
        self.unknown
            .retain(|_, span| received.saturating_sub(span.start) < WAIT_LONGEST);
        // A stream that appears later does so at the place the recording has
        // reached or after it, so its silence and fade begin no earlier than
        // this; a stream that is not known yet keeps what came after it.
        let reach = BEFORE + FADE;
        let limit = self
            .unknown
            .values()
            .map(|span| span.start)
            .fold(received, u64::min)
            .saturating_sub(reach);
        self.move_out(limit, false, out);
    }

    /// Moves everything to `out`, as when the stream ends. A stream that is
    /// not known yet counts as a cue: the end of a recording is no place
    /// for a cue that slipped through.
    pub fn flush(&mut self, out: &mut Vec<f32>) {
        let all = self.received();
        self.move_out(all, true, out);
        self.unknown.clear();
    }

    fn move_out(&mut self, limit: u64, unknown_too: bool, out: &mut Vec<f32>) {
        let count = limit
            .saturating_sub(self.first)
            .min(self.received() - self.first);
        let unknown = self.unknown.values().filter(|_| unknown_too);
        let spans: Vec<Span> = self
            .playing
            .values()
            .chain(self.ended.iter())
            .chain(unknown)
            .copied()
            .collect();
        out.reserve(count as usize * self.channels);
        for frame in self.first..self.first + count {
            let gain = spans.iter().map(|s| s.gain(frame)).fold(1.0f32, f32::min);
            for _ in 0..self.channels {
                let sample = self.held.pop_front().unwrap_or(0.0);
                out.push(sample * gain);
            }
        }
        self.first += count;
        // Cues whose silence and fade are behind are done with.
        let first = self.first;
        self.ended.retain(|span| span.silent().1 + FADE > first);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn appeared(index: u32, at: u64) -> (u64, Heard) {
        (at, Heard::Appeared { index, at })
    }

    fn gone(index: u32, at: u64) -> (u64, Heard) {
        (at, Heard::Gone { index, at })
    }

    /// The answer about `index`, heard when the recording reached `when`.
    fn identified(index: u32, cue: bool, when: u64) -> (u64, Heard) {
        (when, Heard::Identified { index, cue })
    }

    /// Runs `frames` mono frames of full scale through new `Cues` in chunks
    /// of `chunk` frames. Each message of `heard` comes after the chunk that
    /// holds the frame it names. Returns what came out.
    fn run(frames: u64, chunk: u64, heard: &[(u64, Heard)]) -> Vec<f32> {
        let mut cues = Cues::new(1);
        let mut out = Vec::new();
        let mut at = 0;
        while at < frames {
            let n = chunk.min(frames - at);
            cues.push(&vec![1.0; n as usize]);
            for (when, message) in heard {
                if (at..at + n).contains(when) {
                    cues.hear(*message);
                }
            }
            at += n;
            cues.release(&mut out);
        }
        cues.flush(&mut out);
        out
    }

    /// Asserts that `out` is silent from `from` to `until` and whole outside
    /// that and its fades.
    fn assert_silent(out: &[f32], from: u64, until: u64) {
        let (from, until, fade) = (from as usize, until as usize, FADE as usize);
        let before = from.saturating_sub(fade);
        assert!(out[..before].iter().all(|&s| s == 1.0));
        assert!(out[from..until].iter().all(|&s| s == 0.0));
        let after = (until + fade).min(out.len());
        assert!(out[after..].iter().all(|&s| s == 1.0));
    }

    #[test]
    fn without_cues_the_audio_passes_unchanged() {
        let mut cues = Cues::new(2);
        let mut out = Vec::new();
        cues.push(&[0.5, -0.5].repeat(10_000));
        cues.release(&mut out);
        assert!(out.len() < 20_000, "some is held back");
        cues.flush(&mut out);
        assert_eq!(out, [0.5, -0.5].repeat(10_000));
    }

    #[test]
    fn a_cue_is_silent_from_before_it_appeared_to_after_it_went() {
        let (start, end) = (frames(1000), frames(1200));
        let out = run(
            frames(2000),
            1600,
            &[
                appeared(7, start),
                identified(7, true, start + 50),
                gone(7, end),
            ],
        );
        assert_eq!(out.len() as u64, frames(2000));
        let (from, until) = (start - BEFORE, end + AFTER);
        assert_silent(&out, from, until);
        // The fades go down and up step by step.
        let fade_out = &out[(from - FADE) as usize..from as usize];
        assert!(fade_out.windows(2).all(|w| w[1] < w[0]));
        let fade_in = &out[until as usize..(until + FADE) as usize];
        assert!(fade_in.windows(2).all(|w| w[1] > w[0]));
    }

    #[test]
    fn other_streams_stay_audible() {
        let start = frames(500);
        let out = run(
            frames(1500),
            480,
            &[
                appeared(3, start),
                identified(3, false, start + 100),
                gone(3, start + 9000),
            ],
        );
        assert!(out.iter().all(|&s| s == 1.0));
    }

    #[test]
    fn audio_waits_until_a_new_stream_is_known() {
        let mut cues = Cues::new(1);
        let mut out = Vec::new();
        cues.push(&vec![1.0; 10_000]);
        cues.hear(Heard::Appeared {
            index: 1,
            at: 10_000,
        });
        cues.push(&vec![1.0; 20_000]);
        cues.release(&mut out);
        assert_eq!(out.len() as u64, 10_000 - BEFORE - FADE);
        cues.hear(Heard::Identified {
            index: 1,
            cue: false,
        });
        cues.release(&mut out);
        assert_eq!(out.len() as u64, 30_000 - BEFORE - FADE);
    }

    #[test]
    fn a_stream_without_an_answer_holds_the_audio_back_only_so_long() {
        let at = frames(200);
        let out = run(frames(2000), 480, &[appeared(6, at)]);
        assert_eq!(out.len() as u64, frames(2000));
        assert!(out.iter().all(|&s| s == 1.0));
        let mut cues = Cues::new(1);
        let mut released = Vec::new();
        cues.push(&vec![1.0; at as usize]);
        cues.hear(Heard::Appeared { index: 6, at });
        cues.push(&vec![1.0; (WAIT_LONGEST - 1) as usize]);
        cues.release(&mut released);
        assert_eq!(released.len() as u64, at - BEFORE - FADE);
        cues.push(&[1.0]);
        cues.release(&mut released);
        assert_eq!(released.len() as u64, at + WAIT_LONGEST - BEFORE - FADE);
    }

    #[test]
    fn a_short_cue_that_went_before_it_was_known_is_silent() {
        let at = frames(400);
        let out = run(
            frames(1000),
            240,
            &[
                appeared(9, at),
                gone(9, at + 10),
                identified(9, true, at + 500),
            ],
        );
        assert_silent(&out, at - BEFORE, at + 10 + AFTER);
    }

    #[test]
    fn a_cue_that_plays_when_the_recording_starts_is_silent_from_the_start() {
        let end = frames(150);
        let out = run(
            frames(600),
            480,
            &[appeared(2, 0), identified(2, true, 0), gone(2, end)],
        );
        assert_silent(&out, 0, end + AFTER);
    }

    #[test]
    fn a_cue_still_unknown_at_the_end_is_kept_out() {
        let mut cues = Cues::new(1);
        let mut out = Vec::new();
        cues.push(&vec![1.0; 20_000]);
        cues.hear(Heard::Appeared {
            index: 4,
            at: 19_000,
        });
        cues.push(&vec![1.0; 1_000]);
        cues.flush(&mut out);
        assert_eq!(out.len(), 21_000);
        assert_silent(&out, 19_000 - BEFORE, 21_000);
    }

    #[test]
    fn a_cue_whose_end_was_missed_is_silent_only_so_long() {
        let start = frames(100);
        let out = run(
            LONGEST + frames(1000),
            4800,
            &[appeared(5, start), identified(5, true, start + 100)],
        );
        assert_silent(&out, start - BEFORE, start + LONGEST + AFTER);
    }

    #[test]
    fn overlapping_cues_stay_silent_until_the_last_one_ends() {
        let out = run(
            frames(1000),
            480,
            &[
                appeared(1, frames(100)),
                identified(1, true, frames(100)),
                appeared(2, frames(200)),
                identified(2, true, frames(200)),
                gone(1, frames(250)),
                gone(2, frames(500)),
            ],
        );
        assert_silent(&out, frames(100) - BEFORE, frames(500) + AFTER);
    }

    fn changed(index: u32, at: u64) -> (u64, Heard) {
        (at, Heard::Changed { index, at })
    }

    #[test]
    fn a_cue_that_no_longer_plays_on_the_recorded_output_stops_its_silence() {
        // The recorded output changes while the cue plays on the old one.
        let (start, moved) = (frames(200), frames(600));
        let out = run(
            frames(2000),
            480,
            &[
                appeared(3, start),
                identified(3, true, start + 50),
                changed(3, moved),
                identified(3, false, moved + 50),
                gone(3, frames(1500)),
            ],
        );
        assert_silent(&out, start - BEFORE, moved + AFTER);
    }

    #[test]
    fn a_cue_that_still_plays_on_the_recorded_output_stays_silent() {
        let (start, moved, end) = (frames(200), frames(600), frames(1500));
        let out = run(
            frames(2000),
            480,
            &[
                appeared(3, start),
                identified(3, true, start + 50),
                changed(3, moved),
                identified(3, true, moved + 50),
                gone(3, end),
            ],
        );
        assert_silent(&out, start - BEFORE, end + AFTER);
    }

    #[test]
    fn a_cue_that_comes_to_the_recorded_output_is_silent_from_there() {
        // It played on another output, which counted as no cue.
        let (moved, end) = (frames(600), frames(1500));
        let out = run(
            frames(2000),
            480,
            &[
                appeared(3, frames(200)),
                identified(3, false, frames(250)),
                changed(3, moved),
                identified(3, true, moved + 50),
                gone(3, end),
            ],
        );
        assert_silent(&out, moved - BEFORE, end + AFTER);
    }

    #[test]
    fn channels_stay_together() {
        let mut cues = Cues::new(2);
        let mut out = Vec::new();
        for chunk in 0..50u64 {
            cues.push(&[0.25, -0.75].repeat(480));
            match chunk {
                10 => {
                    cues.hear(Heard::Appeared { index: 1, at: 4800 });
                    cues.hear(Heard::Identified {
                        index: 1,
                        cue: true,
                    });
                }
                20 => cues.hear(Heard::Gone { index: 1, at: 9600 }),
                _ => {}
            }
            cues.release(&mut out);
        }
        cues.flush(&mut out);
        assert_eq!(out.len(), 48_000);
        assert!(out.chunks(2).any(|f| f[0] == 0.0));
        for frame in out.chunks(2) {
            assert!((frame[0] * -3.0 - frame[1]).abs() < 1e-6, "{frame:?}");
        }
    }
}
