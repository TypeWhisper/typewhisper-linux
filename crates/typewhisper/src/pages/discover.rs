//! Discover Plugins, as on macOS: the catalog's plugins that are not
//! installed, with a search, a filter by function and one by where the
//! plugins run, and what each row offers here.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gdk, glib};
use tw_platform::i18n::{tr, tr_with};
use tw_plugin_catalog::{Locality, Unavailable};

use super::job::JobControl;
use crate::catalog::job::JobState;
use crate::catalog::{
    Counts, FUNCTIONS, Filter, Hosting, Offer, Row, function_options, short_version,
};

/// What the user asked a row for.
pub enum Action {
    /// Open the add-on in GNOME Software or Discover.
    Install(Row),
    /// Download the plugin into the plugin folder.
    Download(Row),
    /// Install the plugin's system package through PackageKit.
    InstallPackage(Row),
    /// Stop the download.
    Cancel(Row),
    CopyCommand(Row),
    Restart(Row),
    /// The plugin's page on typewhisper.com.
    Details(String),
}

/// What the app tells about the installation, above the list.
pub struct Banner {
    pub text: String,
    pub button: Option<BannerButton>,
}

/// The banner's button.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BannerButton {
    /// Load the catalog again.
    Retry,
    /// Tell how to set up TypeWhisper's package repository.
    SetUp,
}

/// The name of a function, as on the macOS app's badges.
pub fn function_title(function: &str) -> String {
    match function {
        "transcription" => tr("Transcription"),
        "llm" => tr("LLM"),
        "tts" => tr("TTS"),
        "post-processor" => tr("Post-processing"),
        "file-automation" => tr("File automation"),
        "action" => tr("Actions"),
        "memory" => tr("Memory"),
        other => other.to_owned(),
    }
}

/// A symbol for a plugin without its own icon, by its first function.
fn function_icon(categories: &[String]) -> &'static str {
    let first = FUNCTIONS
        .iter()
        .find(|function| categories.iter().any(|c| c == *function));
    match first.copied() {
        Some("transcription") => "audio-input-microphone-symbolic",
        Some("llm") => "chat-message-new-symbolic",
        Some("tts") => "audio-speakers-symbolic",
        Some("post-processor") => "edit-clear-all-symbolic",
        Some("file-automation") => "folder-symbolic",
        Some("action") => "system-run-symbolic",
        Some("memory") => "user-bookmarks-symbolic",
        _ => "application-x-addon-symbolic",
    }
}

fn locality(locality: Locality) -> String {
    match locality {
        Locality::Local => tr("Local"),
        Locality::Cloud => tr("Cloud"),
        Locality::Configurable => tr("Local or Cloud"),
    }
}

/// A processor as people know it, the way the plugin pages name it.
fn processor() -> &'static str {
    match tw_plugin_catalog::current_architecture() {
        "arm64" => "ARM",
        "x64" => "x86-64",
        other => other,
    }
}

/// Why the row cannot be installed, in a few words. `package_form` names
/// what this installation takes, such as "as Flatpak".
pub fn unavailable_text(reason: &Unavailable, package_form: &str) -> String {
    match reason {
        Unavailable::NeedsNewerApp {
            min_host_version: Some(version),
        } => tr_with(
            "Requires TypeWhisper {version} or later",
            &[("version", &short_version(version))],
        ),
        Unavailable::NeedsNewerApp {
            min_host_version: None,
        } => tr("Requires a newer TypeWhisper"),
        Unavailable::NeedsNewerPlugin => tr("Not compatible with this TypeWhisper"),
        Unavailable::Architecture => tr_with(
            "Not available for {architecture}",
            &[("architecture", processor())],
        ),
        Unavailable::PackageForm => package_form.to_owned(),
        Unavailable::DownloadsDisabled => tr("Not available as an add-on"),
        Unavailable::UnsupportedSystem => tr("Not available for this system"),
    }
}

