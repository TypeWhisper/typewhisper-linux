//! "Snippets", after the macOS app's page: spoken triggers that expand into
//! longer text, with placeholders for the date, the time and the clipboard.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gio, glib};
use tw_platform::i18n::{tr, tr_with};

use super::dictionary::badge;
use super::{
    LoadFailed, MovedAside, editor_content, error_label, icon_button, name_for_screen_readers,
    open_json, save_json, show_error, spawn,
};
use crate::snippets::{self, Draft, ImportError, Invalid, Snippet, Snippets};

type OnToast = Box<dyn Fn(&str)>;

pub struct SnippetsPage {
    pub page: adw::PreferencesPage,
    store: Rc<RefCell<Snippets>>,
    /// Shown instead of the snippets while the file cannot be read.
    failed: LoadFailed,
    /// Where a damaged file went, until dismissed.
    moved: MovedAside,
    controls: adw::PreferencesGroup,
    list: adw::PreferencesGroup,
    rows: RefCell<Vec<adw::ActionRow>>,
    empty: adw::StatusPage,
    on_toast: RefCell<Option<OnToast>>,
}

impl SnippetsPage {
    pub fn new(store: Rc<RefCell<Snippets>>) -> Rc<Self> {
        let add = gtk::Button::builder()
            .label(tr("Add Snippet"))
            .valign(gtk::Align::Center)
            .build();
        add.add_css_class("suggested-action");
        let menu = gio::Menu::new();
        menu.append(Some(&tr("Export…")), Some("snippets.export"));
        menu.append(Some(&tr("Import…")), Some("snippets.import"));
        let more = gtk::MenuButton::builder()
            .icon_name("view-more-symbolic")
            .tooltip_text(tr("More"))
            .menu_model(&menu)
            .valign(gtk::Align::Center)
            .build();
        let actions_box = gtk::Box::builder().spacing(6).build();
        actions_box.append(&add);
        actions_box.append(&more);
        let description =
            tr("Create snippets to automatically expand short triggers into longer text");
        let controls = adw::PreferencesGroup::builder()
            .description(&description)
            .header_suffix(&actions_box)
            .build();
        let list = adw::PreferencesGroup::new();
        controls.set_visible(false);

        let empty_add = gtk::Button::with_label(&tr("Add Snippet"));
        empty_add.add_css_class("pill");
        empty_add.add_css_class("suggested-action");
        let empty_import = gtk::Button::builder()
            .label(tr("Import…"))
            .action_name("snippets.import")
            .build();
        empty_import.add_css_class("pill");
        let empty_actions = gtk::Box::builder()
            .spacing(12)
            .halign(gtk::Align::Center)
            .build();
        empty_actions.append(&empty_add);
        empty_actions.append(&empty_import);
        let empty = adw::StatusPage::builder()
            .icon_name("accessories-text-editor-symbolic")
            .title(tr("No snippets yet"))
            .description(&description)
            .css_classes(["compact"])
            .child(&empty_actions)
            .build();
        let empty_group = adw::PreferencesGroup::new();
        empty_group.add(&empty);
        let failed = LoadFailed::new(&tr("The snippets could not be loaded"));
        let moved = MovedAside::new(&tr("The snippets file was damaged"));

        let page = adw::PreferencesPage::new();
        page.add(&failed.group);
        page.add(&moved.group);
        page.add(&controls);
        page.add(&list);
        page.add(&empty_group);
        let this = Rc::new(Self {
            page,
            store,
            failed,
            moved,
            controls,
            list,
            rows: RefCell::default(),
            empty,
            on_toast: RefCell::default(),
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
        this.page.insert_action_group("snippets", Some(&actions));
        this.failed.retry.connect_clicked(glib::clone!(
            #[weak]
            this,
            move |_| {
                this.store.borrow_mut().retry_load();
                this.show_snippets();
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
                this.show_snippets();
            }
        ));
        for button in [&add, &empty_add] {
            button.connect_clicked(glib::clone!(
                #[weak]
                this,
                move |_| Editor::open(&this, None)
            ));
        }
        this.show_snippets();
        this
    }

    pub fn connect_toast(&self, toast: impl Fn(&str) + 'static) {
        *self.on_toast.borrow_mut() = Some(Box::new(toast));
    }

    fn toast(&self, text: &str) {
        if let Some(toast) = self.on_toast.borrow().as_ref() {
            toast(text);
        }
    }

    pub fn show_snippets(self: &Rc<Self>) {
        for row in self.rows.take() {
            self.list.remove(&row);
        }
        self.moved.show(self.store.borrow().moved_aside());
        if self.failed.show(self.store.borrow().load_error()) {
            self.controls.set_visible(false);
            self.list.set_visible(false);
            self.empty.set_visible(false);
            return;
        }
        let rows: Vec<adw::ActionRow> = self
            .store
            .borrow()
            .all()
            .iter()
            .map(|snippet| self.snippet_row(snippet))
            .collect();
        for row in &rows {
            self.list.add(row);
        }
        let nothing = rows.is_empty();
        self.controls.set_visible(!nothing);
        self.list.set_visible(!nothing);
        self.empty.set_visible(nothing);
        *self.rows.borrow_mut() = rows;
    }

    fn snippet_row(self: &Rc<Self>, snippet: &Snippet) -> adw::ActionRow {
        // One line of the replacement, as on macOS.
        let replacement: String = snippet.replacement().lines().collect::<Vec<_>>().join(" ");
        let row = adw::ActionRow::builder()
            .title(&replacement)
            .title_lines(1)
            .use_markup(false)
            .activatable(true)
            .build();
        let trigger = badge(snippet.trigger(), Some("tw-badge-accent"));
        trigger.add_css_class("monospace");
        trigger.set_ellipsize(gtk::pango::EllipsizeMode::End);
        trigger.set_max_width_chars(24);
        // Each prefix goes in front of the earlier ones.
        let arrow = gtk::Label::builder()
            .label("→")
            .css_classes(["dim-label"])
            .build();
        row.add_prefix(&arrow);
        row.add_prefix(&trigger);
        let mut summary = tr_with(
            "{trigger}, expands to {replacement}",
            &[
                ("trigger", snippet.trigger()),
                ("replacement", snippet.replacement()),
            ],
        );
        if snippet.case_sensitive() {
            let label = badge("Aa", None);
            label.set_tooltip_text(Some(&tr("Case sensitive")));
            row.add_suffix(&label);
            summary = format!("{summary}, {}", tr("Case sensitive"));
        }
        name_for_screen_readers(&row, &summary);
        let enabled = gtk::Switch::builder()
            .active(snippet.enabled())
            .valign(gtk::Align::Center)
            .build();
        enabled.update_property(&[gtk::accessible::Property::Label(&tr_with(
            "Enable {original}",
            &[("original", snippet.trigger())],
        ))]);
        let delete = icon_button(
            "user-trash-symbolic",
            &tr("Delete"),
            &tr_with("Delete {original}", &[("original", snippet.trigger())]),
        );
        row.add_suffix(&enabled);
        row.add_suffix(&delete);
        let id = snippet.id.clone();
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
                this.show_snippets();
            }
        ));
        row.connect_activated(glib::clone!(
            #[weak(rename_to = this)]
            self,
            move |_| Editor::open(&this, Some(id.clone()))
        ));
        row
    }

    fn save(&self) -> bool {
        match self.store.borrow().save() {
            Ok(()) => true,
            Err(error) => {
                eprintln!("typewhisper: the snippets cannot be saved: {error}");
                self.toast(&tr("Could not save the snippet."));
                false
            }
        }
    }

    async fn export(self: Rc<Self>) {
        let text = self.store.borrow().export_json();
        if let Err(error) = save_json(&self.page, snippets::EXPORT_NAME, text).await {
            self.toast(&tr_with(
                "The file could not be saved: {error}",
                &[("error", &error)],
            ));
        }
    }

    async fn import(self: Rc<Self>) {
        let bytes = match open_json(&self.page, &tr("Select a snippets JSON file to import.")).await
        {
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
                self.show_snippets();
                self.toast(&tr_with(
                    "Entries imported: {imported}. Duplicates skipped: {skipped}.",
                    &[
                        ("imported", &imported.imported.to_string()),
                        ("skipped", &imported.skipped.to_string()),
                    ],
                ));
            }
            Err(ImportError::Missing(field)) => self.toast(&tr_with(
                "Missing required field: {field}",
                &[("field", field)],
            )),
            Err(ImportError::Empty) => self.toast(&tr("The file contains no snippets.")),
            Err(ImportError::Format | ImportError::TooLarge) => {
                self.toast(&tr("The file is not a valid snippets JSON file."));
            }
        }
    }
}

