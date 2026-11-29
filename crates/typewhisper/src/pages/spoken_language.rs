//! "Spoken Language" on Dictation, after the macOS app's
//! `LanguageSelectionEditor`: detection of any language or only of those in a
//! list the user orders, and whether dictations are translated into English.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;
use tw_platform::i18n::{tr, tr_with};
use tw_plugin_protocol::SpokenLanguages;

use crate::languages::{self, LanguageSelection, Task};

type OnSelection = Box<dyn Fn(&LanguageSelection)>;
type OnTask = Box<dyn Fn(Task)>;

/// The position of the first language row in the list, after the two modes.
const FIRST_LANGUAGE_ROW: i32 = 2;

pub struct SpokenLanguageGroup {
    pub group: adw::PreferencesGroup,
    /// The group's own list, so that the languages can go between the modes
    /// and the button that adds one.
    list: gtk::ListBox,
    auto: gtk::CheckButton,
    restrict: gtk::CheckButton,
    restrict_row: adw::ActionRow,
    language_rows: RefCell<Vec<adw::ActionRow>>,
    empty: adw::ActionRow,
    add: adw::ButtonRow,
    task: adw::ComboRow,
    state: RefCell<State>,
    /// Set while the group shows a state, so that only the user's changes count.
    showing: Cell<bool>,
    on_selection: RefCell<Option<OnSelection>>,
    on_task: RefCell<Option<OnTask>>,
}

struct State {
    selection: LanguageSelection,
    task: Task,
    /// The user chose to restrict detection and has picked no language yet.
    /// The saved selection stays auto meanwhile, as on the Mac.
    pending: bool,
    /// What the model in use does with spoken languages; `None` while no
    /// model is known.
    support: Option<SpokenLanguages>,
    /// The name of the engine in use, for the hint.
    engine: String,
}

impl SpokenLanguageGroup {
    pub fn new() -> Rc<Self> {
        let auto = gtk::CheckButton::builder()
            .valign(gtk::Align::Center)
            .build();
        let restrict = gtk::CheckButton::builder()
            .valign(gtk::Align::Center)
            .group(&auto)
            .build();
        let auto_row = mode_row(
            &tr("Auto-detect all languages"),
            &tr("Let the engine detect the spoken language without restrictions."),
            &auto,
        );
        let restrict_row = mode_row(
            &tr("Restrict detection to selected languages"),
            &tr("Improve detection by limiting it to one or more expected languages."),
            &restrict,
        );
        let empty = adw::ActionRow::builder()
            .title(tr("No languages selected yet."))
            .css_classes(["dim-label"])
            .build();
        let add = adw::ButtonRow::builder()
            .title(tr("Add Language…"))
            .start_icon_name("list-add-symbolic")
            .build();
        let tasks = gtk::StringList::new(&[&tr("Transcribe"), &tr("Translate to English")]);
        let task = adw::ComboRow::builder()
            .title(tr("Task"))
            .model(&tasks)
            .build();
        task.add_prefix(&gtk::Image::from_icon_name(
            "preferences-desktop-locale-symbolic",
        ));
        let list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .css_classes(["boxed-list"])
            .build();
        list.append(&auto_row);
        list.append(&restrict_row);
        list.append(&task);
        let group = adw::PreferencesGroup::builder()
            .title(tr("Spoken Language"))
            .build();
        group.add(&list);

        let this = Rc::new(Self {
            group,
            list,
            auto,
            restrict,
            restrict_row,
            language_rows: RefCell::default(),
            empty,
            add,
            task,
            state: RefCell::new(State {
                selection: LanguageSelection::Auto,
                task: Task::Transcribe,
                pending: false,
                support: None,
                engine: String::new(),
            }),
            showing: Cell::new(false),
            on_selection: RefCell::default(),
            on_task: RefCell::default(),
        });
        let weak = Rc::downgrade(&this);
        this.auto.connect_toggled(move |check| {
            if let Some(this) = weak.upgrade()
                && check.is_active()
                && !this.showing.get()
            {
                this.restrict_to(false);
            }
        });
        let weak = Rc::downgrade(&this);
        this.restrict.connect_toggled(move |check| {
            if let Some(this) = weak.upgrade()
                && check.is_active()
                && !this.showing.get()
            {
                this.restrict_to(true);
            }
        });
        let weak = Rc::downgrade(&this);
        this.add.connect_activated(move |row| {
            if let Some(this) = weak.upgrade() {
                this.pick(row);
            }
        });
        let weak = Rc::downgrade(&this);
        this.task.connect_selected_notify(move |row| {
            if let Some(this) = weak.upgrade()
                && !this.showing.get()
            {
                let task = if row.selected() == 1 {
                    Task::Translate
                } else {
                    Task::Transcribe
                };
                this.state.borrow_mut().task = task;
                if let Some(saved) = this.on_task.borrow().as_ref() {
                    saved(task);
                }
            }
        });
        this.refresh();
        this
    }