/// "4 installed · 1 update · 12 available", as on macOS.
pub fn summary(counts: &Counts) -> String {
    let count = |n: usize| n.to_string();
    let mut parts = vec![if counts.installed == 1 {
        tr("1 installed")
    } else {
        tr_with("{count} installed", &[("count", &count(counts.installed))])
    }];
    if counts.updates > 0 {
        parts.push(if counts.updates == 1 {
            tr("1 update")
        } else {
            tr_with("{count} updates", &[("count", &count(counts.updates))])
        });
    }
    parts.push(if counts.available == 1 {
        tr("1 available")
    } else {
        tr_with("{count} available", &[("count", &count(counts.available))])
    });
    parts.join(" · ")
}

/// A row as the list shows it.
struct Shown {
    row: Row,
    widget: gtk::ListBoxRow,
    /// The description in the app's language.
    description: String,
    icon: gtk::Image,
    /// For a download or a package: its button and progress.
    job: Option<JobControl>,
    /// Why the last download failed.
    error: gtk::Label,
}

#[derive(Default)]
struct State {
    shown: Vec<Shown>,
    filter: Filter,
    /// Brand icons by address, once loaded.
    icons: HashMap<String, gdk::Texture>,
    act: Option<Rc<dyn Fn(Action)>>,
    /// The words for a row this installation has no build for.
    package_form: String,
    /// The downloads that run or failed, by plugin ID.
    jobs: HashMap<String, JobState>,
}

