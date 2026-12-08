//! Advanced, as on macOS: Managed Settings while an administrator manages
//! any; Support Diagnostics, with the error log, the support report and, as
//! on Windows, the diagnostic log; the Recording group: when a local model
//! is unloaded, how short or quiet recordings are judged, what Esc does
//! while a dictation runs, and below how many words a dictation skips the
//! language model of its workflow; then Spoken Punctuation and clearing the
//! usage statistics; the local API server; and the command line tool.

use std::cell::RefCell;

use adw::prelude::*;
use tw_platform::i18n::{tr, tr_with};

use crate::diagnostics::log::RETENTION_CHOICES;
use crate::engine_setup::AutoUnload;
use crate::hotkeys::CancellationBehavior;
use crate::managed::Row;
use crate::postprocessing::punctuation::Scenario;
use crate::postprocessing::punctuation::profiles::{Strategy, Verification};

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

/// What Spoken Punctuation lacks to offer a strategy, as on macOS.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PunctuationMissing {
    /// A single spoken language: the engine detects it, or picks among
    /// several.
    Language,
    Engine,
    /// A profile, while the engine is not running.
    Profile,
}

/// What Spoken Punctuation shows for the engine, model and language in use.
pub struct PunctuationView<'a> {
    /// Such as "Whisper • Base • German".
    pub summary: &'a str,
    pub strategy: Strategy,
    pub verification: Verification,
}

pub struct AdvancedPage {
    pub page: adw::PreferencesPage,
    pub managed: ManagedGroup,
    /// "Auto-unload model", with the choices in the order of
    /// `AutoUnload::ALL`.
    pub auto_unload: adw::ComboRow,
    pub quiet_clips: adw::SwitchRow,
    pub cancellation: adw::ComboRow,
    /// "Skip AI post-processing": the words below which a dictation skips a
    /// workflow's language model, 0 to 50.
    pub short_dictation: adw::SpinRow,
    pub error_log: gtk::Button,
    pub export_report: gtk::Button,
    pub keep_log: adw::SwitchRow,
    /// "Keep entries for", with the days of `RETENTION_CHOICES`.
    pub retention: adw::ComboRow,
    log_row: adw::ActionRow,
    pub export_log: gtk::Button,
    pub delete_log: gtk::Button,
    /// Backup & Restore and Your Data, as on macOS.
    pub export_settings: gtk::Button,
    pub import_settings: gtk::Button,
    pub export_all_data: gtk::Button,
    /// "Delete All Data…", which asks first.
    pub delete_all_data: adw::ButtonRow,
    punctuation: adw::PreferencesGroup,
    /// "Strategy", with the choices in the order of `Strategy::ALL`.
    pub punctuation_strategy: adw::ComboRow,
    punctuation_status: adw::ActionRow,
    /// Opens the phrases to test the engine with.
    pub punctuation_test: gtk::Button,
    /// "Clear Usage Statistics", which asks first.
    pub clear_statistics: adw::ButtonRow,
    pub api_enabled: adw::SwitchRow,
    pub api_token_required: adw::SwitchRow,
    /// Warns while the server runs without a token.
    api_open: adw::ActionRow,
    /// Whether the server runs, and on which port, or why it does not.
    api_status: adw::ActionRow,
    pub copy_token: gtk::Button,
    cli: adw::PreferencesGroup,
    examples: adw::PreferencesGroup,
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
        let short_dictation =
            adw::SpinRow::with_range(0.0, f64::from(tw_workflows::SHORT_DICTATION_MAX_WORDS), 1.0);
        short_dictation.set_title(&tr("Skip AI post-processing"));
        short_dictation.set_subtitle(&tr(
            "Dictations with fewer words than this skip the language model of the matching workflow and are processed as usual without AI. 0 turns this off.",
        ));
        recording.add(&auto_unload);
        recording.add(&quiet_clips);
        recording.add(&cancellation);
        recording.add(&short_dictation);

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

        let export_settings = super::button(&tr("Export…"));
        let export_settings_row = super::row(
            &tr("Export Settings"),
            &tr(
                "Saves workflows, dictionary, snippets, installed plugins, history (text only, no saved audio) and preferences to one file, which you can import here, on another computer or on a Mac.",
            ),
            "document-save-symbolic",
        );
        export_settings_row.add_suffix(&export_settings);
        let import_settings = super::button(&tr("Import…"));
        let import_settings_row = super::row(
            &tr("Import Settings"),
            &tr(
                "Restores a backup made here, on another computer or on a Mac. You choose what to restore first.",
            ),
            "document-open-symbolic",
        );
        import_settings_row.add_suffix(&import_settings);
        // The group's title is markup.
        let backup = adw::PreferencesGroup::builder()
            .title(gtk::glib::markup_escape_text(&tr("Backup & Restore")))
            .description(tr(
                "API keys, the license, Launch at Login, the selected engine and model, and settings only this app has are not included.",
            ))
            .build();
        backup.add(&export_settings_row);
        backup.add(&import_settings_row);

