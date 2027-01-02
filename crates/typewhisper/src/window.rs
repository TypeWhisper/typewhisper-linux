//! The settings window, as in the macOS and Windows apps: a sidebar with every
//! page and the page it selects. A page without content yet says that it comes
//! later; once a page module exists, its page takes the placeholder's place.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gio, glib};
use tw_platform::i18n::{n_, tr, tr_with};

use crate::APP_ID;

pub const HOME: &str = "home";
pub const GENERAL: &str = "general";
pub const APPEARANCE: &str = "appearance";
pub const DICTATION: &str = "dictation";
pub const RECOVERY: &str = "recovery";
pub const HOTKEYS: &str = "hotkeys";
pub const FILE_TRANSCRIPTION: &str = "file-transcription";
pub const RECORDER: &str = "recorder";
pub const HISTORY: &str = "history";
pub const STATISTICS: &str = "statistics";
pub const ADVANCED: &str = "advanced";
pub const DISCOVER_PLUGINS: &str = "discover-plugins";
pub const DICTIONARY: &str = "dictionary";
pub const SNIPPETS: &str = "snippets";
pub const WORKFLOWS: &str = "workflows";
pub const PREMIUM: &str = "premium";
pub const LICENSE: &str = "license";

/// The built-in pages in the macOS app's order: name, title and icon. A line
/// separates the sections, without headings, as on macOS and Windows. The
/// plugins' pages follow Discover Plugins.
const SECTIONS: &[&[(&str, &str, &str)]] = &[
    &[(HOME, n_("Home"), "user-home-symbolic")],
    &[
        (GENERAL, n_("General"), "applications-system-symbolic"),
        (
            APPEARANCE,
            n_("Appearance"),
            "applications-graphics-symbolic",
        ),
        (
            DICTATION,
            n_("Dictation"),
            "audio-input-microphone-symbolic",
        ),
        (RECOVERY, n_("Recovery"), "document-revert-symbolic"),
        (HOTKEYS, n_("Hotkeys"), "input-keyboard-symbolic"),
        (
            FILE_TRANSCRIPTION,
            n_("File Transcription"),
            "text-x-generic-symbolic",
        ),
        (RECORDER, n_("Recorder"), "media-record-symbolic"),
        ("speakers", n_("Speakers"), "avatar-default-symbolic"),
    ],
    &[
        (
            HISTORY,
            n_("History & Sync"),
            "document-open-recent-symbolic",
        ),
        (
            STATISTICS,
            n_("Statistics"),
            "x-office-presentation-symbolic",
        ),
        (
            DICTIONARY,
            n_("Dictionary"),
            "tools-check-spelling-symbolic",
        ),
        // A stored text, as macOS's `text.badge.plus`; Dictation's
        // app-aware formatting has `insert-text-symbolic`.
        (SNIPPETS, n_("Snippets"), "accessories-text-editor-symbolic"),
        (WORKFLOWS, n_("Workflows"), "system-run-symbolic"),
        (PREMIUM, n_("Premium"), "starred-symbolic"),
    ],
    &[(
        DISCOVER_PLUGINS,
        n_("Discover Plugins"),
        "application-x-addon-symbolic",
    )],
    &[
        (ADVANCED, n_("Advanced"), "preferences-system-symbolic"),
        (LICENSE, n_("License"), "application-certificate-symbolic"),
    ],
];
/// The section that ends with the plugins' pages.
const PLUGIN_SECTION: usize = 3;
/// The same text on every page that has no content yet, without promises
/// about what each one will hold.
const LATER: &str = n_("This page is coming in a later version.");
/// Narrower windows show the sidebar or a page, not both.
const NARROW: f64 = 600.0;

/// The names of the built-in pages, in the sidebar's order.
pub fn page_names() -> impl Iterator<Item = &'static str> {
    SECTIONS
        .iter()
        .flat_map(|section| section.iter().map(|(name, _, _)| *name))
}

/// The name of a plugin's page.
pub fn plugin_page(id: &str) -> String {
    format!("plugin:{id}")
}

/// The plugin a page belongs to, if it is a plugin's page.
pub fn plugin_of(page: &str) -> Option<&str> {
    page.strip_prefix("plugin:")
}

