//! "Dictionary", after the macOS app's page: terms that help engines spell
//! names, corrections that change the text after every transcription, and
//! which engines take the terms.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gio, glib};
use tw_platform::i18n::{tr, tr_with};

use super::{
    LoadFailed, MovedAside, editor_content, error_label, icon_button, name_for_screen_readers,
    open_json, save_json, show_error, spawn,
};
use crate::dictionary::{self, Dictionary, Draft, Entry, ImportError, Invalid, Kind};

/// What an engine does with the dictionary, for "Engine Support".
pub struct Engine {
    pub id: String,
    pub name: String,
    pub support: Support,
}

pub enum Support {
    Terms,
    /// Terms while the plugin's setting `name` is on.
    Setting {
        name: String,
        on: bool,
    },
    CorrectionsOnly,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Filter {
    All,
    Terms,
    Corrections,
}

impl Filter {
    const ALL: [(Filter, &'static str); 3] = [
        (Filter::All, "all"),
        (Filter::Terms, "terms"),
        (Filter::Corrections, "corrections"),
    ];

    fn shows(self, entry: &Entry) -> bool {
        match self {
            Filter::All => true,
            Filter::Terms => entry.kind() == Kind::Term,
            Filter::Corrections => entry.kind() == Kind::Correction,
        }
    }
}

type OnToast = Box<dyn Fn(&str)>;
/// Plugin ID, setting and its new value.
type OnSetting = Box<dyn Fn(&str, &str, bool)>;

pub struct DictionaryPage {
    pub page: adw::PreferencesPage,
    store: Rc<RefCell<Dictionary>>,
    /// Shown instead of everything else but the engines while the file
    /// cannot be read.
    failed: LoadFailed,
    /// Where a damaged file went, until dismissed.
    moved: MovedAside,
    controls: adw::PreferencesGroup,
    search: gtk::SearchEntry,
    filter: adw::ToggleGroup,
    list: adw::PreferencesGroup,
    rows: RefCell<Vec<adw::ActionRow>>,
    /// Shown instead of the list when it is empty.
    empty: adw::StatusPage,
    empty_actions: gtk::Box,
    engines: adw::PreferencesGroup,
    engine_rows: RefCell<Vec<adw::ActionRow>>,
    on_toast: RefCell<Option<OnToast>>,
    on_setting: RefCell<Option<OnSetting>>,
}

impl DictionaryPage {
    pub fn new(store: Rc<RefCell<Dictionary>>) -> Rc<Self> {
        let filter = adw::ToggleGroup::builder()
            .valign(gtk::Align::Center)
            .build();
        for (_, name) in Filter::ALL {
            let label = match name {
                "all" => tr("All"),
                "terms" => tr("Terms"),
                _ => tr("Corrections"),
            };
            filter.add(adw::Toggle::builder().name(name).label(label).build());
        }
        filter.set_active_name(Some("all"));
        filter
            .upcast_ref::<gtk::Widget>()
            .update_property(&[gtk::accessible::Property::Label(&tr("Dictionary filter"))]);
        let add_term = gtk::Button::with_label(&tr("Add Term"));
        let add_correction = gtk::Button::with_label(&tr("Add Correction"));
        add_correction.add_css_class("suggested-action");
        let menu = gio::Menu::new();
        menu.append(Some(&tr("Export…")), Some("dictionary.export"));
        menu.append(Some(&tr("Import…")), Some("dictionary.import"));
        let more = gtk::MenuButton::builder()
            .icon_name("view-more-symbolic")
            .tooltip_text(tr("More"))
            .menu_model(&menu)
            .valign(gtk::Align::Center)
            .build();
        let top = gtk::Box::builder().spacing(6).build();
        top.append(&filter);
        top.append(&gtk::Box::builder().hexpand(true).build());
        top.append(&add_term);
        top.append(&add_correction);
        top.append(&more);
        let search = gtk::SearchEntry::builder()
            .placeholder_text(tr("Search…"))
            .build();
        let controls_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(12)
            .build();
        controls_box.append(&top);
        controls_box.append(&search);
        let controls = adw::PreferencesGroup::builder()
            .description(tr(
                "Terms help only on engines that support transcription-time biasing. \
                 Corrections always run after transcription and apply across engines.",
            ))
            .build();
        controls.add(&controls_box);

        let list = adw::PreferencesGroup::new();
        let empty_actions = gtk::Box::builder()
            .spacing(12)
            .halign(gtk::Align::Center)
            .build();
        let empty_term = gtk::Button::with_label(&tr("Add Term"));
        empty_term.add_css_class("pill");
        let empty_correction = gtk::Button::with_label(&tr("Add Correction"));
        empty_correction.add_css_class("pill");
        empty_correction.add_css_class("suggested-action");
        let empty_import = gtk::Button::builder()
            .label(tr("Import…"))
            .action_name("dictionary.import")
            .build();
        empty_import.add_css_class("pill");
        empty_actions.append(&empty_term);
        empty_actions.append(&empty_correction);
        empty_actions.append(&empty_import);
        let empty = adw::StatusPage::builder()
            .icon_name("tools-check-spelling-symbolic")
            .css_classes(["compact"])
            .build();
        empty.set_child(Some(&empty_actions));
        let empty_group = adw::PreferencesGroup::new();
        empty_group.add(&empty);
        let failed = LoadFailed::new(&tr("The dictionary could not be loaded"));
        let moved = MovedAside::new(&tr("The dictionary file was damaged"));

        let engines = adw::PreferencesGroup::builder()
            .title(tr("Engine Support"))
            .description(tr(
                "Terms depend on engine support. Corrections always run after transcription.",
            ))
            .build();

        let page = adw::PreferencesPage::new();
        page.add(&failed.group);
        page.add(&moved.group);
        page.add(&controls);
        page.add(&list);
        page.add(&empty_group);
        page.add(&engines);

        let this = Rc::new(Self {
            page,
            store,
            failed,
            moved,
            controls,
            search,
            filter,
            list,
            rows: RefCell::default(),
            empty,
            empty_actions,
            engines,
            engine_rows: RefCell::default(),
            on_toast: RefCell::default(),
            on_setting: RefCell::default(),
        });

        let actions = gio::SimpleActionGroup::new();
        let export = gio::SimpleAction::new("export", None);
        export.connect_activate(glib::clone!(
            #[weak]
            this,
            move |_, _| spawn(Rc::clone(&this).export())
        ));
        let import = gio::SimpleAction::new("import", None);
        import.connect_activate(glib::clone!(
            #[weak]
            this,
            move |_, _| spawn(Rc::clone(&this).import())
        ));
        actions.add_action(&export);
        actions.add_action(&import);
        this.page.insert_action_group("dictionary", Some(&actions));

        for (button, kind) in [
            (&add_term, Kind::Term),
            (&add_correction, Kind::Correction),
            (&empty_term, Kind::Term),
            (&empty_correction, Kind::Correction),
        ] {
            button.connect_clicked(glib::clone!(
                #[weak]
                this,
                move |_| Editor::open(&this, kind, None)
            ));
        }
        this.failed.retry.connect_clicked(glib::clone!(
            #[weak]
            this,
            move |_| {
                this.store.borrow_mut().retry_load();
                this.show_entries();
                if this.store.borrow().load_error().is_some() {
                    this.toast(&tr("The file still could not be loaded."));
                }
            }
        ));
        this.moved.dismiss.connect_clicked(glib::clone!(
            #[weak]
            this,
            move |_| {
                this.store.borrow_mut().dismiss_moved_aside();
                this.show_entries();
            }
        ));
        this.search.connect_search_changed(glib::clone!(
            #[weak]
            this,
            move |_| this.show_entries()
        ));
        this.filter.connect_active_name_notify(glib::clone!(
            #[weak]
            this,
            move |_| this.show_entries()
        ));
        this.show_entries();
        this
    }