pub struct DiscoverPage {
    pub page: adw::ToolbarView,
    banner: adw::Banner,
    /// What the banner's button does now.
    banner_button: Rc<Cell<Option<BannerButton>>>,
    stack: gtk::Stack,
    error: adw::StatusPage,
    pub retry: gtk::Button,
    summary: gtk::Label,
    search: gtk::SearchEntry,
    functions: gtk::MenuButton,
    function_checks: gtk::Box,
    hosting: adw::ToggleGroup,
    list: gtk::ListBox,
    placeholder: gtk::Label,
    state: Rc<RefCell<State>>,
    /// Set while the page sets the function checks itself.
    updating: Rc<Cell<bool>>,
    /// The functions the menu offers, once it has checks, and the checks;
    /// `None` is "All Functions".
    offered: RefCell<Option<Vec<&'static str>>>,
    checks: RefCell<Vec<(Option<&'static str>, gtk::CheckButton)>>,
}

impl DiscoverPage {
    pub fn new() -> Rc<Self> {
        let title = gtk::Label::builder()
            .label(tr("Discover Plugins"))
            .css_classes(["title-1"])
            .xalign(0.0)
            .wrap(true)
            .build();
        let summary = gtk::Label::builder()
            .css_classes(["dim-label"])
            .xalign(0.0)
            .wrap(true)
            .build();
        let head = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(4)
            .build();
        head.append(&title);
        head.append(&summary);
        let head_group = adw::PreferencesGroup::new();
        head_group.add(&head);

        let search = gtk::SearchEntry::builder()
            .placeholder_text(tr("Search Plugins"))
            .hexpand(true)
            .build();
        search.update_property(&[gtk::accessible::Property::Label(&tr("Search Plugins"))]);
        let function_checks = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(2)
            .margin_top(6)
            .margin_bottom(6)
            .margin_start(6)
            .margin_end(6)
            .build();
        let functions = gtk::MenuButton::builder()
            .label(tr("All Functions"))
            .always_show_arrow(true)
            .tooltip_text(tr("Filter by function"))
            .popover(&gtk::Popover::builder().child(&function_checks).build())
            .build();
        let hosting = adw::ToggleGroup::new();
        for (name, label) in [
            ("all", tr("Local & Cloud")),
            ("local", tr("Local")),
            ("cloud", tr("Cloud")),
        ] {
            hosting.add(adw::Toggle::builder().name(name).label(label).build());
        }
        hosting.set_active_name(Some("all"));
        hosting.set_tooltip_text(Some(&tr("Filter by local or cloud")));
        hosting
            .upcast_ref::<gtk::Widget>()
            .update_property(&[gtk::accessible::Property::Label(&tr(
                "Filter by local or cloud",
            ))]);
        let controls = adw::WrapBox::builder()
            .child_spacing(8)
            .line_spacing(8)
            .build();
        controls.append(&functions);
        controls.append(&hosting);
        let filters = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(8)
            .build();
        filters.append(&search);
        filters.append(&controls);
        let filter_group = adw::PreferencesGroup::new();
        filter_group.add(&filters);

        let placeholder = gtk::Label::builder()
            .label(tr("No plugins match this search or filter."))
            .css_classes(["dim-label"])
            .wrap(true)
            .margin_top(24)
            .margin_bottom(24)
            .margin_start(12)
            .margin_end(12)
            .build();
        let list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .css_classes(["boxed-list"])
            .build();
        list.set_placeholder(Some(&placeholder));
        list.update_property(&[gtk::accessible::Property::Label(&tr("Plugins"))]);
        let list_group = adw::PreferencesGroup::new();
        list_group.add(&list);

        let content = adw::PreferencesPage::new();
        content.add(&head_group);
        content.add(&filter_group);
        content.add(&list_group);

        let loading = adw::StatusPage::builder()
            .title(tr("Loading Plugins"))
            .build();
        loading.set_paintable(Some(&adw::SpinnerPaintable::new(Some(&loading))));
        let retry = gtk::Button::builder()
            .label(tr("Retry"))
            .halign(gtk::Align::Center)
            .build();
        retry.add_css_class("pill");
        let error = adw::StatusPage::builder()
            .icon_name("network-offline-symbolic")
            .title(tr("Could not load plugins."))
            .child(&retry)
            .build();
        let stack = gtk::Stack::new();
        stack.add_named(&loading, Some("loading"));
        stack.add_named(&error, Some("error"));
        stack.add_named(&content, Some("list"));
        stack.set_visible_child_name("loading");

        let banner = adw::Banner::builder().use_markup(false).build();
        let page = adw::ToolbarView::new();
        page.add_top_bar(&banner);
        page.set_content(Some(&stack));

        let this = Rc::new(Self {
            page,
            banner,
            banner_button: Rc::default(),
            stack,
            error,
            retry,
            summary,
            search,
            functions,
            function_checks,
            hosting,
            list,
            placeholder,
            state: Rc::default(),
            updating: Rc::default(),
            offered: RefCell::default(),
            checks: RefCell::default(),
        });
        let state = Rc::clone(&this.state);
        this.list.set_filter_func(move |widget| {
            let state = state.borrow();
            let Some(shown) = state.shown.get(widget.index().max(0) as usize) else {
                return true;
            };
            state
                .filter
                .matches(&shown.row, &shown.description, function_title)
        });
        this.list.connect_row_activated(glib::clone!(
            #[weak]
            this,
            move |_, widget| {
                let url = {
                    let state = this.state.borrow();
                    state
                        .shown
                        .get(widget.index().max(0) as usize)
                        .and_then(|shown| shown.row.entry.details_url.clone())
                };
                if let Some(url) = url {
                    this.act(Action::Details(url));
                }
            }
        ));
        this.search.connect_search_changed(glib::clone!(
            #[weak]
            this,
            move |search| {
                this.state.borrow_mut().filter.query = search.text().to_string();
                this.list.invalidate_filter();
            }
        ));
        this.hosting.connect_active_name_notify(glib::clone!(
            #[weak]
            this,
            move |group| {
                let hosting = match group.active_name().as_deref() {
                    Some("local") => Hosting::Local,
                    Some("cloud") => Hosting::Cloud,
                    _ => Hosting::All,
                };
                this.state.borrow_mut().filter.hosting = hosting;
                this.refresh_functions();
                this.list.invalidate_filter();
            }
        ));
        this
    }

