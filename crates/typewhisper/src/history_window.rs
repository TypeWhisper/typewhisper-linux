//! The History window, as in the macOS and Windows apps: the entries on the
//! left with a search field, the chosen one on the right, where its text can
//! be edited, copied, exported, played back and deleted.
//!
//! The app owns History and hands the window its entries whenever they
//! change; edits and deletions go back as requests.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use adw::prelude::*;
use gtk::{gio, glib};
use tw_platform::audio::SAMPLE_RATE;
use tw_platform::i18n::tr;
use tw_platform::sound::{self, Clip, Playback};

use crate::history::{self, Format, Record, Shown, Timestamp};
use crate::recovery;

/// Narrower windows show the list or an entry, not both.
const NARROW: f64 = 600.0;
/// How often the playback position updates.
const PLAYBACK_TICK: Duration = Duration::from_millis(200);

/// An entry, with what the app looked up for it.
#[derive(Clone, Debug)]
pub struct Entry {
    pub record: Record,
    /// The recording's file, while it is there.
    pub audio: Option<PathBuf>,
    /// The engine's name.
    pub engine: String,
}

/// What the window asks of the app.
pub enum Request {
    SaveText { id: String, text: String },
    Delete(String),
}

/// Where the window's requests go; the answer is whether the app did it.
type Listener<T> = RefCell<Option<Box<dyn Fn(T) -> bool>>>;

/// A row of the list.
struct Row {
    id: String,
    preview: String,
    meta: String,
    audio: bool,
}

/// What happens to an entry's edited text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Unsaved {
    Save,
    Discard,
    Keep,
}

/// Does what the user answered about the edited text. A save that fails
/// keeps the text, so that leaving the entry cannot lose it.
fn settle(answer: Unsaved, save: impl FnOnce() -> bool, discard: impl FnOnce()) -> Unsaved {
    match answer {
        Unsaved::Save => {
            if save() {
                Unsaved::Save
            } else {
                Unsaved::Keep
            }
        }
        Unsaved::Keep => Unsaved::Keep,
        Unsaved::Discard => {
            discard();
            Unsaved::Discard
        }
    }
}

/// Numbers each Play, so that a recording still being read when playback
/// stops, or when Play is pressed again, does not start.
#[derive(Default)]
struct Tickets(Cell<u64>);

impl Tickets {
    /// A new ticket; those issued before are no longer valid.
    fn issue(&self) -> u64 {
        let ticket = self.0.get().wrapping_add(1);
        self.0.set(ticket);
        ticket
    }

    fn cancel(&self) {
        self.issue();
    }

    fn valid(&self, ticket: u64) -> bool {
        self.0.get() == ticket
    }
}

pub struct HistoryWindow {
    pub window: adw::Window,
    toasts: adw::ToastOverlay,
    split: adw::NavigationSplitView,
    search: gtk::SearchEntry,
    store: gio::ListStore,
    selection: gtk::SingleSelection,
    list_stack: gtk::Stack,
    content: adw::NavigationPage,
    detail_stack: gtk::Stack,
    when: gtk::Label,
    meta: gtk::Label,
    audio_bar: gtk::Box,
    play: gtk::Button,
    position: gtk::Label,
    text: gtk::TextView,
    edit_bar: gtk::Revealer,
    language: adw::ActionRow,
    engine: adw::ActionRow,
    model: adw::ActionRow,
    words: adw::ActionRow,
    app: adw::ActionRow,
    detail_actions: Vec<gtk::Widget>,
    /// Every entry, newest first.
    entries: RefCell<Vec<Entry>>,
    /// The entry on the right.
    shown: RefCell<Option<String>>,
    /// Set while the window changes the text or the selection itself.
    filling: Cell<bool>,
    playback: RefCell<Option<(Playback, glib::SourceId)>>,
    /// The Play whose recording is being read.
    playback_tickets: Tickets,
    requests: Listener<Request>,
}

