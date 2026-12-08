//! Announcements for screen readers, as on macOS: a dictation's start and
//! stop, its result and its errors, said while the user works in another app.
//!
//! GTK hands an announcement to the screen reader through a window: the
//! indicator while it shows, on desktops with a layer shell such as KDE
//! Plasma, else a window of the app on screen, such as the settings window
//! or a review window. A closed settings window still says it through a
//! widget inside, see `SettingsWindow::speaker`; before it first shows, as
//! after a start with `--background`, nothing is said. GNOME has no layer
//! shell; its indicator belongs to the Shell extension, not to this app.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gtk::glib::translate::{FromGlibPtrFull, ToGlibPtr};
use gtk::prelude::*;
use tw_platform::i18n::{tr, tr_plural, tr_with};
use unicode_segmentation::UnicodeSegmentation;

/// A message repeated within this time is said once, as on macOS: some
/// paths report the same failure twice in a row.
const DUPLICATE_WINDOW: Duration = Duration::from_secs(1);

/// Announcements that a widget other than a window says within this time
/// go out as one. Orca 49 ignores such an announcement that comes within
/// 0.1 s of the last, so the end of a batch on File Transcription was lost
/// right after the error of its last file when the closed settings window
/// said them. Spacing them out did not help: a busy Orca took both in at
/// once.
pub const BURST: Duration = Duration::from_millis(150);

/// How urgent an announcement is, as on macOS: errors are urgent. GTK hands
/// it on as AT-SPI's politeness, assertive or polite. Orca 51 says each
/// announcement after what it is saying, whatever its priority; Orca 49
/// takes an urgent one before a polite one that came first.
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

/// Says `message` through `widget`, unless no screen reader can hear it.
/// Without an accessibility bus, GTK gives each widget a test context
/// that cannot announce, and GTK 4.22 calls it anyway and crashes; with
/// `GTK_A11Y=none` the widget has no context at all. All of the app's
/// announcements go through here.
pub fn say(
    widget: &impl IsA<gtk::Widget>,
    message: &str,
    priority: gtk::AccessibleAnnouncementPriority,
) {
    if can_say(widget.upcast_ref()) {
        widget
            .upcast_ref::<gtk::Widget>()
            .announce(message, priority);
    }
}