    pub fn connect_toast(&self, toast: impl Fn(&str) + 'static) {
        *self.on_toast.borrow_mut() = Some(Box::new(toast));
    }

    /// Called when the user turns an engine's terms setting on or off.
    pub fn connect_setting(&self, changed: impl Fn(&str, &str, bool) + 'static) {
        *self.on_setting.borrow_mut() = Some(Box::new(changed));
    }

    fn toast(&self, text: &str) {
        if let Some(toast) = self.on_toast.borrow().as_ref() {
            toast(text);
        }
    }

    fn filter(&self) -> Filter {
        let active = self.filter.active_name();
        Filter::ALL
            .iter()
            .find(|(_, name)| active.as_deref() == Some(*name))
            .map_or(Filter::All, |(filter, _)| *filter)
    }

    /// Shows the entries that match the filter and the search.
    pub fn show_entries(self: &Rc<Self>) {
        for row in self.rows.take() {
            self.list.remove(&row);
        }
        let store = self.store.borrow();
        self.moved.show(store.moved_aside());
        if self.failed.show(store.load_error()) {
            self.controls.set_visible(false);
            self.list.set_visible(false);
            self.empty.set_visible(false);
            return;
        }
        let all = store.entries();
        let query = self.search.text().to_lowercase();
        let filter = self.filter();
        let shown: Vec<&Entry> = all
            .iter()
            .filter(|e| filter.shows(e))
            .filter(|e| {
                query.is_empty()
                    || e.original().to_lowercase().contains(&query)
                    || e.replacement()
                        .is_some_and(|r| r.to_lowercase().contains(&query))
            })
            .collect();
        let mut rows = Vec::with_capacity(shown.len());
        for entry in shown {
            let row = self.entry_row(entry);
            self.list.add(&row);
            rows.push(row);
        }
        let nothing = all.is_empty();
        self.controls.set_visible(!nothing);
        self.list.set_visible(!rows.is_empty());
        self.empty_actions.set_visible(nothing);
        self.empty.set_visible(rows.is_empty());
        if nothing {
            self.empty
                .set_icon_name(Some("tools-check-spelling-symbolic"));
            self.empty.set_title(&tr("No dictionary entries"));
            self.empty.set_description(Some(&tr(
                "Terms help only on engines that support transcription-time biasing. \
                 Corrections always run after transcription and apply across engines.",
            )));
        } else if !query.is_empty() {
            self.empty.set_icon_name(Some("edit-find-symbolic"));
            self.empty.set_title(&tr("No search results"));
            self.empty
                .set_description(Some(&tr("Try a different search term or filter.")));
        } else {
            self.empty
                .set_icon_name(Some("tools-check-spelling-symbolic"));
            self.empty.set_title(&tr("No entries for this filter"));
            self.empty.set_description(None);
        }
        *self.rows.borrow_mut() = rows;
    }