/// A page in the sidebar.
struct Entry {
    row: gtk::ListBoxRow,
    /// The page's name in the stack.
    name: String,
    title: String,
    section: usize,
    /// After the title: a count or a mark, see [`SettingsWindow::mark`].
    marks: gtk::Box,
    /// Why a plugin does not run, see [`SettingsWindow::dim_plugin`].
    dim_note: RefCell<Option<String>>,
    /// What the mark means.
    mark_note: RefCell<Option<String>>,
}

impl Entry {
    /// Tells screen readers what the dimming and the marks show.
    fn describe(&self) {
        let notes: Vec<String> = [&self.dim_note, &self.mark_note]
            .iter()
            .filter_map(|note| note.borrow().clone())
            .collect();
        if notes.is_empty() {
            self.row
                .reset_property(gtk::AccessibleProperty::Description);
        } else {
            self.row
                .update_property(&[gtk::accessible::Property::Description(&notes.join(", "))]);
        }
    }
}

/// What follows a page's title in the sidebar.
pub enum Mark {
    None,
    /// A number in a pill, as on Discover Plugins for its updates.
    Count(usize),
    /// The arrow of a plugin with an update. The icon theme has no plain
    /// arrow, only chevrons.
    Update,
}

type Shown = Box<dyn Fn(&str)>;

/// Tells the pages the user picks in the sidebar from those the app opens.
#[derive(Default)]
struct Picking {
    /// How many selections of the app run.
    opening: Cell<u32>,
}

impl Picking {
    /// Runs `select` as the app's selection.
    fn by_app(&self, select: impl FnOnce()) {
        self.opening.set(self.opening.get() + 1);
        select();
        self.opening.set(self.opening.get() - 1);
    }

    /// Whether a page selected now is the user's choice.
    fn by_user(&self) -> bool {
        self.opening.get() == 0
    }
}

pub struct SettingsWindow {
    pub window: adw::ApplicationWindow,
    toasts: adw::ToastOverlay,
    split: adw::NavigationSplitView,
    content: adw::NavigationPage,
    stack: gtk::Stack,
    sidebar: gtk::ListBox,
    /// In the sidebar's order.
    entries: Rc<RefCell<Vec<Entry>>>,
    /// Called with the name of each page the sidebar selects.
    shown: RefCell<Vec<Shown>>,
    /// Called with the name of each page the user picks in the sidebar.
    picked: RefCell<Vec<Shown>>,
    picking: Picking,
}

impl SettingsWindow {
    /// Builds the window with every built-in page. `pages` are those with
    /// content, by name; the others show a placeholder.
    pub fn new(application: &adw::Application, pages: &[(&str, gtk::Widget)]) -> Rc<Self> {
        let sidebar = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::Browse)
            .css_classes(["navigation-sidebar"])
            .build();
        sidebar.update_property(&[gtk::accessible::Property::Label(&tr("Settings"))]);
        // As on macOS, the setup wizard and the Error Log open from the app.
        let tools = gio::Menu::new();
        tools.append(Some(&tr("TypeWhisper Setup")), Some("app.setup"));
        tools.append(Some(&tr("Error Log")), Some("app.error-log"));
        let about = gio::Menu::new();
        about.append(Some(&tr("About TypeWhisper")), Some("app.about"));
        about.append(Some(&tr("Quit")), Some("app.quit"));
        let menu = gio::Menu::new();
        menu.append_section(None, &tools);
        menu.append_section(None, &about);
        let menu_button = gtk::MenuButton::builder()
            .icon_name("open-menu-symbolic")
            .tooltip_text(tr("Main Menu"))
            .primary(true)
            .menu_model(&menu)
            .build();
        let sidebar_header = adw::HeaderBar::new();
        sidebar_header.pack_end(&menu_button);
        let sidebar_view = adw::ToolbarView::new();
        sidebar_view.add_top_bar(&sidebar_header);
        sidebar_view.set_content(Some(
            &gtk::ScrolledWindow::builder()
                .hscrollbar_policy(gtk::PolicyType::Never)
                .child(&sidebar)
                .build(),
        ));
        let sidebar_page = adw::NavigationPage::builder()
            .title("TypeWhisper")
            .child(&sidebar_view)
            .build();

