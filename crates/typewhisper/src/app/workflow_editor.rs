//! The workflow editor, as on macOS: the template's settings, the language
//! model, the output format, when the workflow runs, a test with a sample
//! dictation and the system prompt it gets, and what the workflow does in a
//! sentence. Fields this version does not show stay as they are.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use adw::prelude::*;
use gtk::glib;
use tw_platform::i18n::{n_, tr, tr_with};
use tw_workflows::{
    self as wf, DEFAULT_TEMPERATURE, MAX_TEMPERATURE, PromptContext, TemperatureSetting, Template,
    Tone, Trigger, TriggerKind, Workflow,
};

use super::App;
use super::language_model::{self, Provider};
use super::workflows::{self, app_names, template_description, template_icon, template_name};
use crate::terminals::TerminalApps;

const AUTOMATIC: &str = "automatic";
const MANUAL: &str = "manual";
const ALWAYS: &str = "always";

/// The example of macOS's Try It Out, with a correction and a request.
const EXAMPLE: &str = n_(
    "um so i think we should move the meeting to thursday at three, no wait, at four, and can you ask anna to bring the slides. thanks",
);

pub(super) struct Editor {
    app: Weak<App>,
    dialog: adw::Dialog,
    toasts: adw::ToastOverlay,
    original: Workflow,
    is_new: bool,
    template: Template,
    name: adw::EntryRow,
    target: adw::EntryRow,
    tone: adw::ComboRow,
    instruction: gtk::TextView,
    fine_tuning: gtk::TextView,
    provider: adw::ComboRow,
    model: adw::ComboRow,
    effort: adw::ComboRow,
    temperature_mode: adw::ComboRow,
    temperature: adw::SpinRow,
    format: adw::ComboRow,
    trigger: adw::ToggleGroup,
    trigger_note: gtk::Label,
    apps_group: adw::PreferencesGroup,
    apps: RefCell<Vec<String>>,
    excluded_group: adw::PreferencesGroup,
    excluded: RefCell<Vec<String>>,
    sample: gtk::TextView,
    run: gtk::Button,
    running: adw::Spinner,
    show_prompt: gtk::ToggleButton,
    prompt: gtk::Label,
    prompt_box: gtk::ScrolledWindow,
    short_note: gtk::Label,
    result: adw::ActionRow,
    result_icon: gtk::Image,
    copy: gtk::Button,
    review: gtk::Label,
    /// What the combo rows list, in their order; `None` is the first
    /// choice, which leaves it to the default.
    providers: RefCell<Vec<Option<String>>>,
    models: RefCell<Vec<Option<String>>>,
    efforts: RefCell<Vec<Option<String>>>,
    /// The provider whose models and efforts the rows list.
    models_for: RefCell<Option<Option<String>>>,
    formats: Vec<Option<String>>,
    /// Set while the editor fills its rows, so that only the user's choices
    /// count.
    filling: Cell<bool>,
    testing: Cell<bool>,
    _apps: RefCell<Option<(Rc<TerminalApps>, Rc<TerminalApps>)>>,
}

/// Whether two choices of the provider row name the same provider; `None`
/// is the default language model.
fn same_choice(providers: &[Provider], a: Option<&str>, b: Option<&str>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => language_model::same(providers, a, b),
        _ => false,
    }
}

/// The provider row's choices: their IDs, `None` first for the default
/// language model, their titles, and the one to select for `current`. The
/// workflow's own provider keeps the ID it was saved with, also while
/// another one is chosen, so that choosing it again saves it as it was.
fn provider_rows(
    providers: &[Provider],
    current: Option<&str>,
    original: Option<&str>,
) -> (Vec<Option<String>>, Vec<String>, usize) {
    let saved: Vec<&str> = original.into_iter().chain(current).collect();
    let mut ids: Vec<Option<String>> = vec![None];
    let mut titles = vec![tr("Default Language Model")];
    for (id, name) in language_model::choices(providers, &saved) {
        ids.push(Some(id));
        titles.push(name);
    }
    let selected = ids
        .iter()
        .position(|id| same_choice(providers, id.as_deref(), current))
        .unwrap_or(0);
    (ids, titles, selected)
}

/// The model and effort the rows show for `provider`: the workflow's own,
/// when it chose that provider under either of its IDs.
fn own_choices(
    providers: &[Provider],
    provider: Option<&str>,
    (original, model, effort): (Option<&str>, Option<&str>, Option<&str>),
) -> (Option<String>, Option<String>) {
    if same_choice(providers, provider, original) {
        (model.map(str::to_owned), effort.map(str::to_owned))
    } else {
        (None, None)
    }
}

/// Writes the language model the rows show into the workflow: a model and
/// effort only with a provider of its own, as macOS saves them.
fn set_language_model(
    w: &mut Workflow,
    uses_model: bool,
    provider: Option<String>,
    model: Option<String>,
    effort: Option<String>,
) {
    let own = uses_model && provider.is_some();
    w.behavior.cloud_model = model.filter(|_| own);
    w.behavior.effort_id = effort.filter(|_| own);
    w.behavior.provider_id = provider.filter(|_| uses_model);
}

fn combo(title: &str, subtitle: &str) -> adw::ComboRow {
    let row = adw::ComboRow::builder()
        .title(title)
        .subtitle(subtitle)
        .model(&gtk::StringList::new(&[]))
        .build();
    crate::pages::show_full_choices(&row);
    row
}

/// A field for text of several lines, framed as an entry.
fn text_area(text: &str, height: i32) -> (gtk::TextView, gtk::ScrolledWindow) {
    let view = gtk::TextView::builder()
        .wrap_mode(gtk::WrapMode::WordChar)
        .accepts_tab(false)
        .top_margin(10)
        .bottom_margin(10)
        .left_margin(12)
        .right_margin(12)
        .build();
    view.buffer().set_text(text);
    let scrolled = gtk::ScrolledWindow::builder()
        .child(&view)
        .min_content_height(height)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .has_frame(true)
        .css_classes(["card"])
        .build();
    (view, scrolled)
}

