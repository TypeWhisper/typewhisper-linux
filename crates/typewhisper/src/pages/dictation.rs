//! Dictation, in the order of the macOS app's page: the spoken language, the
//! engine and its model, the microphone, the silence stop of toggle mode, the
//! sounds, the clipboard, terminal apps, output formatting, audio ducking,
//! media pause and the permissions. The output after recording follows the
//! clipboard, as on Windows; the macOS app has no such choice.

use std::rc::Rc;

use adw::prelude::*;
use tw_platform::i18n::tr;

use super::engine::EngineGroup;
use super::microphone::MicrophoneGroup;
use super::sound::{DuckingGroup, SoundGroup, media_pause_group};
use super::spoken_language::SpokenLanguageGroup;
use super::{AccessRow, switch_row};
use crate::output::Mode;
use crate::postprocessing::{DEFAULT_MINIMUM_NUMBER, MINIMUM_NUMBERS};
use crate::silence;
use crate::terminals;

pub struct DictationPage {
    pub page: adw::PreferencesPage,
    pub spoken_language: Rc<SpokenLanguageGroup>,
    pub engine: EngineGroup,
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
        let engine = EngineGroup::new();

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
        page.add(&engine.group);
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
            engine,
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
}
