//! Dictation, in the order of the macOS app's page: the spoken language, the
//! engine and its model, the microphone, the silence stop of toggle mode, the
//! sounds, the clipboard, terminal apps, output formatting, audio ducking,
//! media pause and the permissions. The output after recording follows the
//! clipboard, as on Windows; the macOS app has no such choice.

use std::rc::Rc;

use adw::prelude::*;
use tw_platform::i18n::tr;

use super::microphone::MicrophoneGroup;
use super::sound::{DuckingGroup, SoundGroup, media_pause_group};
use super::spoken_language::SpokenLanguageGroup;
use super::{AccessRow, button, granted, row, switch_row};
use crate::engine_setup::{ModelAction, ModelState};
use crate::output::Mode;
use crate::postprocessing::{DEFAULT_MINIMUM_NUMBER, MINIMUM_NUMBERS};
use crate::silence;
use crate::terminals;

pub struct DictationPage {
    pub page: adw::PreferencesPage,
    pub spoken_language: Rc<SpokenLanguageGroup>,
    pub engine_picker: adw::ComboRow,
    engine_names: gtk::StringList,
    pub model_picker: adw::ComboRow,
    model_names: gtk::StringList,
    /// The model in use: its download, loading and errors.
    model_row: adw::ActionRow,
    pub model_button: gtk::Button,
    /// Opens the engine's page, when its API key or server is missing.
    pub set_up_button: gtk::Button,
    model_progress: gtk::Box,
    model_progress_bar: gtk::ProgressBar,
    model_progress_label: gtk::Label,
    model_spinner: adw::Spinner,
    model_ready: gtk::Box,
    pub microphone: Rc<MicrophoneGroup>,
    pub silence_stop: adw::SwitchRow,
    /// The seconds of silence, shown only while the stop is on.
    pub silence_duration: adw::SpinRow,
    pub sound: Rc<SoundGroup>,
    pub preserve_clipboard: adw::SwitchRow,
    /// "After recording", with the modes in the order of `Mode::ALL`.
    pub output_mode: adw::ComboRow,
    pub lock_paste: adw::SwitchRow,
    /// Filled once the settings are loaded, see `TerminalApps`.
    pub terminal_apps: adw::PreferencesGroup,
    pub app_formatting: adw::SwitchRow,
    pub number_normalization: adw::SwitchRow,
    /// "Convert numbers to digits", with the thresholds of
    /// `postprocessing::MINIMUM_NUMBERS`.
    pub number_minimum: adw::ComboRow,
    pub standalone_value_period: adw::SwitchRow,
    pub short_phrase_punctuation: adw::SwitchRow,
    pub ducking: DuckingGroup,
    pub media_pause: adw::SwitchRow,
    pub access: AccessRow,
}