impl HistoryWindow {
    pub fn new(application: &adw::Application) -> Rc<Self> {
        // The list.
        let search = gtk::SearchEntry::builder()
            .placeholder_text(tr("Search History"))
            .hexpand(true)
            .build();
        search.update_property(&[gtk::accessible::Property::Label(&tr("Search History"))]);
        let search_bar = gtk::Box::builder()
            .margin_start(12)
            .margin_end(12)
            .margin_bottom(6)
            .build();
        search_bar.append(&search);
        let store = gio::ListStore::new::<glib::BoxedAnyObject>();
        let selection = gtk::SingleSelection::builder()
            .model(&store)
            .autoselect(false)
            .can_unselect(true)
            .build();
        let factory = gtk::SignalListItemFactory::new();
        factory.connect_setup(|_, item| {
            let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
                return;
            };
            let preview = gtk::Label::builder()
                .xalign(0.0)
                .wrap(true)
                .wrap_mode(gtk::pango::WrapMode::WordChar)
                .lines(2)
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .build();
            let meta = gtk::Label::builder()
                .xalign(0.0)
                .hexpand(true)
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .css_classes(["caption", "dim-label"])
                .build();
            let audio = gtk::Image::builder()
                .icon_name("audio-x-generic-symbolic")
                .css_classes(["dim-label"])
                .tooltip_text(tr("Audio available"))
                .build();
            let line = gtk::Box::builder().spacing(6).build();
            line.append(&meta);
            line.append(&audio);
            let content = gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .spacing(3)
                .margin_top(9)
                .margin_bottom(9)
                .margin_start(6)
                .margin_end(6)
                .build();
            content.append(&preview);
            content.append(&line);
            item.set_child(Some(&content));
        });
        factory.connect_bind(|_, item| {
            let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
                return;
            };
            let (Some(object), Some(content)) = (
                item.item().and_downcast::<glib::BoxedAnyObject>(),
                item.child(),
            ) else {
                return;
            };
            let row = object.borrow::<Row>();
            let preview = content.first_child().and_downcast::<gtk::Label>();
            let line = content.last_child();
            let meta = line
                .as_ref()
                .and_then(|l| l.first_child())
                .and_downcast::<gtk::Label>();
            let audio = line.as_ref().and_then(|l| l.last_child());
            if let (Some(preview), Some(meta), Some(audio)) = (preview, meta, audio) {
                preview.set_label(&row.preview);
                meta.set_label(&row.meta);
                audio.set_visible(row.audio);
            }
        });
        let list = gtk::ListView::builder()
            .model(&selection)
            .factory(&factory)
            .single_click_activate(true)
            .build();
        list.add_css_class("navigation-sidebar");
        list.update_property(&[gtk::accessible::Property::Label(&tr("History"))]);
        let list_stack = gtk::Stack::new();
        list_stack.add_named(
            &gtk::ScrolledWindow::builder()
                .hscrollbar_policy(gtk::PolicyType::Never)
                .vexpand(true)
                .child(&list)
                .build(),
            Some("list"),
        );
        list_stack.add_named(
            &adw::StatusPage::builder()
                .icon_name("document-open-recent-symbolic")
                .title(tr("No History Yet"))
                .description(tr("Your saved transcriptions will appear here."))
                .css_classes(["compact"])
                .build(),
            Some("empty"),
        );
        list_stack.add_named(
            &adw::StatusPage::builder()
                .icon_name("system-search-symbolic")
                .title(tr("No Results"))
                .description(tr(
                    "No history entries match the current search and filters.",
                ))
                .css_classes(["compact"])
                .build(),
            Some("no-results"),
        );
        let export_all = gio::Menu::new();
        for format in Format::ALL {
            export_all.append(
                Some(&format.title()),
                Some(&format!("history.export-shown::{}", format.extension())),
            );
        }
        let list_menu = gio::Menu::new();
        list_menu.append_submenu(Some(&tr("Export as…")), &export_all);
        let list_menu_button = gtk::MenuButton::builder()
            .icon_name("view-more-symbolic")
            .tooltip_text(tr("Export as…"))
            .menu_model(&list_menu)
            .build();
        let sidebar_header = adw::HeaderBar::new();
        sidebar_header.pack_end(&list_menu_button);
        let sidebar_view = adw::ToolbarView::new();
        sidebar_view.add_top_bar(&sidebar_header);
        sidebar_view.add_top_bar(&search_bar);
        sidebar_view.set_content(Some(&list_stack));
        let sidebar = adw::NavigationPage::builder()
            .title(tr("History"))
            .child(&sidebar_view)
            .build();

        // The entry.
        let when = gtk::Label::builder()
            .xalign(0.0)
            .wrap(true)
            .selectable(true)
            .css_classes(["title-3"])
            .build();
        let meta = gtk::Label::builder()
            .xalign(0.0)
            .wrap(true)
            .css_classes(["dim-label"])
            .build();
        let play = gtk::Button::builder()
            .icon_name("media-playback-start-symbolic")
            .tooltip_text(tr("Play"))
            .valign(gtk::Align::Center)
            .build();
        play.add_css_class("circular");
        let position = gtk::Label::builder()
            .css_classes(["numeric", "dim-label"])
            .build();
        let audio_bar = gtk::Box::builder().spacing(12).build();
        audio_bar.append(&play);
        audio_bar.append(&position);
        let text = gtk::TextView::builder()
            .wrap_mode(gtk::WrapMode::WordChar)
            .top_margin(12)
            .bottom_margin(12)
            .left_margin(12)
            .right_margin(12)
            .height_request(160)
            // Replaces the text view's own `view` class on purpose: its
            // background would cover the card's.
            .css_classes(["card"])
            .build();
        text.update_property(&[gtk::accessible::Property::Label(&tr("Transcription"))]);
        let discard = gtk::Button::with_label(&tr("Discard"));
        let save = gtk::Button::with_label(&tr("Save"));
        save.add_css_class("suggested-action");
        let edit_buttons = gtk::Box::builder()
            .spacing(6)
            .halign(gtk::Align::End)
            .build();
        edit_buttons.append(&discard);
        edit_buttons.append(&save);
        let edit_bar = gtk::Revealer::builder()
            .child(&edit_buttons)
            .transition_type(gtk::RevealerTransitionType::SlideDown)
            .build();
        let property = |title: String| {
            adw::ActionRow::builder()
                .title(title)
                .use_markup(false)
                .subtitle_selectable(true)
                .css_classes(["property"])
                .build()
        };
        let language = property(tr("Language"));
        let engine = property(tr("Engine"));
        let model = property(tr("Model"));
        let words = property(tr("Words"));
        let app = property(tr("App"));
        let details = adw::PreferencesGroup::builder()
            .title(tr("Details"))
            .build();
        for row in [&language, &engine, &model, &words, &app] {
            details.add(row);
        }
        let body = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(12)
            .margin_top(18)
            .margin_bottom(24)
            .margin_start(12)
            .margin_end(12)
            .build();
        let heading = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(3)
            .build();
        heading.append(&when);
        heading.append(&meta);
        body.append(&heading);
        body.append(&audio_bar);
        body.append(&text);
        body.append(&edit_bar);
        body.append(&details);
        let entry_view = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .child(&adw::Clamp::builder().maximum_size(720).child(&body).build())
            .build();
        let detail_stack = gtk::Stack::new();
        detail_stack.add_named(
            &adw::StatusPage::builder()
                .icon_name("document-open-recent-symbolic")
                .title(tr("Select an Entry"))
                .description(tr(
                    "Choose an entry to read and edit its text or inspect its details.",
                ))
                .build(),
            Some("none"),
        );
        detail_stack.add_named(&entry_view, Some("entry"));
        let copy = gtk::Button::builder()
            .icon_name("edit-copy-symbolic")
            .tooltip_text(tr("Copy"))
            .action_name("history.copy")
            .build();
        let export_entry = gio::Menu::new();
        for format in Format::ALL {
            export_entry.append(
                Some(&format.title()),
                Some(&format!("history.export-entry::{}", format.extension())),
            );
        }
        let export = gtk::MenuButton::builder()
            .icon_name("document-save-as-symbolic")
            .tooltip_text(tr("Export as…"))
            .menu_model(&export_entry)
            .build();
        let delete = gtk::Button::builder()
            .icon_name("user-trash-symbolic")
            .tooltip_text(tr("Delete"))
            .action_name("history.delete")
            .build();
        let content_header = adw::HeaderBar::new();
        content_header.pack_end(&delete);
        content_header.pack_end(&export);
        content_header.pack_end(&copy);
        let content_view = adw::ToolbarView::new();
        content_view.add_top_bar(&content_header);
        content_view.set_content(Some(&detail_stack));
        let content = adw::NavigationPage::builder()
            .title(tr("History"))
            .child(&content_view)
            .build();

        let split = adw::NavigationSplitView::builder()
            .sidebar(&sidebar)
            .content(&content)
            .min_sidebar_width(260.0)
            .max_sidebar_width(380.0)
            .sidebar_width_fraction(0.38)
            .build();
        let toasts = adw::ToastOverlay::new();
        toasts.set_child(Some(&split));
        let window = adw::Window::builder()
            .application(application)
            .title(tr("History"))
            .default_width(940)
            .default_height(660)
            .width_request(360)
            .height_request(294)
            .hide_on_close(true)
            .content(&toasts)
            .build();
        let narrow = adw::Breakpoint::new(adw::BreakpointCondition::new_length(
            adw::BreakpointConditionLengthType::MaxWidth,
            NARROW,
            adw::LengthUnit::Sp,
        ));
        narrow.add_setter(&split, "collapsed", Some(&true.to_value()));
        window.add_breakpoint(narrow);
        search.set_key_capture_widget(Some(&window));

        let this = Rc::new(Self {
            window,
            toasts,
            split,
            search,
            store,
            selection,
            list_stack,
            content,
            detail_stack,
            when,
            meta,
            audio_bar,
            play,
            position,
            text,
            edit_bar,
            language,
            engine,
            model,
            words,
            app,
            detail_actions: vec![copy.upcast(), export.upcast(), delete.upcast()],
            entries: RefCell::default(),
            shown: RefCell::default(),
            filling: Cell::new(false),
            playback: RefCell::default(),
            playback_tickets: Tickets::default(),
            requests: RefCell::default(),
        });
        this.connect(&list, &save, &discard);
        this.fill_list();
        this.show_entry(None);
        this
    }

    fn connect(self: &Rc<Self>, list: &gtk::ListView, save: &gtk::Button, discard: &gtk::Button) {
        let actions = gio::SimpleActionGroup::new();
        let copy = gio::SimpleAction::new("copy", None);
        copy.connect_activate(glib::clone!(
            #[weak(rename_to = this)]
            self,
            move |_, _| this.copy()
        ));
        let delete = gio::SimpleAction::new("delete", None);
        delete.connect_activate(glib::clone!(
            #[weak(rename_to = this)]
            self,
            move |_, _| {
                glib::spawn_future_local(Rc::clone(&this).confirm_delete());
            }
        ));
        let export_entry = gio::SimpleAction::new("export-entry", Some(glib::VariantTy::STRING));
        export_entry.connect_activate(glib::clone!(
            #[weak(rename_to = this)]
            self,
            move |_, parameter| {
                if let Some(format) = parameter.and_then(format_of) {
                    let id = this.shown.borrow().clone();
                    glib::spawn_future_local(Rc::clone(&this).export(id, format));
                }
            }
        ));
        let export_shown = gio::SimpleAction::new("export-shown", Some(glib::VariantTy::STRING));
        export_shown.connect_activate(glib::clone!(
            #[weak(rename_to = this)]
            self,
            move |_, parameter| {
                if let Some(format) = parameter.and_then(format_of) {
                    glib::spawn_future_local(Rc::clone(&this).export(None, format));
                }
            }
        ));
        actions.add_action(&copy);
        actions.add_action(&delete);
        actions.add_action(&export_entry);
        actions.add_action(&export_shown);
        self.window.insert_action_group("history", Some(&actions));

        self.search.connect_search_changed(glib::clone!(
            #[weak(rename_to = this)]
            self,
            move |_| this.fill_list()
        ));
        self.selection.connect_selected_notify(glib::clone!(
            #[weak(rename_to = this)]
            self,
            move |selection| {
                if this.filling.get() {
                    return;
                }
                let id = selected_id(selection);
                if id == *this.shown.borrow() {
                    return;
                }
                glib::spawn_future_local(Rc::clone(&this).leave_for(id));
            }
        ));
        list.connect_activate(glib::clone!(
            #[weak(rename_to = this)]
            self,
            move |_, _| this.split.set_show_content(true)
        ));
        self.text.buffer().connect_changed(glib::clone!(
            #[weak(rename_to = this)]
            self,
            move |_| {
                if !this.filling.get() {
                    this.edit_bar
                        .set_reveal_child(this.unsaved_text().is_some());
                }
            }
        ));
        save.connect_clicked(glib::clone!(
            #[weak(rename_to = this)]
            self,
            move |_| {
                // The app shows why when it fails.
                this.save_text();
            }
        ));
        discard.connect_clicked(glib::clone!(
            #[weak(rename_to = this)]
            self,
            move |_| this.discard_text()
        ));
        self.play.connect_clicked(glib::clone!(
            #[weak(rename_to = this)]
            self,
            move |_| this.toggle_playback()
        ));
        self.window.connect_close_request(glib::clone!(
            #[weak(rename_to = this)]
            self,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |_| {
                this.stop_playback();
                if this.unsaved_text().is_none() {
                    return glib::Propagation::Proceed;
                }
                glib::spawn_future_local(glib::clone!(
                    #[strong]
                    this,
                    async move {
                        if this.ask_unsaved().await != Unsaved::Keep {
                            this.window.set_visible(false);
                        }
                    }
                ));
                glib::Propagation::Stop
            }
        ));
    }

    /// Calls `requests` with each edit and deletion; it returns whether
    /// the change was saved.
    pub fn connect_requests(&self, requests: impl Fn(Request) -> bool + 'static) {
        *self.requests.borrow_mut() = Some(Box::new(requests));
    }

    fn request(&self, request: Request) -> bool {
        self.requests
            .borrow()
            .as_ref()
            .is_some_and(|requests| requests(request))
    }

    /// Shows History as it is now. The entry on the right stays, with the
    /// text the user is editing.
    pub fn update(&self, entries: Vec<Entry>) {
        *self.entries.borrow_mut() = entries;
        self.fill_list();
        let shown = self.shown.borrow().clone();
        let exists = shown.as_ref().is_some_and(|id| self.entry(id).is_some());
        if !exists {
            self.show_entry(None);
        } else if self.unsaved_text().is_none() {
            self.show_entry(shown.as_deref());
        }
    }

    /// Opens the window, with the entry `id` if it is given. An ID that no
    /// entry has, as one typed on the command line may be, leaves the
    /// window as it was and says so.
    pub fn present(&self, id: Option<&str>, token: Option<String>) {
        let known = id.map(|id| self.stored_id(id));
        if let Some(Some(id)) = &known {
            if self.position_of(id).is_none() {
                // Not among the search results: show them all.
                self.search.set_text("");
                self.fill_list();
            }
            if self.unsaved_text().is_none() {
                self.select(Some(id));
                self.show_entry(Some(id));
                self.split.set_show_content(true);
            }
        }
        if let Some(token) = token {
            self.window.set_startup_id(&token);
        }
        self.window.present();
        if let (Some(id), Some(None)) = (id, known) {
            self.toast(&tw_platform::i18n::tr_with(
                "No History entry has the ID {id}.",
                &[("id", id)],
            ));
        }
    }

    /// The ID of the entry that `id` names, as the entry has it: an ID
    /// typed on the command line may differ in case.
    fn stored_id(&self, id: &str) -> Option<String> {
        let entries = self.entries.borrow();
        entries
            .iter()
            .find(|e| e.record.id == id)
            .or_else(|| {
                entries
                    .iter()
                    .find(|e| e.record.id.eq_ignore_ascii_case(id))
            })
            .map(|e| e.record.id.clone())
    }

    fn entry(&self, id: &str) -> Option<Entry> {
        self.entries
            .borrow()
            .iter()
            .find(|e| e.record.id == id)
            .cloned()
    }

    /// The entries the search finds, newest first.
    fn shown_entries(&self) -> Vec<Entry> {
        let query = self.search.text();
        let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
        self.entries
            .borrow()
            .iter()
            .filter(|e| history::matches(&e.record, &words))
            .cloned()
            .collect()
    }

    fn fill_list(&self) {
        let shown = self.shown_entries();
        let rows: Vec<glib::BoxedAnyObject> = shown
            .iter()
            .map(|entry| {
                glib::BoxedAnyObject::new(Row {
                    id: entry.record.id.clone(),
                    preview: entry.record.preview(),
                    meta: meta_line(&entry.record, false),
                    audio: entry.audio.is_some(),
                })
            })
            .collect();
        self.filling.set(true);
        self.store.splice(0, self.store.n_items(), &rows);
        self.filling.set(false);
        let name = if !rows.is_empty() {
            "list"
        } else if self.entries.borrow().is_empty() {
            "empty"
        } else {
            "no-results"
        };
        self.list_stack.set_visible_child_name(name);
        let shown = self.shown.borrow().clone();
        self.select(shown.as_deref());
    }

    fn position_of(&self, id: &str) -> Option<u32> {
        (0..self.store.n_items()).find(|&i| {
            self.store
                .item(i)
                .and_downcast::<glib::BoxedAnyObject>()
                .is_some_and(|row| row.borrow::<Row>().id == id)
        })
    }

    fn select(&self, id: Option<&str>) {
        let position = id
            .and_then(|id| self.position_of(id))
            .unwrap_or(gtk::INVALID_LIST_POSITION);
        self.filling.set(true);
        self.selection.set_selected(position);
        self.filling.set(false);
    }

    /// Shows the entry `id` on the right, or the hint to pick one.
    fn show_entry(&self, id: Option<&str>) {
        self.stop_playback();
        let entry = id.and_then(|id| self.entry(id));
        *self.shown.borrow_mut() = entry.as_ref().map(|e| e.record.id.clone());
        for action in &self.detail_actions {
            action.set_sensitive(entry.is_some());
        }
        let Some(entry) = entry else {
            self.detail_stack.set_visible_child_name("none");
            self.content.set_title(&tr("History"));
            return;
        };
        let record = &entry.record;
        let when = date_text(record.timestamp);
        self.content.set_title(&when);
        self.when.set_label(&when);
        self.meta.set_label(&meta_line(record, true));
        self.audio_bar.set_visible(entry.audio.is_some());
        self.show_position(None, record.duration_seconds);
        self.filling.set(true);
        self.text.buffer().set_text(&record.final_text);
        self.filling.set(false);
        self.edit_bar.set_reveal_child(false);
        let show = |row: &adw::ActionRow, value: Option<String>| {
            row.set_visible(value.is_some());
            row.set_subtitle(&value.unwrap_or_default());
        };
        show(
            &self.language,
            Some(
                record
                    .language
                    .as_ref()
                    .map_or_else(|| "—".to_owned(), |l| l.to_uppercase()),
            ),
        );
        show(&self.engine, Some(entry.engine.clone()));
        show(&self.model, record.model_used.clone());
        show(&self.words, Some(record.words_count.to_string()));
        show(&self.app, record.app_name.clone());
        self.detail_stack.set_visible_child_name("entry");
    }

    /// The text in the editor while it differs from the entry's.
    fn unsaved_text(&self) -> Option<String> {
        let id = self.shown.borrow().clone()?;
        let entry = self.entry(&id)?;
        let buffer = self.text.buffer();
        let text = buffer
            .text(&buffer.start_iter(), &buffer.end_iter(), false)
            .to_string();
        (text != entry.record.final_text).then_some(text)
    }

    /// Saves the edited text. False when that failed.
    fn save_text(&self) -> bool {
        let (Some(id), Some(text)) = (self.shown.borrow().clone(), self.unsaved_text()) else {
            return true;
        };
        self.request(Request::SaveText { id, text })
    }

    fn discard_text(&self) {
        let shown = self.shown.borrow().clone();
        self.show_entry(shown.as_deref());
    }

    /// Asks what becomes of the edited text, as on macOS, and does it.
    async fn ask_unsaved(&self) -> Unsaved {
        let dialog = adw::AlertDialog::new(
            Some(&tr("Save Changes?")),
            Some(&tr(
                "Save or discard your changes before leaving this entry.",
            )),
        );
        dialog.add_responses(&[
            ("cancel", &tr("Cancel")),
            ("discard", &tr("Discard")),
            ("save", &tr("Save")),
        ]);
        dialog.set_response_appearance("discard", adw::ResponseAppearance::Destructive);
        dialog.set_response_appearance("save", adw::ResponseAppearance::Suggested);
        dialog.set_default_response(Some("save"));
        dialog.set_close_response("cancel");
        let answer = match dialog.choose_future(Some(&self.window)).await.as_str() {
            "save" => Unsaved::Save,
            "discard" => Unsaved::Discard,
            _ => Unsaved::Keep,
        };
        settle(answer, || self.save_text(), || self.discard_text())
    }

    /// Moves to the entry `id`, once the edited text of the one shown is
    /// saved or discarded.
    async fn leave_for(self: Rc<Self>, id: Option<String>) {
        if self.unsaved_text().is_some() {
            // The selection goes back while the dialog asks.
            let shown = self.shown.borrow().clone();
            self.select(shown.as_deref());
            if self.ask_unsaved().await == Unsaved::Keep {
                return;
            }
            self.select(id.as_deref());
        }
        self.show_entry(id.as_deref());
    }

    fn copy(&self) {
        let Some(entry) = self.shown.borrow().as_deref().and_then(|id| self.entry(id)) else {
            return;
        };
        self.window.clipboard().set_text(&entry.record.final_text);
        self.toast(&tr("Copied to clipboard"));
    }

    async fn confirm_delete(self: Rc<Self>) {
        let Some(entry) = self.shown.borrow().as_deref().and_then(|id| self.entry(id)) else {
            return;
        };
        let dialog = adw::AlertDialog::new(
            Some(&tr("Delete Entry?")),
            Some(&format!(
                "{}\n\n{}",
                entry.record.preview(),
                tr("This cannot be undone.")
            )),
        );
        dialog.add_responses(&[("cancel", &tr("Cancel")), ("delete", &tr("Delete"))]);
        dialog.set_response_appearance("delete", adw::ResponseAppearance::Destructive);
        dialog.set_default_response(Some("cancel"));
        dialog.set_close_response("cancel");
        if dialog.choose_future(Some(&self.window)).await == "delete" {
            self.request(Request::Delete(entry.record.id));
            self.split.set_show_content(false);
        }
    }

    /// Exports the entry `id`, or every entry the search finds, to a file
    /// the user picks.
    async fn export(self: Rc<Self>, id: Option<String>, format: Format) {
        let entries = match &id {
            Some(id) => self.entry(id).into_iter().collect(),
            None => self.shown_entries(),
        };
        if entries.is_empty() {
            return;
        }
        let today = date_only(Timestamp::now());
        let single = match entries.as_slice() {
            [entry] => Some(date_only(entry.record.timestamp)),
            _ => None,
        };
        let records: Vec<&Record> = entries.iter().map(|e| &e.record).collect();
        let contents = history::export(&records, format, |record| Shown {
            date: date_text(record.timestamp),
            engine: entries
                .iter()
                .find(|e| e.record.id == record.id)
                .map(|e| e.engine.clone())
                .unwrap_or_default(),
        });
        let filter = gtk::FileFilter::new();
        filter.add_mime_type(format.mime_type());
        filter.add_suffix(format.extension());
        filter.set_name(Some(&format.title()));
        let filters = gio::ListStore::new::<gtk::FileFilter>();
        filters.append(&filter);
        let dialog = gtk::FileDialog::builder()
            .title(tr("Export as…"))
            .initial_name(history::export_file_name(single.as_deref(), &today, format))
            .filters(&filters)
            .default_filter(&filter)
            .modal(true)
            .build();
        let file = match dialog.save_future(Some(&self.window)).await {
            Ok(file) => file,
            Err(error)
                if error.matches(gtk::DialogError::Dismissed)
                    || error.matches(gtk::DialogError::Cancelled) =>
            {
                return;
            }
            // Such as a desktop whose file chooser cannot start.
            Err(error) => {
                self.toast(&tw_platform::i18n::tr_with(
                    "The file could not be saved: {error}",
                    &[("error", &error.to_string())],
                ));
                return;
            }
        };
        let written = file
            .replace_contents_future(
                contents.into_bytes(),
                None,
                false,
                gio::FileCreateFlags::REPLACE_DESTINATION,
            )
            .await;
        if let Err((_, error)) = written {
            self.toast(&tw_platform::i18n::tr_with(
                "The file could not be saved: {error}",
                &[("error", &error.to_string())],
            ));
        }
    }

    fn toggle_playback(self: &Rc<Self>) {
        if self.playback.borrow().is_some() {
            self.stop_playback();
            return;
        }
        let Some(entry) = self.shown.borrow().as_deref().and_then(|id| self.entry(id)) else {
            return;
        };
        let Some(path) = entry.audio else {
            return;
        };
        let ticket = self.playback_tickets.issue();
        glib::spawn_future_local(glib::clone!(
            #[weak(rename_to = this)]
            self,
            async move {
                let read = gio::spawn_blocking(move || recovery::read_samples(&path)).await;
                // Stopped meanwhile: by Stop, another entry or the window
                // closing.
                if !this.playback_tickets.valid(ticket) {
                    return;
                }
                let samples = match read {
                    Ok(Ok(samples)) => samples,
                    Ok(Err(error)) => {
                        this.toast(&tw_platform::i18n::tr_with(
                            "The recording could not be read: {error}",
                            &[("error", &error.to_string())],
                        ));
                        return;
                    }
                    Err(_) => return,
                };
                this.start_playback(samples);
            }
        ));
    }

    fn start_playback(self: &Rc<Self>, samples: Vec<f32>) {
        let seconds = samples.len() as f64 / f64::from(SAMPLE_RATE);
        let clip = Arc::new(Clip {
            rate: SAMPLE_RATE,
            channels: 1,
            samples,
        });
        let playback = sound::play_recording(clip, &tr("History"));
        let began = Instant::now();
        let tick = glib::timeout_add_local(
            PLAYBACK_TICK,
            glib::clone!(
                #[weak(rename_to = this)]
                self,
                #[upgrade_or]
                glib::ControlFlow::Break,
                move || {
                    let finished = this
                        .playback
                        .borrow()
                        .as_ref()
                        .is_none_or(|(p, _)| p.finished());
                    if finished {
                        // The source ends here, so it must not be removed.
                        if let Some((playback, _)) = this.playback.take() {
                            playback.stop();
                        }
                        this.show_position(None, seconds);
                        return glib::ControlFlow::Break;
                    }
                    let elapsed = began.elapsed().as_secs_f64().min(seconds);
                    this.show_position(Some(elapsed), seconds);
                    glib::ControlFlow::Continue
                }
            ),
        );
        *self.playback.borrow_mut() = Some((playback, tick));
        self.show_position(Some(0.0), seconds);
    }

    fn stop_playback(&self) {
        self.playback_tickets.cancel();
        if let Some((playback, tick)) = self.playback.take() {
            playback.stop();
            tick.remove();
        }
        let seconds = self
            .shown
            .borrow()
            .as_deref()
            .and_then(|id| self.entry(id))
            .map_or(0.0, |e| e.record.duration_seconds);
        self.show_position(None, seconds);
    }

    /// The play button, and where the playback is or how long it is.
    fn show_position(&self, at: Option<f64>, seconds: f64) {
        match at {
            Some(at) => {
                self.play.set_icon_name("media-playback-stop-symbolic");
                self.play.set_tooltip_text(Some(&tr("Stop")));
                self.position
                    .set_label(&format!("{} / {}", clock(at), clock(seconds)));
            }
            None => {
                self.play.set_icon_name("media-playback-start-symbolic");
                self.play.set_tooltip_text(Some(&tr("Play")));
                self.position.set_label(&clock(seconds));
            }
        }
    }

    fn toast(&self, text: &str) {
        self.toasts
            .add_toast(adw::Toast::builder().title(text).use_markup(false).build());
    }
}