    /// `changed` gets every selection the user makes.
    pub fn connect_selection(&self, changed: impl Fn(&LanguageSelection) + 'static) {
        *self.on_selection.borrow_mut() = Some(Box::new(changed));
    }

    /// `changed` gets every task the user chooses.
    pub fn connect_task(&self, changed: impl Fn(Task) + 'static) {
        *self.on_task.borrow_mut() = Some(Box::new(changed));
    }

    /// Shows the saved selection and task, such as one the status menu chose.
    /// A choice from elsewhere also ends a restriction that still waits for
    /// its first language, even when the saved selection stays auto.
    pub fn show(self: &Rc<Self>, selection: &LanguageSelection, task: Task) {
        {
            let mut state = self.state.borrow_mut();
            if state.selection == *selection && state.task == task && !state.pending {
                return;
            }
            state.selection = selection.clone();
            state.task = task;
            state.pending = false;
        }
        self.refresh();
    }

    /// Shows what the model in use does with the selection; `None` while no
    /// model is known. `engine` is the engine's name.
    pub fn show_engine(self: &Rc<Self>, support: Option<&SpokenLanguages>, engine: &str) {
        {
            let mut state = self.state.borrow_mut();
            if state.support.as_ref() == support && state.engine == engine {
                return;
            }
            state.support = support.cloned();
            state.engine = engine.to_owned();
        }
        self.refresh();
    }

    fn restrict_to(self: &Rc<Self>, restricted: bool) {
        if !restricted {
            self.state.borrow_mut().pending = false;
            self.select(LanguageSelection::Auto);
            return;
        }
        // Only auto leads here, and it has no languages to keep: the user picks them.
        self.state.borrow_mut().pending = true;
        self.refresh();
        self.pick(&self.restrict_row);
    }

    /// Adds `code` to the list, or removes it when it is there.
    fn toggle(self: &Rc<Self>, code: &str) {
        let mut codes = self.state.borrow().selection.codes();
        match codes.iter().position(|c| c == code) {
            Some(index) => {
                codes.remove(index);
            }
            None => codes.push(code.to_owned()),
        }
        // An empty list keeps the mode; the saved selection is auto until a
        // language is picked again, as on the Mac.
        self.state.borrow_mut().pending = codes.is_empty();
        self.select(LanguageSelection::with_codes(&codes));
    }

    fn select(self: &Rc<Self>, selection: LanguageSelection) {
        self.state.borrow_mut().selection = selection.clone();
        self.refresh();
        if let Some(changed) = self.on_selection.borrow().as_ref() {
            changed(&selection);
        }
    }

    fn contains(&self, code: &str) -> bool {
        self.state
            .borrow()
            .selection
            .codes()
            .iter()
            .any(|c| c == code)
    }