/// The dialog that adds or changes a snippet.
struct Editor {
    page: Rc<SnippetsPage>,
    dialog: adw::Dialog,
    error: gtk::Label,
    id: Option<String>,
    trigger: adw::EntryRow,
    replacement: gtk::TextBuffer,
    case_sensitive: adw::SwitchRow,
    save: gtk::Button,
    saved: Draft,
    closing: Cell<bool>,
}

impl Editor {
    fn open(page: &Rc<SnippetsPage>, id: Option<String>) {
        let saved = id
            .as_deref()
            .and_then(|id| page.store.borrow().get(id).cloned())
            .map(|s| Draft {
                trigger: s.trigger().to_owned(),
                replacement: s.replacement().to_owned(),
                case_sensitive: s.case_sensitive(),
            })
            .unwrap_or_default();
        let trigger = adw::EntryRow::builder()
            .title(tr("Trigger"))
            .text(&saved.trigger)
            .build();
        let case_sensitive = adw::SwitchRow::builder()
            .title(tr("Case sensitive"))
            .active(saved.case_sensitive)
            .build();
        let trigger_group = adw::PreferencesGroup::new();
        trigger_group.add(&trigger);
        trigger_group.add(&case_sensitive);

        let replacement = gtk::TextBuffer::new(None);
        replacement.set_text(&saved.replacement);
        let view = gtk::TextView::builder()
            .buffer(&replacement)
            .wrap_mode(gtk::WrapMode::WordChar)
            .accepts_tab(false)
            .top_margin(10)
            .bottom_margin(10)
            .left_margin(12)
            .right_margin(12)
            .css_classes(["card"])
            .height_request(110)
            .build();
        view.update_property(&[gtk::accessible::Property::Label(&tr("Replacement"))]);
        let replacement_group = adw::PreferencesGroup::builder()
            .title(tr("Replacement"))
            .build();
        replacement_group.add(&view);

        let now = glib::DateTime::now_local().ok();
        let example = |placeholder: &str| {
            now.as_ref()
                .map(|now| snippets::expand(placeholder, now, ""))
                .unwrap_or_default()
        };
        let placeholders = adw::PreferencesGroup::builder()
            .title(tr("Dynamic Placeholders"))
            .description(tr("Click to insert a placeholder:"))
            .build();
        for (placeholder, title, sample) in [
            (snippets::DATE, tr("Date"), example(snippets::DATE)),
            (snippets::TIME, tr("Time"), example(snippets::TIME)),
            (
                snippets::CLIPBOARD,
                tr("Clipboard"),
                tr("Clipboard content"),
            ),
        ] {
            let row = adw::ActionRow::builder()
                .title(&title)
                .subtitle(tr_with("e.g. {example}", &[("example", &sample)]))
                .use_markup(false)
                .build();
            let insert = gtk::Button::builder()
                .label(placeholder)
                .valign(gtk::Align::Center)
                .tooltip_text(tr("Click to insert"))
                .build();
            insert.add_css_class("monospace");
            row.add_suffix(&insert);
            row.set_activatable_widget(Some(&insert));
            name_for_screen_readers(
                &insert,
                &tr_with("Insert {name} placeholder", &[("name", &title)]),
            );
            insert.connect_clicked(glib::clone!(
                #[weak]
                replacement,
                #[weak]
                view,
                move |_| {
                    replacement.insert_at_cursor(placeholder);
                    view.grab_focus();
                }
            ));
            placeholders.add(&row);
        }

        let error = error_label();
        trigger_group.add(&error);
        let content = editor_content(&[&trigger_group, &replacement_group, &placeholders]);
        let cancel = gtk::Button::with_label(&tr("Cancel"));
        let save = gtk::Button::with_label(&tr("Save"));
        save.add_css_class("suggested-action");
        let header = adw::HeaderBar::builder()
            .show_start_title_buttons(false)
            .show_end_title_buttons(false)
            .build();
        header.pack_start(&cancel);
        header.pack_end(&save);
        let toolbar = adw::ToolbarView::new();
        toolbar.add_top_bar(&header);
        toolbar.set_content(Some(&content));
        let dialog = adw::Dialog::builder()
            .title(if id.is_some() {
                tr("Edit Snippet")
            } else {
                tr("New Snippet")
            })
            .content_width(480)
            .can_close(false)
            .child(&toolbar)
            .build();
        let editor = Rc::new(Self {
            page: Rc::clone(page),
            dialog: dialog.clone(),
            error,
            id,
            trigger,
            replacement,
            case_sensitive,
            save: save.clone(),
            saved,
            closing: Cell::new(false),
        });
        editor.show_save();
        editor.trigger.connect_changed(glib::clone!(
            #[weak]
            editor,
            move |_| editor.show_save()
        ));
        editor.replacement.connect_changed(glib::clone!(
            #[weak]
            editor,
            move |_| editor.show_save()
        ));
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
        let kept = RefCell::new(Some(Rc::clone(&editor)));
        dialog.connect_closed(move |_| drop(kept.take()));
        dialog.present(Some(&page.page));
        editor.trigger.grab_focus();
    }

