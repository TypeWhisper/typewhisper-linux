//! The pages of the settings window that have content, and the rows that more
//! than one page shows.

pub mod advanced;
pub mod dictation;
pub mod discover;
pub mod general;
pub mod home;
pub mod hotkeys;
pub mod job;
pub mod microphone;
pub mod plugin;
pub mod recovery;
pub mod sound;
pub mod spoken_language;
pub mod workflows;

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

/// Lists `titles` in a combo row with the one at `selected` chosen. The list
/// is replaced only when it changed: replacing it while the user picks from
/// it would undo the pick.
pub fn set_choices(row: &adw::ComboRow, titles: &[String], selected: u32) {
    let same = row
        .model()
        .and_downcast::<gtk::StringList>()
        .is_some_and(|list| {
            list.n_items() as usize == titles.len()
                && (0..list.n_items())
                    .all(|i| list.string(i).as_deref() == Some(titles[i as usize].as_str()))
        });
    if !same {
        let titles: Vec<&str> = titles.iter().map(String::as_str).collect();
        row.set_model(Some(&gtk::StringList::new(&titles)));
    }
    if row.selected() != selected {
        row.set_selected(selected);
    }
}

/// Shows a combo row's choices in full, in the row and in its list, where
/// libadwaita cuts them after 20 characters. The list marks the chosen one.
pub fn show_full_choices(combo: &adw::ComboRow) {
    full_choices(combo, gtk::pango::EllipsizeMode::End);
}

/// Like [`show_full_choices`], and the row never shortens the chosen one,
/// which a long subtitle beside it would otherwise do.
pub fn show_whole_choices(combo: &adw::ComboRow) {
    full_choices(combo, gtk::pango::EllipsizeMode::None);
}

fn full_choices(combo: &adw::ComboRow, in_row: gtk::pango::EllipsizeMode) {
    fn text(item: &gtk::ListItem) -> String {
        item.item()
            .and_downcast::<gtk::StringObject>()
            .map(|s| s.string().to_string())
            .unwrap_or_default()
    }
    fn label(ellipsize: gtk::pango::EllipsizeMode) -> gtk::Label {
        gtk::Label::builder()
            .xalign(0.0)
            .ellipsize(ellipsize)
            .build()
    }
    let row = gtk::SignalListItemFactory::new();
    row.connect_setup(move |_, item| {
        if let Some(item) = item.downcast_ref::<gtk::ListItem>() {
            item.set_child(Some(&label(in_row)));
        }
    });
    row.connect_bind(|_, item| {
        if let Some(item) = item.downcast_ref::<gtk::ListItem>()
            && let Some(label) = item.child().and_downcast::<gtk::Label>()
        {
            label.set_label(&text(item));
        }
    });
    let list = gtk::SignalListItemFactory::new();
    list.connect_setup(|_, item| {
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
            return;
        };
        let check = gtk::Image::from_icon_name("object-select-symbolic");
        item.bind_property("selected", &check, "opacity")
            .transform_to(|_, selected: bool| Some(if selected { 1.0 } else { 0.0 }))
            .sync_create()
            .build();
        let content = gtk::Box::builder().spacing(6).build();
        content.append(&label(gtk::pango::EllipsizeMode::End));
        content.append(&check);
        item.set_child(Some(&content));
    });
    list.connect_bind(|_, item| {
        if let Some(item) = item.downcast_ref::<gtk::ListItem>()
            && let Some(label) = item
                .child()
                .and_then(|content| content.first_child())
                .and_downcast::<gtk::Label>()
        {
            label.set_label(&text(item));
        }
    });
    combo.set_factory(Some(&row));
    combo.set_list_factory(Some(&list));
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

/// What the hotkeys still need, such as setting up or resuming. Home shows
/// it while a setup step is open, Hotkeys whenever there is something to say.
pub struct ShortcutRow {
    pub row: adw::ActionRow,
    pub button: gtk::Button,
}

impl ShortcutRow {
    pub fn new() -> Self {
        let row = row(&tr("Dictation Hotkey"), "", "input-keyboard-symbolic");
        let button = button(&tr("Set Up"));
        row.add_suffix(&button);
        Self { row, button }
    }

    /// Shows the notice's title and text, and the button with `button` as
    /// its label, if there is one.
    pub fn show(&self, title: &str, subtitle: &str, button: Option<&str>) {
        self.row.set_title(title);
        self.row.set_subtitle(subtitle);
        self.button.set_visible(button.is_some());
        if let Some(label) = button {
            self.button.set_label(label);
        }
    }
}