    fn entry_row(self: &Rc<Self>, entry: &Entry) -> adw::ActionRow {
        let row = adw::ActionRow::builder()
            .activatable(true)
            .use_markup(true)
            .build();
        let original = glib::markup_escape_text(entry.original());
        let accessible = match (entry.kind(), entry.replacement()) {
            (Kind::Correction, Some(replacement)) => {
                let shown = if replacement.is_empty() {
                    "\"\"".to_owned()
                } else {
                    replacement.to_owned()
                };
                let wrong = if entry.is_regex() {
                    format!("<tt>{original}</tt>")
                } else {
                    format!("<s>{original}</s>")
                };
                row.set_title(&format!(
                    "{wrong}  →  <b>{}</b>",
                    glib::markup_escape_text(&shown)
                ));
                if replacement.is_empty() {
                    tr_with("{original}, removed", &[("original", entry.original())])
                } else {
                    tr_with(
                        "{original}, replaced with {replacement}",
                        &[("original", entry.original()), ("replacement", replacement)],
                    )
                }
            }
            _ => {
                row.set_title(&original);
                entry.original().to_owned()
            }
        };
        let (kind, kind_class) = match entry.kind() {
            Kind::Term => (tr("Term"), "tw-badge-accent"),
            Kind::Correction => (tr("Correction"), "tw-badge-warning"),
        };
        row.add_prefix(&badge(&kind, Some(kind_class)));
        let mut summary = vec![kind, accessible];
        if entry.is_regex() {
            let label = badge(".*", None);
            label.set_tooltip_text(Some(&tr("Regular expression")));
            row.add_suffix(&label);
            summary.push(tr("Regular expression"));
        }
        if entry.case_sensitive() {
            let label = badge("Aa", None);
            label.set_tooltip_text(Some(&tr("Case sensitive")));
            row.add_suffix(&label);
            summary.push(tr("Case sensitive"));
        }
        name_for_screen_readers(&row, &summary.join(", "));
        let enabled = gtk::Switch::builder()
            .active(entry.enabled())
            .valign(gtk::Align::Center)
            .build();
        enabled.update_property(&[gtk::accessible::Property::Label(&tr_with(
            "Enable {original}",
            &[("original", entry.original())],
        ))]);
        let delete = icon_button(
            "user-trash-symbolic",
            &tr("Delete"),
            &tr_with("Delete {original}", &[("original", entry.original())]),
        );
        row.add_suffix(&enabled);
        row.add_suffix(&delete);
        let id = entry.id.clone();
        enabled.connect_active_notify(glib::clone!(
            #[weak(rename_to = this)]
            self,
            #[strong]
            id,
            move |switch| {
                this.store.borrow_mut().set_enabled(&id, switch.is_active());
                this.save();
            }
        ));
        delete.connect_clicked(glib::clone!(
            #[weak(rename_to = this)]
            self,
            #[strong]
            id,
            move |_| {
                this.store.borrow_mut().delete(&id);
                this.save();
                this.show_entries();
            }
        ));
        let kind = entry.kind();
        row.connect_activated(glib::clone!(
            #[weak(rename_to = this)]
            self,
            move |_| Editor::open(&this, kind, Some(id.clone()))
        ));
        row
    }

