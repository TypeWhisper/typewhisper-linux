//! Keeps Parakeet from leaving speech out of a recording, ported from the
//! Windows app's sherpa-onnx plugin (`CompleteDecoding.cs` and
//! `AppendTranscript` in `SherpaOnnxPlugin.cs`), with
//! one difference, noted at `certain`.
//!
//! After a pause or a change of speaker or language the decoder can stay silent
//! for whole sentences, the more so the longer one pass is. So a recording is
//! cut in its pauses into parts of at most 30 s, and a stretch where somebody
//! speaks and no text came out is decoded again on its own. The parts share no
//! audio, so no words repeat. Short passes also take less memory and time, as
//! the cost of a pass grows faster than its length.

use std::collections::HashSet;
use std::ops::Range;

use tw_plugin_protocol::Segment;

use crate::segments::{self, Token};

pub const SAMPLE_RATE: usize = 16_000;
/// The longest part for the first pass.
const LONGEST_PART: usize = 30 * SAMPLE_RATE;
/// The longest part for a stretch that left no text, and for one that left none
/// again. In even shorter parts the model hears words in plain noise.
const LONGEST_AGAIN: [usize; 2] = [LONGEST_PART / 2, LONGEST_PART / 4];
/// How much earlier the pass begins that has to hear the same words, 400 ms.
const SHIFT: usize = SAMPLE_RATE * 2 / 5;
/// Different words that make a sentence rather than a noise.
const SENTENCE_WORDS: usize = 4;
/// 20 ms, for which the recording is either speech or quiet.
const FRAME: usize = SAMPLE_RATE / 50;
const FRAME_SECONDS: f64 = 1.0 / 50.0;
/// Time between the starts of two tokens from which speech may be missing
/// between them.
const GAP_SECONDS: f64 = 1.5;
/// What the token before a gap may still take up.
const TOKEN_SECONDS: f64 = 0.3;
/// Frames with speech in a gap that make it worth another pass, half a second.
const MINIMUM_SPEECH_FRAMES: usize = 25;
/// Quiet frames that count as a pause, 200 ms.
const MINIMUM_PAUSE_FRAMES: usize = 10;

const FRAMES_PER_SECOND: usize = 50;
/// The part of the loud level that speech reaches.
const LOUD_SHARE: f64 = 0.1;
/// How much before and after a second its own loud level is taken from, 2 s.
const AROUND_FRAMES: usize = 2 * FRAMES_PER_SECOND;
/// Nothing below this level counts as speech, however quiet the rest is.
const FAINTEST_SPEECH: f64 = 0.0002;

/// What the model heard in one pass: the text, and the tokens it is made of
/// with their times from the start of the pass.
#[derive(Debug, Default)]
pub struct Recognized {
    pub text: String,
    pub tokens: Vec<Token>,
}

/// Transcribes `samples`, a recording of any length, with `recognize`. Returns
/// the text and its segments, with their times in the whole recording.
pub fn transcribe(
    samples: &[f32],
    recognize: impl FnMut(&[f32]) -> Recognized,
) -> (String, Vec<Segment>) {
    let (text, tokens) = complete(samples, recognize);
    (text, segments::group(&tokens))
}

fn complete(samples: &[f32], recognize: impl FnMut(&[f32]) -> Recognized) -> (String, Vec<Token>) {
    let mut recording = Recording {
        samples,
        speech: speech(samples),
        recognize,
    };
    let parts: Vec<Recognized> = parts(samples, &recording.speech, LONGEST_PART)
        .into_iter()
        .map(|part| recording.decode(part))
        .collect();
    // Without times for every text there is no telling where one is missing.
    if parts
        .iter()
        .any(|part| part.tokens.is_empty() && !part.text.is_empty())
    {
        let text = parts
            .iter()
            .fold(String::new(), |text, part| join(&text, &part.text));
        return (text, Vec::new());
    }

    let mut pieces = Vec::new();
    let mut last = None;
    for mut part in parts {
        let mut whole = true;
        let mut next = 0;
        while let Some(start) = part.tokens.get(next).map(|token| token.start) {
            if let Some(missing) = recording.missing(last, start) {
                if next > 0 {
                    let after = part.tokens.split_off(next);
                    pieces.push(piece(std::mem::replace(&mut part.tokens, after)));
                    next = 0;
                    whole = false;
                }
                pieces.push(missing);
            }
            last = Some(start);
            next += 1;
        }
        pieces.push(if whole { part } else { piece(part.tokens) });
    }
    pieces.extend(recording.missing(last, seconds(samples.len())));

    let mut transcript = String::new();
    let mut tokens = Vec::new();
    for piece in pieces {
        let joined = join(&transcript, &piece.text);
        // A piece that starts with punctuation replaces the one before it, and
        // the segments have to follow the text.
        if joined.len() < transcript.len() + piece.text.len() {
            remove_last_punctuation(&mut tokens);
        }
        tokens.extend(piece.tokens);
        transcript = joined;
    }
    (transcript, tokens)
}