fn text_of(view: &gtk::TextView) -> String {
    let buffer = view.buffer();
    buffer
        .text(&buffer.start_iter(), &buffer.end_iter(), false)
        .to_string()
}

fn effort_name(id: &str, name: &str) -> String {
    match id {
        "none" => tr("Off"),
        "minimal" => tr("Minimal"),
        "low" => tr("Low"),
        "medium" => tr("Medium"),
        "high" => tr("High"),
        "xhigh" => tr("X High"),
        "max" => tr("Max"),
        _ => name.to_owned(),
    }
}

fn tone_title(tone: Tone) -> String {
    tr(match tone {
        Tone::Automatic => n_("Automatic"),
        Tone::Casual => n_("Casual"),
        Tone::Friendly => n_("Friendly"),
        Tone::Professional => n_("Professional"),
    })
}

fn format_title(value: &str) -> String {
    match value {
        "auto" => tr("Auto-Detect"),
        "plaintext" => tr("Plain Text"),
        "code" => tr("Code"),
        "markdown" => "Markdown".to_owned(),
        "html" => "HTML".to_owned(),
        "json" => "JSON".to_owned(),
        other => other.to_owned(),
    }
}

/// Lets the user pick a template for a new workflow, then opens the editor.
pub(super) fn choose_template(app: &Rc<App>) {
    let list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["boxed-list"])
        .valign(gtk::Align::Start)
        .build();
    for template in Template::ALL {
        let row = adw::ActionRow::builder()
            .title(template_name(template))
            .subtitle(template_description(template))
            .activatable(true)
            .build();
        row.add_prefix(&gtk::Image::from_icon_name(template_icon(template)));
        row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
        list.append(&row);
    }
    let header = adw::HeaderBar::new();
    let scrolled = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .child(
            &adw::Clamp::builder()
                .margin_top(6)
                .margin_bottom(12)
                .margin_start(12)
                .margin_end(12)
                .child(&list)
                .build(),
        )
        .build();
    let view = adw::ToolbarView::new();
    view.add_top_bar(&header);
    view.set_content(Some(&scrolled));
    let dialog = adw::Dialog::builder()
        .title(tr("New Workflow"))
        .content_width(460)
        .content_height(640)
        .child(&view)
        .build();
    list.connect_row_activated(glib::clone!(
        #[weak]
        app,
        #[weak]
        dialog,
        move |_, row| {
            let Some(template) = Template::ALL.get(row.index() as usize).copied() else {
                return;
            };
            dialog.close();
            // A new workflow starts with an app trigger, so it runs only
            // where the user chooses. macOS starts most templates as
            // manual, for its Workflow Palette, which Linux does not have yet.
            let mut workflow = Workflow::new(
                workflows::new_id(),
                template_name(template),
                template,
                Trigger::apps(Vec::new()),
                &workflows::now(),
            );
            if template == Template::Translation {
                workflow
                    .behavior
                    .set_setting(wf::TARGET_LANGUAGE, "English");
            }
            open(&app, workflow, true);
        }
    ));
    dialog.present(Some(&app.ui.window.window));
}

/// Opens the editor for `workflow`, unless one is open.
pub(super) fn open(app: &Rc<App>, workflow: Workflow, is_new: bool) {
    if app.workflow_editor.borrow().is_some() {
        return;
    }
    let editor = Editor::new(app, workflow, is_new);
    *app.workflow_editor.borrow_mut() = Some(Rc::clone(&editor));
    editor.dialog.present(Some(&app.ui.window.window));
}

/// The language models changed: the open editor lists them anew.
pub(super) fn providers_changed(app: &Rc<App>) {
    let editor = app.workflow_editor.borrow().clone();
    if let Some(editor) = editor {
        editor.show_providers();
    }
}