    /// Writes the dictionary; returns whether it worked.
    fn save(&self) -> bool {
        match self.store.borrow().save() {
            Ok(()) => true,
            Err(error) => {
                eprintln!("typewhisper: the dictionary cannot be saved: {error}");
                self.toast(&tr("Could not save the dictionary entry."));
                false
            }
        }
    }

    /// Lists the engines and what each does with the terms.
    pub fn show_engines(self: &Rc<Self>, engines: &[Engine]) {
        for row in self.engine_rows.take() {
            self.engines.remove(&row);
        }
        let mut rows = Vec::with_capacity(engines.len());
        for engine in engines {
            let row = adw::ActionRow::builder()
                .title(&engine.name)
                .use_markup(false)
                .build();
            match &engine.support {
                Support::Terms => {
                    row.add_suffix(&badge(&tr("Terms + Corrections"), Some("tw-badge-accent")));
                }
                Support::CorrectionsOnly => {
                    row.set_subtitle(&tr(
                        "This engine currently uses Dictionary Corrections only.",
                    ));
                    row.add_suffix(&badge(&tr("Corrections only"), None));
                }
                Support::Setting { name, on } => {
                    row.set_subtitle(&tr(
                        "Off by default because dictionary terms can make this engine skip \
                         parts of a dictation. Dictionary corrections after transcription \
                         apply either way.",
                    ));
                    let shown = badge("", None);
                    let switch = gtk::Switch::builder()
                        .active(*on)
                        .valign(gtk::Align::Center)
                        .build();
                    show_setting(&shown, *on);
                    row.add_suffix(&shown);
                    row.add_suffix(&switch);
                    row.set_activatable_widget(Some(&switch));
                    name_for_screen_readers(
                        &switch,
                        &tr_with(
                            "Send Dictionary Terms to {engine}",
                            &[("engine", &engine.name)],
                        ),
                    );
                    let (id, setting) = (engine.id.clone(), name.clone());
                    switch.connect_active_notify(glib::clone!(
                        #[weak(rename_to = this)]
                        self,
                        move |switch| {
                            show_setting(&shown, switch.is_active());
                            if let Some(changed) = this.on_setting.borrow().as_ref() {
                                changed(&id, &setting, switch.is_active());
                            }
                        }
                    ));
                }
            }
            self.engines.add(&row);
            rows.push(row);
        }
        self.engines.set_visible(!rows.is_empty());
        *self.engine_rows.borrow_mut() = rows;
    }

    async fn export(self: Rc<Self>) {
        let text = self.store.borrow().export_json();
        if let Err(error) = save_json(&self.page, dictionary::EXPORT_NAME, text).await {
            self.toast(&tr_with(
                "The file could not be saved: {error}",
                &[("error", &error)],
            ));
        }
    }