impl DictationPage {
    pub fn new() -> Self {
        // Filled once the plugins are found; the model picker shows only for
        // an engine with a choice of models, as on macOS and Windows.
        let engine_names = gtk::StringList::new(&[]);
        let engine_picker = adw::ComboRow::builder()
            .title(tr("Default Engine"))
            .model(&engine_names)
            .visible(false)
            .build();
        engine_picker.add_prefix(&gtk::Image::from_icon_name(
            "audio-input-microphone-symbolic",
        ));
        let model_names = gtk::StringList::new(&[]);
        let model_picker = adw::ComboRow::builder()
            .title(tr("Model"))
            .model(&model_names)
            .visible(false)
            .build();
        model_picker.add_prefix(&gtk::Image::from_icon_name("view-list-symbolic"));
        let model_row = row("", "", "package-x-generic-symbolic");
        let model_button = button(&tr("Download"));
        let set_up_button = button(&tr("Set Up"));
        let model_progress_bar = gtk::ProgressBar::builder()
            .valign(gtk::Align::Center)
            .width_request(96)
            .build();
        let model_progress_label = gtk::Label::builder()
            .css_classes(["numeric", "dim-label"])
            .width_chars(4)
            .xalign(1.0)
            .build();
        let model_progress = gtk::Box::builder()
            .spacing(8)
            .valign(gtk::Align::Center)
            .build();
        model_progress.append(&model_progress_bar);
        model_progress.append(&model_progress_label);
        let model_spinner = adw::Spinner::builder()
            .valign(gtk::Align::Center)
            .tooltip_text(tr("Loading"))
            .build();
        let model_ready = granted(&tr("Ready"));
        model_row.add_suffix(&model_button);
        model_row.add_suffix(&set_up_button);
        model_row.add_suffix(&model_progress);
        model_row.add_suffix(&model_spinner);
        model_row.add_suffix(&model_ready);
        let engine = adw::PreferencesGroup::builder().title(tr("Engine")).build();
        engine.add(&engine_picker);
        engine.add(&model_picker);
        engine.add(&model_row);

        let silence_stop = switch_row(
            &tr("Stop recording after silence"),
            &tr(
                "Ends a toggle dictation once you stay silent for the chosen duration, then \
                 transcribes it and handles the text as set under After recording. The indicator \
                 counts down before it stops; keep talking to continue recording. It never stops \
                 before you start speaking. Push-to-talk and holding the Hybrid shortcut are not \
                 affected.",
            ),
            "media-playback-stop-symbolic",
        );
        let silence_duration =
            adw::SpinRow::with_range(silence::MIN_DURATION, silence::MAX_DURATION, 0.5);
        silence_duration.set_title(&tr("Silence duration"));
        silence_duration.set_subtitle(&tr("Seconds, from 1 to 10"));
        silence_duration.set_digits(1);
        silence_duration.add_prefix(&gtk::Image::from_icon_name(
            "preferences-system-time-symbolic",
        ));
        // As on macOS: "3" or "2.5". GTK's own text for 1.5 has the
        // locale's decimal separator.
        silence_duration.set_value(1.5);
        let decimal = silence_duration
            .text()
            .chars()
            .find(|c| !c.is_ascii_digit())
            .unwrap_or('.');
        silence_duration.connect_output(move |row| {
            row.set_text(&silence::duration_text(row.value(), decimal));
            true
        });
        silence_duration.connect_input(|row| silence::parse_duration(&row.text()).map(Ok));
        let toggle_mode = adw::PreferencesGroup::builder()
            .title(tr("Toggle Mode"))
            .build();
        toggle_mode.add(&silence_stop);
        toggle_mode.add(&silence_duration);

        let preserve_clipboard = switch_row(
            &tr("Preserve clipboard content"),
            &tr(
                "Restores your clipboard after text insertion. Without this, your clipboard \
                 contains the transcribed text after dictation.",
            ),
            "edit-copy-symbolic",
        );
        let clipboard = adw::PreferencesGroup::builder()
            .title(tr("Clipboard"))
            .build();
        clipboard.add(&preserve_clipboard);

        let titles: Vec<String> = Mode::ALL.iter().map(|m| m.title()).collect();
        let titles: Vec<&str> = titles.iter().map(String::as_str).collect();
        let output_mode = adw::ComboRow::builder()
            .title(tr("After recording"))
            .model(&gtk::StringList::new(&titles))
            .build();
        output_mode.add_prefix(&gtk::Image::from_icon_name("document-send-symbolic"));
        let lock_paste = switch_row(
            &tr("Paste only into the original field"),
            &tr(
                "Pastes only while the text field that was active when recording started \
                 still has the focus. If the app does not expose that field, its window counts \
                 instead. Otherwise the result opens for review instead of being pasted \
                 elsewhere.",
            ),
            "find-location-symbolic",
        );
        let output = adw::PreferencesGroup::builder().title(tr("Output")).build();
        output.add(&output_mode);
        output.add(&lock_paste);

        let terminal_apps = adw::PreferencesGroup::builder()
            .title(tr("Terminal Apps"))
            .description(tr(terminals::DESCRIPTION))
            .build();

        let app_formatting = switch_row(
            &tr("App-aware formatting"),
            &tr(
                "When enabled, TypeWhisper uses target-app rules and available cursor context \
                 for smarter insertion.",
            ),
            "insert-text-symbolic",
        );
        let number_normalization = adw::SwitchRow::builder()
            .title(tr("Normalize spoken numbers to digits"))
            .build();
        number_normalization.add_prefix(&gtk::Image::from_icon_name(
            "accessories-calculator-symbolic",
        ));
        let thresholds = [tr("Always"), tr("10 and above"), tr("100 and above")];
        let thresholds: Vec<&str> = thresholds.iter().map(String::as_str).collect();
        let number_minimum = adw::ComboRow::builder()
            .title(tr("Convert numbers to digits"))
            .subtitle(tr(
                "Smaller numbers stay as spoken words. Decimals and digit sequences still \
                 convert to digits. Existing digits stay unchanged.",
            ))
            .model(&gtk::StringList::new(&thresholds))
            .build();
        number_minimum.add_prefix(&gtk::Image::from_icon_name("view-list-ordered-symbolic"));
        // The thresholds are short, the explanation is not.
        super::show_whole_choices(&number_minimum);
        // Picking a threshold only matters while numbers become digits.
        number_normalization
            .bind_property("active", &number_minimum, "sensitive")
            .sync_create()
            .build();
        let standalone_value_period = switch_row(
            &tr("Strip final period from standalone values"),
            &tr(
                "Removes a model-added period when a dictated email address, URL, number, or \
             version string is inserted on its own, keeping the value usable in form fields. \
             Abbreviations, dates, and sentences are left alone.",
            ),
            "format-text-plaintext-symbolic",
        );
        // A Windows setting.
        let short_phrase_punctuation = switch_row(
            &tr("Keep punctuation in short phrases"),
            &tr(
                "Keep model punctuation in one- or two-word phrases. When off, remove greeting \
                 commas and ending punctuation from these phrases.",
            ),
            "format-text-rich-symbolic",
        );
        let formatting = adw::PreferencesGroup::builder()
            .title(tr("Output Formatting"))
            .build();
        formatting.add(&app_formatting);
        formatting.add(&number_normalization);
        formatting.add(&number_minimum);
        formatting.add(&standalone_value_period);
        formatting.add(&short_phrase_punctuation);

        let sound = SoundGroup::new();
        let ducking = DuckingGroup::new();
        let (media, media_pause) = media_pause_group();

        let access = AccessRow::new();
        let permissions = adw::PreferencesGroup::builder()
            .title(tr("Permissions"))
            .build();
        permissions.add(&access.row);

        let spoken_language = SpokenLanguageGroup::new();
        let microphone = MicrophoneGroup::new();

        let page = adw::PreferencesPage::new();
        page.add(&spoken_language.group);
        page.add(&engine);
        page.add(&microphone.group);
        page.add(&toggle_mode);
        page.add(&sound.group);
        page.add(&clipboard);
        page.add(&output);
        page.add(&terminal_apps);
        page.add(&formatting);
        page.add(&ducking.group);
        page.add(&media);
        page.add(&permissions);
        Self {
            page,
            spoken_language,
            engine_picker,
            engine_names,
            model_picker,
            model_names,
            model_row,
            model_button,
            set_up_button,
            model_progress,
            model_progress_bar,
            model_progress_label,
            model_spinner,
            model_ready,
            microphone,
            silence_stop,
            silence_duration,
            sound,
            preserve_clipboard,
            output_mode,
            lock_paste,
            terminal_apps,
            app_formatting,
            number_normalization,
            number_minimum,
            standalone_value_period,
            short_phrase_punctuation,
            ducking,
            media_pause,
            access,
        }
    }