    /// `act` runs for each button the user presses in a row.
    pub fn connect_action(&self, act: impl Fn(Action) + 'static) {
        self.state.borrow_mut().act = Some(Rc::new(act));
    }

    /// `pressed` runs for the banner's button, with what it does.
    pub fn connect_banner_button(&self, pressed: impl Fn(BannerButton) + 'static) {
        let button = Rc::clone(&self.banner_button);
        self.banner.connect_button_clicked(move |_| {
            if let Some(button) = button.get() {
                pressed(button);
            }
        });
    }

    fn act(&self, action: Action) {
        let act = self.state.borrow().act.clone();
        if let Some(act) = act {
            act(action);
        }
    }

    pub fn show_loading(&self) {
        self.stack.set_visible_child_name("loading");
        self.banner.set_revealed(false);
    }

    /// Nothing to show: why, and Retry.
    pub fn show_error(&self, message: &str) {
        self.error
            .set_description(Some(&glib::markup_escape_text(message)));
        self.stack.set_visible_child_name("error");
        self.banner.set_revealed(false);
    }

    pub fn show_banner(&self, banner: Option<&Banner>) {
        match banner {
            Some(banner) => {
                self.banner.set_title(&banner.text);
                let label = banner.button.map(|button| match button {
                    BannerButton::Retry => tr("Retry"),
                    BannerButton::SetUp => tr("Set Up…"),
                });
                self.banner.set_button_label(label.as_deref());
                self.banner_button.set(banner.button);
                self.banner.set_revealed(true);
            }
            None => self.banner.set_revealed(false),
        }
    }

    /// Shows `rows`, which are sorted, with descriptions in `languages`.
    /// `package_form` is what a row without a build for this installation
    /// says. The list is only rebuilt when the rows changed, so that a
    /// focused button keeps its focus.
    pub fn show_rows(
        self: &Rc<Self>,
        rows: Vec<Row>,
        counts: &Counts,
        languages: &str,
        package_form: &str,
    ) {
        self.summary.set_label(&summary(counts));
        self.stack.set_visible_child_name("list");
        self.placeholder.set_label(&if rows.is_empty() {
            tr("Every plugin of the catalog is installed.")
        } else {
            tr("No plugins match this search or filter.")
        });
        {
            let state = self.state.borrow();
            let same = state.package_form == package_form
                && state.shown.len() == rows.len()
                && state
                    .shown
                    .iter()
                    .zip(&rows)
                    .all(|(shown, row)| shown.row == *row);
            if same {
                return;
            }
        }
        while let Some(child) = self.list.first_child() {
            if child.is::<gtk::ListBoxRow>() {
                self.list.remove(&child);
            } else {
                break;
            }
        }
        let shown: Vec<Shown> = rows
            .into_iter()
            .map(|row| self.build_row(row, languages, package_form))
            .collect();
        for item in &shown {
            self.list.append(&item.widget);
        }
        {
            let mut state = self.state.borrow_mut();
            state.shown = shown;
            state.package_form = package_form.to_owned();
        }
        self.refresh_functions();
        self.list.invalidate_filter();
    }

    /// Shows the downloads that run or failed, by plugin ID, in their rows.
    pub fn show_jobs(&self, jobs: &HashMap<String, JobState>) {
        let mut state = self.state.borrow_mut();
        state.jobs = jobs.clone();
        for shown in &state.shown {
            show_job(shown, jobs.get(&shown.row.entry.id).copied());
        }
    }

    /// Uses a plugin's brand icon, once loaded, for every row that names it.
    pub fn add_icon(&self, url: &str, texture: &gdk::Texture) {
        let mut state = self.state.borrow_mut();
        state.icons.insert(url.to_owned(), texture.clone());
        for shown in &state.shown {
            if shown.row.entry.icon_url.as_deref() == Some(url) {
                shown.icon.set_paintable(Some(texture));
            }
        }
    }

