//! The files a finished file transcription is saved as, as on macOS: plain
//! text, Markdown with a header and timed paragraphs, and SRT or WebVTT
//! subtitles from the engine's segments.

use std::fs::OpenOptions;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use tw_platform::i18n::tr;
use tw_plugin_protocol::Segment;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Text,
    Markdown,
    Srt,
    Vtt,
}

impl Format {
    pub const ALL: [Format; 4] = [Format::Text, Format::Markdown, Format::Srt, Format::Vtt];

    /// The file extension, which is also the value the setting keeps, as on
    /// macOS.
    pub fn extension(self) -> &'static str {
        match self {
            Format::Text => "txt",
            Format::Markdown => "md",
            Format::Srt => "srt",
            Format::Vtt => "vtt",
        }
    }

    /// The saved format; Markdown when none is saved, as on macOS.
    pub fn from_stored(stored: Option<&str>) -> Self {
        Self::ALL
            .into_iter()
            .find(|format| Some(format.extension()) == stored)
            .unwrap_or(Format::Markdown)
    }

    pub fn title(self) -> String {
        match self {
            Format::Text => tr("Plain Text (.txt)"),
            Format::Markdown => tr("Markdown (.md)"),
            Format::Srt => tr("Subtitles with timecodes (.srt)"),
            Format::Vtt => tr("Subtitles with timecodes (.vtt)"),
        }
    }

    pub fn mime_type(self) -> &'static str {
        match self {
            Format::Text => "text/plain",
            Format::Markdown => "text/markdown",
            Format::Srt => "application/x-subrip",
            Format::Vtt => "text/vtt",
        }
    }
}

/// A finished transcript and what its file says about it.
pub struct Transcript<'a> {
    /// The name of the audio or video file.
    pub file_name: &'a str,
    /// Where that file is, for the Markdown header.
    pub path: Option<&'a Path>,
    pub text: &'a str,
    pub segments: &'a [Segment],
    /// The language the engine heard, when it says.
    pub language: Option<&'a str>,
    /// The length of the audio in seconds.
    pub duration: f64,
    pub engine: &'a str,
    /// When the transcript was done.
    pub date: SystemTime,
}

/// The file's content, or `None` when there is no text to save.
pub fn content(transcript: &Transcript, format: Format) -> Option<String> {
    match format {
        Format::Srt => subtitles(transcript).map(|cues| srt(&cues)),
        Format::Vtt => subtitles(transcript).map(|cues| vtt(&cues)),
        Format::Text => {
            let text = transcript.text.trim();
            (!text.is_empty()).then(|| format!("{text}\n"))
        }
        Format::Markdown => (!transcript.text.trim().is_empty()).then(|| markdown(transcript)),
    }
}

/// The name of a transcript's file without its extension, as the audio
/// file is called.
pub fn base_name(file_name: &str) -> &str {
    Path::new(file_name)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .filter(|stem| !stem.is_empty())
        .unwrap_or(file_name)
}

/// Stops [`write_new_file`] in a folder that already holds this many files of
/// one name, as on macOS.
const MAXIMUM_FILE_NUMBER: u32 = 10_000;

/// Writes `content` to `<base>.<extension>` in `folder`, or to
/// `<base> 2.<extension>` and so on, and returns the file written. Each name
/// is only created when no file has it yet, so no file is ever replaced,
/// also not one another app creates meanwhile.
pub fn write_new_file(
    content: &str,
    folder: &Path,
    base: &str,
    extension: &str,
) -> io::Result<PathBuf> {
    for number in 1..=MAXIMUM_FILE_NUMBER {
        let name = if number == 1 {
            format!("{base}.{extension}")
        } else {
            format!("{base} {number}.{extension}")
        };
        let path = folder.join(name);
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut file) => {
                let written = file
                    .write_all(content.as_bytes())
                    .and_then(|_| file.flush());
                if let Err(error) = written {
                    let _ = std::fs::remove_file(&path);
                    return Err(error);
                }
                return Ok(path);
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "every file name is taken",
    ))
}