    /// Selects the threshold of "Convert numbers to digits".
    pub fn show_number_minimum(&self, minimum: u64) {
        let index = MINIMUM_NUMBERS
            .iter()
            .position(|m| *m == minimum)
            .unwrap_or_default();
        self.number_minimum.set_selected(index as u32);
    }

    /// The threshold the user picked.
    pub fn number_minimum(&self) -> u64 {
        MINIMUM_NUMBERS
            .get(self.number_minimum.selected() as usize)
            .copied()
            .unwrap_or(DEFAULT_MINIMUM_NUMBER)
    }

    /// Selects `mode` and explains it. The field only matters while text is
    /// pasted, so the lock shows only then, as on Windows.
    pub fn show_output_mode(&self, mode: Mode) {
        let index = Mode::ALL
            .iter()
            .position(|m| *m == mode)
            .unwrap_or_default();
        self.output_mode.set_selected(index as u32);
        self.output_mode.set_subtitle(&mode.description());
        self.lock_paste.set_visible(mode == Mode::Insert);
    }

    /// The mode the user picked.
    pub fn output_mode(&self) -> Mode {
        Mode::ALL
            .get(self.output_mode.selected() as usize)
            .copied()
            .unwrap_or(Mode::Insert)
    }

    /// Fills the pickers and selects the engine and the model in use. The
    /// model picker shows only when there is a choice.
    pub fn show_pickers(
        &self,
        engines: &[&str],
        engine: Option<usize>,
        models: &[&str],
        model: Option<usize>,
    ) {
        let position =
            |index: Option<usize>| index.map_or(gtk::INVALID_LIST_POSITION, |i| i as u32);
        self.engine_names
            .splice(0, self.engine_names.n_items(), engines);
        self.engine_picker.set_selected(position(engine));
        self.engine_picker.set_visible(!engines.is_empty());
        self.model_names
            .splice(0, self.model_names.n_items(), models);
        self.model_picker.set_selected(position(model));
        self.model_picker.set_visible(models.len() > 1);
    }