    fn build_row(&self, row: Row, languages: &str, package_form: &str) -> Shown {
        let entry = &row.entry;
        let description = entry.description_for(languages).to_owned();
        let icon = gtk::Image::builder()
            .pixel_size(32)
            .valign(gtk::Align::Center)
            .build();
        let texture = entry
            .icon_url
            .as_ref()
            .and_then(|url| self.state.borrow().icons.get(url).cloned());
        match texture {
            Some(texture) => icon.set_paintable(Some(&texture)),
            None => icon.set_icon_name(Some(function_icon(&entry.categories))),
        }

        let head = adw::WrapBox::builder()
            .child_spacing(6)
            .line_spacing(4)
            .build();
        head.append(
            &gtk::Label::builder()
                .label(&entry.name)
                .css_classes(["heading"])
                .xalign(0.0)
                .wrap(true)
                .build(),
        );
        head.append(
            &gtk::Label::builder()
                .label(entry.version.to_string())
                .css_classes(["dim-label", "caption"])
                .valign(gtk::Align::Center)
                .build(),
        );
        let badge = |text: &str, accent: bool| {
            let label = gtk::Label::builder()
                .label(text)
                .css_classes(["tw-badge", "caption"])
                .valign(gtk::Align::Center)
                .build();
            if accent {
                label.add_css_class("tw-badge-accent");
            }
            label
        };
        head.append(&badge(&locality(entry.locality), true));
        for function in FUNCTIONS
            .iter()
            .filter(|function| entry.categories.iter().any(|c| c == *function))
        {
            head.append(&badge(&function_title(function), false));
        }
        let text = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(3)
            .hexpand(true)
            .valign(gtk::Align::Center)
            .build();
        text.append(&head);
        text.append(
            &gtk::Label::builder()
                .label(&description)
                .xalign(0.0)
                .wrap(true)
                .wrap_mode(gtk::pango::WrapMode::WordChar)
                .lines(2)
                .ellipsize(gtk::pango::EllipsizeMode::End)
                .build(),
        );
        let meta = match &row.offer {
            Offer::Download { size } => format!("{} · {}", entry.author, glib::format_size(*size)),
            _ => entry.author.clone(),
        };
        text.append(
            &gtk::Label::builder()
                .label(meta)
                .css_classes(["dim-label", "caption"])
                .xalign(0.0)
                .wrap(true)
                .build(),
        );
        let error = gtk::Label::builder()
            .css_classes(["error", "caption"])
            .xalign(0.0)
            .wrap(true)
            .visible(false)
            .build();
        text.append(&error);

        let (end, job) = match &row.offer {
            Offer::Download { .. } => {
                let job = self.job_control(&row, Action::Download);
                (job.widget.clone().upcast(), Some(job))
            }
            Offer::Package { .. } => {
                let job = self.job_control(&row, Action::InstallPackage);
                (job.widget.clone().upcast(), Some(job))
            }
            _ => (self.offer_widget(&row, package_form), None),
        };
        let content = gtk::Box::builder()
            .spacing(12)
            .margin_top(10)
            .margin_bottom(10)
            .margin_start(12)
            .margin_end(12)
            .build();
        content.append(&icon);
        content.append(&text);
        content.append(&end);
        if !row.offer.is_available() {
            icon.add_css_class("dim-label");
            text.add_css_class("dim-label");
        }
        let widget = gtk::ListBoxRow::builder()
            .child(&content)
            .activatable(entry.details_url.is_some())
            .build();
        widget.update_property(&[
            gtk::accessible::Property::Label(&format!("{} {}", entry.name, entry.version)),
            gtk::accessible::Property::Description(&description),
        ]);
        if entry.details_url.is_some() {
            widget.set_tooltip_text(Some(&tr("Open the plugin's page on the web")));
        }
        let shown = Shown {
            row,
            widget,
            description,
            icon,
            job,
            error,
        };
        let state = self.state.borrow().jobs.get(&shown.row.entry.id).copied();
        show_job(&shown, state);
        shown
    }

