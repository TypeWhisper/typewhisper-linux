//! Long recordings in chunks that a service accepts, as the macOS plugins
//! split them.
//!
//! OpenAI and Groq take at most 25 MB in one request. Ten minutes of the
//! protocol's audio is 19.2 MB as WAV, so a recording is sent in parts of at
//! most that length and the parts' texts are joined. Each cut lands on the
//! quietest stretch near an even split, so that it does not split a word.

use std::borrow::Cow;
use std::ops::Range;
use std::time::Duration;

use crate::{Error, SAMPLE_RATE, Segment, Transcript};

/// The longest part the macOS plugins send by default.
pub const DEFAULT_LENGTH: Duration = Duration::from_secs(600);
/// Services refuse shorter audio, so the macOS plugins add silence up to it.
pub const SHORTEST: Duration = Duration::from_secs(1);

/// 20 ms energy frames, compared over a 200 ms stretch.
const FRAME: usize = SAMPLE_RATE as usize / 50;
const QUIET_STRETCH: usize = 10;

/// `samples` with silence added up to [`SHORTEST`].
pub fn padded(samples: &[f32]) -> Cow<'_, [f32]> {
    let shortest = samples_in(SHORTEST);
    if samples.len() >= shortest {
        return Cow::Borrowed(samples);
    }
    let mut padded = samples.to_vec();
    padded.resize(shortest, 0.0);
    Cow::Owned(padded)
}

fn samples_in(length: Duration) -> usize {
    (length.as_millis() * u128::from(SAMPLE_RATE) / 1000) as usize
}

/// Sends `samples` to `transcribe_part` in one piece when they fit into
/// `length`, otherwise in parts in order, and joins the answers: the texts
/// with a space, except between Chinese or Japanese characters, the language
/// most parts detected, and the segments with times in the whole recording.
pub fn transcribe(
    samples: &[f32],
    length: Duration,
    mut transcribe_part: impl FnMut(&[f32]) -> Result<Transcript, Error>,
) -> Result<Transcript, Error> {
    let parts = ranges(samples, samples_in(length));
    if parts.len() == 1 {
        return transcribe_part(samples);
    }
    let mut transcripts = Vec::with_capacity(parts.len());
    let mut segments = Vec::new();
    for part in parts {
        let offset = part.start as f64 / f64::from(SAMPLE_RATE);
        let transcript = transcribe_part(&samples[part])?;
        segments.extend(transcript.segments.iter().map(|s| Segment {
            start: s.start + offset,
            end: s.end + offset,
            ..s.clone()
        }));
        transcripts.push(transcript);
    }
    let languages: Vec<&str> = transcripts
        .iter()
        .filter_map(|t| t.language.as_deref())
        .collect();
    Ok(Transcript {
        text: joined_text(transcripts.iter().map(|t| t.text.as_str())),
        language: most_frequent(&languages).map(str::to_owned),
        duration: Some(samples.len() as f64 / f64::from(SAMPLE_RATE)),
        segments,
    })
}

/// Splits `count` samples into the fewest parts of at most `maximum`, each
/// cut at the quietest stretch within 5 % of the part length around an even
/// split.
pub fn ranges(samples: &[f32], maximum: usize) -> Vec<Range<usize>> {
    let count = samples.len();
    if maximum == 0 || count <= maximum {
        return std::iter::once(0..count).collect();
    }
    let search_radius = maximum / 20;
    let mut ranges = Vec::new();
    let mut start = 0;
    while count - start > maximum {
        let remaining = count - start;
        let parts = remaining.div_ceil(maximum);
        let even_cut = start + remaining / parts;
        // Cutting earlier would leave more than the remaining parts can hold.
        let earliest_cut = count - (parts - 1) * maximum;
        let search = even_cut.saturating_sub(search_radius).max(earliest_cut)
            ..(even_cut + search_radius).min(start + maximum);
        let cut = if search.is_empty() {
            even_cut
        } else {
            quietest_point(samples, search)
        };
        ranges.push(start..cut);
        start = cut;
    }
    ranges.push(start..count);
    ranges
}

/// The middle of the 200 ms stretch with the least energy in `range`.
fn quietest_point(samples: &[f32], range: Range<usize>) -> usize {
    let frames = range.len() / FRAME;
    if frames == 0 {
        return range.start + range.len() / 2;
    }
    let energies: Vec<f64> = samples[range.start..range.start + frames * FRAME]
        .as_chunks::<FRAME>()
        .0
        .iter()
        .map(|frame| frame.iter().map(|&s| f64::from(s) * f64::from(s)).sum())
        .collect();
    let stretch = QUIET_STRETCH.min(frames);
    let mut energy: f64 = energies[..stretch].iter().sum();
    let mut quietest = (energy, 0);
    for frame in stretch..frames {
        energy += energies[frame] - energies[frame - stretch];
        if energy < quietest.0 {
            quietest = (energy, frame - stretch + 1);
        }
    }
    range.start + quietest.1 * FRAME + stretch * FRAME / 2
}

/// The texts of the parts, trimmed, with a space between them unless both
/// sides are Chinese or Japanese.
pub fn joined_text<'a>(texts: impl IntoIterator<Item = &'a str>) -> String {
    let mut joined = String::new();
    for text in texts.into_iter().map(str::trim).filter(|t| !t.is_empty()) {
        if let (Some(last), Some(first)) = (joined.chars().last(), text.chars().next())
            && !(written_without_spaces(last) && written_without_spaces(first))
        {
            joined.push(' ');
        }
        joined.push_str(text);
    }
    joined
}

