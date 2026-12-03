//! Groups the model's timed tokens into segments for subtitles: a segment
//! ends after a sentence, at a pause, or when it grows too long to read.

use tw_plugin_protocol::Segment;

/// One token as the model hears it. A token that begins a word starts with a
/// space (or `▁`, the SentencePiece word mark).
#[derive(Debug, Clone, PartialEq)]
pub struct Token {
    pub text: String,
    /// Seconds from the start of the chunk.
    pub start: f32,
    /// How long the token lasts, when the model says.
    pub duration: Option<f32>,
}

impl Token {
    /// The tokens of a result, or none when the model gave no times.
    pub fn list(
        tokens: &[String],
        starts: Option<&[f32]>,
        durations: Option<&[f32]>,
    ) -> Vec<Token> {
        let Some(starts) = starts.filter(|starts| starts.len() == tokens.len()) else {
            return Vec::new();
        };
        let durations = durations.filter(|durations| durations.len() == tokens.len());
        tokens
            .iter()
            .zip(starts)
            .enumerate()
            .map(|(index, (text, start))| Token {
                text: text.clone(),
                start: *start,
                duration: durations.map(|durations| durations[index]),
            })
            .collect()
    }

    fn starts_word(&self) -> bool {
        self.text.starts_with(' ') || self.text.starts_with('▁')
    }

    fn end(&self, next: Option<&Token>) -> f32 {
        match (self.duration, next) {
            (Some(duration), _) if duration > 0.0 => self.start + duration,
            // Without a duration, a token lasts until the next one, but not
            // across a pause.
            (_, Some(next)) => next.start.min(self.start + LONGEST_TOKEN),
            (_, None) => self.start + LONGEST_TOKEN,
        }
    }
}

/// A token without a duration is taken to last this long at most.
const LONGEST_TOKEN: f32 = 0.5;
/// A silence this long between two words starts a new segment.
const PAUSE: f32 = 0.8;
/// A segment this long ends before the next word.
const LONGEST_SEGMENT: f32 = 10.0;
/// About two subtitle lines.
const LONGEST_TEXT: usize = 84;

/// The segments of a chunk's tokens, moved by `offset` seconds to their place
/// in the whole recording.
pub fn group(tokens: &[Token], offset: f64) -> Vec<Segment> {
    let mut segments = Vec::new();
    let mut text = String::new();
    let mut start = 0.0f32;
    let mut end = 0.0f32;
    for (index, token) in tokens.iter().enumerate() {
        let next = tokens.get(index + 1);
        if !text.is_empty() && token.starts_word() {
            let paused = token.start - end >= PAUSE;
            let long = end - start >= LONGEST_SEGMENT || text.chars().count() >= LONGEST_TEXT;
            if paused || long {
                push(&mut segments, &text, start, end, offset);
                text.clear();
            }
        }
        if text.is_empty() {
            start = token.start;
        }
        text.push_str(&token.text.replace('▁', " "));
        end = token.end(next).max(token.start);
        let sentence_ends = token
            .text
            .trim_end()
            .ends_with(['.', '?', '!', '…', '。', '？', '！']);
        // "Dr." or "3.5" go on when the next token continues the word.
        if sentence_ends && next.is_none_or(Token::starts_word) {
            push(&mut segments, &text, start, end, offset);
            text.clear();
        }
    }
    push(&mut segments, &text, start, end, offset);
    segments
}

fn push(segments: &mut Vec<Segment>, text: &str, start: f32, end: f32, offset: f64) {
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.is_empty() {
        return;
    }
    segments.push(Segment {
        text,
        start: offset + round(start),
        end: offset + round(end.max(start)),
    });
}

/// Token times are floats from the model; keep milliseconds.
fn round(seconds: f32) -> f64 {
    (f64::from(seconds) * 1000.0).round() / 1000.0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn token(text: &str, start: f32) -> Token {
        Token {
            text: text.into(),
            start,
            duration: Some(0.2),
        }
    }

    fn texts(segments: &[Segment]) -> Vec<(&str, f64, f64)> {
        segments
            .iter()
            .map(|s| (s.text.as_str(), s.start, s.end))
            .collect()
    }

    #[test]
    fn a_sentence_ends_a_segment() {
        let tokens = [
            token(" Hel", 0.0),
            token("lo", 0.2),
            token(".", 0.4),
            token(" How", 0.8),
            token(" are", 1.0),
            token(" you", 1.2),
            token("?", 1.4),
        ];
        assert_eq!(
            texts(&group(&tokens, 0.0)),
            [("Hello.", 0.0, 0.6), ("How are you?", 0.8, 1.6)]
        );
    }

    #[test]
    fn a_pause_ends_a_segment_and_the_offset_moves_it() {
        let tokens = [
            token("▁wait", 1.0),
            token("▁here", 1.2),
            token("▁then", 3.0),
        ];
        assert_eq!(
            texts(&group(&tokens, 100.0)),
            [("wait here", 101.0, 101.4), ("then", 103.0, 103.2)]
        );
    }

    #[test]
    fn a_full_stop_inside_a_word_goes_on() {
        let tokens = [
            token(" Version", 0.0),
            token(" 3", 0.2),
            token(".", 0.4),
            token("5", 0.6),
        ];
        assert_eq!(texts(&group(&tokens, 0.0)), [("Version 3.5", 0.0, 0.8)]);
    }

    #[test]
    fn a_long_run_of_words_is_split_before_a_word() {
        let tokens: Vec<Token> = (0..30).map(|i| token(" word", i as f32 * 0.5)).collect();
        let segments = group(&tokens, 0.0);
        assert!(segments.len() > 1);
        assert!(
            segments
                .iter()
                .all(|s| s.end - s.start <= LONGEST_SEGMENT as f64 + 0.5)
        );
        assert_eq!(
            segments
                .iter()
                .map(|s| s.text.split(' ').count())
                .sum::<usize>(),
            30
        );
    }

    #[test]
    fn tokens_without_durations_last_until_the_next_one() {
        let tokens = Token::list(&[" one".into(), " two".into()], Some(&[0.0, 0.3]), None);
        assert_eq!(texts(&group(&tokens, 0.0)), [("one two", 0.0, 0.8)]);
    }

    #[test]
    fn tokens_without_times_give_no_segments() {
        assert!(Token::list(&[" one".into()], None, None).is_empty());
        assert!(Token::list(&[" one".into()], Some(&[0.0, 1.0]), None).is_empty());
        assert!(group(&[], 0.0).is_empty());
    }
}
