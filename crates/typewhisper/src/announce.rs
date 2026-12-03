//! Announcements for screen readers, as on macOS: a dictation's start and
//! stop, its result and its errors, said while the user works in another app.
//!
//! GTK hands an announcement to the screen reader through a window on
//! screen: the indicator on desktops with a layer shell, such as KDE Plasma,
//! else the settings window while it shows. Without either, the app has
//! nothing a screen reader sees, and nothing is said. GNOME has no layer
//! shell; its indicator belongs to the Shell extension, not to this app.

use std::time::{Duration, Instant};

use tw_platform::i18n::{tr, tr_with};
use unicode_segmentation::UnicodeSegmentation;

/// A message repeated within this time is said once, as on macOS: some
/// paths report the same failure twice in a row.
const DUPLICATE_WINDOW: Duration = Duration::from_secs(1);

/// How urgent an announcement is, as on macOS: errors are urgent. GTK hands
/// it on as AT-SPI's politeness, assertive or polite. Orca 51 does not use
/// it: it says each announcement after what it is saying, so two in a row
/// are both said, in order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Urgency {
    Normal,
    Error,
}

impl Urgency {
    pub fn priority(self) -> gtk::AccessibleAnnouncementPriority {
        match self {
            Urgency::Normal => gtk::AccessibleAnnouncementPriority::Medium,
            Urgency::Error => gtk::AccessibleAnnouncementPriority::High,
        }
    }
}

/// The last announcement, for the duplicate filter.
#[derive(Default)]
pub struct Recent {
    last: Option<(String, Instant)>,
}

impl Recent {
    /// The trimmed message to say, or `None` when it is empty or was said
    /// within the last second.
    pub fn admit(&mut self, message: &str, now: Instant) -> Option<String> {
        let message = message.trim();
        if message.is_empty() {
            return None;
        }
        if let Some((last, at)) = &self.last
            && last == message
            && now.duration_since(*at) < DUPLICATE_WINDOW
        {
            return None;
        }
        self.last = Some((message.to_owned(), now));
        Some(message.to_owned())
    }
}

pub fn recording_started() -> String {
    tr("Recording started")
}

/// `after_silence` for a toggle dictation that the silence stop ended.
pub fn recording_stopped(after_silence: bool) -> String {
    if after_silence {
        tr("Recording stopped after silence, transcribing")
    } else {
        tr("Recording stopped, transcribing")
    }
}

pub fn transcription_complete(text: &str) -> String {
    match words(text) {
        1 => tr("Transcription complete, 1 word"),
        count => tr_with(
            "Transcription complete, {count} words",
            &[("count", &count.to_string())],
        ),
    }
}

pub fn error(reason: &str) -> String {
    tr_with("Error: {reason}", &[("reason", &one_line(reason))])
}

/// What a screen reader hears for a result the indicator shows in `state`
/// with `text`, as on macOS: an error as urgent, anything else as it is
/// shown. `transcript` is the text a dictation delivered; its word count is
/// said first, and in place of "Inserted", which it already tells.
pub fn feedback(state: &str, text: &str, transcript: Option<&str>) -> Vec<(String, Urgency)> {
    if state == "error" {
        return vec![(error(text), Urgency::Error)];
    }
    let shown = (one_line(text), Urgency::Normal);
    let Some(transcript) = transcript else {
        return vec![shown];
    };
    let complete = (transcription_complete(transcript), Urgency::Normal);
    if state == "inserting" {
        vec![complete]
    } else {
        vec![complete, shown]
    }
}

/// What a batch on File Transcription says when it went through every
/// file, as on macOS: how many of the `total` files are `done`, and how
/// many `failed`.
pub fn batch_complete(done: usize, total: usize, failed: usize) -> String {
    let done = done.to_string();
    let complete = if total == 1 {
        tr_with(
            "Transcription complete: {done} of 1 file",
            &[("done", &done)],
        )
    } else {
        tr_with(
            "Transcription complete: {done} of {total} files",
            &[("done", &done), ("total", &total.to_string())],
        )
    };
    if failed == 0 {
        return complete;
    }
    let failed = tr_with("{failed} failed", &[("failed", &failed.to_string())]);
    format!("{complete}, {failed}")
}

