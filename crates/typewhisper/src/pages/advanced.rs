//! Advanced. For now only its Recording group, with what Esc does while a
//! dictation runs, as on macOS.

use adw::prelude::*;
use tw_platform::i18n::tr;

use crate::hotkeys::CancellationBehavior;

pub struct AdvancedPage {
    pub page: adw::PreferencesPage,
    pub cancellation: adw::ComboRow,
}

impl AdvancedPage {
    pub fn new() -> Self {
        let titles: Vec<String> = CancellationBehavior::ALL
            .iter()
            .map(|b| b.title())
            .collect();
        let titles: Vec<&str> = titles.iter().map(String::as_str).collect();
        let cancellation = adw::ComboRow::builder()
            .title(tr("Cancellation behavior"))
            .model(&gtk::StringList::new(&titles))
            .build();
        let recording = adw::PreferencesGroup::builder()
            .title(tr("Recording"))
            .build();
        recording.add(&cancellation);
        let page = adw::PreferencesPage::new();
        page.add(&recording);
        let page = Self { page, cancellation };
        page.show_escape(true);
        page
    }

    pub fn show_behavior(&self, behavior: CancellationBehavior) {
        let index = CancellationBehavior::ALL
            .iter()
            .position(|b| *b == behavior)
            .unwrap_or_default();
        self.cancellation.set_selected(index as u32);
    }

    /// The behavior the user picked.
    pub fn behavior(&self) -> CancellationBehavior {
        CancellationBehavior::ALL
            .get(self.cancellation.selected() as usize)
            .copied()
            .unwrap_or_default()
    }

    /// Explains the choices and, where the desktop gives the app no Esc,
    /// says so first.
    pub fn show_escape(&self, available: bool) {
        let choices = tr(
            "Double: press Esc twice to cancel. Single: press Esc once. Both show a cancellation banner for 1.5 seconds. Instant: press Esc once without a banner. Disabled: Esc never cancels and passes through to the app. Applies to recording and processing.",
        );
        self.cancellation.set_subtitle(&if available {
            choices
        } else {
            format!(
                "{} {choices}",
                tr("Esc needs the TypeWhisper extension for GNOME Shell. Without it, the Cancel hotkey still cancels.")
            )
        });
    }
}