    async fn import(self: Rc<Self>) {
        let bytes =
            match open_json(&self.page, &tr("Select a dictionary JSON file to import.")).await {
                None => return,
                Some(Err(error)) => {
                    self.toast(&tr_with(
                        "The file could not be read: {error}",
                        &[("error", &error)],
                    ));
                    return;
                }
                Some(Ok(bytes)) => bytes,
            };
        let result = self.store.borrow_mut().import_json(&bytes);
        match result {
            Ok(imported) => {
                if imported.imported > 0 {
                    self.save();
                }
                self.show_entries();
                self.toast(&tr_with(
                    "Entries imported: {imported}. Duplicates skipped: {skipped}.",
                    &[
                        ("imported", &imported.imported.to_string()),
                        ("skipped", &imported.skipped.to_string()),
                    ],
                ));
            }
            Err(error) => self.toast(&import_error_text(&error)),
        }
    }
}

fn show_setting(badge: &gtk::Label, on: bool) {
    if on {
        badge.set_label(&tr("Terms + Corrections"));
        badge.remove_css_class("tw-badge-warning");
        badge.add_css_class("tw-badge-accent");
    } else {
        badge.set_label(&tr("Terms requires plugin setting"));
        badge.remove_css_class("tw-badge-accent");
        badge.add_css_class("tw-badge-warning");
    }
}

/// A small rounded label, such as the kind of an entry.
pub fn badge(text: &str, class: Option<&str>) -> gtk::Label {
    let label = gtk::Label::builder()
        .label(text)
        .valign(gtk::Align::Center)
        .css_classes(["tw-badge", "caption"])
        .build();
    if let Some(class) = class {
        label.add_css_class(class);
    }
    label
}

fn import_error_text(error: &ImportError) -> String {
    match error {
        ImportError::Format | ImportError::TooLarge => {
            tr("The file is not a valid dictionary JSON file.")
        }
        ImportError::Missing(field) => {
            tr_with("Missing required field: {field}", &[("field", field)])
        }
        ImportError::Empty => tr("The file contains no dictionary entries."),
    }
}

/// The dialog that adds or changes an entry.
struct Editor {
    page: Rc<DictionaryPage>,
    dialog: adw::Dialog,
    error: gtk::Label,
    kind: Kind,
    id: Option<String>,
    original: adw::EntryRow,
    replacement: adw::EntryRow,
    regex: adw::SwitchRow,
    case_sensitive: adw::SwitchRow,
    saved: Draft,
    closing: Cell<bool>,
}

impl Editor {
    fn open(page: &Rc<DictionaryPage>, kind: Kind, id: Option<String>) {
        let saved = id
            .as_deref()
            .and_then(|id| page.store.borrow().get(id).cloned())
            .map(|e| Draft {
                original: e.original().to_owned(),
                replacement: e.replacement().unwrap_or_default().to_owned(),
                case_sensitive: e.case_sensitive(),
                is_regex: e.is_regex(),
            })
            .unwrap_or_default();
        let title = match (kind, id.is_some()) {
            (Kind::Term, false) => tr("New Term"),
            (Kind::Correction, false) => tr("New Correction"),
            (Kind::Term, true) => tr("Edit Term"),
            (Kind::Correction, true) => tr("Edit Correction"),
        };
        let original = adw::EntryRow::builder().text(&saved.original).build();
        let replacement = adw::EntryRow::builder()
            .title(tr("Correct Text"))
            .text(&saved.replacement)
            .visible(kind == Kind::Correction)
            .build();
        let regex = adw::SwitchRow::builder()
            .title(tr("Regular expression"))
            .active(saved.is_regex)
            .visible(kind == Kind::Correction)
            .build();
        let case_sensitive = adw::SwitchRow::builder()
            .title(tr("Case sensitive"))
            .active(saved.case_sensitive)
            .build();
        let group = adw::PreferencesGroup::new();
        group.add(&original);
        group.add(&replacement);
        group.add(&regex);
        group.add(&case_sensitive);
        let error = error_label();
        group.add(&error);
        let content = editor_content(&[&group]);
        let cancel = gtk::Button::with_label(&tr("Cancel"));
        let save = gtk::Button::with_label(&tr("Save"));
        save.add_css_class("suggested-action");
        let header = adw::HeaderBar::builder()
            .show_start_title_buttons(false)
            .show_end_title_buttons(false)
            .build();
        header.pack_start(&cancel);
        header.pack_end(&save);
        let view = adw::ToolbarView::new();
        view.add_top_bar(&header);
        view.set_content(Some(&content));
        let dialog = adw::Dialog::builder()
            .title(title)
            .content_width(460)
            .can_close(false)
            .child(&view)
            .default_widget(&save)
            .build();
        let editor = Rc::new(Self {
            page: Rc::clone(page),
            dialog: dialog.clone(),
            error,
            kind,
            id,
            original,
            replacement,
            regex,
            case_sensitive,
            saved,
            closing: Cell::new(false),
        });
        editor.show_original_title();
        editor.regex.connect_active_notify(glib::clone!(
            #[weak]
            editor,
            move |_| {
                editor.show_original_title();
                show_error(&editor.error, None);
            }
        ));
        for entry in [&editor.original, &editor.replacement] {
            entry.set_activates_default(true);
            entry.connect_changed(glib::clone!(
                #[weak]
                editor,
                move |_| show_error(&editor.error, None)
            ));
        }
        cancel.connect_clicked(glib::clone!(
            #[weak]
            editor,
            move |_| spawn(Rc::clone(&editor).close())
        ));
        save.connect_clicked(glib::clone!(
            #[weak]
            editor,
            move |_| editor.save()
        ));
        dialog.connect_close_attempt(glib::clone!(
            #[weak]
            editor,
            move |_| spawn(Rc::clone(&editor).close())
        ));
        // The dialog keeps its editor until it closes.
        let kept = RefCell::new(Some(Rc::clone(&editor)));
        dialog.connect_closed(move |_| drop(kept.take()));
        dialog.present(Some(&page.page));
        editor.original.grab_focus();
    }