        let export_all_data = super::button(&tr("Export…"));
        let export_all_row = super::row(
            &tr("Export All Data"),
            &tr(
                "A ZIP archive with everything TypeWhisper stores on this computer: history with saved audio, dictionary, snippets, workflows, plugin data, logs, all settings and an importable settings backup. API keys, license keys, models and installed plugins are not included.",
            ),
            "package-x-generic-symbolic",
        );
        export_all_row.add_suffix(&export_all_data);
        let delete_all_data = adw::ButtonRow::builder()
            .title(tr("Delete All Data…"))
            .use_markup(false)
            .build();
        delete_all_data.add_css_class("destructive-action");
        let your_data = adw::PreferencesGroup::builder()
            .title(tr("Your Data"))
            .build();
        your_data.add(&export_all_row);
        your_data.add(&delete_all_data);

        let titles: Vec<String> = Strategy::ALL.iter().map(|s| strategy_title(*s)).collect();
        let titles: Vec<&str> = titles.iter().map(String::as_str).collect();
        let punctuation_strategy = adw::ComboRow::builder()
            .title(tr("Strategy"))
            .model(&gtk::StringList::new(&titles))
            .build();
        super::show_whole_choices(&punctuation_strategy);
        let punctuation_test = gtk::Button::builder()
            .label(tr("Test Spoken Punctuation…"))
            .valign(gtk::Align::Center)
            .build();
        let punctuation_status = adw::ActionRow::new();
        punctuation_status.add_suffix(&punctuation_test);
        let punctuation = adw::PreferencesGroup::builder()
            .title(tr("Spoken Punctuation"))
            .build();
        punctuation.add(&punctuation_strategy);
        punctuation.add(&punctuation_status);
        let managed = ManagedGroup::new();
        let clear_statistics = adw::ButtonRow::builder()
            .title(tr("Clear Usage Statistics"))
            .build();
        clear_statistics.add_css_class("destructive-action");
        let statistics = adw::PreferencesGroup::builder()
            .title(tr("Usage Statistics"))
            .build();
        statistics.add(&clear_statistics);

