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

/// How urgent an announcement is. Errors are said in full; anything else
/// gives way to the next announcement, so that a newer state replaces an
/// older one instead of queueing behind it.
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
    tr_with(
        "Transcription complete, {count} words",
        &[("count", &words(text).to_string())],
    )
}

pub fn error(reason: &str) -> String {
    tr_with("Error: {reason}", &[("reason", &one_line(reason))])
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
    fn says_a_two_line_error_as_one() {
        assert_eq!(
            error("No speech detected\nThe recording was saved."),
            "Error: No speech detected. The recording was saved."
        );
    }
}