impl Editor {
    fn new(app: &Rc<App>, workflow: Workflow, is_new: bool) -> Rc<Self> {
        let template = workflow.template();
        let uses_model = template.uses_language_model();
        let w = &workflow;

        let name = adw::EntryRow::builder()
            .title(tr("Name"))
            .text(&w.name)
            .build();
        let template_row = adw::ActionRow::builder()
            .title(template_name(template))
            .subtitle(tr("Template fixed after creation"))
            .build();
        template_row.add_prefix(&gtk::Image::from_icon_name(template_icon(template)));
        let general = adw::PreferencesGroup::new();
        general.add(&name);
        general.add(&template_row);

        let target = adw::EntryRow::builder()
            .title(tr("Target Language"))
            .text(w.target_language().unwrap_or_default())
            .visible(template == Template::Translation)
            .build();
        let tone = combo(&tr("Tone"), "");
        crate::pages::set_choices(
            &tone,
            &Tone::ALL.map(tone_title),
            Tone::ALL.iter().position(|t| *t == w.tone()).unwrap_or(0) as u32,
        );
        tone.set_visible(template.takes_tone());
        let behavior = adw::PreferencesGroup::builder()
            .title(tr("Behavior"))
            .visible(template == Template::Translation || template.takes_tone())
            .build();
        behavior.add(&target);
        behavior.add(&tone);

        let (instruction, instruction_area) = text_area(w.instruction().unwrap_or_default(), 90);
        let instruction_group = adw::PreferencesGroup::builder()
            .title(tr("Instruction"))
            .description(tr("What the language model makes of the dictation."))
            .visible(template == Template::Custom)
            .build();
        instruction_group.add(&instruction_area);
        let (fine_tuning, fine_tuning_area) = text_area(&w.behavior.fine_tuning, 70);
        let fine_tuning_group = adw::PreferencesGroup::builder()
            .title(tr("Fine-Tuning"))
            .description(tr(
                "Extra rules for the language model, such as “Use British spelling.”",
            ))
            .visible(uses_model)
            .build();
        fine_tuning_group.add(&fine_tuning_area);

        let provider = combo(&tr("Provider"), "");
        let model = combo(&tr("Model"), "");
        let effort = combo(&tr("Effort"), "");
        let temperature_mode = combo(&tr("Temperature"), "");
        crate::pages::set_choices(
            &temperature_mode,
            &[tr("Provider Setting"), tr("Provider Default"), tr("Custom")],
            match w.behavior.temperature() {
                TemperatureSetting::Inherit => 0,
                TemperatureSetting::ProviderDefault => 1,
                TemperatureSetting::Custom(_) => 2,
            },
        );
        let temperature = adw::SpinRow::with_range(0.0, MAX_TEMPERATURE, 0.1);
        temperature.set_title(&tr("Temperature Value"));
        temperature.set_subtitle(&tr(
            "From 0 to 2. Lower values give more consistent results.",
        ));
        temperature.set_digits(1);
        temperature.set_value(match w.behavior.temperature() {
            TemperatureSetting::Custom(value) => value,
            _ => DEFAULT_TEMPERATURE,
        });
        let model_group = adw::PreferencesGroup::builder()
            .title(tr("Language Model"))
            .visible(uses_model)
            .build();
        for row in [
            provider.upcast_ref::<gtk::Widget>(),
            model.upcast_ref(),
            effort.upcast_ref(),
            temperature_mode.upcast_ref(),
            temperature.upcast_ref(),
        ] {
            model_group.add(row);
        }

        let mut formats: Vec<Option<String>> = vec![None];
        formats.extend(
            wf::output_formats()
                .iter()
                .map(|(v, _)| Some((*v).to_owned())),
        );
        let stored_format = w
            .output
            .format
            .as_deref()
            .map(str::trim)
            .filter(|f| !f.is_empty());
        if let Some(stored) = stored_format
            && !formats
                .iter()
                .flatten()
                .any(|f| f.eq_ignore_ascii_case(stored))
        {
            formats.push(Some(stored.to_owned()));
        }
        let format = combo(&tr("Output Format"), "");
        let titles: Vec<String> = formats
            .iter()
            .map(|f| f.as_deref().map_or_else(|| tr("None"), format_title))
            .collect();
        let selected = stored_format
            .and_then(|s| {
                formats
                    .iter()
                    .position(|f| f.as_deref().is_some_and(|f| f.eq_ignore_ascii_case(s)))
            })
            .unwrap_or(0);
        crate::pages::set_choices(&format, &titles, selected as u32);
        let output = adw::PreferencesGroup::builder()
            .title(tr("Output"))
            .description(tr(
                "Auto-Detect asks for code in terminals and code editors, Markdown in Markdown editors, and plain text elsewhere.",
            ))
            .visible(uses_model)
            .build();
        output.add(&format);

        let trigger = adw::ToggleGroup::builder()
            .homogeneous(true)
            .valign(gtk::Align::Center)
            .build();
        trigger.add(
            adw::Toggle::builder()
                .name(AUTOMATIC)
                .label(tr("Automatic"))
                .build(),
        );
        if template != Template::Dictation {
            trigger.add(
                adw::Toggle::builder()
                    .name(MANUAL)
                    .label(tr("Manual"))
                    .build(),
            );
        }
        trigger.add(
            adw::Toggle::builder()
                .name(ALWAYS)
                .label(tr("Always"))
                .build(),
        );
        trigger.set_active_name(Some(match w.trigger.kind() {
            Some(TriggerKind::Global) => ALWAYS,
            Some(TriggerKind::Manual) if template != Template::Dictation => MANUAL,
            _ => AUTOMATIC,
        }));
        // Not a row: a group puts its rows before its other widgets.
        let trigger_note = gtk::Label::builder()
            .wrap(true)
            .xalign(0.0)
            .css_classes(["dim-label"])
            .build();
        let trigger_group = adw::PreferencesGroup::builder()
            .title(tr("Trigger"))
            .description(tr("Choose when this workflow runs after a dictation."))
            .build();
        let toggles = gtk::Box::builder().margin_bottom(12).build();
        toggles.append(&trigger);
        trigger.set_hexpand(true);
        trigger_group.add(&toggles);
        trigger_group.add(&trigger_note);
        let apps_group = adw::PreferencesGroup::builder()
            .title(tr("Apps"))
            .description(tr(
                "Runs when you dictate into one of these apps. On GNOME this needs the TypeWhisper extension.",
            ))
            .build();
        let excluded_group = adw::PreferencesGroup::builder()
            .title(tr("Excluded Apps"))
            .description(tr("Runs in every app except these."))
            .build();

        let (sample, sample_area) = text_area("", 80);
        let run = gtk::Button::builder()
            .label(tr("Run Test"))
            .css_classes(["suggested-action", "pill"])
            .build();
        let running = adw::Spinner::builder().visible(false).build();
        let insert_example = gtk::Button::builder()
            .label(tr("Insert Example"))
            .css_classes(["pill"])
            .build();
        let show_prompt = gtk::ToggleButton::builder()
            .label(tr("Show Prompt"))
            .css_classes(["flat"])
            .hexpand(true)
            .halign(gtk::Align::End)
            .build();
        let buttons = gtk::Box::builder().spacing(8).margin_top(12).build();
        buttons.append(&run);
        buttons.append(&running);
        buttons.append(&insert_example);
        buttons.append(&show_prompt);
        let short_note = gtk::Label::builder()
            .label(tr(
                "A real dictation this short is inserted without AI processing. The test still runs it.",
            ))
            .wrap(true)
            .xalign(0.0)
            .margin_top(12)
            .css_classes(["dim-label", "caption"])
            .visible(false)
            .build();
        let prompt = gtk::Label::builder()
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::WordChar)
            .selectable(true)
            .xalign(0.0)
            .yalign(0.0)
            .margin_top(10)
            .margin_bottom(10)
            .margin_start(12)
            .margin_end(12)
            .css_classes(["monospace", "caption"])
            .build();
        let prompt_box = gtk::ScrolledWindow::builder()
            .child(&prompt)
            .hscrollbar_policy(gtk::PolicyType::Never)
            // A wrapping label asks for little height, so the box gets its own.
            .min_content_height(240)
            .max_content_height(360)
            .margin_top(12)
            .css_classes(["card"])
            .visible(false)
            .build();
        let result_icon = gtk::Image::new();
        let result = adw::ActionRow::builder()
            .use_markup(false)
            .title_lines(0)
            .title_selectable(true)
            .visible(false)
            .build();
        result.add_prefix(&result_icon);
        let copy = gtk::Button::builder()
            .icon_name("edit-copy-symbolic")
            .tooltip_text(tr("Copy"))
            .valign(gtk::Align::Center)
            .css_classes(["flat"])
            .build();
        result.add_suffix(&copy);
        let results = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .css_classes(["boxed-list"])
            .margin_top(12)
            .build();
        results.append(&result);
        let test = adw::PreferencesGroup::builder()
            .title(tr("Try It Out"))
            .description(tr(
                "Type or paste a sample dictation and run the workflow with the current settings. Nothing is saved or inserted. The test uses the workflow's language model.",
            ))
            .visible(uses_model)
            .build();
        for widget in [
            sample_area.upcast_ref::<gtk::Widget>(),
            buttons.upcast_ref(),
            short_note.upcast_ref(),
            prompt_box.upcast_ref(),
            results.upcast_ref(),
        ] {
            test.add(widget);
        }

