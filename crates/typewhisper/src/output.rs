//! What happens with a dictation's text once it is transcribed, as on
//! Windows: it is pasted into the focused field, put on the clipboard, or shown
//! in a window for review. Pasting can be limited to the field that had the
//! focus when the recording began.
//!
//! Windows gives the focus back to that field before it pastes. Wayland lets no
//! app move the focus to another, so here the text is pasted only while the
//! field still has the focus, and opens for review otherwise. The check runs
//! before the paste and again right before the paste keys, since the desktop
//! may ask for permission in between.

use tw_platform::accessibility::FieldId;
use tw_platform::i18n::{n_, tr};
use tw_platform::settings::{self, Settings};

use crate::shell_bridge::FocusedApp;

/// The choice of "After recording".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Insert,
    Copy,
    Review,
}

impl Mode {
    /// In the order the page lists them.
    pub const ALL: [Mode; 3] = [Mode::Insert, Mode::Copy, Mode::Review];

    pub fn title(self) -> String {
        tr(match self {
            Mode::Insert => n_("Insert directly"),
            Mode::Copy => n_("Copy to clipboard"),
            Mode::Review => n_("Review first"),
        })
    }

    pub fn description(self) -> String {
        tr(match self {
            Mode::Insert => n_("Paste the finished text into the original app."),
            Mode::Copy => n_(
                "Copy the finished text to the clipboard. Paste it yourself with Ctrl+V. No review window.",
            ),
            Mode::Review => n_("Open the result for review and copying. No automatic paste."),
        })
    }
}

/// The output settings, as the three values Windows stores.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Preferences {
    pub auto_paste: bool,
    pub copy_instead_of_review: bool,
    pub lock_paste_to_focused_field: bool,
}

impl Default for Preferences {
    /// As on Windows: insert directly, wherever the focus is.
    fn default() -> Self {
        Self {
            auto_paste: true,
            copy_instead_of_review: false,
            lock_paste_to_focused_field: false,
        }
    }
}

impl Preferences {
    pub fn load(stored: &Settings) -> Self {
        let defaults = Self::default();
        Self {
            auto_paste: stored.bool(settings::AUTO_PASTE, defaults.auto_paste),
            copy_instead_of_review: stored.bool(
                settings::COPY_INSTEAD_OF_REVIEW,
                defaults.copy_instead_of_review,
            ),
            lock_paste_to_focused_field: stored.bool(
                settings::LOCK_PASTE_TO_FOCUSED_FIELD,
                defaults.lock_paste_to_focused_field,
            ),
        }
    }

    pub fn mode(self) -> Mode {
        match (self.auto_paste, self.copy_instead_of_review) {
            (true, _) => Mode::Insert,
            (false, true) => Mode::Copy,
            (false, false) => Mode::Review,
        }
    }

    /// Saves `mode` in both of its keys at once, as Windows does.
    pub fn save_mode(stored: &mut Settings, mode: Mode) -> std::io::Result<()> {
        stored.set_bools(&[
            (settings::AUTO_PASTE, mode == Mode::Insert),
            (settings::COPY_INSTEAD_OF_REVIEW, mode == Mode::Copy),
        ])
    }

    /// The settings a dictation goes by: those from when its recording began,
    /// restricted by changes since, as on Windows. Turning pasting or copying
    /// off, or the lock on, applies at once; the opposite waits for the next
    /// recording, so a change never lets a dictation paste where it would not
    /// have before.
    pub fn restricted_by(self, current: Self) -> Self {
        Self {
            auto_paste: self.auto_paste && current.auto_paste,
            copy_instead_of_review: self.copy_instead_of_review && current.copy_instead_of_review,
            lock_paste_to_focused_field: self.lock_paste_to_focused_field
                || current.lock_paste_to_focused_field,
        }
    }