    fn draft(&self) -> Draft {
        let (start, end) = self.replacement.bounds();
        Draft {
            trigger: self.trigger.text().to_string(),
            replacement: self.replacement.text(&start, &end, false).to_string(),
            case_sensitive: self.case_sensitive.is_active(),
        }
    }

    /// Saving needs a trigger and a replacement, as on macOS.
    fn show_save(&self) {
        show_error(&self.error, None);
        let draft = self.draft();
        self.save
            .set_sensitive(!draft.trigger.is_empty() && !draft.replacement.is_empty());
    }

    fn save(&self) {
        let draft = self.draft();
        let result = {
            let mut store = self.page.store.borrow_mut();
            match &self.id {
                Some(id) => store.update(id, &draft),
                None => store.add(&draft).map(drop),
            }
        };
        if let Err(invalid) = result {
            let text = match invalid {
                Invalid::Empty => tr("Trigger and replacement cannot be empty"),
                Invalid::Duplicate => tr("A snippet with this trigger already exists."),
            };
            show_error(&self.error, Some(&text));
            return;
        }
        self.page.save();
        self.page.show_snippets();
        self.dialog.force_close();
    }

    async fn close(self: Rc<Self>) {
        if self.closing.replace(true) {
            return;
        }
        let draft = self.draft();
        if draft == self.saved
            || self.id.is_none() && draft.trigger.is_empty() && draft.replacement.is_empty()
        {
            self.dialog.force_close();
            return;
        }
        let alert = adw::AlertDialog::new(
            Some(&tr("Discard Changes?")),
            Some(&tr("The changes to this snippet are not saved.")),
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