        let review = gtk::Label::builder()
            .wrap(true)
            .xalign(0.0)
            .selectable(true)
            .build();
        let review_group = adw::PreferencesGroup::builder()
            .title(tr("Review"))
            .description(tr(
                "This is how the workflow currently reads before saving.",
            ))
            .build();
        review_group.add(&review);

        let page = adw::PreferencesPage::new();
        for group in [
            &general,
            &behavior,
            &instruction_group,
            &model_group,
            &fine_tuning_group,
            &output,
            &trigger_group,
            &apps_group,
            &excluded_group,
            &test,
            &review_group,
        ] {
            page.add(group);
        }
        let delete = adw::ButtonRow::builder()
            .title(tr("Delete Workflow"))
            .build();
        // Added, not set: the builder's list would drop the row's own classes.
        delete.add_css_class("destructive-action");
        if !is_new {
            let danger = adw::PreferencesGroup::new();
            danger.add(&delete);
            page.add(&danger);
        }

        let toasts = adw::ToastOverlay::new();
        toasts.set_child(Some(&page));
        let cancel = gtk::Button::with_label(&tr("Cancel"));
        let save = gtk::Button::builder()
            .label(tr("Save"))
            .css_classes(["suggested-action"])
            .build();
        let header = adw::HeaderBar::builder()
            .show_start_title_buttons(false)
            .show_end_title_buttons(false)
            .build();
        header.pack_start(&cancel);
        header.pack_end(&save);
        let view = adw::ToolbarView::new();
        view.add_top_bar(&header);
        view.set_content(Some(&toasts));
        let dialog = adw::Dialog::builder()
            .title(if is_new {
                tr("New Workflow")
            } else {
                w.name.clone()
            })
            .content_width(600)
            .content_height(760)
            .can_close(false)
            .child(&view)
            .build();

        let apps = w.trigger.app_bundle_identifiers.clone();
        let excluded = w.trigger.excluded_app_bundle_identifiers.clone();
        let editor = Rc::new(Self {
            app: Rc::downgrade(app),
            dialog: dialog.clone(),
            toasts,
            original: workflow.clone(),
            is_new,
            template,
            name,
            target,
            tone,
            instruction,
            fine_tuning,
            provider,
            model,
            effort,
            temperature_mode,
            temperature,
            format,
            trigger,
            trigger_note,
            apps_group,
            apps: RefCell::new(apps.clone()),
            excluded_group,
            excluded: RefCell::new(excluded.clone()),
            sample,
            run,
            running,
            show_prompt,
            prompt,
            prompt_box,
            short_note,
            result,
            result_icon,
            copy,
            review,
            providers: RefCell::default(),
            models: RefCell::default(),
            efforts: RefCell::default(),
            models_for: RefCell::default(),
            formats,
            filling: Cell::new(false),
            testing: Cell::new(false),
            _apps: RefCell::default(),
        });

        let changed = |editor: &Rc<Self>| {
            let weak = Rc::downgrade(editor);
            move || {
                if let Some(editor) = weak.upgrade() {
                    editor.refresh();
                }
            }
        };
        let app_list = |group: &adw::PreferencesGroup, ids: Vec<String>, excluded: bool| {
            let weak = Rc::downgrade(&editor);
            TerminalApps::new(group, ids, move |ids| {
                if let Some(editor) = weak.upgrade() {
                    let list = if excluded {
                        &editor.excluded
                    } else {
                        &editor.apps
                    };
                    *list.borrow_mut() = ids.to_vec();
                    editor.refresh();
                }
            })
        };
        let lists = (
            app_list(&editor.apps_group, apps, false),
            app_list(&editor.excluded_group, excluded, true),
        );
        *editor._apps.borrow_mut() = Some(lists);