    /// What happens with the text, apart from the lock's check at the paste.
    pub fn delivery(self) -> Delivery {
        match self.mode() {
            Mode::Insert => Delivery::Insert {
                locked: self.lock_paste_to_focused_field,
            },
            Mode::Copy => Delivery::Copy,
            Mode::Review => Delivery::Review,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delivery {
    /// Pasted into the focused field. A `locked` paste goes ahead only where
    /// [`may_paste`] allows it.
    Insert {
        locked: bool,
    },
    /// Put on the clipboard; a window shows it for review if that fails.
    Copy,
    Review,
}

/// Where the text was meant to go when the recording began, or would go now:
/// the focused field as AT-SPI shows it and the active window by the ID the
/// GNOME Shell extension or KWin reports. Either may be unknown.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Target {
    pub field: Option<FieldId>,
    pub window: Option<String>,
}

impl Target {
    /// App ID and title do not tell apart two windows of one app with the same
    /// title, so a report without a window ID leaves the window unknown.
    pub fn new(field: Option<FieldId>, window: FocusedApp) -> Self {
        Self {
            field,
            window: window.window_id,
        }
    }

    /// The target from one look at the focus: the window reported `before`
    /// and `after` AT-SPI was asked for the `field`. When the report changed
    /// meanwhile, the field may lie in either window, so the whole target
    /// counts as unknown. A field from another window must not stand in for
    /// the one the recording began in.
    pub fn observed(field: Option<FieldId>, before: FocusedApp, after: &FocusedApp) -> Self {
        if before.window_id != after.window_id {
            return Self::default();
        }
        Self::new(field, before)
    }
}

/// Whether a locked paste may go where the focus is now. The field the
/// recording began in must still have the focus. An app that showed no field
/// over AT-SPI is held to its window instead, as on Windows. With neither
/// known, nothing is pasted, since the text could land anywhere.
pub fn may_paste(original: &Target, now: &Target) -> bool {
    if let Some(field) = &original.field {
        return now.field.as_ref() == Some(field);
    }
    match (&original.window, &now.window) {
        (Some(before), Some(current)) => before == current,
        _ => false,
    }
}

/// Why a dictation opens for review, which its window says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReviewReason {
    /// "Review first" is chosen, or the copy instead of it failed.
    AutomaticPasteOff,
    /// The lock kept the text from going where the focus is now.
    PasteBlocked,
    /// A recording from Recovery was transcribed again.
    Recovered,
}

impl ReviewReason {
    pub fn title(self) -> String {
        match self {
            ReviewReason::AutomaticPasteOff => tr("Your dictation"),
            ReviewReason::PasteBlocked => tr("Text could not be inserted"),
            ReviewReason::Recovered => tr("Recovered dictation"),
        }
    }

