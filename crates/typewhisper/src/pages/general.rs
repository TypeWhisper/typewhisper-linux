//! General, as on macOS: the language of the app's texts and Launch at
//! Login, and, as on Windows, the setup wizard. The spoken language lives on
//! Dictation, next to the engine.

use std::cell::Cell;

use adw::prelude::*;
use tw_platform::i18n::{APP_LANGUAGES, tr};

/// What the App Language row notes below its title.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LanguageNote {
    None,
    /// The picked language shows after a restart.
    Restart,
    /// The picked language is the one the app started with, but no
    /// installed locale lets the texts show in it.
    Unavailable,
}

pub struct GeneralPage {
    pub page: adw::PreferencesPage,
    /// "System Default", then the languages of `APP_LANGUAGES` in its order.
    pub language: adw::ComboRow,
    pub launch_at_login: adw::SwitchRow,
    /// Opens the setup wizard.
    pub open_setup: gtk::Button,
    /// Set while the app itself sets the picker or the switch, so only the
    /// user's changes count.
    showing: Cell<bool>,
}

impl GeneralPage {
    pub fn new() -> Self {
        let mut names = vec![tr("System Default")];
        names.extend(APP_LANGUAGES.iter().map(|l| l.name.to_owned()));
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let language = adw::ComboRow::builder()
            .title(tr("App Language"))
            .model(&gtk::StringList::new(&names))
            .build();
        // The note on a restart beside it would cut a long name short.
        super::show_whole_choices(&language);
        let language_group = adw::PreferencesGroup::builder()
            .title(tr("Language"))
            .build();
        language_group.add(&language);

        let launch_at_login = adw::SwitchRow::builder()
            .title(tr("Launch at Login"))
            .subtitle(tr("TypeWhisper will start automatically when you log in."))
            .build();
        let startup = adw::PreferencesGroup::builder()
            .title(tr("Startup"))
            .build();
        startup.add(&launch_at_login);

        let open_setup = super::button(&tr("Open Setup Wizard"));
        let setup_row = super::row(
            &tr("TypeWhisper Setup"),
            &tr("Walks through permissions, the hotkey, the engine and a first dictation."),
            "system-run-symbolic",
        );
        setup_row.add_suffix(&open_setup);
        setup_row.set_activatable_widget(Some(&open_setup));
        let setup = adw::PreferencesGroup::builder().title(tr("Setup")).build();
        setup.add(&setup_row);

        let page = adw::PreferencesPage::new();
        page.add(&language_group);
        page.add(&startup);
        page.add(&setup);
        Self {
            page,
            language,
            launch_at_login,
            open_setup,
            showing: Cell::new(false),
        }
    }

    /// Shows the app language with the macOS code `code`; `None`, and a code
    /// this version does not know, show the system's.
    pub fn show_language(&self, code: Option<&str>) {
        let index = code
            .and_then(|code| APP_LANGUAGES.iter().position(|l| l.code == code))
            .map_or(0, |i| i + 1);
        self.showing.set(true);
        self.language.set_selected(index as u32);
        self.showing.set(false);
    }

    /// The app language the user picked, by its macOS code; `None` for the
    /// system's.
    pub fn language(&self) -> Option<&'static str> {
        let index = self.language.selected() as usize;
        index
            .checked_sub(1)
            .and_then(|i| APP_LANGUAGES.get(i))
            .map(|l| l.code)
    }

    pub fn show_language_note(&self, note: LanguageNote) {
        self.language.set_subtitle(&match note {
            LanguageNote::None => String::new(),
            LanguageNote::Restart => {
                tr("The language change will take effect after restarting TypeWhisper.")
            }
            LanguageNote::Unavailable => tr(
                "The texts stay in English: the system has no locale that allows translations. Install a UTF-8 locale, such as en_US.UTF-8, and restart TypeWhisper.",
            ),
        });
    }

    /// `locked` while the managed settings enforce it: the switch then
    /// stays as it is and says so.
    pub fn show_launch_at_login(&self, enabled: bool, locked: bool) {
        self.showing.set(true);
        self.launch_at_login.set_active(enabled);
        self.showing.set(false);
        self.launch_at_login.set_sensitive(!locked);
        self.launch_at_login.set_subtitle(&if locked {
            crate::managed::managed_text()
        } else {
            tr("TypeWhisper will start automatically when you log in.")
        });
    }

    /// True while the app itself sets the picker or the switch.
    pub fn showing(&self) -> bool {
        self.showing.get()
    }
}
