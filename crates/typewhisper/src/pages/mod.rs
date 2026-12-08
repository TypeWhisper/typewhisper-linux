//! The pages of the settings window that have content, and the rows that more
//! than one page shows.

pub mod advanced;
pub mod appearance;
pub mod dictation;
pub mod dictionary;
pub mod discover;
pub mod engine;
pub mod file_engine;
pub mod file_transcription;
pub mod general;
pub mod history;
pub mod home;
pub mod hotkeys;
pub mod job;
pub mod license;
pub mod microphone;
pub mod plugin;
pub mod premium;
pub mod recorder;
pub mod recovery;
pub mod snippets;
pub mod sound;
pub mod spoken_language;
pub mod statistics;
pub mod watch_folder;
pub mod workflows;

use std::path::Path;

use adw::prelude::*;
use gtk::{gio, glib};
use tw_platform::i18n::{tr, tr_with};

use crate::announce;
use crate::dictionary::{LoadError, LoadProblem};

/// A row with an icon. Titles and subtitles show text from the desktop, from
/// errors and from dictations, none of which is markup.
///
/// A subtitle with "<" or "&" given to the builder makes GTK warn that it is
/// no valid markup, even with `use_markup(false)`: the row hands it to its
/// label before `use-markup` reaches that. Such subtitles are set once the
/// row is built. A title before `use_markup` in the builder is fine.
pub fn row(title: &str, subtitle: &str, icon: &str) -> adw::ActionRow {
    let row = adw::ActionRow::builder()
        .title(title)
        .use_markup(false)
        .build();
    row.set_subtitle(subtitle);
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

/// A flat button with an icon, a tooltip and a label for screen readers.
pub fn icon_button(icon: &str, tooltip: &str, label: &str) -> gtk::Button {
    let button = gtk::Button::builder()
        .icon_name(icon)
        .tooltip_text(tooltip)
        .valign(gtk::Align::Center)
        .build();
    button.add_css_class("flat");
    button.update_property(&[gtk::accessible::Property::Label(label)]);
    button
}

/// Names `widget` for screen readers. GTK and libadwaita name a row or a
/// button after the text it shows, which beats a label set without this.
pub fn name_for_screen_readers(widget: &impl IsA<gtk::Widget>, name: &str) {
    let widget = widget.upcast_ref::<gtk::Widget>();
    widget.reset_relation(gtk::AccessibleRelation::LabelledBy);
    widget.update_property(&[gtk::accessible::Property::Label(name)]);
}

/// The content of an editor dialog: its groups without a scrolled page, so
/// that the dialog grows when an [`error_label`] appears.
pub fn editor_content(groups: &[&adw::PreferencesGroup]) -> gtk::Box {
    let content = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(24)
        .margin_top(12)
        .margin_bottom(24)
        .margin_start(12)
        .margin_end(12)
        .build();
    for group in groups {
        content.append(*group);
    }
    content
}

/// A line under an editor's fields that says why it cannot save yet.
pub fn error_label() -> gtk::Label {
    gtk::Label::builder()
        .wrap(true)
        .xalign(0.0)
        .margin_top(12)
        .css_classes(["error"])
        .visible(false)
        .build()
}

/// Shows `text` in an [`error_label`] and reads it out, or hides the label.
pub fn show_error(label: &gtk::Label, text: Option<&str>) {
    label.set_visible(text.is_some());
    if let Some(text) = text {
        label.set_label(text);
        announce::say(label, text, gtk::AccessibleAnnouncementPriority::High);
    }
}

/// What the Dictionary and Snippets pages show instead of their entries
/// while their file cannot be read.
pub struct LoadFailed {
    pub group: adw::PreferencesGroup,
    status: adw::StatusPage,
    pub retry: gtk::Button,
}

impl LoadFailed {
    pub fn new(title: &str) -> Self {
        let retry = gtk::Button::builder()
            .label(tr("Try Again"))
            .halign(gtk::Align::Center)
            .css_classes(["pill"])
            .build();
        let status = adw::StatusPage::builder()
            .icon_name("dialog-warning-symbolic")
            .title(title)
            .css_classes(["compact"])
            .child(&retry)
            .build();
        let group = adw::PreferencesGroup::new();
        group.add(&status);
        group.set_visible(false);
        Self {
            group,
            status,
            retry,
        }
    }

    /// Shows `error`, or hides itself without one. Returns whether it shows.
    pub fn show(&self, error: Option<&LoadError>) -> bool {
        self.group.set_visible(error.is_some());
        if let Some(error) = error {
            // The description is markup; a path may hold `&` or `<`.
            let text = load_error_text(error);
            self.status
                .set_description(Some(&glib::markup_escape_text(&text)));
        }
        error.is_some()
    }
}

fn load_error_text(error: &LoadError) -> String {
    let path = error.path.display().to_string();
    let reason = match &error.problem {
        LoadProblem::NoFolder(reason) => {
            return format!(
                "{}\n\n{}",
                tr_with(
                    "TypeWhisper could not open its data folder: {error}",
                    &[("error", reason)],
                ),
                tr("TypeWhisper saves no changes here until the problem is fixed.")
            );
        }
        LoadProblem::Unreadable(reason) => tr_with(
            "TypeWhisper could not read {path}: {error}",
            &[("path", &path), ("error", reason)],
        ),
        LoadProblem::Damaged(reason) => tr_with(
            "{path} is damaged and could not be moved aside: {error}",
            &[("path", &path), ("error", reason)],
        ),
    };
    format!(
        "{reason}\n\n{}",
        tr(
            "TypeWhisper leaves the file as it is and saves no changes here until the problem is fixed."
        )
    )
}

/// What the Dictionary and Snippets pages show after their file was
/// damaged and moved aside, until it is dismissed: where it is now.
pub struct MovedAside {
    pub group: adw::PreferencesGroup,
    row: adw::ActionRow,
    pub dismiss: gtk::Button,
}

impl MovedAside {
    pub fn new(title: &str) -> Self {
        let row = adw::ActionRow::builder()
            .title(title)
            .use_markup(false)
            .subtitle_selectable(true)
            .build();
        let icon = gtk::Image::from_icon_name("dialog-warning-symbolic");
        icon.add_css_class("warning");
        row.add_prefix(&icon);
        let dismiss = icon_button("window-close-symbolic", &tr("Dismiss"), &tr("Dismiss"));
        row.add_suffix(&dismiss);
        let group = adw::PreferencesGroup::new();
        group.add(&row);
        group.set_visible(false);
        Self {
            group,
            row,
            dismiss,
        }
    }

    /// Shows where the damaged file is now, or hides itself.
    pub fn show(&self, aside: Option<&Path>) {
        self.group.set_visible(aside.is_some());
        if let Some(aside) = aside {
            self.row.set_subtitle(&tr_with(
                "TypeWhisper moved it to {path} and started a new, empty one.",
                &[("path", &aside.display().to_string())],
            ));
        }
    }
}

fn json_filters() -> gio::ListStore {
    let filter = gtk::FileFilter::new();
    filter.set_name(Some(&tr("JSON files")));
    filter.add_mime_type("application/json");
    filter.add_suffix("json");
    let filters = gio::ListStore::new::<gtk::FileFilter>();
    filters.append(&filter);
    filters
}

/// Asks where to save `text`, offering `name`, and writes it there. Closing
/// the dialog is no error.
pub async fn save_json(
    parent: &impl IsA<gtk::Widget>,
    name: &str,
    text: String,
) -> Result<(), String> {
    let window = parent.root().and_downcast::<gtk::Window>();
    let dialog = gtk::FileDialog::builder()
        .modal(true)
        .initial_name(name)
        .filters(&json_filters())
        .build();
    let Ok(file) = dialog.save_future(window.as_ref()).await else {
        return Ok(());
    };
    file.replace_contents_future(
        text.into_bytes(),
        None,
        false,
        gio::FileCreateFlags::REPLACE_DESTINATION,
    )
    .await
    .map(drop)
    .map_err(|(_, error)| error.message().to_owned())
}

/// Asks for a JSON file and reads it, or `None` when the dialog was closed.
pub async fn open_json(
    parent: &impl IsA<gtk::Widget>,
    title: &str,
) -> Option<Result<Vec<u8>, String>> {
    let window = parent.root().and_downcast::<gtk::Window>();
    let dialog = gtk::FileDialog::builder()
        .title(title)
        .modal(true)
        .filters(&json_filters())
        .build();
    let file = dialog.open_future(window.as_ref()).await.ok()?;
    Some(
        file.load_contents_future()
            .await
            .map(|(bytes, _)| bytes.to_vec())
            .map_err(|error| error.message().to_owned()),
    )
}

/// Runs `future` on the main loop; the window's pages do their file work so.
pub fn spawn(future: impl std::future::Future<Output = ()> + 'static) {
    glib::spawn_future_local(future);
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
        .visible(false)
        .build();
    pill.add_css_class("success");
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
