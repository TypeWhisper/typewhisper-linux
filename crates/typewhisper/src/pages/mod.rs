//! The pages of the settings window that have content, and the rows that more
//! than one page shows.

pub mod dictation;
pub mod home;
pub mod hotkeys;
pub mod plugin;
pub mod spoken_language;

use adw::prelude::*;
use tw_platform::i18n::tr;

/// A row with an icon. Titles and subtitles show text from the desktop, from
/// errors and from dictations, none of which is markup.
pub fn row(title: &str, subtitle: &str, icon: &str) -> adw::ActionRow {
    let row = adw::ActionRow::builder()
        .title(title)
        .subtitle(subtitle)
        .use_markup(false)
        .build();
    row.add_prefix(&gtk::Image::from_icon_name(icon));
    row
}

pub fn switch_row(title: &str, subtitle: &str, icon: &str) -> adw::SwitchRow {
    let row = adw::SwitchRow::builder()
        .title(title)
        .subtitle(subtitle)
        .build();
    row.add_prefix(&gtk::Image::from_icon_name(icon));
    row
}

pub fn button(label: &str) -> gtk::Button {
    gtk::Button::builder()
        .label(label)
        .valign(gtk::Align::Center)
        .build()
}

/// A check mark with a word such as "Granted", where a button was.
pub fn granted(text: &str) -> gtk::Box {
    let pill = gtk::Box::builder()
        .spacing(6)
        .valign(gtk::Align::Center)
        .css_classes(["success"])
        .visible(false)
        .build();
    pill.append(&gtk::Image::from_icon_name("object-select-symbolic"));
    pill.append(&gtk::Label::new(Some(text)));
    pill
}

/// A key, such as Ctrl+Alt+D, in running text or in a row.
pub fn keycap() -> gtk::Label {
    gtk::Label::builder()
        .css_classes(["tw-key"])
        .valign(gtk::Align::Center)
        .visible(false)
        .build()
}

/// "Keyboard and Clipboard Access". Dictation always shows it, Home only
/// while access is missing.
pub struct AccessRow {
    pub row: adw::ActionRow,
    pub button: gtk::Button,
    granted: gtk::Box,
}

impl AccessRow {
    pub fn new() -> Self {
        let row = row(
            &tr("Keyboard and Clipboard Access"),
            "",
            "edit-paste-symbolic",
        );
        let button = button(&tr("Grant Access"));
        let granted = granted(&tr("Granted"));
        row.add_suffix(&button);
        row.add_suffix(&granted);
        Self {
            row,
            button,
            granted,
        }
    }

    pub fn show(&self, approved: bool) {
        self.row.set_subtitle(&if approved {
            tr("Pastes text into other apps.")
        } else {
            tr("Pastes text into other apps. In the desktop's dialog, switch on remote interaction and clipboard access.")
        });
        self.button.set_visible(!approved);
        self.granted.set_visible(approved);
    }
}

/// The dictation hotkey. Hotkeys always shows it, Home only while no key is
/// set.
pub struct ShortcutRow {
    pub row: adw::ActionRow,
    pub button: gtk::Button,
    key: gtk::Label,
}

impl ShortcutRow {
    pub fn new() -> Self {
        let row = row(&tr("Dictation Hotkey"), "", "input-keyboard-symbolic");
        let key = keycap();
        let button = button(&tr("Set Up"));
        row.add_suffix(&key);
        row.add_suffix(&button);
        Self { row, button, key }
    }

    /// Shows the bound key, which may be empty, or the button while no
    /// shortcut is bound.
    pub fn show(&self, key: &str, bound: bool, subtitle: &str) {
        self.key.set_label(key);
        self.key.set_visible(!key.is_empty());
        self.button.set_visible(!bound);
        self.row.set_subtitle(subtitle);
    }
}