        let stack = gtk::Stack::new();
        let content_view = adw::ToolbarView::new();
        content_view.add_top_bar(&adw::HeaderBar::new());
        content_view.set_content(Some(&stack));
        let content = adw::NavigationPage::builder()
            .title(tr(SECTIONS[0][0].1))
            .child(&content_view)
            .build();
        let split = adw::NavigationSplitView::builder()
            .sidebar(&sidebar_page)
            .content(&content)
            .build();
        // Toasts show over the whole window, whichever page is open.
        let toasts = adw::ToastOverlay::new();
        toasts.set_child(Some(&split));

        // The application keeps the window; activate() presents it again.
        let window = adw::ApplicationWindow::builder()
            .application(application)
            .title("TypeWhisper")
            .default_width(860)
            .default_height(700)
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

        let about = gio::SimpleAction::new("about", None);
        about.connect_activate(glib::clone!(
            #[weak]
            window,
            move |_, _| show_about(&window)
        ));
        application.add_action(&about);

        let this = Rc::new(Self {
            window,
            toasts,
            split,
            content,
            stack,
            sidebar,
            entries: Rc::default(),
            shown: RefCell::default(),
            picked: RefCell::default(),
            picking: Picking::default(),
        });
        let entries = Rc::clone(&this.entries);
        this.sidebar.set_header_func(move |row, before| {
            let entries = entries.borrow();
            let section =
                |row: &gtk::ListBoxRow| entries.iter().find(|e| &e.row == row).map(|e| e.section);
            if before.is_none_or(|before| section(before) == section(row)) {
                row.set_header(None::<&gtk::Widget>);
            } else if row.header().is_none() {
                row.set_header(Some(&gtk::Separator::new(gtk::Orientation::Horizontal)));
            }
        });
        for (section, pages_in_section) in SECTIONS.iter().enumerate() {
            for &(name, title, icon) in *pages_in_section {
                let title = tr(title);
                let page = pages
                    .iter()
                    .find(|(page, _)| *page == name)
                    .map(|(_, widget)| widget.clone())
                    .unwrap_or_else(|| placeholder(&title, icon).upcast());
                this.insert(None, section, name, &title, icon, &page);
            }
        }
        this.sidebar.connect_row_selected(glib::clone!(
            #[weak]
            this,
            move |_, row| {
                let Some(row) = row else {
                    return;
                };
                let Some((name, title)) = this
                    .entries
                    .borrow()
                    .iter()
                    .find(|e| &e.row == row)
                    .map(|e| (e.name.clone(), e.title.clone()))
                else {
                    return;
                };
                this.stack.set_visible_child_name(&name);
                this.content.set_title(&title);
                for shown in this.shown.borrow().iter() {
                    shown(&name);
                }
                if this.picking.by_user() {
                    this.notify_picked(&name);
                }
            }
        ));
        // A list box moves the focus from row to row with Tab, and each row
        // it passes opens its page. Tab leaves the sidebar instead, for the
        // page or the main menu; the arrow keys move between the pages.
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        keys.connect_key_pressed(glib::clone!(
            #[weak]
            this,
            #[weak]
            menu_button,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |_, key, _, _| match key {
                gtk::gdk::Key::Tab | gtk::gdk::Key::KP_Tab if this.focus_page() => {
                    glib::Propagation::Stop
                }
                gtk::gdk::Key::ISO_Left_Tab if menu_button.grab_focus() => {
                    glib::Propagation::Stop
                }
                _ => glib::Propagation::Proceed,
            }
        ));
        this.sidebar.add_controller(keys);
        // In a narrow window, choosing a page opens it; arrow keys only move
        // the selection. A click on the page that is open picks it again.
        this.sidebar.connect_row_activated(glib::clone!(
            #[weak]
            this,
            move |_, row| {
                this.split.set_show_content(true);
                let name = this
                    .entries
                    .borrow()
                    .iter()
                    .find(|e| &e.row == row)
                    .map(|e| e.name.clone());
                if let Some(name) = name {
                    this.notify_picked(&name);
                }
            }
        ));
        let first = this.entries.borrow().first().map(|e| e.row.clone());
        if let Some(first) = first {
            this.picking
                .by_app(|| this.sidebar.select_row(Some(&first)));
            gtk::prelude::GtkWindowExt::set_focus(&this.window, Some(&first));
        }
        this
    }

    /// Adds a plugin's page after Discover Plugins, among the plugins by
    /// name.
    pub fn add_plugin_page(&self, id: &str, title: &str, icon: &str, page: &gtk::Widget) {
        let position = {
            let entries = self.entries.borrow();
            let key = title.to_lowercase();
            entries
                .iter()
                .position(|e| plugin_of(&e.name).is_some() && e.title.to_lowercase() > key)
                .or_else(|| {
                    entries
                        .iter()
                        .rposition(|e| e.section == PLUGIN_SECTION)
                        .map(|i| i + 1)
                })
                .unwrap_or(0)
        };
        self.insert(
            Some(position),
            PLUGIN_SECTION,
            &plugin_page(id),
            title,
            icon,
            page,
        );
    }

    /// Removes a plugin's page. Returns whether it was the open one, so that
    /// the caller opens another.
    pub fn remove_plugin_page(&self, id: &str) -> bool {
        let name = plugin_page(id);
        let showing = self.showing(&name);
        let entry = {
            let mut entries = self.entries.borrow_mut();
            let Some(index) = entries.iter().position(|e| e.name == name) else {
                return false;
            };
            entries.remove(index)
        };
        if showing {
            // The focus would otherwise move on to the next row and open it.
            gtk::prelude::GtkWindowExt::set_focus(&self.window, None::<&gtk::Widget>);
        }
        self.picking.by_app(|| self.sidebar.remove(&entry.row));
        if let Some(page) = self.stack.child_by_name(&name) {
            self.stack.remove(&page);
        }
        self.sidebar.invalidate_headers();
        showing
    }

    /// Dims a plugin's entry while the plugin does not run, as macOS dims a
    /// disabled plugin. `note` says why, for screen readers.
    pub fn dim_plugin(&self, id: &str, note: Option<&str>) {
        let name = plugin_page(id);
        let entries = self.entries.borrow();
        let Some(entry) = entries.iter().find(|e| e.name == name) else {
            return;
        };
        if let Some(content) = entry.row.child() {
            if note.is_some() {
                content.add_css_class("dim-label");
            } else {
                content.remove_css_class("dim-label");
            }
        }
        *entry.dim_note.borrow_mut() = note.map(str::to_owned);
        entry.describe();
    }

    /// Shows `mark` after the title of the page `name`; `note` says what it
    /// means, for screen readers and as its tooltip.
    pub fn mark(&self, name: &str, mark: Mark, note: Option<&str>) {
        let entries = self.entries.borrow();
        let Some(entry) = entries.iter().find(|e| e.name == name) else {
            return;
        };
        while let Some(child) = entry.marks.first_child() {
            entry.marks.remove(&child);
        }
        let widget: Option<gtk::Widget> = match mark {
            Mark::None => None,
            Mark::Count(count) => Some(
                gtk::Label::builder()
                    .label(count.to_string())
                    .css_classes(["tw-count"])
                    .valign(gtk::Align::Center)
                    .build()
                    .upcast(),
            ),
            Mark::Update => Some(
                gtk::Label::builder()
                    .label("↑")
                    .css_classes(["accent", "heading"])
                    .build()
                    .upcast(),
            ),
        };
        if let Some(widget) = &widget {
            widget.set_tooltip_text(note);
            entry.marks.append(widget);
        }
        entry.marks.set_visible(widget.is_some());
        *entry.mark_note.borrow_mut() = widget.and(note.map(str::to_owned));
        entry.describe();
    }

    /// Whether the page `name` is the one open.
    pub fn showing(&self, name: &str) -> bool {
        self.stack.visible_child_name().as_deref() == Some(name)
    }

    /// Whether the page `name` exists, such as a plugin's.
    pub fn has_page(&self, name: &str) -> bool {
        self.entries.borrow().iter().any(|e| e.name == name)
    }

    fn insert(
        &self,
        position: Option<usize>,
        section: usize,
        name: &str,
        title: &str,
        icon: &str,
        page: &gtk::Widget,
    ) {
        let label = gtk::Label::builder()
            .label(title)
            .xalign(0.0)
            .hexpand(true)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .build();
        let marks = gtk::Box::builder().visible(false).build();
        let content = gtk::Box::builder().spacing(12).build();
        content.append(&gtk::Image::from_icon_name(icon));
        content.append(&label);
        content.append(&marks);
        let row = gtk::ListBoxRow::builder().child(&content).build();
        row.update_property(&[gtk::accessible::Property::Label(title)]);
        self.stack.add_named(page, Some(name));
        let entry = Entry {
            row: row.clone(),
            name: name.to_owned(),
            title: title.to_owned(),
            section,
            marks,
            dim_note: RefCell::default(),
            mark_note: RefCell::default(),
        };
        // The sidebar asks for the sections while it inserts the row.
        let position = {
            let mut entries = self.entries.borrow_mut();
            let position = position.unwrap_or(entries.len());
            entries.insert(position, entry);
            position
        };
        self.picking
            .by_app(|| self.sidebar.insert(&row, position as i32));
        self.sidebar.invalidate_headers();
    }

    /// Opens the page with this name, and moves the keyboard focus into it.
    pub fn show(&self, name: &str) {
        let row = self
            .entries
            .borrow()
            .iter()
            .find(|e| e.name == name)
            .map(|e| e.row.clone());
        let Some(row) = row else {
            return;
        };
        // A focused control on the page that closes would make GTK move the
        // focus on by one once the new page shows.
        gtk::prelude::GtkWindowExt::set_focus(&self.window, None::<&gtk::Widget>);
        self.picking.by_app(|| self.sidebar.select_row(Some(&row)));
        self.split.set_show_content(true);
        self.focus_page();
    }

    /// Moves the keyboard focus to the first control of the open page.
    /// False when it is not shown, as in a narrow window that shows the
    /// sidebar.
    fn focus_page(&self) -> bool {
        let Some(page) = self.stack.visible_child() else {
            return false;
        };
        // Containers remember their last focused child, and the focus would
        // go on after it; the page starts at its top instead.
        let mut widget = page.clone();
        while let Some(child) = widget.focus_child() {
            widget.set_focus_child(None::<&gtk::Widget>);
            widget = child;
        }
        page.child_focus(gtk::DirectionType::TabForward)
    }

    /// Calls `shown` with the name of each page the sidebar selects.
    pub fn connect_shown(&self, shown: impl Fn(&str) + 'static) {
        self.shown.borrow_mut().push(Box::new(shown));
    }

    /// Calls `picked` with the name of each page the user picks in the
    /// sidebar, by a click or the keyboard; not for a page that [`show`]
    /// opens.
    ///
    /// [`show`]: Self::show
    pub fn connect_picked(&self, picked: impl Fn(&str) + 'static) {
        self.picked.borrow_mut().push(Box::new(picked));
    }

    fn notify_picked(&self, name: &str) {
        for picked in self.picked.borrow().iter() {
            picked(name);
        }
    }

    pub fn toast(&self, text: &str) {
        self.toasts
            .add_toast(adw::Toast::builder().title(text).use_markup(false).build());
    }

    /// A toast for work under way, which stays until the caller dismisses
    /// it, so the toast with the result follows at once.
    pub fn toast_until_dismissed(&self, text: &str) -> adw::Toast {
        let toast = adw::Toast::builder()
            .title(text)
            .use_markup(false)
            .timeout(0)
            .build();
        self.toasts.add_toast(toast.clone());
        toast
    }

    /// What says an announcement to a screen reader: the window while it
    /// shows, else the toast overlay inside it. GTK 4.20 sends nothing for a
    /// window once it is closed, but still does for a widget in it that a
    /// screen reader has seen, as libadwaita's toasts in a closed window are
    /// said. Before the window first shows, nothing is said either way.
    pub fn speaker(&self) -> gtk::Widget {
        if self.window.is_visible() {
            self.window.clone().upcast()
        } else {
            self.toasts.clone().upcast()
        }
    }

    /// A toast whose text wraps to more lines, for a notice that must be
    /// read in full, such as where to change a setting. It stays 10 seconds.
    pub fn toast_long(&self, text: &str) {
        let title = gtk::Label::builder()
            .label(text)
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::WordChar)
            .css_classes(["heading"])
            .build();
        self.toasts.add_toast(
            adw::Toast::builder()
                .custom_title(&title)
                .timeout(10)
                .build(),
        );
    }

    /// A toast with a button that runs `pressed`, such as one that opens the
    /// page of a plugin that was just installed.
    pub fn toast_with_button(&self, text: &str, button: &str, pressed: impl Fn() + 'static) {
        let toast = adw::Toast::builder()
            .title(text)
            .use_markup(false)
            .button_label(button)
            .timeout(12)
            .build();
        toast.connect_button_clicked(move |_| pressed());
        self.toasts.add_toast(toast);
    }

    /// A toast with a button that runs the action `action`, such as
    /// `app.open-recovery`. It stays 12 seconds, as long as the macOS app
    /// offers its button.
    pub fn toast_with_action(&self, text: &str, button: &str, action: &str) {
        self.toasts.add_toast(
            adw::Toast::builder()
                .title(text)
                .use_markup(false)
                .button_label(button)
                .action_name(action)
                .timeout(12)
                .build(),
        );
    }
}