        editor.name.connect_changed({
            let changed = changed(&editor);
            move |_| changed()
        });
        editor.target.connect_changed({
            let changed = changed(&editor);
            move |_| changed()
        });
        for view in [&editor.instruction, &editor.fine_tuning, &editor.sample] {
            view.buffer().connect_changed({
                let changed = changed(&editor);
                move |_| changed()
            });
        }
        for row in [
            &editor.tone,
            &editor.effort,
            &editor.temperature_mode,
            &editor.format,
        ] {
            row.connect_selected_notify({
                let changed = changed(&editor);
                move |_| changed()
            });
        }
        editor.provider.connect_selected_notify(glib::clone!(
            #[weak]
            editor,
            move |_| {
                if !editor.filling.get() {
                    editor.show_models();
                    editor.refresh();
                }
            }
        ));
        // Most services take an effort only with some of their models.
        editor.model.connect_selected_notify(glib::clone!(
            #[weak]
            editor,
            move |_| {
                if !editor.filling.get() {
                    // An effort the new model does not take goes back to
                    // the provider's default.
                    let offered = editor.offered_efforts();
                    let effort = Self::chosen(&editor.efforts, &editor.effort)
                        .filter(|effort| offered.iter().any(|choice| &choice.id == effort));
                    editor.show_efforts(effort);
                }
                editor.refresh();
            }
        ));
        editor.temperature.connect_value_notify({
            let changed = changed(&editor);
            move |_| changed()
        });
        editor.trigger.connect_active_name_notify({
            let changed = changed(&editor);
            move |_| changed()
        });
        editor.show_prompt.connect_toggled({
            let changed = changed(&editor);
            move |_| changed()
        });
        insert_example.connect_clicked(glib::clone!(
            #[weak]
            editor,
            move |_| editor.sample.buffer().set_text(&tr(EXAMPLE))
        ));
        editor.run.connect_clicked(glib::clone!(
            #[weak]
            editor,
            move |_| {
                glib::spawn_future_local(Rc::clone(&editor).run_test());
            }
        ));
        editor.copy.connect_clicked(glib::clone!(
            #[weak]
            editor,
            move |button| {
                button.clipboard().set_text(&editor.result.title());
                editor.toast(&tr("Copied to clipboard"));
            }
        ));
        delete.connect_activated(glib::clone!(
            #[weak]
            editor,
            move |_| {
                glib::spawn_future_local(Rc::clone(&editor).delete());
            }
        ));
        cancel.connect_clicked(glib::clone!(
            #[weak]
            editor,
            move |_| {
                glib::spawn_future_local(Rc::clone(&editor).close());
            }
        ));
        save.connect_clicked(glib::clone!(
            #[weak]
            editor,
            move |_| editor.save()
        ));
        dialog.connect_close_attempt(glib::clone!(
            #[weak]
            editor,
            move |_| {
                glib::spawn_future_local(Rc::clone(&editor).close());
            }
        ));
        dialog.connect_closed(glib::clone!(
            #[weak]
            app,
            move |_| {
                app.workflow_editor.borrow_mut().take();
            }
        ));