/// The indicator shows a second line below some errors, such as where the
/// recording went; it is said as a sentence of its own.
fn one_line(text: &str) -> String {
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let last = lines.len().saturating_sub(1);
    lines
        .iter()
        .enumerate()
        .map(|(index, line)| {
            let ended = line.ends_with(['.', '!', '?', '。', '！', '？']);
            if index < last && !ended {
                format!("{line}.")
            } else {
                (*line).to_owned()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// The words of a transcript by Unicode's word boundaries, so that text
/// without spaces, such as Chinese, counts per word and not as one.
fn words(text: &str) -> usize {
    text.unicode_words().count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_a_message_again_only_after_a_second() {
        let mut recent = Recent::default();
        let start = Instant::now();
        assert_eq!(
            recent.admit(" Recording started ", start).as_deref(),
            Some("Recording started")
        );
        let soon = start + Duration::from_millis(400);
        assert_eq!(recent.admit("Recording started", soon), None);
        // Another message goes through and becomes the one to compare.
        assert!(recent.admit("Cancelled", soon).is_some());
        assert!(recent.admit("Recording started", soon).is_some());
        let later = soon + DUPLICATE_WINDOW;
        assert!(recent.admit("Recording started", later).is_some());
        assert_eq!(recent.admit("  ", later), None);
    }

    #[test]
    fn counts_words_also_without_spaces() {
        assert_eq!(words("Hello, world. It's 3.5 degrees."), 5);
        assert_eq!(words(""), 0);
        // Unicode counts each Han character as a word.
        assert_eq!(words("你好世界"), 4);
    }

    #[test]
    fn says_one_word_in_the_singular() {
        assert_eq!(
            transcription_complete("Hello."),
            "Transcription complete, 1 word"
        );
        assert_eq!(
            transcription_complete("Hello world"),
            "Transcription complete, 2 words"
        );
        assert_eq!(
            transcription_complete(""),
            "Transcription complete, 0 words"
        );
    }

    #[test]
    fn says_every_result_the_indicator_shows() {
        let normal = |text: &str| (text.to_owned(), Urgency::Normal);
        // Paste Last, which delivers no new dictation.
        assert_eq!(
            feedback("error", "No recent transcriptions", None),
            [("Error: No recent transcriptions".to_owned(), Urgency::Error)]
        );
        assert_eq!(
            feedback("inserting", "Inserted", None),
            [normal("Inserted")]
        );
        assert_eq!(
            feedback("cancelled", "Cancelled", None),
            [normal("Cancelled")]
        );
        // A dictation says its words, and how they went out unless inserted.
        assert_eq!(
            feedback("inserting", "Inserted", Some("Hello world")),
            [normal("Transcription complete, 2 words")]
        );
        assert_eq!(
            feedback("copied", "Copied to clipboard", Some("Hello world")),
            [
                normal("Transcription complete, 2 words"),
                normal("Copied to clipboard")
            ]
        );
        assert_eq!(
            feedback(
                "error",
                "No speech detected\nThe recording was saved.",
                None
            ),
            [(
                "Error: No speech detected. The recording was saved.".to_owned(),
                Urgency::Error
            )]
        );
    }

    #[test]
    fn says_how_a_batch_ended() {
        assert_eq!(
            batch_complete(3, 3, 0),
            "Transcription complete: 3 of 3 files"
        );
        assert_eq!(
            batch_complete(1, 3, 2),
            "Transcription complete: 1 of 3 files, 2 failed"
        );
        assert_eq!(
            batch_complete(1, 1, 0),
            "Transcription complete: 1 of 1 file"
        );
        assert_eq!(
            batch_complete(0, 1, 1),
            "Transcription complete: 0 of 1 file, 1 failed"
        );
    }

    #[test]
    fn says_a_two_line_error_as_one() {
        assert_eq!(
            error("No speech detected\nThe recording was saved."),
            "Error: No speech detected. The recording was saved."
        );
    }
}