    /// Shows the state: the mode, the list, the hint and the task.
    fn refresh(self: &Rc<Self>) {
        self.showing.set(true);
        let state = self.state.borrow();
        let restricted = state.pending || state.selection.is_restricting();
        self.auto.set_active(!restricted);
        self.restrict.set_active(restricted);

        for row in self.language_rows.take() {
            self.list.remove(&row);
        }
        if self.empty.parent().is_some() {
            self.list.remove(&self.empty);
        }
        if self.add.parent().is_some() {
            self.list.remove(&self.add);
        }
        let mut position = FIRST_LANGUAGE_ROW;
        let mut insert = |row: &gtk::ListBoxRow| {
            self.list.insert(row, position);
            position += 1;
        };
        if restricted {
            let codes = state.selection.codes();
            let supported = state
                .support
                .as_ref()
                .and_then(|s| s.supported_languages.clone())
                .unwrap_or_default();
            let mut rows = Vec::new();
            for (index, code) in codes.iter().enumerate() {
                let row = self.language_row(code, index, codes.len(), &supported);
                insert(row.upcast_ref());
                rows.push(row);
            }
            *self.language_rows.borrow_mut() = rows;
            if codes.is_empty() {
                insert(self.empty.upcast_ref());
            }
            insert(self.add.upcast_ref());
        }

        let hint = state
            .support
            .as_ref()
            .and_then(|support| languages::hint(&state.selection, support, &state.engine));
        self.group.set_description(hint.as_deref());

        let translates = state
            .support
            .as_ref()
            .is_none_or(|s| s.supports_translation);
        self.task.set_sensitive(translates);
        let translating = translates && state.task == Task::Translate;
        self.task.set_selected(u32::from(translating));
        self.task.set_subtitle(&if translates {
            String::new()
        } else {
            tr("This model cannot translate.")
        });
        drop(state);
        self.showing.set(false);
    }

    /// The row of a selected language, with its place in the list and the
    /// buttons that move and remove it.
    fn language_row(
        self: &Rc<Self>,
        code: &str,
        index: usize,
        count: usize,
        supported: &[String],
    ) -> adw::ActionRow {
        let name = languages::name(code);
        let row = adw::ActionRow::builder()
            .title(&name)
            .use_markup(false)
            .build();
        if !languages::is_supported(code, supported) {
            row.set_subtitle(&tr("Not supported by the model"));
        }
        row.add_prefix(
            &gtk::Label::builder()
                .label((index + 1).to_string())
                .css_classes(["dim-label", "numeric"])
                .width_chars(2)
                .build(),
        );
        let button = |icon: &str, tooltip: String, label: String| {
            let button = gtk::Button::builder()
                .icon_name(icon)
                .tooltip_text(tooltip)
                .valign(gtk::Align::Center)
                .css_classes(["flat"])
                .build();
            button.update_property(&[gtk::accessible::Property::Label(&label)]);
            row.add_suffix(&button);
            button
        };
        let language = [("language", name.as_str())];
        if count > 1 {
            let up = button(
                "go-up-symbolic",
                tr("Move Up"),
                tr_with("Move {language} up", &language),
            );
            up.set_sensitive(index > 0);
            let down = button(
                "go-down-symbolic",
                tr("Move Down"),
                tr_with("Move {language} down", &language),
            );
            down.set_sensitive(index + 1 < count);
            for (button, offset) in [(up, -1), (down, 1)] {
                let weak = Rc::downgrade(self);
                let code = code.to_owned();
                button.connect_clicked(move |_| {
                    if let Some(this) = weak.upgrade() {
                        let moved = this.state.borrow().selection.moved(&code, offset);
                        this.select(moved);
                    }
                });
            }
        }
        let remove = button(
            "list-remove-symbolic",
            tr("Remove"),
            tr_with("Remove {language}", &language),
        );
        let weak = Rc::downgrade(self);
        let code = code.to_owned();
        remove.connect_clicked(move |_| {
            if let Some(this) = weak.upgrade() {
                this.toggle(&code);
            }
        });
        row
    }