    /// Install, then the download's progress with Cancel, for a plugin the
    /// app downloads; Install, then the password and a spinner, for a
    /// package. `install` is what Install asks for.
    fn job_control(&self, row: &Row, install: fn(Row) -> Action) -> JobControl {
        let job = JobControl::new(&tr("Install"), &row.entry.name);
        for (button, action) in [
            (&job.button, install),
            (&job.cancel, Action::Cancel as fn(Row) -> Action),
        ] {
            let state = Rc::downgrade(&self.state);
            let row = row.clone();
            button.connect_clicked(move |_| {
                let act = state.upgrade().and_then(|s| s.borrow().act.clone());
                if let Some(act) = act {
                    act(action(row.clone()));
                }
            });
        }
        job
    }

    /// The button or the reason on a row's right.
    fn offer_widget(&self, row: &Row, package_form: &str) -> gtk::Widget {
        let name = row.entry.name.clone();
        let button = |label: &str, suggested: bool, action: fn(Row) -> Action| {
            let button = gtk::Button::builder().valign(gtk::Align::Center).build();
            // An icon button names itself; a label would stay its name.
            if label.ends_with("-symbolic") {
                button.set_icon_name(label);
            } else {
                button.set_label(label);
            }
            if suggested {
                button.add_css_class("suggested-action");
            }
            button.update_property(&[gtk::accessible::Property::Description(&name)]);
            let state = Rc::downgrade(&self.state);
            let row = row.clone();
            button.connect_clicked(move |_| {
                let act = state.upgrade().and_then(|s| s.borrow().act.clone());
                if let Some(act) = act {
                    act(action(row.clone()));
                }
            });
            button
        };
        match &row.offer {
            Offer::AddOn { .. } => {
                let install = button(&tr("Install…"), true, Action::Install);
                let copy = button("edit-copy-symbolic", false, Action::CopyCommand);
                copy.add_css_class("flat");
                copy.set_tooltip_text(Some(&tr("Copy Command")));
                copy.update_property(&[gtk::accessible::Property::Label(&tr("Copy Command"))]);
                let both = gtk::Box::builder()
                    .spacing(6)
                    .valign(gtk::Align::Center)
                    .build();
                both.append(&install);
                both.append(&copy);
                both.upcast()
            }
            Offer::Command(_) => button(&tr("Copy Command"), false, Action::CopyCommand).upcast(),
            Offer::Restart => button(&tr("Restart"), true, Action::Restart).upcast(),
            // See `job_control`.
            Offer::Download { .. } | Offer::Package { .. } => {
                gtk::Box::new(gtk::Orientation::Horizontal, 0).upcast()
            }
            Offer::Unavailable(_) | Offer::Refused(_) => gtk::Label::builder()
                .label(match &row.offer {
                    Offer::Refused(reason) => reason.clone(),
                    Offer::Unavailable(reason) => unavailable_text(reason, package_form),
                    _ => String::new(),
                })
                .css_classes(["dim-label"])
                .wrap(true)
                .width_chars(12)
                .max_width_chars(24)
                .justify(gtk::Justification::Right)
                .xalign(1.0)
                .valign(gtk::Align::Center)
                .build()
                .upcast(),
        }
    }