fn selected_id(selection: &gtk::SingleSelection) -> Option<String> {
    selection
        .selected_item()
        .and_downcast::<glib::BoxedAnyObject>()
        .map(|row| row.borrow::<Row>().id.clone())
}

fn format_of(parameter: &glib::Variant) -> Option<Format> {
    let extension = parameter.str()?;
    Format::ALL.into_iter().find(|f| f.extension() == extension)
}

/// When something happened, in the date and time format of the locale.
pub fn date_text(time: Timestamp) -> String {
    glib::DateTime::from_unix_local(time.seconds())
        .and_then(|local| local.format("%x %X"))
        .map(|text| text.to_string())
        .unwrap_or_default()
}

/// The local date as `2026-12-03`, for file names.
fn date_only(time: Timestamp) -> String {
    glib::DateTime::from_unix_local(time.seconds())
        .and_then(|local| local.format("%Y-%m-%d"))
        .map(|text| text.to_string())
        .unwrap_or_default()
}

/// Minutes and seconds, as the indicator counts them.
pub fn clock(seconds: f64) -> String {
    let whole = if seconds.is_finite() && seconds > 0.0 {
        seconds.round().max(1.0) as u64
    } else {
        0
    };
    format!("{}:{:02}", whole / 60, whole % 60)
}