    pub fn message(self) -> String {
        match self {
            ReviewReason::AutomaticPasteOff => tr(
                "Automatic insertion is off. Copy the text, then paste it into the field you want to use.",
            ),
            ReviewReason::PasteBlocked => tr(
                "TypeWhisper could not complete automatic insertion. Copy the text, check the intended field, and paste any missing text there.",
            ),
            ReviewReason::Recovered => tr(
                "Transcribed from a recovery recording. Copy the text, then paste it into the field you want to use.",
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What happens with a result, put together the way the app does it.
    #[derive(Debug, PartialEq)]
    enum Outcome {
        Inserted,
        Copied,
        Review(ReviewReason),
    }

    fn outcome(preferences: Preferences, original: &Target, now: &Target) -> Outcome {
        match preferences.delivery() {
            Delivery::Insert { locked } if locked && !may_paste(original, now) => {
                Outcome::Review(ReviewReason::PasteBlocked)
            }
            Delivery::Insert { .. } => Outcome::Inserted,
            Delivery::Copy => Outcome::Copied,
            Delivery::Review => Outcome::Review(ReviewReason::AutomaticPasteOff),
        }
    }

    fn preferences(mode: Mode, locked: bool) -> Preferences {
        Preferences {
            auto_paste: mode == Mode::Insert,
            copy_instead_of_review: mode == Mode::Copy,
            lock_paste_to_focused_field: locked,
        }
    }

    fn field(path: &str) -> Option<FieldId> {
        Some(FieldId {
            bus_name: ":1.42".to_owned(),
            path: path.to_owned(),
        })
    }

    /// A window of an app that shows "Notes" in every title bar.
    fn window(window_id: &str) -> FocusedApp {
        FocusedApp {
            app_id: "org.example.Notes".to_owned(),
            title: "Notes".to_owned(),
            window_id: Some(window_id.to_owned()),
        }
    }

    #[test]
    fn defaults_are_those_of_windows() {
        let defaults = Preferences::default();
        assert_eq!(defaults.mode(), Mode::Insert);
        assert!(!defaults.lock_paste_to_focused_field);
    }

    #[test]
    fn each_mode_does_its_own_thing_wherever_the_focus_is() {
        let original = Target::new(field("/a"), window("1"));
        let same = original.clone();
        let other = Target::new(field("/b"), window("2"));
        let unknown = Target::default();
        for now in [&same, &other, &unknown] {
            for locked in [false, true] {
                assert_eq!(
                    outcome(preferences(Mode::Copy, locked), &original, now),
                    Outcome::Copied
                );
                assert_eq!(
                    outcome(preferences(Mode::Review, locked), &original, now),
                    Outcome::Review(ReviewReason::AutomaticPasteOff)
                );
            }
            assert_eq!(
                outcome(preferences(Mode::Insert, false), &Target::default(), now),
                Outcome::Inserted
            );
        }
    }

    #[test]
    fn a_locked_paste_needs_the_same_field() {
        let locked = preferences(Mode::Insert, true);
        let original = Target::new(field("/a"), window("1"));
        assert_eq!(
            outcome(locked, &original, &original.clone()),
            Outcome::Inserted
        );
        // Another field in the same window counts as elsewhere.
        let other_field = Target::new(field("/b"), window("1"));
        assert_eq!(
            outcome(locked, &original, &other_field),
            Outcome::Review(ReviewReason::PasteBlocked)
        );
        // A field that no longer shows may have lost the focus.
        let no_field = Target::new(None, window("1"));
        assert_eq!(
            outcome(locked, &original, &no_field),
            Outcome::Review(ReviewReason::PasteBlocked)
        );
        assert_eq!(
            outcome(locked, &original, &Target::default()),
            Outcome::Review(ReviewReason::PasteBlocked)
        );
    }

    #[test]
    fn a_locked_paste_without_a_field_needs_the_same_window() {
        let locked = preferences(Mode::Insert, true);
        let original = Target::new(None, window("1"));
        assert_eq!(
            outcome(locked, &original, &original.clone()),
            Outcome::Inserted
        );
        // The app may show its field only once asked again.
        let field_now = Target::new(field("/a"), window("1"));
        assert_eq!(outcome(locked, &original, &field_now), Outcome::Inserted);
        // Another window of the same app, with the same title.
        let twin = Target::new(None, window("2"));
        assert_eq!(
            outcome(locked, &original, &twin),
            Outcome::Review(ReviewReason::PasteBlocked)
        );
        // The title may change while the window stays the same.
        let retitled = Target::new(
            None,
            FocusedApp {
                title: "Other notes".to_owned(),
                ..window("1")
            },
        );
        assert_eq!(outcome(locked, &original, &retitled), Outcome::Inserted);
        assert_eq!(
            outcome(locked, &original, &Target::default()),
            Outcome::Review(ReviewReason::PasteBlocked)
        );
    }

    #[test]
    fn a_focus_that_moved_during_the_look_is_unknown() {
        let steady = Target::observed(field("/a"), window("1"), &window("1"));
        assert_eq!(steady, Target::new(field("/a"), window("1")));
        // The title may change without the window changing.
        let retitled = FocusedApp {
            title: "Other notes".to_owned(),
            ..window("1")
        };
        assert_eq!(
            Target::observed(field("/a"), window("1"), &retitled),
            steady
        );
        assert_eq!(
            Target::observed(field("/b"), window("1"), &window("2")),
            Target::default()
        );
        // Without window IDs there is nothing to compare, and the field stands.
        let unreported = FocusedApp::default();
        assert_eq!(
            Target::observed(field("/a"), unreported.clone(), &unreported),
            Target::new(field("/a"), FocusedApp::default())
        );
    }

    #[test]
    fn a_window_reported_without_an_id_is_unknown() {
        let locked = preferences(Mode::Insert, true);
        // An older extension reports only the app ID and the title.
        let report = FocusedApp {
            window_id: None,
            ..window("1")
        };
        let original = Target::new(None, report.clone());
        assert_eq!(original, Target::default());
        assert_eq!(
            outcome(locked, &original, &Target::new(None, report)),
            Outcome::Review(ReviewReason::PasteBlocked)
        );
    }

    #[test]
    fn a_locked_paste_with_nothing_known_opens_for_review() {
        let locked = preferences(Mode::Insert, true);
        let nothing = Target::new(None, FocusedApp::default());
        assert_eq!(nothing, Target::default());
        let now = Target::new(field("/a"), window("1"));
        assert_eq!(
            outcome(locked, &nothing, &now),
            Outcome::Review(ReviewReason::PasteBlocked)
        );
    }

    #[test]
    fn changes_during_a_recording_only_restrict() {
        let insert = preferences(Mode::Insert, false);
        let copy = preferences(Mode::Copy, false);
        let review = preferences(Mode::Review, false);
        assert_eq!(insert.restricted_by(review).mode(), Mode::Review);
        assert_eq!(insert.restricted_by(copy).mode(), Mode::Review);
        assert_eq!(review.restricted_by(insert).mode(), Mode::Review);
        assert_eq!(copy.restricted_by(review).mode(), Mode::Review);
        assert_eq!(copy.restricted_by(copy).mode(), Mode::Copy);
        let locked = preferences(Mode::Insert, true);
        assert!(insert.restricted_by(locked).lock_paste_to_focused_field);
        assert!(locked.restricted_by(insert).lock_paste_to_focused_field);
    }

    #[test]
    fn saves_and_loads_the_windows_keys() {
        let dir = std::env::temp_dir().join(format!("tw-output-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        std::fs::write(&path, r#"{"someMacKey": 3}"#).unwrap();

        let mut stored = Settings::load_from(path.clone());
        assert_eq!(Preferences::load(&stored), Preferences::default());
        for mode in Mode::ALL {
            Preferences::save_mode(&mut stored, mode).unwrap();
            let again = Settings::load_from(path.clone());
            assert_eq!(Preferences::load(&again).mode(), mode);
        }
        stored
            .set_bool(settings::LOCK_PASTE_TO_FOCUSED_FIELD, true)
            .unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        let values: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(values["autoPaste"], false);
        assert_eq!(values["copyInsteadOfReview"], false);
        assert_eq!(values["lockPasteToFocusedField"], true);
        assert_eq!(values["someMacKey"], 3);
        let _ = std::fs::remove_dir_all(dir);
    }
}
