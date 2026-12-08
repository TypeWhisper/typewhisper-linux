//! The History window, as in the macOS and Windows apps: the entries on the
//! left with a search field, mailboxes, filters, a sort order and groups by
//! date; the chosen entry on the right, where its text can be edited,
//! compared with the original, copied, exported, played back and deleted.
//! Several entries can be chosen at once to copy, export or delete them.
//!
//! The app owns History and hands the window its entries whenever they
//! change; edits and deletions go back as requests.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use adw::prelude::*;
use gtk::{gdk, gio, glib};
use tw_platform::audio::SAMPLE_RATE;
use tw_platform::i18n::{tr, tr_plural, tr_with};
use tw_platform::sound::{self, Clip, Playback};

use crate::history::{self, Format, Record, Shown, Timestamp};
use crate::history_diff::{self, Segment};
use crate::history_list::{self, DateRange, Group, Mailbox, SortOrder, View};
use crate::recovery;
use crate::statistics::Day;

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
    Delete(Vec<String>),
}

/// Where the window's requests go; the answer is whether the app did it.
type Listener<T> = RefCell<Option<Box<dyn Fn(T) -> bool>>>;
/// What an action of the window does.
type Run = Box<dyn Fn(&Rc<HistoryWindow>)>;
/// What an action with a text does with it.
type RunWith = Box<dyn Fn(&Rc<HistoryWindow>, &str)>;

/// A row of the list: the heading of a group or an entry.
enum Item {
    Group {
        group: Group,
        count: usize,
        expanded: bool,
    },
    Entry {
        id: String,
        preview: String,
        meta: String,
        audio: bool,
    },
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

/// Numbers each start of a slow task, such as reading a recording, so that
/// one that was stopped or started again meanwhile does not finish.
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

/// The text the right side shows of an entry, as on macOS.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Version {
    Final,
    Original,
    Changes,
}

impl Version {
    const ALL: [Version; 3] = [Version::Final, Version::Original, Version::Changes];

    fn name(self) -> &'static str {
        match self {
            Version::Final => "final",
            Version::Original => "original",
            Version::Changes => "changes",
        }
    }

    fn title(self) -> String {
        match self {
            Version::Final => tr("Final"),
            Version::Original => tr("Original"),
            Version::Changes => tr("Changes"),
        }
    }

    fn from_name(name: &str) -> Self {
        Self::ALL
            .into_iter()
            .find(|v| v.name() == name)
            .unwrap_or(Version::Final)
    }
}

/// Where the list sends the user, once the edited text is settled.
#[derive(Clone, Debug, PartialEq)]
enum Target {
    /// No entry: the hint to pick one.
    Nothing,
    One(String),
    /// Several entries, in the order of the list.
    Several(Vec<String>),
}

impl Target {
    fn of(ids: Vec<String>) -> Self {
        match ids.len() {
            0 => Target::Nothing,
            1 => Target::One(ids.into_iter().next().unwrap_or_default()),
            _ => Target::Several(ids),
        }
    }

    fn ids(&self) -> Vec<String> {
        match self {
            Target::Nothing => Vec::new(),
            Target::One(id) => vec![id.clone()],
            Target::Several(ids) => ids.clone(),
        }
    }
}