    /// The languages the model knows, each with a check box, the common ones
    /// first, and a search. A change applies right away.
    fn pick(self: &Rc<Self>, parent: &impl IsA<gtk::Widget>) {
        let codes = {
            let state = self.state.borrow();
            let default = SpokenLanguages::default();
            languages::choices(state.support.as_ref().unwrap_or(&default))
        };
        let (mut common, others): (Vec<String>, Vec<String>) = languages::sorted_by_name(&codes)
            .into_iter()
            .partition(|code| languages::featured_rank(code).is_some());
        common.sort_by_key(|code| languages::featured_rank(code));
        let common_list = self.choice_list(&common);
        let other_list = self.choice_list(&others);

        let search = gtk::SearchEntry::builder()
            .placeholder_text(tr("Search Languages…"))
            .build();
        let none = adw::StatusPage::builder()
            .icon_name("system-search-symbolic")
            .title(tr("No languages found"))
            .visible(false)
            .vexpand(true)
            .build();
        search.connect_search_changed(glib::clone!(
            #[weak]
            common_list,
            #[weak]
            other_list,
            #[weak]
            none,
            move |search| {
                let query = search.text().trim().to_owned();
                let shown = |list: &gtk::ListBox, codes: &[String]| {
                    list.invalidate_filter();
                    let any = codes.iter().any(|code| languages::matches(code, &query));
                    list.set_visible(any);
                    any
                };
                let found = shown(&common_list, &common) | shown(&other_list, &others);
                none.set_visible(!found);
            }
        ));
        for list in [&common_list, &other_list] {
            list.set_filter_func(glib::clone!(
                #[weak]
                search,
                #[upgrade_or]
                true,
                move |row| languages::matches(&row.widget_name(), search.text().trim())
            ));
        }

        let done = gtk::Button::builder()
            .label(tr("Done"))
            .css_classes(["suggested-action"])
            .build();
        let header = adw::HeaderBar::builder()
            .show_start_title_buttons(false)
            .show_end_title_buttons(false)
            .build();
        header.pack_end(&done);
        let search_bar = adw::Clamp::builder()
            .margin_start(12)
            .margin_end(12)
            .margin_bottom(6)
            .child(&search)
            .build();
        let lists = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(18)
            .margin_top(6)
            .margin_bottom(12)
            .margin_start(12)
            .margin_end(12)
            .build();
        lists.append(&common_list);
        lists.append(&other_list);
        lists.append(&none);
        let scrolled = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&adw::Clamp::builder().child(&lists).build())
            .build();
        let view = adw::ToolbarView::new();
        view.add_top_bar(&header);
        view.add_top_bar(&search_bar);
        view.set_content(Some(&scrolled));
        let dialog = adw::Dialog::builder()
            .title(tr("Select Languages"))
            .content_width(440)
            .content_height(560)
            .child(&view)
            .build();
        search.set_key_capture_widget(Some(&dialog));
        done.connect_clicked(glib::clone!(
            #[weak]
            dialog,
            move |_| {
                dialog.close();
            }
        ));
        dialog.present(Some(parent));
        search.grab_focus();
    }

    /// A list of languages with a check box each, marked while selected.
    fn choice_list(self: &Rc<Self>, codes: &[String]) -> gtk::ListBox {
        let list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .css_classes(["boxed-list"])
            .valign(gtk::Align::Start)
            .visible(!codes.is_empty())
            .build();
        for code in codes {
            let name = languages::name(code);
            let row = adw::ActionRow::builder()
                .title(&name)
                .use_markup(false)
                // The filter finds the row's language by it.
                .name(code.as_str())
                .build();
            if let Some(own) = languages::own_name(code).filter(|own| *own != name) {
                row.set_subtitle(own);
            }
            row.add_prefix(
                &gtk::Label::builder()
                    .label(code.to_uppercase())
                    .css_classes(["dim-label", "monospace", "caption"])
                    .width_chars(3)
                    .build(),
            );
            let check = gtk::CheckButton::builder()
                .active(self.contains(code))
                .valign(gtk::Align::Center)
                .css_classes(["selection-mode"])
                .build();
            row.add_suffix(&check);
            row.set_activatable_widget(Some(&check));
            let weak = Rc::downgrade(self);
            let code = code.clone();
            check.connect_toggled(move |check| {
                if let Some(this) = weak.upgrade()
                    && this.contains(&code) != check.is_active()
                {
                    this.toggle(&code);
                }
            });
            list.append(&row);
        }
        list
    }
}

/// A row with a radio button, for one of the two modes.
fn mode_row(title: &str, subtitle: &str, check: &gtk::CheckButton) -> adw::ActionRow {
    let row = adw::ActionRow::builder()
        .title(title)
        .subtitle(subtitle)
        .activatable_widget(check)
        .build();
    row.add_prefix(check);
    row
}