/// Chinese and Japanese put no spaces between words or after their
/// punctuation. Korean does, so Hangul is not included.
fn written_without_spaces(character: char) -> bool {
    matches!(
        u32::from(character),
        0x3000..=0x303F // CJK symbols and punctuation
            | 0x3040..=0x30FF // Hiragana and Katakana
            | 0x3400..=0x4DBF // CJK extension A
            | 0x4E00..=0x9FFF // CJK ideographs
            | 0xF900..=0xFAFF // CJK compatibility ideographs
            | 0xFF00..=0xFFEF // Halfwidth and fullwidth forms
            | 0x20000..=0x323AF // CJK extensions B to H
    )
}

/// The language most parts detected; the earliest wins a tie.
fn most_frequent<'a>(languages: &[&'a str]) -> Option<&'a str> {
    let count = |language: &str| languages.iter().filter(|l| **l == language).count();
    let mut best: Option<(&str, usize)> = None;
    for &language in languages {
        let n = count(language);
        if best.is_none_or(|(_, most)| n > most) {
            best = Some((language, n));
        }
    }
    best.map(|(language, _)| language)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECOND: usize = SAMPLE_RATE as usize;

    /// Loud audio with a quiet stretch at `quiet`.
    fn loud_with_pause(len: usize, quiet: Range<usize>) -> Vec<f32> {
        (0..len)
            .map(|i| if quiet.contains(&i) { 0.0 } else { 0.5 })
            .collect()
    }

    #[test]
    fn keeps_short_audio_in_one_part_and_pads_it_to_a_second() {
        assert!(
            ranges(&[0.1; 100], 1000)
                .iter()
                .eq(std::iter::once(&(0..100)))
        );
        assert_eq!(padded(&[0.1; 10]).len(), SECOND);
        assert_eq!(padded(&[0.1; 10])[9..11], [0.1, 0.0]);
        assert!(matches!(padded(&vec![0.1; SECOND]), Cow::Borrowed(_)));
    }

    #[test]
    fn cuts_at_the_pause_near_an_even_split() {
        // 25 seconds in parts of at most 10: three parts, the first cut near
        // 8.3 s, where the pause from 8.0 to 8.4 s is.
        let samples = loud_with_pause(25 * SECOND, 8 * SECOND..8 * SECOND + 6400);
        let parts = ranges(&samples, 10 * SECOND);
        assert_eq!(parts.len(), 3);
        let first_cut = parts[0].end;
        assert!((8 * SECOND..8 * SECOND + 6400).contains(&first_cut));
        assert!(parts.iter().all(|p| p.len() <= 10 * SECOND));
        assert_eq!(parts.last().unwrap().end, samples.len());
        for pair in parts.windows(2) {
            assert_eq!(pair[0].end, pair[1].start);
        }
    }

    #[test]
    fn joins_texts_without_spaces_between_chinese_or_japanese() {
        assert_eq!(joined_text([" Hallo ", "", "Welt."]), "Hallo Welt.");
        assert_eq!(joined_text(["你好。", "世界"]), "你好。世界");
        assert_eq!(joined_text(["こんにちは", "Welt"]), "こんにちは Welt");
        assert_eq!(joined_text(["안녕", "하세요"]), "안녕 하세요");
    }

    #[test]
    fn sends_long_audio_in_parts_and_joins_the_answers() {
        let samples = vec![0.2; 25 * SECOND];
        let mut lengths = Vec::new();
        let languages = ["de", "en", "en"];
        let transcript = transcribe(&samples, Duration::from_secs(10), |part| {
            let n = lengths.len();
            lengths.push(part.len());
            Ok(Transcript {
                text: format!("Teil {n}"),
                language: Some(languages[n].into()),
                segments: vec![Segment {
                    text: format!("Teil {n}"),
                    start: 1.0,
                    end: 2.0,
                    no_speech_probability: Some(0.1),
                }],
                ..Transcript::default()
            })
        })
        .unwrap();
        assert_eq!(lengths.len(), 3);
        assert_eq!(lengths.iter().sum::<usize>(), samples.len());
        assert_eq!(transcript.text, "Teil 0 Teil 1 Teil 2");
        assert_eq!(transcript.language.as_deref(), Some("en"));
        let offset = lengths[0] as f64 / f64::from(SAMPLE_RATE);
        assert_eq!(transcript.segments[1].start, 1.0 + offset);
        assert_eq!(transcript.duration, Some(25.0));

        // Short audio goes as it is; a failed part ends the transcription.
        let mut calls = 0;
        let one = transcribe(&samples, DEFAULT_LENGTH, |part| {
            calls += 1;
            assert_eq!(part.len(), samples.len());
            Ok(Transcript::default())
        });
        assert!(one.is_ok() && calls == 1);
        let failed = transcribe(&samples, Duration::from_secs(10), |_| {
            Err(Error::new(crate::ErrorKind::Server, "down"))
        });
        assert_eq!(failed.unwrap_err().message, "down");
    }

    #[test]
    fn prefers_the_language_most_parts_detected() {
        assert_eq!(most_frequent(&[]), None);
        assert_eq!(most_frequent(&["de", "en"]), Some("de"));
        assert_eq!(most_frequent(&["de", "en", "en"]), Some("en"));
    }
}