    /// `locked` while the managed settings enforce the engine and model:
    /// the pickers then stay as they are and say so.
    pub fn set_pickers_sensitive(&self, sensitive: bool, locked: bool) {
        self.engine_picker.set_sensitive(sensitive && !locked);
        self.model_picker.set_sensitive(sensitive && !locked);
        let subtitle = locked.then(crate::managed::managed_text);
        self.engine_picker
            .set_subtitle(subtitle.as_deref().unwrap_or_default());
    }

    /// Shows the model in use. `button` is what the model button offers;
    /// `set_up` shows the button to the engine's page instead.
    pub fn show_model(
        &self,
        title: &str,
        subtitle: &str,
        state: &ModelState,
        button: Option<ModelAction>,
        set_up: bool,
    ) {
        self.model_row.set_title(title);
        self.model_row.set_subtitle(subtitle);
        self.model_button.set_visible(button.is_some());
        self.model_button.set_label(&match button {
            Some(ModelAction::Restart) => tr("Restart"),
            Some(ModelAction::TryAgain) => tr("Try Again"),
            Some(ModelAction::Download) | None => tr("Download"),
        });
        self.set_up_button.set_visible(set_up);
        if let ModelState::Downloading(Some(fraction)) = state {
            self.model_progress_bar.set_fraction(*fraction);
            self.model_progress_label
                .set_label(&format!("{:.0}%", 100.0 * fraction));
        }
        self.model_progress
            .set_visible(matches!(state, ModelState::Downloading(Some(_))));
        self.model_spinner.set_visible(matches!(
            state,
            ModelState::Searching | ModelState::Downloading(None) | ModelState::Loading
        ));
        // An unloaded model is ready too: it loads again for the dictation.
        self.model_ready
            .set_visible(matches!(state, ModelState::Ready | ModelState::Unloaded));
    }
}