pub struct HistoryWindow {
    pub window: adw::Window,
    toasts: adw::ToastOverlay,
    split: adw::NavigationSplitView,
    list_title: adw::WindowTitle,
    search: gtk::SearchEntry,
    mailboxes: adw::ToggleGroup,
    filter_menu: gio::Menu,
    store: gio::ListStore,
    selection: gtk::MultiSelection,
    list: gtk::ListView,
    list_stack: gtk::Stack,
    context_menu: gtk::PopoverMenu,
    content: adw::NavigationPage,
    detail_stack: gtk::Stack,
    several: adw::StatusPage,
    when: gtk::Label,
    meta: gtk::Label,
    audio_bar: gtk::Box,
    play: gtk::Button,
    position: gtk::Label,
    versions: adw::ToggleGroup,
    version_stack: gtk::Stack,
    text: gtk::TextView,
    edit_bar: gtk::Revealer,
    original: gtk::TextView,
    changes: gtk::TextView,
    changes_stack: gtk::Stack,
    /// Labels whose colours the diff takes from the style.
    removed_color: gtk::Label,
    added_color: gtk::Label,
    language: adw::ActionRow,
    engine: adw::ActionRow,
    model: adw::ActionRow,
    words: adw::ActionRow,
    app: adw::ActionRow,
    detail_actions: Vec<gtk::Widget>,
    actions: gio::SimpleActionGroup,
    /// Every entry, newest first.
    entries: RefCell<Vec<Entry>>,
    /// Where each entry is in `entries`, by ID.
    entry_index: RefCell<HashMap<String, usize>>,
    /// The mailbox, search, filters and order of the list.
    view: RefCell<View>,
    /// The groups the user folded.
    folded: RefCell<HashSet<Group>>,
    /// Where each entry is in the list, by ID; a folded one is not.
    positions: RefCell<HashMap<String, u32>>,
    /// The entry on the right, when one is.
    shown: RefCell<Option<String>>,
    /// The final text of that entry when it was shown, to tell an edit
    /// from another change of History.
    shown_text: RefCell<Option<String>>,
    /// The chosen entries, in the order of the list.
    chosen: RefCell<Vec<String>>,
    /// The day the list was built on, whose groups say Today and Yesterday,
    /// and how many entries it lists: fewer pass a date filter as time goes
    /// on.
    listed_for: Cell<Option<(Day, usize)>>,
    /// The entry whose diff Changes holds.
    diffed: RefCell<Option<String>>,
    diff_tickets: Tickets,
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
        let mailboxes = adw::ToggleGroup::builder().homogeneous(true).build();
        for mailbox in Mailbox::ALL {
            mailboxes.add(
                adw::Toggle::builder()
                    .name(mailbox.name())
                    .label(mailbox.title())
                    .build(),
            );
        }
        mailboxes.set_active_name(Some(Mailbox::All.name()));
        mailboxes
            .upcast_ref::<gtk::Widget>()
            .update_property(&[gtk::accessible::Property::Label(&tr("Smart Mailboxes"))]);
        let controls = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(6)
            .margin_start(12)
            .margin_end(12)
            .margin_bottom(6)
            .build();
        controls.append(&search);
        controls.append(&mailboxes);
        let store = gio::ListStore::new::<glib::BoxedAnyObject>();
        let selection = gtk::MultiSelection::new(Some(store.clone()));
        let factory = gtk::SignalListItemFactory::new();
        let list = gtk::ListView::builder()
            .model(&selection)
            .factory(&factory)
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
                .icon_name("audio-x-generic-symbolic")
                .title(tr("No Audio Saved"))
                // A status page reads its description as markup.
                .description(glib::markup_escape_text(&tr(
                    "Turn on “Save audio with transcriptions” in History & Sync to listen to new dictations again.",
                )))
                .css_classes(["compact"])
                .build(),
            Some("no-audio"),
        );
        let clear = gtk::Button::builder()
            .label(tr("Clear Filters"))
            .halign(gtk::Align::Center)
            .action_name("history.clear-filters")
            .css_classes(["pill"])
            .build();
        list_stack.add_named(
            &adw::StatusPage::builder()
                .icon_name("system-search-symbolic")
                .title(tr("No Results"))
                .description(tr(
                    "No history entries match the current search and filters.",
                ))
                .child(&clear)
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
        let filter_menu = gio::Menu::new();
        let filter = gtk::MenuButton::builder()
            .label(tr("Filter"))
            .tooltip_text(tr("Filter History"))
            .menu_model(&filter_menu)
            .build();
        let sort_menu = gio::Menu::new();
        for order in SortOrder::ALL {
            sort_menu.append(
                Some(&order.title()),
                Some(&format!("history.sort::{}", order.name())),
            );
        }
        let sort = gtk::MenuButton::builder()
            .icon_name("view-sort-descending-symbolic")
            .tooltip_text(tr("Sort History"))
            .menu_model(&sort_menu)
            .build();
        let list_title = adw::WindowTitle::new(&Mailbox::All.title(), "");
        let sidebar_header = adw::HeaderBar::builder().title_widget(&list_title).build();
        sidebar_header.pack_start(&filter);
        sidebar_header.pack_end(&list_menu_button);
        sidebar_header.pack_end(&sort);
        let sidebar_view = adw::ToolbarView::new();
        sidebar_view.add_top_bar(&sidebar_header);
        sidebar_view.add_top_bar(&controls);
        sidebar_view.set_content(Some(&list_stack));
        let sidebar = adw::NavigationPage::builder()
            .title(tr("History"))
            .child(&sidebar_view)
            .build();
        let export_chosen = export_menu();
        let context = gio::Menu::new();
        context.append(Some(&tr("Copy")), Some("history.copy"));
        context.append_submenu(Some(&tr("Export as…")), &export_chosen);
        let delete_section = gio::Menu::new();
        delete_section.append(Some(&tr("Delete")), Some("history.delete"));
        context.append_section(None, &delete_section);
        let context_menu = gtk::PopoverMenu::builder()
            .menu_model(&context)
            .has_arrow(false)
            .halign(gtk::Align::Start)
            .build();
        context_menu.set_parent(&list);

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
        let versions = adw::ToggleGroup::builder()
            .halign(gtk::Align::Start)
            .build();
        for version in Version::ALL {
            versions.add(
                adw::Toggle::builder()
                    .name(version.name())
                    .label(version.title())
                    .build(),
            );
        }
        versions.set_active_name(Some(Version::Final.name()));
        versions.set_tooltip_text(Some(&tr("Text Version")));
        versions
            .upcast_ref::<gtk::Widget>()
            .update_property(&[gtk::accessible::Property::Label(&tr("Text Version"))]);
        let text = text_view(true);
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
        let final_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(12)
            .build();
        final_box.append(&text);
        final_box.append(&edit_bar);
        let original = text_view(false);
        original.update_property(&[gtk::accessible::Property::Label(&tr("Original"))]);
        let changes = text_view(false);
        changes.update_property(&[gtk::accessible::Property::Label(&tr("Changes"))]);
        let buffer = changes.buffer();
        buffer.create_tag(Some("removed"), &[("strikethrough", &true)]);
        buffer.create_tag(
            Some("added"),
            &[("underline", &gtk::pango::Underline::Single)],
        );
        let removed_color = gtk::Label::builder()
            .visible(false)
            .css_classes(["error"])
            .build();
        let added_color = gtk::Label::builder()
            .visible(false)
            .css_classes(["success"])
            .build();
        let loading = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(12)
            .margin_top(24)
            .margin_bottom(24)
            .build();
        loading.append(&adw::Spinner::new());
        loading.append(
            &gtk::Label::builder()
                .label(tr("Loading"))
                .css_classes(["dim-label"])
                .build(),
        );
        let changes_stack = gtk::Stack::new();
        changes_stack.add_named(&changes, Some("diff"));
        changes_stack.add_named(&loading, Some("loading"));
        changes_stack.add_named(
            &adw::StatusPage::builder()
                .icon_name("dialog-information-symbolic")
                .title(tr("Changes Unavailable"))
                .description(tr(
                    "This entry is too long to compare word by word. Use Final or Original to read the full text.",
                ))
                .css_classes(["compact"])
                .build(),
            Some("unavailable"),
        );
        let changes_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .build();
        changes_box.append(&changes_stack);
        changes_box.append(&removed_color);
        changes_box.append(&added_color);
        let version_stack = gtk::Stack::builder()
            .vhomogeneous(false)
            .interpolate_size(true)
            .build();
        version_stack.add_named(&final_box, Some(Version::Final.name()));
        version_stack.add_named(&original, Some(Version::Original.name()));
        version_stack.add_named(&changes_box, Some(Version::Changes.name()));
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
        body.append(&versions);
        body.append(&version_stack);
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
        let several_buttons = gtk::Box::builder()
            .spacing(12)
            .halign(gtk::Align::Center)
            .build();
        let copy_several = gtk::Button::builder()
            .label(tr("Copy"))
            .action_name("history.copy")
            .css_classes(["pill"])
            .build();
        let export_several = gtk::MenuButton::builder()
            .label(tr("Export as…"))
            .menu_model(&export_menu())
            .css_classes(["pill"])
            .build();
        let delete_several = gtk::Button::builder()
            .label(tr("Delete"))
            .action_name("history.delete")
            .css_classes(["pill", "destructive-action"])
            .build();
        several_buttons.append(&copy_several);
        several_buttons.append(&export_several);
        several_buttons.append(&delete_several);
        let several = adw::StatusPage::builder()
            .icon_name("object-select-symbolic")
            .description(tr("Copy, export, or delete the selected entries."))
            .child(&several_buttons)
            .build();
        detail_stack.add_named(&several, Some("several"));
        let copy = gtk::Button::builder()
            .icon_name("edit-copy-symbolic")
            .tooltip_text(tr("Copy"))
            .action_name("history.copy")
            .build();
        let export = gtk::MenuButton::builder()
            .icon_name("document-save-as-symbolic")
            .tooltip_text(tr("Export as…"))
            .menu_model(&export_menu())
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
            .min_sidebar_width(280.0)
            .max_sidebar_width(400.0)
            .sidebar_width_fraction(0.38)
            .build();
        let toasts = adw::ToastOverlay::new();
        toasts.set_child(Some(&split));
        let window = adw::Window::builder()
            .application(application)
            .title(tr("History"))
            .default_width(960)
            .default_height(680)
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
            list_title,
            search,
            mailboxes,
            filter_menu,
            store,
            selection,
            list,
            list_stack,
            context_menu,
            content,
            detail_stack,
            several,
            when,
            meta,
            audio_bar,
            play,
            position,
            versions,
            version_stack,
            text,
            edit_bar,
            original,
            changes,
            changes_stack,
            removed_color,
            added_color,
            language,
            engine,
            model,
            words,
            app,
            detail_actions: vec![copy.upcast(), export.upcast(), delete.upcast()],
            actions: gio::SimpleActionGroup::new(),
            entries: RefCell::default(),
            entry_index: RefCell::default(),
            view: RefCell::default(),
            folded: RefCell::default(),
            positions: RefCell::default(),
            shown: RefCell::default(),
            shown_text: RefCell::default(),
            chosen: RefCell::default(),
            listed_for: Cell::new(None),
            diffed: RefCell::default(),
            diff_tickets: Tickets::default(),
            filling: Cell::new(false),
            playback: RefCell::default(),
            playback_tickets: Tickets::default(),
            requests: RefCell::default(),
        });
        this.set_up_rows(&factory);
        this.connect(&save, &discard);
        this.fill_filter_menu();
        this.fill_list();
        this.show_target(&Target::Nothing);
        this
    }

    /// How the rows look: a group's heading folds it, an entry shows its
    /// text, time, app and whether it has a recording.
    fn set_up_rows(self: &Rc<Self>, factory: &gtk::SignalListItemFactory) {
        factory.connect_setup(glib::clone!(
            #[weak(rename_to = this)]
            self,
            move |_, item| {
                let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
                    return;
                };
                item.set_child(Some(&this.row_widget(item)));
            }
        ));
        factory.connect_bind(|_, item| {
            let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
                return;
            };
            let (Some(object), Some(stack)) = (
                item.item().and_downcast::<glib::BoxedAnyObject>(),
                item.child().and_downcast::<gtk::Stack>(),
            ) else {
                return;
            };
            match &*object.borrow::<Item>() {
                Item::Group {
                    group,
                    count,
                    expanded,
                } => {
                    item.set_selectable(false);
                    item.set_activatable(false);
                    // The button inside takes the focus.
                    item.set_focusable(false);
                    stack.set_visible_child_name("group");
                    let Some(button) = stack.child_by_name("group").and_downcast::<gtk::Button>()
                    else {
                        return;
                    };
                    let parts = button.child();
                    let chevron = parts
                        .as_ref()
                        .and_then(|p| p.first_child())
                        .and_downcast::<gtk::Image>();
                    let title = chevron
                        .as_ref()
                        .and_then(|c| c.next_sibling())
                        .and_downcast::<gtk::Label>();
                    let number = parts
                        .as_ref()
                        .and_then(|p| p.last_child())
                        .and_downcast::<gtk::Label>();
                    if let (Some(chevron), Some(title), Some(number)) = (chevron, title, number) {
                        chevron.set_icon_name(Some(if *expanded {
                            "pan-down-symbolic"
                        } else {
                            "pan-end-symbolic"
                        }));
                        title.set_label(&group.title());
                        number.set_label(&count.to_string());
                    }
                    button.set_action_target_value(Some(&group_index(*group).to_variant()));
                    button.update_property(&[gtk::accessible::Property::Label(&tr_plural(
                        "{group}, {count} entry",
                        "{group}, {count} entries",
                        *count,
                        &[("group", &group.title()), ("count", &count.to_string())],
                    ))]);
                    button.update_state(&[gtk::accessible::State::Expanded(Some(*expanded))]);
                }
                Item::Entry {
                    preview,
                    meta,
                    audio,
                    ..
                } => {
                    item.set_selectable(true);
                    item.set_activatable(true);
                    item.set_focusable(true);
                    stack.set_visible_child_name("entry");
                    let Some(content) = stack.child_by_name("entry") else {
                        return;
                    };
                    let preview_label = content.first_child().and_downcast::<gtk::Label>();
                    let line = content.last_child();
                    let meta_label = line
                        .as_ref()
                        .and_then(|l| l.first_child())
                        .and_downcast::<gtk::Label>();
                    let audio_icon = line.as_ref().and_then(|l| l.last_child());
                    if let (Some(preview_label), Some(meta_label), Some(audio_icon)) =
                        (preview_label, meta_label, audio_icon)
                    {
                        preview_label.set_label(preview);
                        meta_label.set_label(meta);
                        audio_icon.set_visible(*audio);
                    }
                }
            }
        });
    }

    /// The widgets of one row, for either kind.
    fn row_widget(self: &Rc<Self>, item: &gtk::ListItem) -> gtk::Stack {
        let chevron = gtk::Image::from_icon_name("pan-down-symbolic");
        let title = gtk::Label::builder()
            .xalign(0.0)
            .hexpand(true)
            .css_classes(["heading"])
            .build();
        let number = gtk::Label::builder()
            .css_classes(["dim-label", "numeric", "caption"])
            .build();
        let parts = gtk::Box::builder().spacing(6).build();
        parts.append(&chevron);
        parts.append(&title);
        parts.append(&number);
        let group = gtk::Button::builder()
            .child(&parts)
            .action_name("history.fold")
            // Of the type the action takes; the row sets the group.
            .action_target(&0i32.to_variant())
            .css_classes(["flat"])
            .build();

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
        let entry = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(3)
            .margin_top(9)
            .margin_bottom(9)
            .margin_start(6)
            .margin_end(6)
            .build();
        entry.append(&preview);
        entry.append(&line);
        // A right click or a long press opens the menu of the chosen
        // entries, with this one among them, as on macOS.
        let menu =
            |this: &Rc<Self>, item: &glib::WeakRef<gtk::ListItem>, widget: &gtk::Widget, x, y| {
                let Some(item) = item.upgrade() else {
                    return;
                };
                this.open_context_menu(item.position(), widget, x, y);
            };
        let right_click = gtk::GestureClick::builder()
            .button(gdk::BUTTON_SECONDARY)
            .build();
        let weak_item = item.downgrade();
        right_click.connect_pressed(glib::clone!(
            #[weak(rename_to = this)]
            self,
            #[weak]
            entry,
            move |gesture, _, x, y| {
                gesture.set_state(gtk::EventSequenceState::Claimed);
                menu(&this, &weak_item, entry.upcast_ref(), x, y);
            }
        ));
        entry.add_controller(right_click);
        let long_press = gtk::GestureLongPress::builder().touch_only(true).build();
        let weak_item = item.downgrade();
        long_press.connect_pressed(glib::clone!(
            #[weak(rename_to = this)]
            self,
            #[weak]
            entry,
            move |gesture, x, y| {
                gesture.set_state(gtk::EventSequenceState::Claimed);
                menu(&this, &weak_item, entry.upcast_ref(), x, y);
            }
        ));
        entry.add_controller(long_press);

        let stack = gtk::Stack::builder().vhomogeneous(false).build();
        stack.add_named(&group, Some("group"));
        stack.add_named(&entry, Some("entry"));
        stack
    }

    fn connect(self: &Rc<Self>, save: &gtk::Button, discard: &gtk::Button) {
        let actions = &self.actions;
        let add = |name: &str, run: Run| {
            let action = gio::SimpleAction::new(name, None);
            action.connect_activate(glib::clone!(
                #[weak(rename_to = this)]
                self,
                move |_, _| run(&this)
            ));
            actions.add_action(&action);
        };
        add("copy", Box::new(|this| this.copy()));
        add(
            "delete",
            Box::new(|this| {
                glib::spawn_future_local(Rc::clone(this).confirm_delete());
            }),
        );
        add("clear-filters", Box::new(|this| this.clear_filters()));
        add("select-all", Box::new(|this| this.select_all()));
        let with_string = |name: &str, run: RunWith| {
            let action = gio::SimpleAction::new(name, Some(glib::VariantTy::STRING));
            action.connect_activate(glib::clone!(
                #[weak(rename_to = this)]
                self,
                move |_, parameter| {
                    if let Some(value) = parameter.and_then(|p| p.str()) {
                        run(&this, value);
                    }
                }
            ));
            actions.add_action(&action);
        };
        with_string(
            "export-chosen",
            Box::new(|this, extension| {
                if let Some(format) = format_of(extension) {
                    let ids = this.targets();
                    glib::spawn_future_local(Rc::clone(this).export(Some(ids), format));
                }
            }),
        );
        with_string(
            "export-shown",
            Box::new(|this, extension| {
                if let Some(format) = format_of(extension) {
                    glib::spawn_future_local(Rc::clone(this).export(None, format));
                }
            }),
        );
        let fold = gio::SimpleAction::new("fold", Some(glib::VariantTy::INT32));
        fold.connect_activate(glib::clone!(
            #[weak(rename_to = this)]
            self,
            move |_, parameter| {
                if let Some(group) = parameter
                    .and_then(|p| p.get::<i32>())
                    .and_then(|i| Group::ALL.get(usize::try_from(i).ok()?).copied())
                {
                    this.fold(group);
                }
            }
        ));
        actions.add_action(&fold);
        // The menus' choices, which keep their state.
        let stateful = |name: &str, initial: &str, run: RunWith| {
            let action = gio::SimpleAction::new_stateful(
                name,
                Some(glib::VariantTy::STRING),
                &initial.to_variant(),
            );
            action.connect_change_state(glib::clone!(
                #[weak(rename_to = this)]
                self,
                move |action, value| {
                    let Some(value) = value.and_then(|v| v.str()) else {
                        return;
                    };
                    action.set_state(&value.to_variant());
                    run(&this, value);
                }
            ));
            actions.add_action(&action);
        };
        stateful(
            "date",
            DateRange::AllTime.name(),
            Box::new(|this, name| {
                this.view.borrow_mut().date = DateRange::from_name(name);
                this.filters_changed();
            }),
        );
        stateful(
            "app",
            "",
            Box::new(|this, id| {
                this.view.borrow_mut().app = (!id.is_empty()).then(|| id.to_owned());
                this.filters_changed();
            }),
        );
        stateful(
            "sort",
            SortOrder::NewestFirst.name(),
            Box::new(|this, name| {
                this.view.borrow_mut().sort = SortOrder::from_name(name);
                this.fill_list();
            }),
        );
        self.window.insert_action_group("history", Some(actions));

        // When the list fills the window, a click anywhere on an entry's
        // row opens it, after the list has chosen it. GTK's
        // single-click-activate would also choose the rows the pointer
        // passes over. The list sees the click before the row, which
        // claims it.
        let click = gtk::GestureClick::builder()
            .button(gdk::BUTTON_PRIMARY)
            .propagation_phase(gtk::PropagationPhase::Capture)
            .build();
        click.connect_released(glib::clone!(
            #[weak(rename_to = this)]
            self,
            move |gesture, presses, x, y| {
                let choosing = gesture
                    .current_event_state()
                    .intersects(gdk::ModifierType::CONTROL_MASK | gdk::ModifierType::SHIFT_MASK);
                if presses == 1 && !choosing && this.split.is_collapsed() && this.entry_at(x, y) {
                    glib::idle_add_local_once(glib::clone!(
                        #[weak]
                        this,
                        move || this.split.set_show_content(true)
                    ));
                }
            }
        ));
        self.list.add_controller(click);

        // The keys of the list: Delete deletes the chosen entries, Ctrl+C
        // copies them, Ctrl+A chooses every entry but no heading.
        let keys = gtk::ShortcutController::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        for (trigger, action) in [
            ("Delete|KP_Delete", "history.delete"),
            ("<Control>c", "history.copy"),
            ("<Control>a", "history.select-all"),
        ] {
            keys.add_shortcut(gtk::Shortcut::new(
                gtk::ShortcutTrigger::parse_string(trigger),
                Some(gtk::NamedAction::new(action)),
            ));
        }
        self.list.add_controller(keys);

        self.search.connect_search_changed(glib::clone!(
            #[weak(rename_to = this)]
            self,
            move |search| {
                this.view.borrow_mut().words = words_of(&search.text());
                this.filters_changed();
            }
        ));
        self.mailboxes.connect_active_name_notify(glib::clone!(
            #[weak(rename_to = this)]
            self,
            move |toggles| {
                let mailbox =
                    Mailbox::from_name(toggles.active_name().as_deref().unwrap_or_default());
                if this.view.borrow().mailbox != mailbox {
                    this.view.borrow_mut().mailbox = mailbox;
                    this.fill_list();
                }
            }
        ));
        self.selection.connect_selection_changed(glib::clone!(
            #[weak(rename_to = this)]
            self,
            move |_, _, _| this.selection_changed()
        ));
        self.list.connect_activate(glib::clone!(
            #[weak(rename_to = this)]
            self,
            move |_, position| {
                if this.id_at(position).is_some() {
                    this.split.set_show_content(true);
                }
            }
        ));
        self.versions.connect_active_name_notify(glib::clone!(
            #[weak(rename_to = this)]
            self,
            move |toggles| {
                let version =
                    Version::from_name(toggles.active_name().as_deref().unwrap_or_default());
                this.show_version(version);
            }
        ));
        // The list may be out of date when the window comes back.
        self.window.connect_is_active_notify(glib::clone!(
            #[weak(rename_to = this)]
            self,
            move |window| {
                if window.is_active() {
                    this.refresh();
                }
            }
        ));
        adw::StyleManager::default().connect_dark_notify(glib::clone!(
            #[weak(rename_to = this)]
            self,
            move |_| this.color_changes()
        ));
        self.changes.connect_map(glib::clone!(
            #[weak(rename_to = this)]
            self,
            move |_| this.color_changes()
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
        let mut index = HashMap::with_capacity(entries.len());
        for (i, entry) in entries.iter().enumerate() {
            index.entry(entry.record.id.clone()).or_insert(i);
        }
        *self.entries.borrow_mut() = entries;
        *self.entry_index.borrow_mut() = index;
        self.fill_filter_menu();
        self.fill_list();
        let shown = self.shown.borrow().clone();
        let exists = shown.as_ref().is_some_and(|id| self.entry(id).is_some());
        if shown.is_some() && !exists {
            // A copy: showing the target changes the chosen entries.
            let chosen = self.chosen.borrow().clone();
            self.show_target(&Target::of(chosen));
        } else if exists && self.unsaved_text().is_none() {
            self.show_entry(shown.as_deref());
        }
    }

    /// Opens the window, with the entry `id` if it is given. An ID that no
    /// entry has, as one typed on the command line may be, leaves the
    /// window as it was and says so.
    pub fn present(&self, id: Option<&str>, token: Option<String>) {
        self.refresh();
        let known = id.map(|id| self.stored_id(id));
        if let Some(Some(id)) = &known {
            if self.position_of(id).is_none() {
                // Not in the list: show every entry, its group unfolded.
                self.show_everything(id);
            }
            if self.unsaved_text().is_none() {
                self.choose(std::slice::from_ref(id));
                self.show_target(&Target::One(id.clone()));
                if let Some(position) = self.position_of(id) {
                    self.list
                        .scroll_to(position, gtk::ListScrollFlags::FOCUS, None);
                }
                self.split.set_show_content(true);
            }
        }
        if let Some(token) = token {
            self.window.set_startup_id(&token);
        }
        self.window.present();
        if let (Some(id), Some(None)) = (id, known) {
            self.toast(&tr_with("No History entry has the ID {id}.", &[("id", id)]));
        }
    }

    /// Clears the search, the filters and the mailbox, and unfolds the
    /// group of the entry `id`.
    fn show_everything(&self, id: &str) {
        self.filling.set(true);
        self.search.set_text("");
        self.mailboxes.set_active_name(Some(Mailbox::All.name()));
        self.filling.set(false);
        {
            let mut view = self.view.borrow_mut();
            view.words.clear();
            view.mailbox = Mailbox::All;
            view.date = DateRange::AllTime;
            view.app = None;
        }
        self.set_action_state("date", DateRange::AllTime.name());
        self.set_action_state("app", "");
        if let Some(entry) = self.entry(id) {
            let group = Group::of(
                history_list::local_day(entry.record.timestamp),
                history_list::local_day(Timestamp::now()),
            );
            self.folded.borrow_mut().remove(&group);
        }
        self.fill_filter_menu();
        self.fill_list();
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
        let i = *self.entry_index.borrow().get(id)?;
        self.entries.borrow().get(i).cloned()
    }

    /// The entries the mailbox, the search and the filters let through, in
    /// their groups.
    fn listed(&self, now: Timestamp) -> Vec<(Group, Vec<Entry>)> {
        let view = self.view.borrow();
        let cutoff = view.date.cutoff(now);
        let shown: Vec<Entry> = self
            .entries
            .borrow()
            .iter()
            .filter(|e| view.shows(&e.record, e.audio.is_some(), cutoff))
            .cloned()
            .collect();
        view.grouped(
            shown,
            |e| &e.record,
            history_list::local_day(now),
            history_list::local_day,
        )
    }

    /// Builds the list again when time has changed it: on a new day, which
    /// moves Today and Yesterday, or once an entry is past the date filter.
    pub fn refresh(&self) {
        let now = Timestamp::now();
        let stale = self.listed_for.get().is_none_or(|(day, count)| {
            if day != history_list::local_day(now) {
                return true;
            }
            let view = self.view.borrow();
            let cutoff = view.date.cutoff(now);
            cutoff.is_some()
                && self
                    .entries
                    .borrow()
                    .iter()
                    .filter(|e| view.shows(&e.record, e.audio.is_some(), cutoff))
                    .count()
                    != count
        });
        if stale {
            self.fill_list();
        }
    }

    /// The entries of the list, in its order.
    fn listed_entries(&self) -> Vec<Entry> {
        self.listed(Timestamp::now())
            .into_iter()
            .flat_map(|(_, entries)| entries)
            .collect()
    }

    fn fill_list(&self) {
        let now = Timestamp::now();
        let groups = self.listed(now);
        let count: usize = groups.iter().map(|(_, members)| members.len()).sum();
        self.listed_for
            .set(Some((history_list::local_day(now), count)));
        let folded = self.folded.borrow().clone();
        let mut rows = Vec::new();
        let mut positions = HashMap::with_capacity(count);
        for (group, members) in &groups {
            let expanded = !folded.contains(group);
            rows.push(glib::BoxedAnyObject::new(Item::Group {
                group: *group,
                count: members.len(),
                expanded,
            }));
            if expanded {
                for entry in members {
                    let position = u32::try_from(rows.len()).unwrap_or(u32::MAX);
                    positions.entry(entry.record.id.clone()).or_insert(position);
                    rows.push(glib::BoxedAnyObject::new(Item::Entry {
                        id: entry.record.id.clone(),
                        preview: entry.record.preview(),
                        meta: meta_line(&entry.record, false),
                        audio: entry.audio.is_some(),
                    }));
                }
            }
        }
        self.filling.set(true);
        *self.positions.borrow_mut() = positions;
        self.store.splice(0, self.store.n_items(), &rows);
        self.filling.set(false);
        let view = self.view.borrow().clone();
        self.list_title.set_title(&view.mailbox.title());
        self.list_title.set_subtitle(&tr_plural(
            "{count} entry",
            "{count} entries",
            count,
            &[("count", &count.to_string())],
        ));
        let name = if count > 0 {
            "list"
        } else if view.is_filtered() {
            "no-results"
        } else if view.mailbox == Mailbox::WithAudio {
            "no-audio"
        } else {
            "empty"
        };
        self.list_stack.set_visible_child_name(name);
        // The chosen entries that are still listed stay chosen, as on macOS,
        // in the order of the list, which a new sort order changes.
        let mut chosen: Vec<(u32, String)> = self
            .chosen
            .borrow()
            .iter()
            .filter_map(|id| Some((self.position_of(id)?, id.clone())))
            .collect();
        chosen.sort_unstable_by_key(|(position, _)| *position);
        let chosen: Vec<String> = chosen.into_iter().map(|(_, id)| id).collect();
        self.choose(&chosen);
        let before = self.chosen.replace(chosen.clone());
        // Several chosen entries may be fewer now.
        if before != chosen
            && !matches!(
                self.detail_stack.visible_child_name().as_deref(),
                Some("entry")
            )
        {
            self.show_target(&Target::of(chosen));
        }
        let filtered = self.view.borrow().is_filtered();
        if let Some(action) = self.actions.lookup_action("clear-filters")
            && let Ok(action) = action.downcast::<gio::SimpleAction>()
        {
            action.set_enabled(filtered);
        }
    }

    /// The Filter menu: the dates, the apps of History, and Clear Filters
    /// while a filter or the search leaves entries out.
    fn fill_filter_menu(&self) {
        let dates = gio::Menu::new();
        for range in DateRange::ALL {
            dates.append(
                Some(&range.title()),
                Some(&format!("history.date::{}", range.name())),
            );
        }
        let apps = gio::Menu::new();
        let all = gio::MenuItem::new(Some(&tr("All Apps")), None);
        all.set_action_and_target_value(Some("history.app"), Some(&"".to_variant()));
        apps.append_item(&all);
        let listed = gio::Menu::new();
        let records: Vec<Record> = self
            .entries
            .borrow()
            .iter()
            .map(|e| e.record.clone())
            .collect();
        for (id, name) in history_list::apps(&records) {
            let item = gio::MenuItem::new(Some(&name), None);
            item.set_action_and_target_value(Some("history.app"), Some(&id.to_variant()));
            listed.append_item(&item);
        }
        apps.append_section(None, &listed);
        let menu = &self.filter_menu;
        menu.remove_all();
        menu.append_submenu(Some(&tr("Date")), &dates);
        menu.append_submenu(Some(&tr("App")), &apps);
        let clear = gio::Menu::new();
        clear.append(Some(&tr("Clear Filters")), Some("history.clear-filters"));
        menu.append_section(None, &clear);
    }

    /// The search or a filter changed.
    fn filters_changed(&self) {
        if self.filling.get() {
            return;
        }
        self.fill_list();
    }

    /// As on macOS: every app and date, and no search; the mailbox stays.
    fn clear_filters(&self) {
        {
            let mut view = self.view.borrow_mut();
            view.date = DateRange::AllTime;
            view.app = None;
        }
        self.set_action_state("date", DateRange::AllTime.name());
        self.set_action_state("app", "");
        // Fills the list.
        self.search.set_text("");
        self.view.borrow_mut().words.clear();
        self.fill_list();
    }

    fn set_action_state(&self, name: &str, value: &str) {
        if let Some(action) = self.actions.lookup_action(name)
            && let Ok(action) = action.downcast::<gio::SimpleAction>()
        {
            action.set_state(&value.to_variant());
        }
    }

    /// Folds a group's entries away, or shows them again.
    fn fold(&self, group: Group) {
        {
            let mut folded = self.folded.borrow_mut();
            if !folded.remove(&group) {
                folded.insert(group);
            }
        }
        self.fill_list();
    }

    fn item_at(&self, position: u32) -> Option<glib::BoxedAnyObject> {
        self.store.item(position).and_downcast()
    }

    /// The ID of the entry at `position`, not of a heading.
    fn id_at(&self, position: u32) -> Option<String> {
        let object = self.item_at(position)?;
        match &*object.borrow::<Item>() {
            Item::Entry { id, .. } => Some(id.clone()),
            Item::Group { .. } => None,
        }
    }

    /// Whether the row at `x`, `y` of the list is an entry, not a heading,
    /// including the row's padding around its content.
    fn entry_at(&self, x: f64, y: f64) -> bool {
        let list = self.list.upcast_ref::<gtk::Widget>();
        let mut widget = self.list.pick(x, y, gtk::PickFlags::DEFAULT);
        while let Some(current) = widget {
            let parent = current.parent();
            if parent.as_ref() == Some(list) {
                return current
                    .first_child()
                    .and_downcast::<gtk::Stack>()
                    .is_some_and(|stack| stack.visible_child_name().as_deref() == Some("entry"));
            }
            widget = parent;
        }
        false
    }

    fn position_of(&self, id: &str) -> Option<u32> {
        self.positions.borrow().get(id).copied()
    }

    /// The chosen entries, in the order of the list.
    fn selected_ids(&self) -> Vec<String> {
        let bits = self.selection.selection();
        (0..self.store.n_items())
            .filter(|&i| bits.contains(i))
            .filter_map(|i| self.id_at(i))
            .collect()
    }

    /// Chooses the entries `ids` and no others, quietly.
    fn choose(&self, ids: &[String]) {
        let selected = gtk::Bitset::new_empty();
        for id in ids {
            if let Some(position) = self.position_of(id) {
                selected.add(position);
            }
        }
        let mask = gtk::Bitset::new_range(0, self.store.n_items());
        self.filling.set(true);
        self.selection.set_selection(&selected, &mask);
        self.filling.set(false);
    }

    /// Ctrl+A: every entry of the list, none of the headings.
    fn select_all(self: &Rc<Self>) {
        let ids: Vec<String> = (0..self.store.n_items())
            .filter_map(|i| self.id_at(i))
            .collect();
        self.choose(&ids);
        self.selection_changed();
    }

    /// The entries the copy, export and delete actions act on: those chosen
    /// in the list, or else the one on the right.
    fn targets(&self) -> Vec<String> {
        let chosen = self.chosen.borrow().clone();
        if !chosen.is_empty() {
            return chosen;
        }
        self.shown.borrow().iter().cloned().collect()
    }

    fn selection_changed(self: &Rc<Self>) {
        if self.filling.get() {
            return;
        }
        let ids = self.selected_ids();
        if ids == *self.chosen.borrow() {
            return;
        }
        glib::spawn_future_local(Rc::clone(self).leave_for(Target::of(ids)));
    }

    /// Opens the menu of the chosen entries at the row at `position`, which
    /// is chosen alone first unless it is among them.
    fn open_context_menu(self: &Rc<Self>, position: u32, widget: &gtk::Widget, x: f64, y: f64) {
        let Some(id) = self.id_at(position) else {
            return;
        };
        if !self.chosen.borrow().contains(&id) {
            self.selection.select_item(position, true);
        }
        let Some(point) =
            widget.compute_point(&self.list, &gtk::graphene::Point::new(x as f32, y as f32))
        else {
            return;
        };
        self.context_menu.set_pointing_to(Some(&gdk::Rectangle::new(
            point.x() as i32,
            point.y() as i32,
            1,
            1,
        )));
        self.context_menu.popup();
    }

    /// Shows `target` on the right: an entry, the chosen entries, or the
    /// hint to pick one.
    fn show_target(&self, target: &Target) {
        match target {
            Target::Nothing => self.show_entry(None),
            Target::One(id) => self.show_entry(Some(id)),
            Target::Several(ids) => {
                self.stop_playback();
                *self.shown.borrow_mut() = None;
                *self.shown_text.borrow_mut() = None;
                self.several.set_title(&tr_plural(
                    "{count} Entry Selected",
                    "{count} Entries Selected",
                    ids.len(),
                    &[("count", &ids.len().to_string())],
                ));
                self.content.set_title(&tr("History"));
                self.detail_stack.set_visible_child_name("several");
                for action in &self.detail_actions {
                    action.set_sensitive(true);
                }
            }
        }
        *self.chosen.borrow_mut() = target.ids();
    }

    /// Shows the entry `id` on the right, or the hint to pick one.
    fn show_entry(&self, id: Option<&str>) {
        let entry = id.and_then(|id| self.entry(id));
        let same = entry.as_ref().is_some_and(|e| {
            self.shown.borrow().as_deref() == Some(e.record.id.as_str())
                && self.shown_text.borrow().as_deref() == Some(e.record.final_text.as_str())
        });
        if !same {
            self.stop_playback();
        }
        *self.shown.borrow_mut() = entry.as_ref().map(|e| e.record.id.clone());
        *self.shown_text.borrow_mut() = entry.as_ref().map(|e| e.record.final_text.clone());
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
        if !same {
            self.show_position(None, record.duration_seconds);
        }
        self.filling.set(true);
        self.text.buffer().set_text(&record.final_text);
        self.original.buffer().set_text(&record.raw_text);
        self.filling.set(false);
        self.edit_bar.set_reveal_child(false);
        // As on macOS, only an entry whose text changed after the engine
        // has an original to compare; a new entry starts on Final.
        let compared = record.was_post_processed();
        self.versions.set_visible(compared);
        if !same || !compared {
            *self.diffed.borrow_mut() = None;
            self.diff_tickets.cancel();
            self.versions.set_active_name(Some(Version::Final.name()));
            self.version_stack
                .set_visible_child_name(Version::Final.name());
        }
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

    /// Shows the final text to edit, the original, or the changes between
    /// them.
    fn show_version(self: &Rc<Self>, version: Version) {
        self.version_stack.set_visible_child_name(version.name());
        if version == Version::Changes {
            self.fill_changes();
        }
    }

    /// Fills Changes with the diff of the entry on the right, off the main
    /// thread when its texts are long, as on macOS.
    fn fill_changes(self: &Rc<Self>) {
        let Some(entry) = self.shown.borrow().as_deref().and_then(|id| self.entry(id)) else {
            return;
        };
        if self.diffed.borrow().as_deref() == Some(entry.record.id.as_str()) {
            return;
        }
        let original = entry.record.raw_text.trim().to_owned();
        let processed = entry.record.final_text.clone();
        let id = entry.record.id.clone();
        if original.len() + processed.len() <= history_diff::INLINE_BYTES {
            let diff = history_diff::word_diff(&original, &processed, history_diff::MAX_CELLS);
            self.show_diff(&id, diff);
            return;
        }
        self.changes_stack.set_visible_child_name("loading");
        let ticket = self.diff_tickets.issue();
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let diff = gio::spawn_blocking(move || {
                history_diff::word_diff(&original, &processed, history_diff::MAX_CELLS)
            })
            .await
            .unwrap_or(None);
            // The window went, or shows another entry now. A hidden window
            // keeps the diff for when it opens again.
            let Some(this) = weak.upgrade() else {
                return;
            };
            if this.diff_tickets.valid(ticket) {
                this.show_diff(&id, diff);
            }
        });
    }

    fn show_diff(&self, id: &str, diff: Option<Vec<Segment>>) {
        *self.diffed.borrow_mut() = Some(id.to_owned());
        let Some(segments) = diff else {
            self.changes_stack.set_visible_child_name("unavailable");
            return;
        };
        let buffer = self.changes.buffer();
        buffer.set_text("");
        for (index, segment) in segments.iter().enumerate() {
            let mut end = buffer.end_iter();
            if index > 0 {
                buffer.insert(&mut end, " ");
            }
            match segment {
                Segment::Unchanged(word) => buffer.insert(&mut end, word),
                Segment::Removed(word) => {
                    buffer.insert_with_tags_by_name(&mut end, word, &["removed"])
                }
                Segment::Added(word) => buffer.insert_with_tags_by_name(&mut end, word, &["added"]),
            }
        }
        self.changes
            .update_property(&[gtk::accessible::Property::Description(
                &history_diff::spoken(
                    &segments,
                    |word| tr_with("(Removed: {word})", &[("word", word)]),
                    |word| tr_with("(Added: {word})", &[("word", word)]),
                ),
            )]);
        self.color_changes();
        self.changes_stack.set_visible_child_name("diff");
    }

    /// Colours removed words as errors and added ones as successes, in the
    /// colours of the style, with a light background as on macOS.
    fn color_changes(&self) {
        let table = self.changes.buffer().tag_table();
        for (name, probe) in [
            ("removed", &self.removed_color),
            ("added", &self.added_color),
        ] {
            let Some(tag) = table.lookup(name) else {
                continue;
            };
            let color = probe.color();
            let background = gdk::RGBA::new(color.red(), color.green(), color.blue(), 0.12);
            tag.set_foreground_rgba(Some(&color));
            tag.set_background_rgba(Some(&background));
        }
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
        *self.shown_text.borrow_mut() = None;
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

    /// Moves to `target`, once the edited text of the entry shown is saved
    /// or discarded.
    async fn leave_for(self: Rc<Self>, target: Target) {
        if self.unsaved_text().is_some() {
            // The selection goes back while the dialog asks.
            let shown: Vec<String> = self.shown.borrow().iter().cloned().collect();
            self.choose(&shown);
            if self.ask_unsaved().await == Unsaved::Keep {
                return;
            }
            // Entries may have gone while the dialog asked: those that are
            // still listed, in the list's order.
            self.choose(&target.ids());
            self.show_target(&Target::of(self.selected_ids()));
            return;
        }
        self.show_target(&target);
    }

    fn copy(&self) {
        let ids = self.targets();
        let texts: Vec<String> = ids
            .iter()
            .filter_map(|id| self.entry(id))
            .map(|e| e.record.final_text)
            .collect();
        if texts.is_empty() {
            return;
        }
        // As on macOS, several entries go one after the other.
        self.window.clipboard().set_text(&texts.join("\n\n"));
        self.toast(&tr("Copied to clipboard"));
    }

    async fn confirm_delete(self: Rc<Self>) {
        let entries: Vec<Entry> = self
            .targets()
            .iter()
            .filter_map(|id| self.entry(id))
            .collect();
        let (heading, body) = match entries.as_slice() {
            [] => return,
            [entry] => (
                tr("Delete Entry?"),
                format!(
                    "{}\n\n{}",
                    entry.record.preview(),
                    tr("This cannot be undone.")
                ),
            ),
            several => (
                tr_plural(
                    "Delete {count} Entry?",
                    "Delete {count} Entries?",
                    several.len(),
                    &[("count", &several.len().to_string())],
                ),
                tr("This removes the selected history from this computer. This cannot be undone."),
            ),
        };
        let dialog = adw::AlertDialog::new(Some(&heading), Some(&body));
        dialog.add_responses(&[("cancel", &tr("Cancel")), ("delete", &tr("Delete"))]);
        dialog.set_response_appearance("delete", adw::ResponseAppearance::Destructive);
        dialog.set_default_response(Some("cancel"));
        dialog.set_close_response("cancel");
        if dialog.choose_future(Some(&self.window)).await == "delete" {
            let ids = entries.into_iter().map(|e| e.record.id).collect();
            self.request(Request::Delete(ids));
            self.split.set_show_content(false);
        }
    }

    /// Exports the entries `ids`, or every entry of the list, to a file the
    /// user picks.
    async fn export(self: Rc<Self>, ids: Option<Vec<String>>, format: Format) {
        let entries = match &ids {
            Some(ids) => ids.iter().filter_map(|id| self.entry(id)).collect(),
            // The list as it is now, which time may have changed.
            None => {
                self.refresh();
                self.listed_entries()
            }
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
                self.toast(&tr_with(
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
            self.toast(&tr_with(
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
                        this.toast(&tr_with(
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

/// A text view in a card, as the entry shows its texts. Only the final
/// text can be edited.
fn text_view(editable: bool) -> gtk::TextView {
    gtk::TextView::builder()
        .wrap_mode(gtk::WrapMode::WordChar)
        .top_margin(12)
        .bottom_margin(12)
        .left_margin(12)
        .right_margin(12)
        .height_request(160)
        .editable(editable)
        .cursor_visible(editable)
        // Replaces the text view's own `view` class on purpose: its
        // background would cover the card's.
        .css_classes(["card"])
        .build()
}

/// The export formats, for the chosen entries.
fn export_menu() -> gio::Menu {
    let menu = gio::Menu::new();
    for format in Format::ALL {
        menu.append(
            Some(&format.title()),
            Some(&format!("history.export-chosen::{}", format.extension())),
        );
    }
    menu
}

fn group_index(group: Group) -> i32 {
    Group::ALL
        .iter()
        .position(|g| *g == group)
        .unwrap_or_default() as i32
}

/// The words of a search, in lower case.
fn words_of(query: &str) -> Vec<String> {
    query.split_whitespace().map(str::to_lowercase).collect()
}

fn format_of(extension: &str) -> Option<Format> {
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

    #[test]
    fn several_entries_are_a_target_of_their_own() {
        assert_eq!(Target::of(Vec::new()), Target::Nothing);
        assert_eq!(Target::of(vec!["A".into()]), Target::One("A".into()));
        let several = Target::of(vec!["A".into(), "B".into()]);
        assert_eq!(several.ids(), ["A", "B"]);
        assert_eq!(Version::from_name("changes"), Version::Changes);
        assert_eq!(Version::from_name("?"), Version::Final);
        assert_eq!(words_of("  Hello  World "), ["hello", "world"]);
        assert_eq!(group_index(Group::Older), 4);
    }

    /// Runs `test` on GTK's thread for tests. Without a display, as in CI,
    /// it is skipped.
    fn with_gtk(test: impl FnOnce() + Send + std::panic::UnwindSafe + 'static) {
        if std::env::var_os("WAYLAND_DISPLAY").is_none() && std::env::var_os("DISPLAY").is_none() {
            eprintln!("skipped: no display");
            return;
        }
        gtk::test_synced(move || {
            adw::init().expect("libadwaita starts");
            test();
        });
    }

    /// The application of every window test: a second one could not
    /// register on the session bus.
    fn application() -> adw::Application {
        thread_local! {
            static APPLICATION: adw::Application = {
                let application =
                    adw::Application::new(None::<&str>, gio::ApplicationFlags::NON_UNIQUE);
                application
                    .register(None::<&gio::Cancellable>)
                    .expect("the application registers");
                application
            };
        }
        APPLICATION.with(Clone::clone)
    }

    fn entry(text: &str, minutes_ago: i64) -> Entry {
        let time = Timestamp(Timestamp::now().0 - minutes_ago * 60_000);
        Entry {
            record: Record::new(time, text, text, "whisper"),
            audio: None,
            engine: "Whisper".into(),
        }
    }

    #[test]
    fn entries_can_go_while_the_window_shows_them() {
        with_gtk(|| {
            let window = HistoryWindow::new(&application());
            let [a, b, c] = [entry("first", 1), entry("second", 2), entry("third", 3)];
            let id = |e: &Entry| e.record.id.clone();
            window.update(vec![a.clone(), b.clone(), c.clone()]);
            for e in [&a, &b, &c] {
                let position = window.position_of(&e.record.id).expect("listed");
                assert_eq!(window.id_at(position), Some(id(e)));
                assert_eq!(window.entry(&e.record.id).map(|e| e.record.id), Some(id(e)));
            }

            // The entry on the right goes, as when the retention removes it
            // or the API deletes it.
            window.choose(&[id(&a)]);
            window.show_target(&Target::One(id(&a)));
            window.update(vec![b.clone(), c.clone()]);
            assert!(window.chosen.borrow().is_empty());
            assert_eq!(*window.shown.borrow(), None);
            assert_eq!(
                window.detail_stack.visible_child_name().as_deref(),
                Some("none")
            );
            assert_eq!(window.position_of(&id(&a)), None);
            assert!(window.entry(&id(&a)).is_none());

            // One of two chosen entries goes: the other one is shown.
            window.choose(&[id(&b), id(&c)]);
            window.show_target(&Target::Several(vec![id(&b), id(&c)]));
            window.update(vec![c.clone()]);
            assert_eq!(*window.chosen.borrow(), [id(&c)]);
            assert_eq!(window.shown.borrow().as_deref(), Some(id(&c).as_str()));
            assert_eq!(window.selected_ids(), [id(&c)]);

            // Folded groups have no rows.
            for group in Group::ALL {
                window.fold(group);
            }
            assert_eq!(window.position_of(&id(&c)), None);
            for group in Group::ALL {
                window.fold(group);
            }
            assert!(window.position_of(&id(&c)).is_some());
            window.window.destroy();
        });
    }

    #[test]
    fn the_list_follows_the_order_and_the_time() {
        with_gtk(|| {
            let window = HistoryWindow::new(&application());
            let [a, b, c] = [entry("first", 1), entry("second", 2), entry("third", 3)];
            let id = |e: &Entry| e.record.id.clone();
            window.update(vec![a.clone(), b.clone(), c.clone()]);

            // Chosen entries keep the order of the list when it changes.
            window.choose(&[id(&a), id(&c)]);
            window.show_target(&Target::Several(vec![id(&a), id(&c)]));
            window.view.borrow_mut().sort = SortOrder::OldestFirst;
            window.fill_list();
            assert_eq!(window.targets(), [id(&c), id(&a)]);
            assert_eq!(window.selected_ids(), [id(&c), id(&a)]);

            // Nothing changed: the list stays as it is.
            let listed = window.listed_for.get();
            window.refresh();
            assert_eq!(window.listed_for.get(), listed);

            // A new day builds it again.
            let (today, count) = listed.expect("listed");
            window.listed_for.set(Some((Day(today.0 - 1), count)));
            window.refresh();
            assert_eq!(window.listed_for.get(), listed);

            // An entry past the date filter leaves the list.
            window.view.borrow_mut().date = DateRange::Last7Days;
            window.fill_list();
            assert!(window.position_of(&id(&c)).is_some());
            let index = *window.entry_index.borrow().get(&id(&c)).expect("an entry");
            let eight_days_ago = Timestamp(Timestamp::now().0 - 8 * 86_400_000);
            window.entries.borrow_mut()[index].record.timestamp = eight_days_ago;
            window.refresh();
            assert_eq!(window.position_of(&id(&c)), None);
            assert_eq!(window.targets(), [id(&a)]);
            window.window.destroy();
        });
    }
}