/// The segments as subtitles. Without segments, the text is one subtitle
/// over the whole audio, or one second when its length is not known.
fn subtitles(transcript: &Transcript) -> Option<Vec<Segment>> {
    if !transcript.segments.is_empty() {
        return Some(transcript.segments.to_vec());
    }
    let text = transcript.text.trim();
    if text.is_empty() {
        return None;
    }
    let end = if transcript.duration.is_finite() && transcript.duration > 0.0 {
        transcript.duration
    } else {
        1.0
    };
    Some(vec![Segment {
        text: text.to_owned(),
        start: 0.0,
        end,
    }])
}

fn srt(cues: &[Segment]) -> String {
    cues.iter()
        .enumerate()
        .map(|(index, cue)| {
            format!(
                "{}\n{} --> {}\n{}",
                index + 1,
                time(cue.start, ','),
                time(cue.end, ','),
                cue.text
            )
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn vtt(cues: &[Segment]) -> String {
    let mut lines = vec!["WEBVTT".to_owned(), String::new()];
    for (index, cue) in cues.iter().enumerate() {
        lines.push((index + 1).to_string());
        lines.push(format!(
            "{} --> {}",
            time(cue.start, '.'),
            time(cue.end, '.')
        ));
        lines.push(cue.text.clone());
        lines.push(String::new());
    }
    lines.join("\n")
}

/// About 31,700 years, far beyond any recording.
const MAXIMUM_MILLISECONDS: f64 = 1e15;

/// `HH:MM:SS,mmm`, rounded to whole milliseconds first: 18.72 is 18.7199…
/// as a float, and cutting it off would end a cue a millisecond early.
fn time(seconds: f64, separator: char) -> String {
    let rounded = (seconds * 1000.0).round();
    let total = if rounded.is_nan() {
        0
    } else {
        rounded.clamp(0.0, MAXIMUM_MILLISECONDS) as u64
    };
    format!(
        "{:02}:{:02}:{:02}{separator}{:03}",
        total / 3_600_000,
        total / 60_000 % 60,
        total / 1000 % 60,
        total % 1000
    )
}

/// A long transcript gets a new paragraph with its time after this many
/// seconds.
const PARAGRAPH_SECONDS: f64 = 60.0;

fn markdown(transcript: &Transcript) -> String {
    let mut lines = vec!["---".to_owned()];
    if let Some(path) = transcript.path {
        lines.push(format!("audio: {}", yaml_scalar(&path.to_string_lossy())));
    }
    lines.push(format!("date: {}", iso_date(transcript.date)));
    if transcript.duration.is_finite() && transcript.duration > 0.0 {
        lines.push(format!("duration: {:.1}", transcript.duration));
    }
    if let Some(language) = transcript.language.filter(|l| !l.is_empty()) {
        lines.push(format!("language: {}", yaml_scalar(language)));
    }
    lines.push(format!("engine: {}", yaml_scalar(transcript.engine)));
    lines.push("---".to_owned());
    lines.push(String::new());
    // The macOS app writes this title in English in every language.
    lines.push(format!("# Transcription: {}", transcript.file_name));
    lines.push(String::new());
    let segments: Vec<&Segment> = transcript
        .segments
        .iter()
        .filter(|s| !s.text.trim().is_empty() && s.start.is_finite())
        .collect();
    lines.push(timed_paragraphs(transcript.text, &segments));
    lines.join("\n") + "\n"
}

/// The transcript's own text, split into paragraphs about a minute apart,
/// each starting with its time. The segments are found in the text one after
/// the other, close to where the one before ended; a segment the text does
/// not contain there is passed over. Without segments, the text stays whole.
fn timed_paragraphs(text: &str, segments: &[&Segment]) -> String {
    let text = text.trim();
    let Some(first) = segments.first() else {
        return text.to_owned();
    };
    if text.is_empty() {
        return String::new();
    }
    // The text without whitespace and where each character is, so that a
    // segment is found whatever spacing joins the segments, also in Chinese
    // or Japanese.
    let (positions, compact): (Vec<usize>, Vec<char>) = text
        .char_indices()
        .filter(|(_, c)| !c.is_whitespace())
        .unzip();
    let mut starts: Vec<(f64, usize)> = vec![(first.start, 0)];
    let mut cursor = 0;
    // Characters of the segments passed over since the last one found: the
    // text moved on by about as much.
    let mut passed_over = 0;
    for segment in segments {
        let needle: Vec<char> = segment
            .text
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        if needle.is_empty() {
            continue;
        }
        let window = 40 + 2 * passed_over;
        let Some(offset) = first_offset(&needle, &compact, cursor, window) else {
            passed_over += needle.len();
            continue;
        };
        cursor = offset + needle.len();
        passed_over = 0;
        let (last_time, last_offset) = starts[starts.len() - 1];
        if segment.start - last_time >= PARAGRAPH_SECONDS && offset > last_offset {
            starts.push((segment.start, offset));
        }
    }
    let mut paragraphs = Vec::with_capacity(starts.len());
    for (number, (time, offset)) in starts.iter().enumerate() {
        let from = positions[*offset];
        let to = starts
            .get(number + 1)
            .map_or(text.len(), |(_, next)| positions[*next]);
        paragraphs.push(format!("**[{}]** {}", clock(*time), text[from..to].trim()));
    }
    paragraphs.join("\n\n")
}

/// Where `needle` starts in `haystack`, at most `window` characters after
/// `start`.
fn first_offset(needle: &[char], haystack: &[char], start: usize, window: usize) -> Option<usize> {
    let last = (start + window).min(haystack.len().checked_sub(needle.len())?);
    (start..=last).find(|&offset| haystack[offset..offset + needle.len()] == *needle)
}

fn clock(seconds: f64) -> String {
    let total = if seconds.is_finite() {
        seconds.max(0.0).floor() as u64
    } else {
        0
    };
    format!(
        "{:02}:{:02}:{:02}",
        total / 3600,
        total % 3600 / 60,
        total % 60
    )
}

/// A double-quoted YAML scalar; JSON's string escaping is valid YAML.
fn yaml_scalar(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "\"\"".to_owned())
}

/// The time in UTC as ISO 8601, as the macOS app writes it.
fn iso_date(date: SystemTime) -> String {
    let seconds = date
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    gtk::glib::DateTime::from_unix_utc(seconds)
        .and_then(|time| time.format("%Y-%m-%dT%H:%M:%SZ"))
        .map(|text| text.to_string())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn segment(text: &str, start: f64, end: f64) -> Segment {
        Segment {
            text: text.into(),
            start,
            end,
        }
    }

    fn transcript<'a>(text: &'a str, segments: &'a [Segment]) -> Transcript<'a> {
        Transcript {
            file_name: "meeting.mp3",
            path: Some(Path::new("/home/me/Audio/meeting.mp3")),
            text,
            segments,
            language: Some("en"),
            duration: 12.34,
            engine: "NVIDIA Parakeet",
            date: UNIX_EPOCH + Duration::from_secs(1_700_000_000),
        }
    }

    #[test]
    fn subtitles_number_their_cues_and_round_to_milliseconds() {
        let segments = [
            segment("Hello.", 0.0, 1.5),
            segment("Again.", 18.72, 3661.0005),
        ];
        let t = transcript("Hello. Again.", &segments);
        assert_eq!(
            content(&t, Format::Srt).unwrap(),
            "1\n00:00:00,000 --> 00:00:01,500\nHello.\n\n\
             2\n00:00:18,720 --> 01:01:01,001\nAgain."
        );
        assert_eq!(
            content(&t, Format::Vtt).unwrap(),
            "WEBVTT\n\n1\n00:00:00.000 --> 00:00:01.500\nHello.\n\n\
             2\n00:00:18.720 --> 01:01:01.001\nAgain.\n"
        );
    }

    #[test]
    fn text_without_segments_is_one_subtitle_over_the_audio() {
        let mut t = transcript(" Just text. ", &[]);
        assert_eq!(
            content(&t, Format::Srt).unwrap(),
            "1\n00:00:00,000 --> 00:00:12,340\nJust text."
        );
        t.duration = 0.0;
        assert!(
            content(&t, Format::Srt)
                .unwrap()
                .contains("--> 00:00:01,000")
        );
    }

    #[test]
    fn an_empty_transcript_saves_nothing() {
        let t = transcript("  ", &[]);
        for format in Format::ALL {
            assert_eq!(content(&t, format), None, "{format:?}");
        }
    }

    #[test]
    fn plain_text_is_the_trimmed_text() {
        let t = transcript("\n Hello there. \n", &[]);
        assert_eq!(content(&t, Format::Text).unwrap(), "Hello there.\n");
    }

    #[test]
    fn markdown_has_a_header_and_a_title() {
        let t = transcript("Hello there.", &[]);
        assert_eq!(
            content(&t, Format::Markdown).unwrap(),
            "---\naudio: \"/home/me/Audio/meeting.mp3\"\ndate: 2023-11-14T22:13:20Z\n\
             duration: 12.3\nlanguage: \"en\"\nengine: \"NVIDIA Parakeet\"\n---\n\n\
             # Transcription: meeting.mp3\n\nHello there.\n"
        );
    }

    #[test]
    fn markdown_starts_a_timed_paragraph_about_every_minute() {
        let segments = [
            segment("First part.", 0.0, 30.0),
            segment("Still first.", 30.0, 59.0),
            segment("Second part.", 65.5, 90.0),
            segment("Not in the text.", 130.0, 140.0),
            segment("Third.", 3725.0, 3730.0),
        ];
        let t = transcript("First part. Still first. Second part. Third.", &segments);
        let markdown = content(&t, Format::Markdown).unwrap();
        let body = markdown
            .split("# Transcription: meeting.mp3\n\n")
            .nth(1)
            .unwrap();
        assert_eq!(
            body,
            "**[00:00:00]** First part. Still first.\n\n\
             **[00:01:05]** Second part.\n\n\
             **[01:02:05]** Third.\n"
        );
    }

    #[test]
    fn markdown_finds_segments_without_spaces() {
        let segments = [segment("你好", 0.0, 1.0), segment("世界", 61.0, 62.0)];
        let t = transcript("你好世界", &segments);
        let markdown = content(&t, Format::Markdown).unwrap();
        assert!(markdown.ends_with("**[00:00:00]** 你好\n\n**[00:01:01]** 世界\n"));
    }

    #[test]
    fn yaml_values_are_quoted_and_escaped() {
        assert_eq!(yaml_scalar("a \"b\": c"), "\"a \\\"b\\\": c\"");
    }

    #[test]
    fn formats_read_the_saved_value() {
        assert_eq!(Format::from_stored(Some("srt")), Format::Srt);
        assert_eq!(Format::from_stored(Some("txt")), Format::Text);
        assert_eq!(Format::from_stored(Some("docx")), Format::Markdown);
        assert_eq!(Format::from_stored(None), Format::Markdown);
    }

    #[test]
    fn base_names_drop_only_the_last_extension() {
        assert_eq!(base_name("talk.2024.mp3"), "talk.2024");
        assert_eq!(base_name("talk"), "talk");
        assert_eq!(base_name(".hidden"), ".hidden");
    }

    #[test]
    fn new_files_never_replace_one() {
        let folder = std::env::temp_dir().join(format!("tw-export-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&folder);
        std::fs::create_dir_all(&folder).unwrap();
        let first = write_new_file("one", &folder, "talk", "md").unwrap();
        let second = write_new_file("two", &folder, "talk", "md").unwrap();
        assert_eq!(first.file_name().unwrap(), "talk.md");
        assert_eq!(second.file_name().unwrap(), "talk 2.md");
        assert_eq!(std::fs::read_to_string(first).unwrap(), "one");
        assert!(write_new_file("x", &folder.join("missing"), "talk", "md").is_err());
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
