//! Advanced, as on macOS: the Recording group, with when a local model is
//! unloaded, how short or quiet recordings are judged and what Esc does
//! while a dictation runs, and Support Diagnostics, with the error log, the
//! support report and, as on Windows, the diagnostic log.

use adw::prelude::*;
use tw_platform::i18n::tr;

use crate::diagnostics::log::RETENTION_CHOICES;
use crate::engine_setup::AutoUnload;
use crate::hotkeys::CancellationBehavior;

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
    /// "Auto-unload model", with the choices in the order of
    /// `AutoUnload::ALL`.
    pub auto_unload: adw::ComboRow,
    pub quiet_clips: adw::SwitchRow,
    pub cancellation: adw::ComboRow,
    pub error_log: gtk::Button,
    pub export_report: gtk::Button,
    pub keep_log: adw::SwitchRow,
    /// "Keep entries for", with the days of `RETENTION_CHOICES`.
    pub retention: adw::ComboRow,
    log_row: adw::ActionRow,
    pub export_log: gtk::Button,
    pub delete_log: gtk::Button,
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

        let error_log = super::button(&tr("Show"));
        let error_log_row = super::row(
            &tr("Error Log"),
            &tr("Errors TypeWhisper recorded, such as failed dictations."),
            "dialog-warning-symbolic",
        );
        error_log_row.add_suffix(&error_log);
        let export_report = super::button(&tr("Export…"));
        let report_row = super::row(
            &tr("Export Diagnostics"),
            &tr(
                "Creates a JSON support report with app, system, desktop, permission, plugin, settings and audio device diagnostics. It contains no API keys, dictated text or audio. Microphone names may contain personal names.",
            ),
            "document-save-symbolic",
        );
        report_row.add_suffix(&export_report);
        let keep_log = super::switch_row(
            &tr("Keep diagnostic log"),
            &tr(
                "Records dictation steps, timings, settings choices such as the engine, and error types on this device. It never contains dictated text, clipboard contents, window titles, file names or error messages, and it is never sent automatically. Turning the log off deletes it.",
            ),
            "text-x-generic-symbolic",
        );
        let days: Vec<String> = RETENTION_CHOICES.iter().map(|d| days_title(*d)).collect();
        let days: Vec<&str> = days.iter().map(String::as_str).collect();
        let retention = adw::ComboRow::builder()
            .title(tr("Keep entries for"))
            .subtitle(tr("Older entries are deleted automatically."))
            .model(&gtk::StringList::new(&days))
            .build();
        retention.add_prefix(&gtk::Image::from_icon_name(
            "preferences-system-time-symbolic",
        ));
        let export_log = super::button(&tr("Export…"));
        let delete_log = super::button(&tr("Delete"));
        let log_row = super::row(
            &tr("Diagnostic Log"),
            &tr("Export the log and attach it when you contact support."),
            "document-send-symbolic",
        );
        log_row.add_suffix(&export_log);
        log_row.add_suffix(&delete_log);
        let support = adw::PreferencesGroup::builder()
            .title(tr("Support Diagnostics"))
            .build();
        support.add(&error_log_row);
        support.add(&report_row);
        support.add(&keep_log);
        support.add(&retention);
        support.add(&log_row);

        let page = adw::PreferencesPage::new();
        page.add(&recording);
        page.add(&support);
        let page = Self {
            page,
            auto_unload,
            quiet_clips,
            cancellation,
            error_log,
            export_report,
            keep_log,
            retention,
            log_row,
            export_log,
            delete_log,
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

    /// Shows whether the diagnostic log is kept, and for how long; the
    /// retention and the log's buttons only while it is.
    pub fn show_diagnostic_log(&self, enabled: bool, retention_days: u32) {
        self.keep_log.set_active(enabled);
        let index = RETENTION_CHOICES
            .iter()
            .position(|d| *d == retention_days)
            .unwrap_or_default();
        self.retention.set_selected(index as u32);
        self.retention.set_visible(enabled);
        self.log_row.set_visible(enabled);
    }

    /// The retention the user picked, in days.
    pub fn retention_days(&self) -> u32 {
        RETENTION_CHOICES
            .get(self.retention.selected() as usize)
            .copied()
            .unwrap_or(crate::diagnostics::log::DEFAULT_RETENTION_DAYS)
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

fn days_title(days: u32) -> String {
    match days {
        1 => tr("1 day"),
        3 => tr("3 days"),
        7 => tr("7 days"),
        14 => tr("14 days"),
        _ => tr("30 days"),
    }
}