    /// The menu offers the functions of the rows the hosting filter shows,
    /// and drops chosen ones it no longer offers, as on macOS. The checks
    /// are only made anew when the offer changes, so the focus stays.
    fn refresh_functions(self: &Rc<Self>) {
        let offered = {
            let mut state = self.state.borrow_mut();
            let rows: Vec<Row> = state.shown.iter().map(|s| s.row.clone()).collect();
            let offered = function_options(&rows, state.filter.hosting);
            state.filter.keep_functions(&offered);
            offered
        };
        if self.offered.borrow().as_deref() != Some(&offered[..]) {
            self.build_function_checks(&offered);
            *self.offered.borrow_mut() = Some(offered);
        }
        let chosen = self.state.borrow().filter.functions.clone();
        self.updating.set(true);
        for (function, check) in self.checks.borrow().iter() {
            check.set_active(match function {
                Some(function) => chosen.contains(*function),
                None => chosen.is_empty(),
            });
        }
        self.updating.set(false);
        let label = match chosen.len() {
            0 => tr("All Functions"),
            1 => function_title(chosen.iter().next().map_or("", String::as_str)),
            n => tr_with("{count} Functions", &[("count", &n.to_string())]),
        };
        self.functions.set_label(&label);
        // Without a name of its own, the button takes its menu's words too.
        let named = [
            Some(self.functions.clone().upcast::<gtk::Widget>()),
            self.functions.first_child(),
        ];
        for widget in named.into_iter().flatten() {
            widget.update_property(&[gtk::accessible::Property::Label(&label)]);
        }
    }

    /// "All Functions", then a check for each function in `offered`.
    fn build_function_checks(self: &Rc<Self>, offered: &[&'static str]) {
        while let Some(child) = self.function_checks.first_child() {
            self.function_checks.remove(&child);
        }
        let mut checks = Vec::new();
        let all = gtk::CheckButton::with_label(&tr("All Functions"));
        all.connect_toggled(glib::clone!(
            #[weak(rename_to = this)]
            self,
            move |check| {
                if this.updating.get() {
                    return;
                }
                if check.is_active() {
                    this.state.borrow_mut().filter.functions.clear();
                }
                // Unchecking it alone changes nothing: no function chosen
                // is all of them.
                this.refresh_functions();
                this.list.invalidate_filter();
            }
        ));
        self.function_checks.append(&all);
        checks.push((None, all));
        if !offered.is_empty() {
            self.function_checks
                .append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        }
        for &function in offered {
            let check = gtk::CheckButton::with_label(&function_title(function));
            check.connect_toggled(glib::clone!(
                #[weak(rename_to = this)]
                self,
                move |check| {
                    if this.updating.get() {
                        return;
                    }
                    {
                        let mut state = this.state.borrow_mut();
                        if check.is_active() {
                            state.filter.functions.insert(function.to_owned());
                        } else {
                            state.filter.functions.remove(function);
                        }
                    }
                    this.refresh_functions();
                    this.list.invalidate_filter();
                }
            ));
            self.function_checks.append(&check);
            checks.push((Some(function), check));
        }
        *self.checks.borrow_mut() = checks;
    }
}

/// Shows a download's or a package's state in its row: the control, and why
/// it failed.
fn show_job(shown: &Shown, state: Option<JobState>) {
    let Some(job) = &shown.job else {
        return;
    };
    job.show(state);
    match state {
        Some(JobState::Failed(problem)) => {
            shown.error.set_label(&problem.text());
            shown.error.set_visible(true);
            shown
                .widget
                .update_property(&[gtk::accessible::Property::Description(&format!(
                    "{} {}",
                    shown.description,
                    problem.text()
                ))]);
        }
        _ => {
            if shown.error.is_visible() {
                shown.error.set_visible(false);
                shown
                    .widget
                    .update_property(&[gtk::accessible::Property::Description(&shown.description)]);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_a_symbol_by_the_first_function() {
        assert_eq!(
            function_icon(&["llm".into(), "transcription".into()]),
            "audio-input-microphone-symbolic"
        );
        assert_eq!(function_icon(&["memory".into()]), "user-bookmarks-symbolic");
        assert_eq!(
            function_icon(&["utility".into()]),
            "application-x-addon-symbolic"
        );
    }
}