struct Recording<'a, F> {
    samples: &'a [f32],
    /// Whether somebody speaks, for each frame.
    speech: Vec<bool>,
    recognize: F,
}

impl<F: FnMut(&[f32]) -> Recognized> Recording<'_, F> {
    /// Decodes a range of the samples; the tokens get their times in the whole
    /// recording.
    fn decode(&mut self, range: Range<usize>) -> Recognized {
        let offset = seconds(range.start);
        let length = seconds(self.samples.len());
        let mut heard = (self.recognize)(&self.samples[range]);
        heard.text = heard.text.trim().to_owned();
        for token in &mut heard.tokens {
            token.start += offset;
            token.duration = token
                .duration
                .map(|duration| duration.min(length - token.start).max(0.0));
        }
        heard
    }

    /// Decodes a range that left no text. A part that stays silent although
    /// somebody speaks is decoded in shorter ones, as the same samples would
    /// only give the same silence.
    fn decode_again(&mut self, range: Range<usize>, gap: &Gap) -> Vec<Token> {
        let [longest, shorter] = LONGEST_AGAIN;
        let mut tokens = Vec::new();
        for part in self.parts(range, longest) {
            if let Some(heard) = self.certain(part.clone(), gap) {
                tokens.extend(heard);
            } else if part.len() > shorter {
                for part in self.parts(part, shorter) {
                    tokens.extend(self.certain(part, gap).unwrap_or_default());
                }
            }
        }
        tokens
    }

    /// What the decoder hears in a part that left no text before, or nothing
    /// when it may have made that up: in knocks, barks or hiss it finds words
    /// as well. Those are few for the length of the sound, or others once the
    /// part begins earlier.
    fn certain(&mut self, part: Range<usize>, gap: &Gap) -> Option<Vec<Token>> {
        let spoken = self.spoken(part.start / FRAME..part.end / FRAME);
        if spoken < MINIMUM_SPEECH_FRAMES {
            return None;
        }
        let mut heard = self.decode(part.clone()).tokens;
        // People say two or three words a second. One word more leaves room for
        // a long one. The first word may come without a mark.
        let more = heard.iter().skip(1).filter(|token| token.starts_word());
        let said = more.count() + usize::from(!heard.is_empty());
        if (said + 1) * FRAMES_PER_SECOND < spoken {
            return None;
        }
        // Words written already must not vouch for the new ones.
        gap.keep_missing(&mut heard);
        let words = words(&heard);
        if words.is_empty() {
            return None;
        }
        let mut others = self.words_around(&part, SHIFT, gap);
        // The decoder may have stayed silent for speech this time. Other than
        // on Windows, a sentence gets one more try, but no "ha ha ha".
        if others.is_empty() && words.iter().collect::<HashSet<_>>().len() >= SENTENCE_WORDS {
            others = self.words_around(&part, SHIFT * 2, gap);
        }
        (in_common(&words, &others) * 2 >= words.len()).then_some(heard)
    }

    /// The missing words the decoder hears when a part begins `shift` samples earlier,
    /// or ends later at the beginning of the recording.
    fn words_around(&mut self, part: &Range<usize>, shift: usize, gap: &Gap) -> Vec<String> {
        let around = if part.start == 0 {
            0..(part.end + shift).min(self.samples.len())
        } else {
            part.start.saturating_sub(shift)..part.end
        };
        let mut heard = self.decode(around).tokens;
        gap.keep_missing(&mut heard);
        words(&heard)
    }

    /// Cuts a range of the samples into parts of at most `longest`.
    fn parts(&self, range: Range<usize>, longest: usize) -> Vec<Range<usize>> {
        let speech = &self.speech[(range.start / FRAME).min(self.speech.len())..];
        parts(&self.samples[range.clone()], speech, longest)
            .into_iter()
            .map(|part| range.start + part.start..range.start + part.end)
            .collect()
    }

    /// The number of frames with speech.
    fn spoken(&self, frames: Range<usize>) -> usize {
        let end = frames.end.min(self.speech.len());
        let frames = self.speech.get(frames.start..end).unwrap_or_default();
        frames.iter().filter(|spoken| **spoken).count()
    }

    /// The words spoken between two tokens that left no text. Without a token
    /// before, from the beginning.
    fn missing(&mut self, after: Option<f64>, before: f64) -> Option<Recognized> {
        if before - after.unwrap_or(0.0) <= GAP_SECONDS {
            return None;
        }
        let begin = after.map_or(0.0, |after| after + TOKEN_SECONDS);
        let frames = (begin / FRAME_SECONDS) as usize..(before / FRAME_SECONDS) as usize;
        if self.spoken(frames) < MINIMUM_SPEECH_FRAMES {
            return None;
        }
        let sample = |seconds: f64| (seconds.max(0.0) * SAMPLE_RATE as f64) as usize;
        let start = sample(begin - 0.2);
        let end = sample(before + 0.1).min(self.samples.len());
        let tokens = self.decode_again(start..end, &Gap { after, before });
        tokens
            .iter()
            .any(|token| token.text.contains(char::is_alphanumeric))
            .then(|| piece(tokens))
    }
}