/// `widget` has a context that reaches a screen reader. GTK names its test
/// context `GtkTestATContext`; its type is private, so only the name tells.
fn can_say(widget: &gtk::Widget) -> bool {
    let accessible: &gtk::Accessible = widget.upcast_ref();
    // SAFETY: `gtk_accessible_get_at_context` takes a valid accessible and
    // returns a new reference or NULL, which `Option` takes in.
    // `AccessibleExt::at_context` cannot, it expects one.
    let context: Option<gtk::ATContext> = unsafe {
        FromGlibPtrFull::from_glib_full(gtk::ffi::gtk_accessible_get_at_context(
            accessible.to_glib_none().0,
        ))
    };
    context.is_some_and(|context| context.type_().name() != "GtkTestATContext")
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

/// The announcements of a widget other than a window, collected for
/// [`BURST`] and said as one.
#[derive(Clone, Default)]
pub struct Burst(Rc<RefCell<Vec<(String, Urgency)>>>);

impl Burst {
    /// Adds `message`, and tells whether it begins the burst, which is then
    /// to be taken after [`BURST`].
    pub fn add(&self, message: String, urgency: Urgency) -> bool {
        let mut messages = self.0.borrow_mut();
        messages.push((message, urgency));
        messages.len() == 1
    }

    /// The burst as one announcement, each message a sentence of its own,
    /// urgent if one of them is; the burst is empty again.
    pub fn take(&self) -> Option<(String, Urgency)> {
        let messages = std::mem::take(&mut *self.0.borrow_mut());
        (!messages.is_empty()).then(|| joined(&messages))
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
    let count = words(text);
    tr_plural(
        "Transcription complete, {count} word",
        "Transcription complete, {count} words",
        count,
        &[("count", &count.to_string())],
    )
}

pub fn error(reason: &str) -> String {
    tr_with("Error: {reason}", &[("reason", &one_line(reason))])
}

/// What a screen reader hears for a result the indicator shows in `state`
/// with `text`, as on macOS: an error as urgent, anything else as it is
/// shown. `transcript` is the text a dictation delivered; its word count is
/// said first, also before an error such as a paste that was blocked, and in
/// place of "Inserted", which it already tells. Both go out as one
/// announcement: Orca 49 says an urgent one first, and drops the second of
/// two from a widget, see [`BURST`].
pub fn feedback(state: &str, text: &str, transcript: Option<&str>) -> (String, Urgency) {
    let shown = if state == "error" {
        (error(text), Urgency::Error)
    } else {
        (one_line(text), Urgency::Normal)
    };
    let Some(transcript) = transcript else {
        return shown;
    };
    let complete = (transcription_complete(transcript), Urgency::Normal);
    if state == "inserting" {
        complete
    } else {
        joined(&[complete, shown])
    }
}

/// `messages` as one announcement, each a sentence of its own, urgent if
/// one of them is.
fn joined(messages: &[(String, Urgency)]) -> (String, Urgency) {
    let urgency = messages
        .iter()
        .map(|(_, urgency)| *urgency)
        .find(|urgency| *urgency == Urgency::Error)
        .unwrap_or(Urgency::Normal);
    let lines: Vec<&str> = messages.iter().map(|(text, _)| text.as_str()).collect();
    (one_line(&lines.join("\n")), urgency)
}

/// What a batch on File Transcription says when it went through every
/// file, as on macOS: how many of the `total` files are `done`, and how
/// many `failed`.
pub fn batch_complete(done: usize, total: usize, failed: usize) -> String {
    let complete = tr_plural(
        "Transcription complete: {done} of {total} file",
        "Transcription complete: {done} of {total} files",
        total,
        &[("done", &done.to_string()), ("total", &total.to_string())],
    );
    if failed == 0 {
        return complete;
    }
    let failed = tr_plural(
        "{failed} failed",
        "{failed} failed",
        failed,
        &[("failed", &failed.to_string())],
    );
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
    fn says_messages_that_come_together_as_one() {
        let burst = Burst::default();
        assert_eq!(burst.take(), None);
        assert!(burst.add("Transcription complete, 17 words".into(), Urgency::Normal));
        assert!(!burst.add(
            "Error: Not inserted. Copy the text from the review window.".into(),
            Urgency::Error
        ));
        assert_eq!(
            burst.take(),
            Some((
                "Transcription complete, 17 words. Error: Not inserted. Copy the text from the review window."
                    .to_owned(),
                Urgency::Error
            ))
        );
        // The next message begins a new burst.
        assert!(burst.add("Recording started".into(), Urgency::Normal));
        assert_eq!(
            burst.take(),
            Some(("Recording started".to_owned(), Urgency::Normal))
        );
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
            ("Error: No recent transcriptions".to_owned(), Urgency::Error)
        );
        assert_eq!(feedback("inserting", "Inserted", None), normal("Inserted"));
        assert_eq!(
            feedback("cancelled", "Cancelled", None),
            normal("Cancelled")
        );
        // A dictation says its words, and how they went out unless inserted.
        assert_eq!(
            feedback("inserting", "Inserted", Some("Hello world")),
            normal("Transcription complete, 2 words")
        );
        assert_eq!(
            feedback("copied", "Copied to clipboard", Some("Hello world")),
            normal("Transcription complete, 2 words. Copied to clipboard")
        );
        assert_eq!(
            feedback(
                "error",
                "No speech detected\nThe recording was saved.",
                None
            ),
            (
                "Error: No speech detected. The recording was saved.".to_owned(),
                Urgency::Error
            )
        );
        // A paste that was blocked: the words first, then where they are.
        assert_eq!(
            feedback(
                "error",
                "Not inserted. Copy the text from the review window.",
                Some("Hello world")
            ),
            (
                "Transcription complete, 2 words. Error: Not inserted. Copy the text from the review window."
                    .to_owned(),
                Urgency::Error
            )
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