/// The time or the length, and the app: `14:05 · Text Editor` in the list,
/// `0:12 · Text Editor` on the right.
pub fn meta_line(record: &Record, length: bool) -> String {
    let first = if length {
        clock(record.duration_seconds)
    } else {
        date_text(record.timestamp)
    };
    match &record.app_name {
        Some(app) => format!("{first} · {app}"),
        None => first,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_save_keeps_the_edited_text() {
        let discarded = Cell::new(false);
        let discard = || discarded.set(true);
        assert_eq!(settle(Unsaved::Save, || true, discard), Unsaved::Save);
        assert_eq!(settle(Unsaved::Save, || false, discard), Unsaved::Keep);
        assert!(!discarded.get());
        assert_eq!(
            settle(Unsaved::Keep, || unreachable!(), discard),
            Unsaved::Keep
        );
        assert_eq!(
            settle(Unsaved::Discard, || unreachable!(), discard),
            Unsaved::Discard
        );
        assert!(discarded.get());
    }

    #[test]
    fn stopping_cancels_a_pending_playback() {
        let tickets = Tickets::default();
        let first = tickets.issue();
        assert!(tickets.valid(first));
        tickets.cancel();
        assert!(!tickets.valid(first));
        let second = tickets.issue();
        let third = tickets.issue();
        assert!(!tickets.valid(second));
        assert!(tickets.valid(third));
    }

    #[test]
    fn clocks_read_like_the_indicator() {
        assert_eq!(clock(0.0), "0:00");
        assert_eq!(clock(0.3), "0:01");
        assert_eq!(clock(75.6), "1:16");
        assert_eq!(clock(f64::NAN), "0:00");
    }
}
