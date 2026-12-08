//! Workflows, as on macOS: the workflows in the order they are tried, each
//! with a switch and a menu, a button for a new one, and the language model
//! that workflows use when they choose none.

use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gio, glib};
use tw_platform::i18n::{tr, tr_with};

/// What the user asks of the list.
pub enum Request {
    New,
    Edit(String),
    Enable(String, bool),
    Move(String, isize),
    Delete(String),
}

/// A workflow as its row shows it.
pub struct RowView {
    pub id: String,
    pub name: String,
    /// The template and when it runs, such as "Cleaned Text · Always".
    pub subtitle: String,
    pub icon: &'static str,
    pub enabled: bool,
    pub first: bool,
    pub last: bool,
}

/// Where the rows send what the user asks, once the app has connected it.
type Requests = Rc<RefCell<Option<Box<dyn Fn(Request)>>>>;

pub struct WorkflowsPage {
    pub page: adw::PreferencesPage,
    list: adw::PreferencesGroup,
    empty: adw::ActionRow,
    rows: RefCell<Vec<adw::ActionRow>>,
    requests: Requests,
    /// The default language model: "Automatic", then each provider.
    pub default_provider: adw::ComboRow,
    /// Its model: the provider's own, then each model it lists.
    pub default_model: adw::ComboRow,
    models_group: adw::PreferencesGroup,
}

fn send(requests: &Requests, request: Request) {
    if let Some(send) = requests.borrow().as_ref() {
        send(request);
    }
}

impl WorkflowsPage {
    pub fn new() -> Self {
        let requests: Requests = Rc::default();
        let add = gtk::Button::builder()
            .icon_name("list-add-symbolic")
            .tooltip_text(tr("New Workflow"))
            .valign(gtk::Align::Center)
            .css_classes(["flat"])
            .build();
        let list = adw::PreferencesGroup::builder()
            .title(tr("Workflows"))
            .description(tr(
                "After a dictation, the first enabled workflow for the app in front runs, else the first one that runs always.",
            ))
            .header_suffix(&add)
            .build();
        let empty = adw::ActionRow::builder()
            .title(tr("No Workflows Yet"))
            .subtitle(tr(
                "Start with a concrete outcome, such as cleaned text or a translation, and choose when it runs.",
            ))
            .build();
        empty.add_prefix(&gtk::Image::from_icon_name("system-run-symbolic"));
        let create = gtk::Button::builder()
            .label(tr("Create First Workflow"))
            .valign(gtk::Align::Center)
            .css_classes(["suggested-action"])
            .build();
        empty.add_suffix(&create);
        list.add(&empty);
        for button in [&add, &create] {
            let requests = Rc::clone(&requests);
            button.connect_clicked(move |_| send(&requests, Request::New));
        }

        let default_provider = adw::ComboRow::builder()
            .title(tr("Provider"))
            .model(&gtk::StringList::new(&[]))
            .build();
        super::show_full_choices(&default_provider);
        let default_model = adw::ComboRow::builder()
            .title(tr("Model"))
            .model(&gtk::StringList::new(&[]))
            .build();
        super::show_full_choices(&default_model);
        let models_group = adw::PreferencesGroup::builder()
            .title(tr("Default Language Model"))
            .build();
        models_group.add(&default_provider);
        models_group.add(&default_model);

        let page = adw::PreferencesPage::new();
        page.add(&list);
        page.add(&models_group);
        Self {
            page,
            list,
            empty,
            rows: RefCell::default(),
            requests,
            default_provider,
            default_model,
            models_group,
        }
    }

    pub fn connect(&self, requests: impl Fn(Request) + 'static) {
        *self.requests.borrow_mut() = Some(Box::new(requests));
    }

    pub fn show(&self, workflows: &[RowView]) {
        for row in self.rows.take() {
            self.list.remove(&row);
        }
        self.empty.set_visible(workflows.is_empty());
        let mut rows = Vec::new();
        for view in workflows {
            let row = self.row(view);
            self.list.add(&row);
            rows.push(row);
        }
        *self.rows.borrow_mut() = rows;
    }

    fn row(&self, view: &RowView) -> adw::ActionRow {
        let row = adw::ActionRow::builder()
            .title(&view.name)
            .use_markup(false)
            .activatable(true)
            .build();
        // Plain text once built, see `super::row`.
        row.set_subtitle(&view.subtitle);
        row.add_prefix(&gtk::Image::from_icon_name(view.icon));
        let switch = gtk::Switch::builder()
            .active(view.enabled)
            .valign(gtk::Align::Center)
            .build();
        switch.update_property(&[gtk::accessible::Property::Label(&tr_with(
            "Enable {workflow}",
            &[("workflow", &view.name)],
        ))]);
        let id = view.id.clone();
        let requests = Rc::clone(&self.requests);
        switch.connect_state_set(move |_, on| {
            send(&requests, Request::Enable(id.clone(), on));
            glib::Propagation::Proceed
        });
        row.add_suffix(&switch);

        let actions = gio::SimpleActionGroup::new();
        let menu = gio::Menu::new();
        let action = |name: &str, label: String, enabled: bool, request: fn(String) -> Request| {
            let item = gio::SimpleAction::new(name, None);
            item.set_enabled(enabled);
            let id = view.id.clone();
            let requests = Rc::clone(&self.requests);
            item.connect_activate(move |_, _| send(&requests, request(id.clone())));
            actions.add_action(&item);
            menu.append(Some(&label), Some(&format!("workflow.{name}")));
        };
        action("edit", tr("Edit"), true, Request::Edit);
        action("up", tr("Move Up"), !view.first, |id| Request::Move(id, -1));
        action("down", tr("Move Down"), !view.last, |id| {
            Request::Move(id, 1)
        });
        action("delete", tr("Delete"), true, Request::Delete);
        row.insert_action_group("workflow", Some(&actions));
        let more = gtk::MenuButton::builder()
            .icon_name("view-more-symbolic")
            .menu_model(&menu)
            .valign(gtk::Align::Center)
            .css_classes(["flat"])
            .tooltip_text(tr("More"))
            .build();
        row.add_suffix(&more);
        let id = view.id.clone();
        let requests = Rc::clone(&self.requests);
        row.connect_activated(move |_| send(&requests, Request::Edit(id.clone())));
        row
    }

    /// Shows the language models workflows can use: `providers` after
    /// "Automatic", the chosen one, and the models of the chosen provider
    /// after its own default. `managed` locks the choice and says why.
    pub fn show_models(
        &self,
        providers: &[String],
        provider: u32,
        models: &[String],
        model: u32,
        description: &str,
        managed: Option<&str>,
    ) {
        let mut titles = vec![tr("Automatic")];
        titles.extend(providers.iter().cloned());
        super::set_choices(&self.default_provider, &titles, provider);
        let mut titles = vec![tr("Provider Default")];
        titles.extend(models.iter().cloned());
        super::set_choices(&self.default_model, &titles, model);
        let locked = managed.is_some();
        self.default_model.set_sensitive(provider > 0 && !locked);
        self.default_provider
            .set_sensitive(!providers.is_empty() && !locked);
        self.default_provider
            .set_subtitle(managed.unwrap_or_default());
        self.models_group.set_description(Some(description));
    }
}