        let api_enabled = adw::SwitchRow::builder()
            .title(tr("Enable API Server"))
            .subtitle(tr(
                "Advanced automation interface for local tools. Disabled by default and bound to 127.0.0.1 only.",
            ))
            .build();
        let api_token_required = adw::SwitchRow::builder()
            .title(tr("Require API Token"))
            .subtitle(tr(
                "Clients must send the API token as a bearer token. The command line tool and other local tools read it from api-discovery.json in TypeWhisper's data folder.",
            ))
            .build();
        let api_open = super::row(
            &tr(
                "Without a token, any app you run on this computer can start dictation and transcribe audio through the API.",
            ),
            "",
            "dialog-warning-symbolic",
        );
        api_open.set_title_lines(0);
        api_open.add_css_class("warning");
        let api_status = adw::ActionRow::builder().use_markup(false).build();
        let copy_token = super::button(&tr("Copy API Token"));
        api_status.add_suffix(&copy_token);
        let api = adw::PreferencesGroup::builder()
            .title(tr("API Server"))
            .build();
        api.add(&api_enabled);
        api.add(&api_token_required);
        api.add(&api_open);
        api.add(&api_status);
        let cli = adw::PreferencesGroup::builder()
            .title(tr("Command Line Tool"))
            .description(tr(
                "Requires the API server to be running. The CLI tool connects to TypeWhisper's API for fast transcription without model cold starts.",
            ))
            .build();
        let examples = adw::PreferencesGroup::builder()
            .title(tr("Usage Examples"))
            .build();
        let page = adw::PreferencesPage::new();
        page.add(&managed.group);
        page.add(&support);
        page.add(&backup);
        page.add(&your_data);
        page.add(&recording);
        page.add(&punctuation);
        page.add(&statistics);
        page.add(&api);
        page.add(&cli);
        page.add(&examples);
        let page = Self {
            page,
            managed,
            auto_unload,
            quiet_clips,
            cancellation,
            short_dictation,
            error_log,
            export_report,
            keep_log,
            retention,
            log_row,
            export_log,
            delete_log,
            export_settings,
            import_settings,
            export_all_data,
            delete_all_data,
            punctuation,
            punctuation_strategy,
            punctuation_status,
            punctuation_test,
            clear_statistics,
            api_enabled,
            api_token_required,
            api_open,
            api_status,
            copy_token,
            cli,
            examples,
        };
        page.show_escape(EscapeNote::None);
        page.show_punctuation(Err(PunctuationMissing::Language));
        page
    }

    /// Shows the strategy for the engine, model and language in use, or why
    /// there is none.
    pub fn show_punctuation(&self, view: Result<PunctuationView, PunctuationMissing>) {
        let view = match view {
            Ok(view) => view,
            Err(note) => {
                self.punctuation.set_description(Some(&match note {
                    PunctuationMissing::Language => {
                        tr("Set a spoken language to configure punctuation behavior.")
                    }
                    PunctuationMissing::Engine => {
                        tr("Select a transcription engine to configure punctuation behavior.")
                    }
                    PunctuationMissing::Profile => {
                        tr("No punctuation profile is available for the current selection.")
                    }
                }));
                self.punctuation_strategy.set_visible(false);
                self.punctuation_status.set_visible(false);
                return;
            }
        };
        self.punctuation.set_description(Some(view.summary));
        let index = Strategy::ALL
            .iter()
            .position(|s| *s == view.strategy)
            .unwrap_or_default();
        self.punctuation_strategy.set_selected(index as u32);
        self.punctuation_strategy
            .set_subtitle(&strategy_description(view.strategy));
        self.punctuation_status
            .set_title(&verification_text(view.verification));
        self.punctuation_strategy.set_visible(true);
        self.punctuation_status.set_visible(true);
    }

    /// The strategy the user picked.
    pub fn punctuation_strategy(&self) -> Strategy {
        Strategy::ALL
            .get(self.punctuation_strategy.selected() as usize)
            .copied()
            .unwrap_or(Strategy::Automatic)
    }

    /// While a backup is made or imported, or the data is exported or
    /// deleted, the others wait, as on macOS.
    pub fn show_data_busy(&self, busy: bool) {
        for button in [
            &self.export_settings,
            &self.import_settings,
            &self.export_all_data,
        ] {
            button.set_sensitive(!busy);
        }
        self.delete_all_data.set_sensitive(!busy);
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

    /// Shows the server's state: `status` says on which port it runs, or why
    /// it does not.
    pub fn show_api(&self, enabled: bool, required: bool, status: Result<String, String>) {
        self.api_open.set_visible(enabled && !required);
        self.api_status.set_visible(enabled);
        match status {
            Ok(text) => {
                self.api_status.set_title(&text);
                self.api_status.set_subtitle("");
                self.api_status.remove_css_class("tw-failed");
            }
            Err(error) => {
                self.api_status.set_title(&tr("Not running"));
                self.api_status.set_subtitle(&error);
                self.api_status.add_css_class("tw-failed");
            }
        }
        self.examples.set_visible(enabled);
    }

    /// Shows the token's copy button while the server runs and asks for it.
    pub fn show_token(&self, shown: bool) {
        self.copy_token.set_visible(shown);
    }

    /// Fills the command line tool's group and its examples for `command`,
    /// the way to run it, and the path it is `installed_at`; the Flatpak has
    /// none. Returns each copy button with what it copies.
    pub fn show_cli(
        &self,
        command: &str,
        installed_at: Option<&str>,
    ) -> Vec<(gtk::Button, String)> {
        let mut buttons = Vec::new();
        let flatpak = installed_at.is_none();
        if let Some(path) = installed_at {
            let row = super::row(
                &tr_with("Installed at {path}", &[("path", path)]),
                "",
                "utilities-terminal-symbolic",
            );
            self.cli.add(&row);
        } else {
            let alias = format!("alias typewhisper='{command}'");
            let row = example(
                &tr(
                    "Flatpak apps cannot add commands to your system. Run the tool through Flatpak, or add this alias to your shell's startup file:",
                ),
                &alias,
            );
            buttons.push((row.1, alias));
            self.cli.add(&row.0);
        }
        let audio = if flatpak {
            "- < audio.wav"
        } else {
            "audio.wav"
        };
        for (label, arguments) in [
            (tr("Show help:"), "--help".to_owned()),
            (tr("Check status:"), "status".to_owned()),
            (tr("Transcribe audio:"), format!("transcribe {audio}")),
            (
                tr("Transcribe with language:"),
                format!("transcribe {audio} --language de"),
            ),
            (tr("JSON output:"), format!("transcribe {audio} --json")),
            (tr("List models:"), "models".to_owned()),
        ] {
            let text = format!("{command} {arguments}");
            let (row, button) = example(&label, &text);
            self.examples.add(&row);
            buttons.push((button, text));
        }
        buttons
    }
}