/// A page that has no content yet.
fn placeholder(title: &str, icon: &str) -> adw::StatusPage {
    adw::StatusPage::builder()
        .icon_name(icon)
        .title(title)
        .description(tr(LATER))
        .build()
}

/// The About dialog. Like the macOS app's About panel, it names the app and
/// its version; the links and the license are the ones GNOME apps show. Legal
/// names the speech models and the libraries that run them, see issue #17.
fn show_about(window: &adw::ApplicationWindow) {
    let dialog = adw::AboutDialog::builder()
        .application_name("TypeWhisper")
        .application_icon(APP_ID)
        .version(env!("CARGO_PKG_VERSION"))
        .website("https://typewhisper.com")
        .issue_url("https://github.com/TypeWhisper/typewhisper-linux/issues")
        .license_type(gtk::License::Gpl30)
        .build();
    dialog.add_link(
        &tr("Source Code"),
        "https://github.com/TypeWhisper/typewhisper-linux",
    );
    // The speech models and the libraries the Parakeet plugin runs them with.
    // CC BY asks for credit, a link to the license and a note on changes.
    dialog.add_legal_section(
        "NVIDIA Parakeet TDT 0.6B v3",
        Some("© NVIDIA Corporation"),
        gtk::License::Custom,
        Some(&tr_with(
            "Licensed under {license}. TypeWhisper uses the int8 ONNX conversion from sherpa-onnx.",
            &[(
                "license",
                "<a href=\"https://creativecommons.org/licenses/by/4.0/\">CC BY 4.0</a>",
            )],
        )),
    );
    dialog.add_legal_section(
        "Parakeet Ultra",
        Some("© Moondream"),
        gtk::License::Custom,
        Some(&tr_with(
            "Parakeet Ultra by Moondream, derived from parakeet-tdt-0.6b-v3 by NVIDIA. Converted to ONNX by csukuangfj, encoder quantized to int8 by TypeWhisper. Licensed under {license}.",
            &[(
                "license",
                "<a href=\"https://creativecommons.org/licenses/by/4.0/\">CC BY 4.0</a>",
            )],
        )),
    );
    dialog.add_legal_section(
        "sherpa-onnx",
        Some("© Xiaomi Corporation"),
        gtk::License::Apache20,
        None,
    );
    dialog.add_legal_section(
        "ONNX Runtime",
        Some("© Microsoft Corporation"),
        gtk::License::MitX11,
        None,
    );
    // The Whisper plugin's models and the library it runs them with.
    dialog.add_legal_section(
        "OpenAI Whisper",
        Some("© OpenAI"),
        gtk::License::MitX11,
        None,
    );
    dialog.add_legal_section(
        "whisper.cpp",
        Some("© The ggml authors"),
        gtk::License::MitX11,
        None,
    );
    dialog.present(Some(window));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tells_the_users_pages_from_those_the_app_opens() {
        let picking = Picking::default();
        assert!(picking.by_user());
        picking.by_app(|| {
            assert!(!picking.by_user());
            // Nested, as when a page that opens adds a plugin's page.
            picking.by_app(|| assert!(!picking.by_user()));
            assert!(!picking.by_user());
        });
        assert!(picking.by_user());
    }

    #[test]
    fn names_plugin_pages_by_id() {
        let name = plugin_page("com.typewhisper.groq");
        assert_eq!(plugin_of(&name), Some("com.typewhisper.groq"));
        assert_eq!(plugin_of(DICTATION), None);
    }

    #[test]
    fn lists_every_page_once() {
        let mut names: Vec<&str> = SECTIONS
            .iter()
            .flat_map(|s| s.iter().map(|p| p.0))
            .collect();
        assert_eq!(names.len(), 18);
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), 18);
        assert_eq!(SECTIONS[PLUGIN_SECTION][0].0, DISCOVER_PLUGINS);
    }
}
