//! Advanced, as on macOS: the Recording group, with when a local model is
//! unloaded, how short or quiet recordings are judged, and what Esc does
//! while a dictation runs; the local API server; and the command line tool.

use adw::prelude::*;
use tw_platform::i18n::{tr, tr_with};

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
        recording.add(&auto_unload);
        recording.add(&quiet_clips);
        recording.add(&cancellation);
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
        page.add(&recording);
        page.add(&api);
        page.add(&cli);
        page.add(&examples);
        let page = Self {
            page,
            auto_unload,
            quiet_clips,
            cancellation,
            api_enabled,
            api_token_required,
            api_open,
            api_status,
            copy_token,
            cli,
            examples,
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
        .subtitle(command)
        .use_markup(false)
        .build();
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