    fn show_original_title(&self) {
        self.original
            .set_title(&match (self.kind, self.regex.is_active()) {
                (Kind::Term, _) => tr("Term"),
                (Kind::Correction, false) => tr("Wrong Text"),
                (Kind::Correction, true) => tr("Regex pattern"),
            });
    }

    fn draft(&self) -> Draft {
        let correction = self.kind == Kind::Correction;
        Draft {
            original: self.original.text().to_string(),
            replacement: if correction {
                self.replacement.text().to_string()
            } else {
                String::new()
            },
            case_sensitive: self.case_sensitive.is_active(),
            is_regex: correction && self.regex.is_active(),
        }
    }

    fn save(&self) {
        let draft = self.draft();
        let result = {
            let mut store = self.page.store.borrow_mut();
            match &self.id {
                Some(id) => store.update(id, &draft),
                None => store.add(self.kind, &draft).map(drop),
            }
        };
        if let Err(invalid) = result {
            let text = match invalid {
                Invalid::Empty => tr("Original text cannot be empty"),
                Invalid::Regex => tr("Invalid regular expression."),
                Invalid::Duplicate => {
                    tr("An entry with this original and matching mode already exists.")
                }
            };
            show_error(&self.error, Some(&text));
            return;
        }
        self.page.save();
        self.page.show_entries();
        self.dialog.force_close();
    }

    /// Closes, after asking when there are unsaved changes.
    async fn close(self: Rc<Self>) {
        if self.closing.replace(true) {
            return;
        }
        if self.draft() == self.saved
            || self.draft().original.trim().is_empty() && self.id.is_none()
        {
            self.dialog.force_close();
            return;
        }
        let alert = adw::AlertDialog::new(
            Some(&tr("Discard Changes?")),
            Some(&tr("The changes to this entry are not saved.")),
        );
        alert.add_responses(&[("keep", &tr("Keep Editing")), ("discard", &tr("Discard"))]);
        alert.set_response_appearance("discard", adw::ResponseAppearance::Destructive);
        alert.set_default_response(Some("keep"));
        alert.set_close_response("keep");
        let discard = alert.choose_future(Some(&self.dialog)).await == "discard";
        self.closing.set(false);
        if discard {
            self.dialog.force_close();
        }
    }
}