/// A command with its label above it and a button that copies it.
fn example(label: &str, command: &str) -> (adw::ActionRow, gtk::Button) {
    let row = adw::ActionRow::builder()
        .title(label)
        .use_markup(false)
        .build();
    // The command may hold "<", see `super::row`.
    row.set_subtitle(command);
    row.set_title_lines(0);
    row.add_css_class("property");
    row.add_css_class("tw-command");
    let button = gtk::Button::builder()
        .icon_name("edit-copy-symbolic")
        .valign(gtk::Align::Center)
        .tooltip_text(tr("Copy"))
        .build();
    button.add_css_class("flat");
    let name = label.trim_end_matches([':', '：', ' ']);
    button.update_property(&[gtk::accessible::Property::Label(&tr_with(
        "Copy {name} command",
        &[("name", name)],
    ))]);
    row.add_suffix(&button);
    (row, button)
}

pub fn strategy_title(strategy: Strategy) -> String {
    match strategy {
        Strategy::NativeOnly => tr("Native"),
        Strategy::Automatic => tr("Automatic"),
        Strategy::FallbackOnly => tr("Fallback"),
    }
}

fn strategy_description(strategy: Strategy) -> String {
    match strategy {
        Strategy::NativeOnly => tr("Use the engine output unchanged."),
        Strategy::Automatic => {
            tr("Prefer native punctuation and only fix visible spoken commands.")
        }
        Strategy::FallbackOnly => tr("Always apply spoken punctuation fallback rules."),
    }
}

fn verification_text(verification: Verification) -> String {
    match verification {
        Verification::Unknown => tr("Unverified"),
        Verification::VendorHint => tr("Suggested default"),
        Verification::UserVerifiedGood => tr("Verified: native works"),
        Verification::UserVerifiedBad => tr("Verified: fallback needed"),
    }
}

/// The answers of the punctuation test: Keep Automatic, Use Fallback and
/// Native Works.
pub const TEST_KEEP: &str = "keep";
pub const TEST_FALLBACK: &str = "fallback";
pub const TEST_NATIVE: &str = "native";

/// Phrases to dictate with the engine in use, and what each should give, as
/// the macOS sheet. `summary` names the engine, model and language.
pub fn punctuation_test(summary: &str, scenarios: &[Scenario]) -> adw::AlertDialog {
    // Wide, so that the phrases fit on one line.
    let dialog = adw::AlertDialog::builder()
        .prefer_wide_layout(true)
        .heading(tr("Test Spoken Punctuation"))
        .body(tr_with(
            "Use these phrases with {selection} in any text field. If the native output already \
             matches the expected result, keep Native. Otherwise use Fallback for this \
             combination.",
            &[("selection", summary)],
        ))
        .build();
    if scenarios.is_empty() {
        let none = gtk::Label::builder()
            .label(tr("No guided phrases are available for this language yet."))
            .wrap(true)
            .css_classes(["dim-label"])
            .build();
        dialog.set_extra_child(Some(&none));
    } else {
        let list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .css_classes(["boxed-list"])
            .build();
        for scenario in scenarios {
            let row = adw::ActionRow::builder()
                .title(&scenario.spoken)
                .title_selectable(true)
                .use_markup(false)
                .build();
            // Plain text once built, see `super::row`.
            row.set_subtitle(&tr_with(
                "Expected: {text}",
                &[("text", &scenario.expected)],
            ));
            list.append(&row);
        }
        dialog.set_extra_child(Some(&list));
    }
    dialog.add_responses(&[
        (TEST_KEEP, &tr("Keep Automatic")),
        (TEST_FALLBACK, &tr("Use Fallback")),
        (TEST_NATIVE, &tr("Native Works")),
    ]);
    dialog.set_response_appearance(TEST_NATIVE, adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some(TEST_NATIVE));
    dialog.set_close_response(TEST_KEEP);
    dialog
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
                .use_markup(false)
                .subtitle_selectable(true)
                .build();
            // Plain text once built, see `super::row`.
            line.set_subtitle(&format!("{} · {}", row.scope, row.value));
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

fn days_title(days: u32) -> String {
    match days {
        1 => tr("1 day"),
        3 => tr("3 days"),
        7 => tr("7 days"),
        14 => tr("14 days"),
        _ => tr("30 days"),
    }
}