/// The time between the starts of two tokens, without a token before from the
/// beginning.
struct Gap {
    after: Option<f64>,
    before: f64,
}

impl Gap {
    /// Drops what the passes before have written already.
    fn keep_missing(&self, tokens: &mut Vec<Token>) {
        tokens.retain(|token| {
            self.after.is_none_or(|after| token.start > after + 0.1)
                && token.start < self.before - 0.05
        });
        // The rest of the word before the gap has been written already. Further
        // on, a first token without a word mark is a word of its own.
        if let Some(after) = self.after {
            let rest = tokens
                .iter()
                .take_while(|t| !t.starts_word() && t.start < after + TOKEN_SECONDS * 2.0)
                .count();
            tokens.drain(..rest);
        }
    }
}

/// The words of tokens, without case and punctuation.
fn words(tokens: &[Token]) -> Vec<String> {
    piece(tokens.to_vec())
        .text
        .split(|character: char| !character.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// How many words two texts have in common, in the same order.
fn in_common(words: &[String], others: &[String]) -> usize {
    let mut common = vec![0; others.len() + 1];
    for word in words {
        let mut diagonal = 0;
        for (at, other) in others.iter().enumerate() {
            let above = common[at + 1];
            common[at + 1] = if word == other {
                diagonal + 1
            } else {
                above.max(common[at])
            };
            diagonal = above;
        }
    }
    common[others.len()]
}

/// Tokens with the text they make.
fn piece(tokens: Vec<Token>) -> Recognized {
    let text: String = tokens.iter().map(|t| t.text.replace('▁', " ")).collect();
    Recognized {
        text: text.trim().to_owned(),
        tokens,
    }
}

fn seconds(samples: usize) -> f64 {
    samples as f64 / SAMPLE_RATE as f64
}

/// Cuts samples in the middle of their longest pauses, so that no part is
/// longer than `longest`. Without a pause the quietest moment is taken.
/// The last part is not left with a second or two either.
fn parts(samples: &[f32], speech: &[bool], longest: usize) -> Vec<Range<usize>> {
    let mut parts = Vec::new();
    let mut start = 0;
    while samples.len() - start > longest {
        let (mut longest_pause, mut pause, mut cut) = (0, 0, 0);
        // No part is shorter than a third of the longest.
        let end = (start + longest).min(samples.len() - longest / 3);
        let (from, to) = ((start + longest / 3) / FRAME, end / FRAME);
        for (frame, spoken) in speech.iter().enumerate().take(to).skip(from) {
            if *spoken {
                pause = 0;
                continue;
            }
            pause += 1;
            if pause >= longest_pause {
                longest_pause = pause;
                cut = (frame - pause / 2) * FRAME;
            }
        }
        if longest_pause < MINIMUM_PAUSE_FRAMES {
            cut = quietest(samples, end - longest / 3..end);
        }
        parts.push(start..cut);
        start = cut;
    }
    parts.push(start..samples.len());
    parts
}

/// The middle of the quietest 100 ms in `range`.
fn quietest(samples: &[f32], range: Range<usize>) -> usize {
    const WINDOW: usize = FRAME * 5;
    (range.start..=range.end - WINDOW)
        .step_by(FRAME)
        .min_by(|a, b| {
            energy(&samples[*a..a + WINDOW]).total_cmp(&energy(&samples[*b..b + WINDOW]))
        })
        .map_or(range.end, |at| at + WINDOW / 2)
}

/// Whether each frame is speech: what reaches a tenth of the recording's loud
/// level. A quiet stretch is also measured by the seconds
/// around it, as somebody far from the microphone stays below that.
fn speech(samples: &[f32]) -> Vec<bool> {
    let levels: Vec<f64> = samples
        .as_chunks::<FRAME>()
        .0
        .iter()
        .map(|frame| (energy(frame) / FRAME as f64).sqrt())
        .collect();
    let limit = (ranked(&levels, 90) * LOUD_SHARE).max(0.002);
    let mut speech = Vec::with_capacity(levels.len());
    for (second, frames) in levels.chunks(FRAMES_PER_SECOND).enumerate() {
        let at = second * FRAMES_PER_SECOND;
        let from = at.saturating_sub(AROUND_FRAMES);
        let around = &levels[from..(at + frames.len() + AROUND_FRAMES).min(levels.len())];
        // Steady noise stays near its own quiet level; speech rises above it.
        let nearby = (ranked(around, 90) * LOUD_SHARE)
            .max(ranked(around, 10) * 3.0)
            .max(FAINTEST_SPEECH);
        speech.extend(frames.iter().map(|level| *level > nearby.min(limit)));
    }
    speech
}

/// The level that `percent` of the levels stay below.
fn ranked(levels: &[f64], percent: usize) -> f64 {
    let mut sorted = levels.to_vec();
    sorted.sort_by(f64::total_cmp);
    sorted
        .get(sorted.len() * percent / 100)
        .copied()
        .unwrap_or_default()
}

fn energy(samples: &[f32]) -> f64 {
    samples.iter().map(|s| f64::from(s * s)).sum()
}

fn remove_last_punctuation(tokens: &mut Vec<Token>) {
    while let Some(token) = tokens.last_mut() {
        let kept = token.text.trim_end_matches(is_punctuation);
        if !kept.trim_matches([' ', '▁']).is_empty() {
            token.text.truncate(kept.len());
            return;
        }
        tokens.pop();
    }
}

/// Puts two texts that follow each other together.
fn join(transcript: &str, next: &str) -> String {
    if transcript.is_empty() {
        next.to_owned()
    } else {
        append(transcript, next)
    }
}

/// Joins with a space, or without one before closing punctuation, which then
/// replaces the punctuation at the end of `transcript`.
fn append(transcript: &str, tail: &str) -> String {
    let tail = tail.trim_start();
    let Some(first) = tail.chars().next() else {
        return transcript.to_owned();
    };
    let quote_before_text = (first == '"' || first == '\'')
        && tail[first.len_utf8()..]
            .chars()
            .next()
            .is_some_and(|next| !next.is_whitespace());
    if is_punctuation(first) && !is_opening(first) && !quote_before_text {
        let kept = transcript.trim_end_matches(is_punctuation);
        return format!("{kept}{tail}");
    }
    format!("{transcript} {tail}")
}

/// Unicode punctuation (categories P*), for the characters a transcript has.
fn is_punctuation(character: char) -> bool {
    matches!(
        character,
        '!' | '"'
            | '#'
            | '%'
            | '&'
            | '\''
            | '('
            | ')'
            | '*'
            | ','
            | '-'
            | '.'
            | '/'
            | ':'
            | ';'
            | '?'
            | '@'
            | '['
            | '\\'
            | ']'
            | '_'
            | '{'
            | '}'
            | '¡'
            | '§'
            | '«'
            | '¶'
            | '·'
            | '»'
            | '¿'
            | '‐'..='‧'
            | '‹'
            | '›'
            | '、'..='〃'
            | '〈'..='】'
            | '！'
            | '（'
            | '）'
            | '，'
            | '．'
            | '：'
            | '；'
            | '？'
    )
}

/// Opening brackets and opening quotes (categories Ps and Pi).
fn is_opening(character: char) -> bool {
    matches!(
        character,
        '(' | '['
            | '{'
            | '«'
            | '‘'
            | '‚'
            | '‛'
            | '“'
            | '„'
            | '‟'
            | '‹'
            | '〈'
            | '《'
            | '「'
            | '『'
            | '【'
            | '（'
    )
}

#[cfg(test)]
#[allow(clippy::single_range_in_vec_init)] // The ranges are seconds of a recording.
mod tests {
    use super::*;

    fn token(text: &str, start: f64, end: f64) -> Token {
        Token {
            text: text.into(),
            start,
            duration: Some(end - start),
        }
    }

    fn heard(text: &str, tokens: &[(&str, f64, f64)]) -> Recognized {
        Recognized {
            text: text.into(),
            tokens: tokens.iter().map(|(t, s, e)| token(t, *s, *e)).collect(),
        }
    }

    /// A recording with a word in every second, except in the pauses. The word
    /// is the number of the second.
    struct Spoken {
        samples: Vec<f32>,
        /// Seconds the decoder skips when it hears ten seconds or more at once.
        skipped: Range<usize>,
        /// How long after its beginning a word is timed.
        late: f64,
        /// How a word is written, given the number of the pass.
        write: fn(&str, usize) -> String,
        /// The length of each pass in seconds.
        passes: Vec<f64>,
    }

    impl Spoken {
        fn new(seconds: usize, pauses: &[Range<usize>]) -> Self {
            let sample = |at: usize| {
                let second = at / SAMPLE_RATE;
                let quiet = pauses.iter().any(|pause| pause.contains(&second))
                    || at % SAMPLE_RATE >= SAMPLE_RATE * 3 / 4;
                if quiet {
                    0.0
                } else {
                    0.1 + second as f32 / 1000.0
                }
            };
            Self {
                samples: (0..seconds * SAMPLE_RATE).map(sample).collect(),
                skipped: 0..0,
                late: 0.0,
                write: |word, _| format!("▁{word}"),
                passes: Vec::new(),
            }
        }

        fn skipping(skipped: Range<usize>) -> Self {
            Self {
                skipped,
                ..Self::new(28, &[])
            }
        }

        fn transcribe(&mut self) -> (String, Vec<Token>) {
            let samples = std::mem::take(&mut self.samples);
            complete(&samples, |part| self.decode(part))
        }

        fn decode(&mut self, samples: &[f32]) -> Recognized {
            let length = seconds(samples.len());
            self.passes.push(length);
            let mut tokens = Vec::new();
            let mut at = 0;
            for run in samples.chunk_by(|a, b| a == b) {
                let end = at + run.len();
                let second = ((run[0] - 0.1) * 1000.0).round();
                if second >= 0.0
                    && run.len() > SAMPLE_RATE / 2
                    && (length < 10.0 || !self.skipped.contains(&(second as usize)))
                {
                    let word = (self.write)(&second.to_string(), self.passes.len());
                    tokens.push(token(&word, seconds(at) + self.late, seconds(end)));
                }
                at = end;
            }
            piece(tokens)
        }
    }

    fn words(spoken: &[Range<usize>]) -> String {
        let words: Vec<String> = spoken
            .iter()
            .cloned()
            .flatten()
            .map(|s| s.to_string())
            .collect();
        words.join(" ")
    }

    #[test]
    fn speech_the_decoder_skipped_is_decoded_again() {
        let mut recording = Spoken::skipping(10..16);
        let (text, tokens) = recording.transcribe();
        assert_eq!(text, words(&[0..28]));
        // The whole, the gap, and the gap with an earlier beginning.
        assert_eq!(recording.passes.len(), 3);
        let starts: Vec<usize> = tokens.iter().map(|t| t.start.round() as usize).collect();
        assert_eq!(starts, (0..28).collect::<Vec<_>>());
        for edge in [0..6, 20..28] {
            assert_eq!(Spoken::skipping(edge).transcribe().0, words(&[0..28]));
        }
    }

    #[test]
    fn a_part_that_stays_silent_is_decoded_in_shorter_ones() {
        let mut recording = Spoken::skipping(0..28);
        assert_eq!(recording.transcribe().0, words(&[0..28]));
        // The whole, two halves of at most 15 s, and five parts of at most
        // 7.5 s, which the decoder hears, with a second pass for each.
        assert_eq!(recording.passes.len(), 13);
    }

    #[test]
    fn a_word_in_seconds_of_noise_is_not_taken() {
        let samples = Spoken::new(28, &[]).samples;
        let (text, _) = complete(&samples, |part| {
            if part.len() > 8 * SAMPLE_RATE {
                Recognized::default()
            } else {
                heard("Yeah.", &[("▁Yeah.", 2.0, 2.4)])
            }
        });
        assert_eq!(text, "");
    }

    #[test]
    fn words_only_one_pass_hears_are_not_taken() {
        // (what the repeated pass hears, what the next two do, whether it stays)
        let sentence = "▁one ▁two ▁three ▁four";
        for (first, again, taken) in [
            (sentence, ["▁Two ▁three ▁four", ""], true),
            (sentence, ["▁one, ▁TWO ▁five", ""], true),
            (sentence, ["▁four ▁three ▁two ▁one", sentence], false),
            (sentence, ["▁Pikachu.", sentence], false),
            (sentence, ["", sentence], true),
            (sentence, ["", ""], false),
            ("▁ha ▁ha ▁ha ▁ha", ["", "▁ha ▁ha ▁ha ▁ha"], false),
        ] {
            let hear = |text: &str| {
                let tokens = text.split(' ').filter(|t| !t.is_empty()).enumerate();
                piece(
                    tokens
                        .map(|(at, t)| token(t, at as f64 + 1.0, at as f64 + 1.4))
                        .collect(),
                )
            };
            let [second, third] = again.map(hear);
            let mut passes = [Recognized::default(), hear(first), second, third].into_iter();
            let (text, _) = complete(&vec![0.5; 5 * SAMPLE_RATE], |_| {
                passes.next().unwrap_or_default()
            });
            assert_eq!(
                text,
                if taken { "one two three four" } else { "" },
                "{first}, {again:?}"
            );
        }
    }

    #[test]
    fn a_word_next_to_the_gap_does_not_confirm_a_new_one() {
        // The word after the gap is heard again in both passes.
        let gap = |confirmed: bool| {
            let known = token("▁world", 3.52, 3.6);
            let ghost = token("▁ghost", 1.0, 1.4);
            let first = heard("Hello world", &[("▁Hello", 0.0, 0.3), ("▁world", 3.6, 4.0)]);
            let again = piece(vec![ghost.clone(), known.clone()]);
            let shifted = piece(if confirmed {
                vec![ghost, known]
            } else {
                vec![known]
            });
            let mut passes = [first, again, shifted].into_iter();
            let sound = |at: usize| match at * 10 / SAMPLE_RATE {
                0..3 | 10..25 | 36..40 => 0.5,
                _ => 0.0,
            };
            let samples: Vec<f32> = (0..4 * SAMPLE_RATE).map(sound).collect();
            complete(&samples, |_| passes.next().unwrap_or_default()).0
        };
        assert_eq!(gap(true), "Hello ghost world");
        assert_eq!(gap(false), "Hello world");
    }

    #[test]
    fn quiet_speech_between_loud_speech_is_decoded_again() {
        // Seconds 10 to 16 are spoken at a hundredth of the loud level.
        let mut samples = Spoken::new(28, &[]).samples;
        for sample in &mut samples[10 * SAMPLE_RATE..16 * SAMPLE_RATE] {
            *sample *= 0.01;
        }
        let mut passes = 0;
        let (text, _) = complete(&samples, |_| {
            passes += 1;
            if passes == 1 {
                let loud = (0..10).chain(16..28);
                piece(
                    loud.map(|s| token("▁loud", s as f64, s as f64 + 0.7))
                        .collect(),
                )
            } else {
                let quiet = (1..6).map(|s| token("▁quiet", s as f64, s as f64 + 0.4));
                piece(quiet.collect())
            }
        });
        assert_eq!(passes, 3);
        assert_eq!(
            text,
            ["loud ".repeat(10), "quiet ".repeat(5), "loud ".repeat(12)]
                .concat()
                .trim_end()
        );
    }

    #[test]
    fn steady_noise_is_not_speech() {
        for level in [0.001, 0.01] {
            // A hiss far below the speech before it.
            let mut samples = vec![0.3; 5 * SAMPLE_RATE];
            let mut state = 1u32;
            samples.extend((0..20 * SAMPLE_RATE).map(|_| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (state as f32 / u32::MAX as f32 - 0.5) * level
            }));
            let speech = speech(&samples);
            assert!(speech[..250].iter().all(|s| *s));
            assert!(!speech[250..].contains(&true));
        }
    }

    #[test]
    fn silence_is_not_decoded_again() {
        let mut recording = Spoken::new(28, &[10..16]);
        assert_eq!(recording.transcribe().0, words(&[0..10, 16..28]));
        assert_eq!(recording.passes, [28.0]);
    }

    #[test]
    fn sound_without_words_adds_nothing() {
        let mut recording = Spoken::skipping(10..16);
        recording.write = |word, pass| {
            if pass > 1 {
                ".".into()
            } else {
                format!("▁{word}")
            }
        };
        assert_eq!(recording.transcribe().0, words(&[0..10, 16..28]));
    }

    #[test]
    fn the_rest_of_the_word_before_the_gap_is_not_written_twice() {
        // The second pass starts within the word of second 9.
        let mut recording = Spoken::skipping(10..16);
        recording.late = 0.2;
        recording.write = |word, pass| match word {
            "9" if pass > 1 => "ine".into(),
            _ => format!("▁{word}"),
        };
        assert_eq!(recording.transcribe().0, words(&[0..28]));
    }

    #[test]
    fn the_first_word_of_the_gap_needs_no_word_mark() {
        let mut recording = Spoken::skipping(10..11);
        recording.write = |word, pass| {
            if pass > 1 {
                word.into()
            } else {
                format!("▁{word}")
            }
        };
        assert_eq!(recording.transcribe().0, words(&[0..28]));
    }

    /// Transcribes 6 s with sound at the beginning, in the middle and at the
    /// end: `first` is what the first pass hears, and `gap` what the next two do
    /// between the tokens.
    fn with_gap(first: Recognized, gap: Recognized) -> (String, Vec<Token>) {
        let sound = |at: usize| match at * 10 / SAMPLE_RATE {
            0..3 | 10..25 | 46..50 => 0.5,
            _ => 0.0,
        };
        let samples: Vec<f32> = (0..6 * SAMPLE_RATE).map(sound).collect();
        let mut first = Some(first);
        complete(&samples, |_| {
            first.take().unwrap_or_else(|| Recognized {
                text: gap.text.clone(),
                tokens: gap.tokens.clone(),
            })
        })
    }

    #[test]
    fn tokens_follow_punctuation_that_is_replaced() {
        for (before, first) in [(".", ","), (".", "."), ("?!", ",")] {
            let (text, tokens) = with_gap(
                heard(
                    &format!("Hello{before} world"),
                    &[
                        ("▁Hello", 0.0, 0.3),
                        (before, 0.3, 0.4),
                        ("▁world", 4.6, 5.0),
                    ],
                ),
                heard(
                    &format!("{first} again"),
                    &[(first, 1.0, 1.1), ("▁again", 2.0, 2.4)],
                ),
            );
            assert_eq!(text, format!("Hello{first} again world"));
            assert_eq!(piece(tokens).text, text);
        }
        // Also within a token.
        let (text, tokens) = with_gap(
            heard(
                "Hello. world",
                &[("▁Hello.", 0.0, 0.3), ("▁world", 4.6, 5.0)],
            ),
            heard(", again", &[(",", 1.0, 1.1), ("▁again", 2.0, 2.4)]),
        );
        assert_eq!(text, "Hello, again world");
        let texts: Vec<&str> = tokens.iter().map(|t| t.text.as_str()).collect();
        assert_eq!(texts, ["▁Hello", ",", "▁again", "▁world"]);
    }

    #[test]
    fn a_long_recording_is_cut_in_its_pauses_and_keeps_the_times() {
        let mut recording = Spoken::new(100, &[17..19, 24..25, 40..43, 70..72]);
        let (text, tokens) = recording.transcribe();
        assert_eq!(text, words(&[0..17, 19..24, 25..40, 43..70, 72..100]));
        let passes: Vec<f64> = recording.passes.iter().map(|s| s.round()).collect();
        assert_eq!(passes, [18.0, 24.0, 29.0, 29.0]);
        let starts: Vec<String> = tokens.iter().map(|t| t.start.round().to_string()).collect();
        assert_eq!(starts.join(" "), text);
    }

    #[test]
    fn parts_without_a_pause_stay_short_and_cover_everything() {
        let samples = vec![0.5; 95 * SAMPLE_RATE];
        let parts = parts(&samples, &speech(&samples), LONGEST_PART);
        assert!(
            parts
                .iter()
                .all(|p| p.len() >= LONGEST_PART / 3 && p.len() <= LONGEST_PART)
        );
        assert_eq!(
            (parts[0].start, parts.last().unwrap().end),
            (0, samples.len())
        );
        assert!(parts.windows(2).all(|pair| pair[0].end == pair[1].start));
    }

    #[test]
    fn short_and_empty_recordings_stay_whole() {
        for length in [0, 100, 30 * SAMPLE_RATE] {
            let mut passes = Vec::new();
            let (text, tokens) = complete(&vec![0.0; length], |part| {
                passes.push(part.len());
                Recognized::default()
            });
            assert_eq!((text.as_str(), tokens.len()), ("", 0));
            assert_eq!(passes, [length]);
        }
    }

    #[test]
    fn times_never_end_after_the_recording() {
        let samples = vec![0.5; 496_003];
        let (_, tokens) = complete(&samples, |part| {
            heard("a", &[("▁a", 0.0, seconds(part.len()) + 1.0)])
        });
        assert!(!tokens.is_empty());
        for token in tokens {
            assert!(token.start + token.duration.unwrap() <= seconds(samples.len()) + 1e-9);
        }
    }

    #[test]
    fn texts_without_times_are_joined_without_segments() {
        let mut results = ["Hello there.", ", said she"].into_iter();
        let (text, segments) = transcribe(&vec![0.5; 40 * SAMPLE_RATE], |_| {
            heard(results.next().unwrap(), &[])
        });
        assert_eq!(text, "Hello there, said she");
        assert!(segments.is_empty());
    }

    #[test]
    fn a_word_repeated_across_a_cut_stays() {
        let (text, _) = transcribe(&vec![0.5; 40 * SAMPLE_RATE], |_| heard("very good", &[]));
        assert_eq!(text, "very good very good");
    }

    #[test]
    fn closing_punctuation_replaces_the_punctuation_before_it() {
        assert_eq!(join("Hello there.", ", said she"), "Hello there, said she");
        assert_eq!(join("Hello there", "(aside)"), "Hello there (aside)");
        assert_eq!(join("He said", "\"yes\" twice"), "He said \"yes\" twice");
    }
}