        editor.show_providers();
        editor.refresh();
        // The language models may not be known yet, or a plugin may have
        // fetched its models since.
        workflows::shown(app);
        editor
    }

    fn toast(&self, text: &str) {
        self.toasts.add_toast(
            adw::Toast::builder()
                .title(text)
                .use_markup(false)
                .timeout(5)
                .build(),
        );
    }

    fn known_providers(&self) -> Vec<Provider> {
        self.app
            .upgrade()
            .and_then(|app| language_model::known_providers(&app))
            .unwrap_or_default()
    }

    fn chosen(list: &RefCell<Vec<Option<String>>>, row: &adw::ComboRow) -> Option<String> {
        list.borrow()
            .get(row.selected() as usize)
            .cloned()
            .flatten()
    }

    /// Lists the providers, keeping the choice.
    fn show_providers(&self) {
        let original = self.original.language_model().0;
        let current = if self.providers.borrow().is_empty() {
            original.map(str::to_owned)
        } else {
            Self::chosen(&self.providers, &self.provider)
        };
        let (ids, titles, selected) =
            provider_rows(&self.known_providers(), current.as_deref(), original);
        self.filling.set(true);
        *self.providers.borrow_mut() = ids;
        crate::pages::set_choices(&self.provider, &titles, selected as u32);
        self.filling.set(false);
        self.show_models();
        self.refresh();
    }

    /// The chosen provider, if it is known.
    fn chosen_provider(&self) -> Option<Provider> {
        let id = Self::chosen(&self.providers, &self.provider)?;
        language_model::find(&self.known_providers(), &id).cloned()
    }

    /// The efforts the chosen provider lists for the chosen model; its own
    /// for a model it does not list.
    fn offered_efforts(&self) -> Vec<tw_plugin_protocol::LlmChoice> {
        let model = Self::chosen(&self.models, &self.model);
        self.chosen_provider()
            .map(|p| {
                let info = p.info;
                info.efforts_for(model.as_deref())
                    .unwrap_or(&info.efforts)
                    .to_vec()
            })
            .unwrap_or_default()
    }

    /// Lists the efforts of the chosen provider and model, with `effort`
    /// chosen, also when they do not list it.
    fn show_efforts(&self, effort: Option<String>) {
        let mut ids: Vec<Option<String>> = vec![None];
        let mut titles = vec![tr("Provider Default")];
        for choice in self.offered_efforts() {
            ids.push(Some(choice.id.clone()));
            titles.push(effort_name(&choice.id, &choice.name));
        }
        if let Some(effort) = &effort
            && !ids.iter().flatten().any(|id| id == effort)
        {
            ids.push(Some(effort.clone()));
            titles.push(effort_name(effort, effort));
        }
        let selected = ids.iter().position(|id| *id == effort).unwrap_or(0);
        let has_efforts = ids.len() > 1;
        self.filling.set(true);
        *self.efforts.borrow_mut() = ids;
        crate::pages::set_choices(&self.effort, &titles, selected as u32);
        self.filling.set(false);
        self.effort.set_visible(has_efforts);
    }

    /// Lists the chosen provider's models and efforts, keeping the choices.
    fn show_models(&self) {
        let provider_id = Self::chosen(&self.providers, &self.provider);
        let provider = self.chosen_provider();
        let known = self.known_providers();
        let listed_for = self.models_for.replace(Some(provider_id.clone()));
        let (model, effort) = match listed_for {
            // The same provider, listed again: the choices stay.
            Some(previous) if same_choice(&known, previous.as_deref(), provider_id.as_deref()) => (
                Self::chosen(&self.models, &self.model),
                Self::chosen(&self.efforts, &self.effort),
            ),
            // At first and for another provider: the workflow's own choices,
            // if it chose that provider.
            _ => own_choices(
                &known,
                provider_id.as_deref(),
                self.original.language_model(),
            ),
        };

        let models = workflows::listed_models(provider.as_ref(), model.as_deref());
        let mut ids: Vec<Option<String>> = vec![None];
        let mut titles = vec![tr("Provider Default")];
        for (id, name) in models {
            ids.push(Some(id));
            titles.push(name);
        }
        let selected = ids.iter().position(|id| *id == model).unwrap_or(0);
        self.filling.set(true);
        *self.models.borrow_mut() = ids;
        crate::pages::set_choices(&self.model, &titles, selected as u32);
        self.filling.set(false);
        self.show_efforts(effort);

        self.model.set_sensitive(provider_id.is_some());
        let temperature = provider.as_ref().is_none_or(|p| p.info.temperature);
        self.temperature_mode.set_visible(temperature);
        self.provider
            .set_subtitle(&match (&provider_id, &provider) {
                (None, _) => tr("The default language model on Workflows."),
                (Some(_), None) => tr("Not set up on this computer."),
                (Some(_), Some(_)) => String::new(),
            });
    }

    fn trigger_mode(&self) -> String {
        self.trigger
            .active_name()
            .map(|n| n.to_string())
            .unwrap_or_else(|| AUTOMATIC.to_owned())
    }

    fn temperature_setting(&self) -> TemperatureSetting {
        match self.temperature_mode.selected() {
            1 => TemperatureSetting::ProviderDefault,
            2 => TemperatureSetting::Custom(self.temperature.value()),
            _ => TemperatureSetting::Inherit,
        }
    }

    /// The workflow as the editor shows it, as macOS's `WorkflowDraft`
    /// writes it.
    fn draft(&self) -> Workflow {
        let mut w = self.original.clone();
        let template = self.template;
        let uses_model = template.uses_language_model();
        let name = self.name.text().trim().to_owned();
        w.name = if name.is_empty() {
            template_name(template)
        } else {
            name
        };

        let settings = &mut w.behavior.settings;
        for key in [
            wf::TARGET_LANGUAGE,
            "target",
            wf::WRITING_TONE,
            wf::INSTRUCTION,
            "goal",
            "prompt",
        ] {
            settings.remove(key);
        }
        let processor = settings.remove("translationProcessor");
        let target = self.target.text().trim().to_owned();
        if template == Template::Translation && !target.is_empty() {
            w.behavior.set_setting(wf::TARGET_LANGUAGE, &target);
            // Linux translates with the language model; a macOS workflow
            // keeps its choice.
            let processor = processor
                .and_then(|p| p.as_str().map(str::to_owned))
                .unwrap_or_else(|| "llmPrompt".to_owned());
            w.behavior.set_setting("translationProcessor", &processor);
        }
        let tone = Tone::ALL
            .get(self.tone.selected() as usize)
            .copied()
            .unwrap_or(Tone::Automatic);
        if template.takes_tone() && tone != Tone::Automatic {
            w.behavior.set_setting(wf::WRITING_TONE, tone.raw());
        }
        if template == Template::Custom {
            w.behavior
                .set_setting(wf::INSTRUCTION, &text_of(&self.instruction));
        }
        w.behavior.fine_tuning = if uses_model {
            text_of(&self.fine_tuning).trim().to_owned()
        } else {
            String::new()
        };
        set_language_model(
            &mut w,
            uses_model,
            Self::chosen(&self.providers, &self.provider),
            Self::chosen(&self.models, &self.model),
            Self::chosen(&self.efforts, &self.effort),
        );
        if uses_model {
            w.behavior.set_temperature(self.temperature_setting());
        }
        w.output.format = self
            .formats
            .get(self.format.selected() as usize)
            .cloned()
            .flatten()
            .filter(|_| uses_model);

        let original = &self.original.trigger;
        let mut trigger = match self.trigger_mode().as_str() {
            ALWAYS => {
                let mut trigger = Trigger::always(self.excluded.borrow().clone());
                trigger.excluded_website_patterns = original.excluded_website_patterns.clone();
                trigger
            }
            MANUAL => Trigger::manual(),
            _ => {
                let mut trigger = original.clone();
                trigger.app_bundle_identifiers = self.apps.borrow().clone();
                trigger.excluded_app_bundle_identifiers.clear();
                trigger.excluded_website_patterns.clear();
                // As macOS picks the kind of an automatic trigger.
                let kind = if !trigger.app_bundle_identifiers.is_empty() {
                    TriggerKind::App
                } else if !trigger.website_patterns.is_empty() {
                    TriggerKind::Website
                } else if !trigger.hotkeys.is_empty() {
                    TriggerKind::Hotkey
                } else {
                    TriggerKind::App
                };
                trigger.kind = kind.raw().to_owned();
                trigger
            }
        };
        trigger.extra = original.extra.clone();
        w.trigger = trigger;
        w
    }

    /// Why the workflow cannot be saved, as macOS checks it.
    fn problem(&self, draft: &Workflow) -> Option<String> {
        let trigger = &draft.trigger;
        if self.trigger_mode() == AUTOMATIC
            && trigger.app_bundle_identifiers.is_empty()
            && trigger.website_patterns.is_empty()
            && trigger.hotkeys.is_empty()
        {
            return Some(tr("Please select at least one app."));
        }
        if self.template == Template::Translation && draft.target_language().is_none() {
            return Some(tr("Translation workflows need a target language."));
        }
        if self.template == Template::Custom
            && draft.instruction().is_none()
            && draft.behavior.fine_tuning.is_empty()
        {
            return Some(tr(
                "Custom workflows need an instruction or fine-tuning text.",
            ));
        }
        None
    }

    /// What the workflow does, in a sentence, as macOS's Review says it.
    fn review_text(&self, draft: &Workflow) -> String {
        let name = &draft.name;
        let template = template_name(self.template);
        let trigger = &draft.trigger;
        match self.trigger_mode().as_str() {
            MANUAL => tr_with(
                "{name} is kept as {template} but never runs automatically after dictation.",
                &[("name", name), ("template", &template)],
            ),
            ALWAYS if trigger.excluded_app_bundle_identifiers.is_empty() => tr_with(
                "{name} runs always as {template}.",
                &[("name", name), ("template", &template)],
            ),
            ALWAYS => tr_with(
                "{name} runs always as {template}, except in {apps}.",
                &[
                    ("name", name),
                    ("template", &template),
                    ("apps", &app_names(&trigger.excluded_app_bundle_identifiers)),
                ],
            ),
            _ if trigger.app_bundle_identifiers.is_empty() => tr_with(
                "{name} runs as {template} once you select apps.",
                &[("name", name), ("template", &template)],
            ),
            _ => tr_with(
                "{name} runs as {template} in {apps}.",
                &[
                    ("name", name),
                    ("template", &template),
                    ("apps", &app_names(&trigger.app_bundle_identifiers)),
                ],
            ),
        }
    }

    /// The prompt the draft sends for a test, or why it sends none.
    fn test_prompt(&self, app: &App, draft: &Workflow) -> Result<String, String> {
        let language = app.transcription_options().text_languages.language;
        let format = wf::resolved_output_format(draft.output.format.as_deref(), None, false);
        let context = PromptContext {
            detected_language: None,
            configured_language: workflows::configured_language(draft, language.as_deref()),
            output_format: format.as_deref(),
            vocabulary: &[],
        };
        draft
            .system_prompt(&context)
            .ok_or_else(|| tr("Enter an instruction or fine-tuning text first."))
    }

    /// Shows what follows from the editor's values.
    fn refresh(&self) {
        if self.filling.get() {
            return;
        }
        let Some(app) = self.app.upgrade() else {
            return;
        };
        let draft = self.draft();
        let mode = self.trigger_mode();
        self.apps_group.set_visible(mode == AUTOMATIC);
        self.excluded_group.set_visible(mode == ALWAYS);
        let original = &self.original.trigger;
        let elsewhere = !original.website_patterns.is_empty() || !original.hotkeys.is_empty();
        let note = match mode.as_str() {
            MANUAL => tr("It never runs automatically after dictation."),
            ALWAYS => tr("Runs when no workflow for the app in front matches."),
            _ if elsewhere => tr(
                "The websites and hotkeys this workflow has from macOS are kept, but Linux does not use them yet.",
            ),
            _ => String::new(),
        };
        self.trigger_note.set_label(&note);
        self.trigger_note.set_visible(!note.is_empty());
        self.temperature.set_visible(
            self.temperature_mode.is_visible() && self.temperature_mode.selected() == 2,
        );
        self.review.set_label(&self.review_text(&draft));

        let sample = text_of(&self.sample);
        let words =
            wf::short_dictation_words(app.settings.borrow().integer(wf::SHORT_DICTATION_WORDS));
        self.short_note
            .set_visible(!self.testing.get() && wf::is_short_dictation(&sample, words));
        self.run
            .set_sensitive(!self.testing.get() && !sample.trim().is_empty());
        let showing = self.show_prompt.is_active();
        self.show_prompt.set_label(&if showing {
            tr("Hide Prompt")
        } else {
            tr("Show Prompt")
        });
        self.prompt_box.set_visible(showing);
        if showing {
            self.prompt
                .set_label(&match self.test_prompt(&app, &draft) {
                    Ok(prompt) | Err(prompt) => prompt,
                });
        }
    }

    fn show_result(&self, success: bool, text: &str) {
        let (icon, tone) = if success {
            ("object-select-symbolic", "success")
        } else {
            ("dialog-error-symbolic", "error")
        };
        self.result_icon.set_icon_name(Some(icon));
        self.result_icon.set_css_classes(&[tone]);
        self.result.set_title(text);
        self.result
            .set_subtitle(&if success { tr("Result") } else { String::new() });
        self.copy.set_visible(success);
        self.result.set_visible(true);
    }

    async fn run_test(self: Rc<Self>) {
        let Some(app) = self.app.upgrade() else {
            return;
        };
        let sample = text_of(&self.sample);
        if self.testing.get() || sample.trim().is_empty() {
            return;
        }
        let draft = self.draft();
        let prompt = match self.test_prompt(&app, &draft) {
            Ok(prompt) => prompt,
            Err(error) => {
                self.show_result(false, &error);
                return;
            }
        };
        self.testing.set(true);
        self.running.set_visible(true);
        self.result.set_visible(false);
        self.refresh();
        let answer =
            language_model::process(&app, workflows::request(&draft, prompt, sample.trim())).await;
        self.testing.set(false);
        self.running.set_visible(false);
        match answer {
            Ok(text) => self.show_result(true, &draft.finished_result(&text)),
            Err(error) => self.show_result(false, &error),
        }
        self.refresh();
    }

    fn is_dirty(&self) -> bool {
        let mut draft = self.draft();
        draft.updated_at = self.original.updated_at.clone();
        self.is_new || draft != self.original
    }

    fn save(&self) {
        let Some(app) = self.app.upgrade() else {
            return;
        };
        let mut draft = self.draft();
        if let Some(problem) = self.problem(&draft) {
            self.toast(&problem);
            return;
        }
        draft.updated_at = workflows::now();
        // A workflow that could not be saved leaves the list as it was, so
        // that saving again adds it once and discarding drops it.
        let saved = workflows::change(&app, |list| {
            if self.is_new || !list.replace(draft.clone()) {
                list.add(draft);
            }
        });
        match saved {
            Ok(()) => self.dialog.force_close(),
            Err(error) => self.toast(&error),
        }
    }

    /// Closes, after asking when there are unsaved changes.
    async fn close(self: Rc<Self>) {
        if !self.is_dirty() {
            self.dialog.force_close();
            return;
        }
        let alert = adw::AlertDialog::new(
            Some(&tr("Discard Changes?")),
            Some(&tr("The changes to this workflow are not saved.")),
        );
        alert.add_responses(&[("keep", &tr("Keep Editing")), ("discard", &tr("Discard"))]);
        alert.set_response_appearance("discard", adw::ResponseAppearance::Destructive);
        alert.set_default_response(Some("keep"));
        alert.set_close_response("keep");
        if alert.choose_future(Some(&self.dialog)).await == "discard" {
            self.dialog.force_close();
        }
    }

    async fn delete(self: Rc<Self>) {
        let Some(app) = self.app.upgrade() else {
            return;
        };
        if workflows::confirm_delete(&app, &self.original.id, Some(&self.dialog)).await {
            self.dialog.force_close();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::language_model::tests::of_plugin;
    use super::*;

    fn providers() -> [Provider; 2] {
        [
            of_plugin("Claude", "com.typewhisper.claude"),
            of_plugin("Groq", "com.typewhisper.groq"),
        ]
    }

    /// A workflow from Windows, which saves the plugin's ID.
    fn from_windows() -> Workflow {
        let mut workflow = Workflow::new(
            "w".into(),
            "Clean Up".into(),
            Template::CleanedText,
            Trigger::manual(),
            "2026-12-03T00:00:00Z",
        );
        workflow.behavior.provider_id = Some("com.typewhisper.claude".into());
        workflow.behavior.cloud_model = Some("claude-opus-4-8".into());
        workflow.behavior.effort_id = Some("high".into());
        workflow
    }

    #[test]
    fn keeps_a_windows_workflows_provider_model_and_effort_after_another_choice() {
        let providers = providers();
        let workflow = from_windows();
        let original = workflow.language_model();
        let row = |ids: &[Option<String>], id: &str| {
            ids.iter()
                .position(|row| row.as_deref() == Some(id))
                .unwrap()
        };
        // Opened: Claude, under the plugin's ID.
        let (ids, titles, selected) = provider_rows(&providers, original.0, original.0);
        assert_eq!(selected, row(&ids, "com.typewhisper.claude"));
        assert_eq!(titles[selected], "Claude");
        // Groq chosen, with none of the workflow's model and effort, and
        // the list built again as a plugin answers.
        let groq = row(&ids, "Groq");
        assert_eq!(
            own_choices(&providers, Some("Groq"), original),
            (None, None)
        );
        let (ids, _, selected) = provider_rows(&providers, Some("Groq"), original.0);
        assert_eq!(selected, groq);
        // Claude chosen again: saved as it was, with its model and effort.
        let claude = ids[row(&ids, "com.typewhisper.claude")].clone();
        let (model, effort) = own_choices(&providers, claude.as_deref(), original);
        let mut draft = workflow.clone();
        set_language_model(&mut draft, true, claude, model, effort);
        assert_eq!(draft, workflow);
        assert_eq!(
            draft.language_model(),
            (
                Some("com.typewhisper.claude"),
                Some("claude-opus-4-8"),
                Some("high")
            )
        );
    }

    #[test]
    fn takes_either_id_of_a_provider_as_the_same_choice() {
        let providers = providers();
        let workflow = from_windows();
        let original = workflow.language_model();
        // The provider's ID, as macOS saves it, selects the same row.
        let (ids, _, selected) = provider_rows(&providers, Some("Claude"), original.0);
        assert_eq!(ids[selected].as_deref(), Some("com.typewhisper.claude"));
        assert_eq!(
            own_choices(&providers, Some("Claude"), original),
            (Some("claude-opus-4-8".into()), Some("high".into()))
        );
        assert_eq!(own_choices(&providers, None, original), (None, None));
        assert!(same_choice(&providers, None, None));
        assert!(!same_choice(&providers, None, Some("Claude")));
        // A provider that is gone stays listed while another is chosen.
        let groq_only = [of_plugin("Groq", "com.typewhisper.groq")];
        let (ids, titles, selected) = provider_rows(&groq_only, Some("Groq"), original.0);
        assert_eq!(ids[selected].as_deref(), Some("Groq"));
        assert_eq!(
            ids.last().unwrap().as_deref(),
            Some("com.typewhisper.claude")
        );
        assert_eq!(
            titles.last().unwrap(),
            "com.typewhisper.claude (not available)"
        );
    }

    #[test]
    fn saves_a_model_and_effort_only_with_a_provider_of_its_own() {
        let mut workflow = from_windows();
        set_language_model(
            &mut workflow,
            true,
            None,
            Some("claude-opus-4-8".into()),
            Some("high".into()),
        );
        assert_eq!(workflow.language_model(), (None, None, None));
        let mut workflow = from_windows();
        set_language_model(
            &mut workflow,
            false,
            Some("Groq".into()),
            Some("llama".into()),
            None,
        );
        assert_eq!(workflow.language_model(), (None, None, None));
    }
}
