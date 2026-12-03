//! Advanced, as on macOS: Managed Settings while an administrator manages
//! any, then the Recording group: when a local model is unloaded, how short
//! or quiet recordings are judged, and what Esc does while a dictation runs;
//! and clearing the usage statistics.

use std::cell::RefCell;

use adw::prelude::*;
use tw_platform::i18n::tr;

use crate::engine_setup::AutoUnload;
use crate::hotkeys::CancellationBehavior;
use crate::managed::Row;

/// Why Esc cannot cancel, if it cannot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EscapeNote {
    None,
    /// GNOME without the TypeWhisper extension.
    NeedsExtension,
    /// The desktop bound Esc without a key.
    NoKey,
    /// Another global shortcut of KDE Plasma has Esc.
    Taken,
}

pub struct AdvancedPage {
    pub page: adw::PreferencesPage,
    pub managed: ManagedGroup,
    /// "Auto-unload model", with the choices in the order of
    /// `AutoUnload::ALL`.
    pub auto_unload: adw::ComboRow,
    pub quiet_clips: adw::SwitchRow,
    pub cancellation: adw::ComboRow,
    /// "Clear Usage Statistics", which asks first.
    pub clear_statistics: adw::ButtonRow,
}

impl AdvancedPage {
    pub fn new() -> Self {
        let titles: Vec<String> = AutoUnload::ALL.iter().map(|a| a.title()).collect();
        let titles: Vec<&str> = titles.iter().map(String::as_str).collect();
        let auto_unload = adw::ComboRow::builder()
            .title(tr("Auto-unload model"))
            .subtitle(tr(
                "Automatically unloads local models from memory after inactivity. It reloads when needed. Does not affect cloud engines.",
            ))
            .model(&gtk::StringList::new(&titles))
            .build();
        // The explanation beside it would cut "Immediate" short.
        super::show_whole_choices(&auto_unload);
        let quiet_clips = adw::SwitchRow::builder()
            .title(tr("Transcribe short / quiet clips more aggressively"))
            .subtitle(tr(
                "Still discards accidental ultra-short taps, but keeps more very short or quiet recordings instead of classifying them as no speech.",
            ))
            .build();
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
        recording.add(&auto_unload);
        recording.add(&quiet_clips);
        recording.add(&cancellation);
        let managed = ManagedGroup::new();
        let clear_statistics = adw::ButtonRow::builder()
            .title(tr("Clear Usage Statistics"))
            .build();
        clear_statistics.add_css_class("destructive-action");
        let statistics = adw::PreferencesGroup::builder()
            .title(tr("Usage Statistics"))
            .build();
        statistics.add(&clear_statistics);
        let page = adw::PreferencesPage::new();
        page.add(&managed.group);
        page.add(&recording);
        page.add(&statistics);
        let page = Self {
            page,
            managed,
            auto_unload,
            quiet_clips,
            cancellation,
            clear_statistics,
        };
        page.show_escape(EscapeNote::None);
        page
    }

    pub fn show_auto_unload(&self, choice: AutoUnload) {
        let index = AutoUnload::ALL
            .iter()
            .position(|a| *a == choice)
            .unwrap_or_default();
        self.auto_unload.set_selected(index as u32);
    }

    /// The time the user picked.
    pub fn auto_unload_choice(&self) -> AutoUnload {
        AutoUnload::ALL
            .get(self.auto_unload.selected() as usize)
            .copied()
            .unwrap_or(AutoUnload::DEFAULT)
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

    /// Explains the choices and, where Esc cannot cancel, says why first.
    pub fn show_escape(&self, note: EscapeNote) {
        let choices = tr(
            "Double: press Esc twice to cancel. Single: press Esc once. Both show a cancellation banner for 1.5 seconds. Instant: press Esc once without a banner. Disabled: Esc never cancels and passes through to the app. Applies to recording and processing.",
        );
        let note = match note {
            EscapeNote::None => {
                self.cancellation.set_subtitle(&choices);
                return;
            }
            EscapeNote::NeedsExtension => tr(
                "Esc needs the TypeWhisper extension for GNOME Shell. Without it, the Cancel hotkey still cancels.",
            ),
            EscapeNote::NoKey => tr(
                "The desktop gave cancelling with Esc no key. Assign one in its keyboard settings; the Cancel hotkey still cancels.",
            ),
            EscapeNote::Taken => tr(
                "Another shortcut in the desktop's keyboard settings uses Esc. Free Esc there to cancel with it; the Cancel hotkey still cancels.",
            ),
        };
        self.cancellation.set_subtitle(&format!("{note} {choices}"));
    }
}

/// Managed Settings: the values an administrator set, what is wrong with
/// them, and when they were read. Read-only, as on macOS.
pub struct ManagedGroup {
    group: adw::PreferencesGroup,
    /// The rows of the values and problems shown now.
    rows: RefCell<Vec<adw::ActionRow>>,
    checked: adw::ActionRow,
    pub refresh: gtk::Button,
}

impl ManagedGroup {
    fn new() -> Self {
        let group = adw::PreferencesGroup::builder()
            .title(tr("Managed Settings"))
            .visible(false)
            .build();
        let refresh = gtk::Button::builder()
            .label(tr("Refresh"))
            .valign(gtk::Align::Center)
            .build();
        let checked = adw::ActionRow::builder()
            .subtitle(tr(
                "TypeWhisper checks again every 30 seconds and when it becomes active.",
            ))
            .use_markup(false)
            .build();
        checked.add_suffix(&refresh);
        group.add(&checked);
        Self {
            group,
            rows: RefCell::default(),
            checked,
            refresh,
        }
    }

    /// Shows the values with their scope, each in a row that a screen
    /// reader reads as one line, such as "AllowCloudTranscription, Enforced ·
    /// Off", then each problem in a row of its own.
    pub fn show(
        &self,
        visible: bool,
        summary: &str,
        rows: &[Row],
        problems: &[String],
        checked: Option<&str>,
    ) {
        self.group.set_visible(visible);
        self.group.set_description(Some(summary));
        for row in self.rows.take() {
            self.group.remove(&row);
        }
        self.group.remove(&self.checked);
        let mut shown = Vec::new();
        for row in rows {
            let line = adw::ActionRow::builder()
                .title(row.name)
                .subtitle(format!("{} · {}", row.scope, row.value))
                .use_markup(false)
                .subtitle_selectable(true)
                .build();
            if row.invalid {
                line.add_css_class("tw-failed");
            }
            shown.push(line);
        }
        for problem in problems {
            let line = adw::ActionRow::builder()
                .title(problem.as_str())
                .title_lines(0)
                .title_selectable(true)
                .use_markup(false)
                .build();
            line.add_prefix(&gtk::Image::from_icon_name("dialog-warning-symbolic"));
            shown.push(line);
        }
        for line in &shown {
            self.group.add(line);
        }
        self.checked.set_title(checked.unwrap_or_default());
        self.group.add(&self.checked);
        *self.rows.borrow_mut() = shown;
    }
}
