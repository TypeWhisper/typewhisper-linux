//! The workflow editor, as on macOS: the template's settings, the language
//! model, the output format and Enter after the text, when the workflow
//! runs, also by a hotkey of its own, a test with a sample dictation and the
//! system prompt it gets, and what the workflow does in a sentence. Fields
//! this version does not show stay as they are.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use adw::prelude::*;
use gtk::glib;
use tw_platform::i18n::{n_, tr, tr_with};
use tw_workflows::{
    self as wf, AutoEnter, DEFAULT_TEMPERATURE, MAX_TEMPERATURE, PromptContext, TemperatureSetting,
    Template, Tone, Trigger, TriggerKind, Workflow,
};

use super::language_model::{self, Provider};
use super::workflows::{self, app_names, template_description, template_icon, template_name};
use super::{App, configure_hotkeys, set_up_hotkeys, submit_key};
use crate::hotkeys::Row;
use crate::pages::hotkeys::{keys_box, show_keys};
use crate::terminals::TerminalApps;

const AUTOMATIC: &str = "automatic";
const MANUAL: &str = "manual";
const ALWAYS: &str = "always";

/// The example of macOS's Try It Out, with a correction and a request.
const EXAMPLE: &str = n_(
    "um so i think we should move the meeting to thursday at three, no wait, at four, and can you ask anna to bring the slides. thanks",
);

/// What a test's result was made with.
struct Tested {
    sample: String,
    draft: Workflow,
    /// The language models' generation, for the settings of the plugins
    /// and the managed settings.
    generation: u64,
    /// The dictation language, which the prompt names.
    language: Option<String>,
}

impl Tested {
    /// Whether a result made with this still holds for what the editor
    /// shows now.
    fn holds_for(
        &self,
        sample: &str,
        draft: &Workflow,
        generation: u64,
        language: Option<&str>,
    ) -> bool {
        self.sample == sample
            && self.draft == *draft
            && self.generation == generation
            && self.language.as_deref() == language
    }
}

/// The editor's test runs. At most one is current: the one the editor
/// waits for, whose result it shows. A test that was cancelled, or that
/// ran when the editor closed, is no longer wanted, and its answer is
/// dropped when it comes. Once the editor closed, no test starts, also not
/// one whose Run Test click was still queued.
#[derive(Default)]
struct TestRuns {
    /// Counts the tests started, so that each has its own number.
    started: Cell<u64>,
    /// The number of the test that runs.
    current: Cell<Option<u64>>,
    /// Whether the editor closed.
    closed: Cell<bool>,
}

impl TestRuns {
    /// Starts a test and returns its number, or nothing once the editor
    /// closed.
    fn start(&self) -> Option<u64> {
        if self.closed.get() {
            return None;
        }
        let run = self.started.get() + 1;
        self.started.set(run);
        self.current.set(Some(run));
        Some(run)
    }

    /// Ends the tests when the editor closes: the one that runs is no
    /// longer wanted, and none starts after.
    fn close(&self) {
        self.closed.set(true);
        self.current.set(None);
    }

    /// Whether a test runs.
    fn running(&self) -> bool {
        self.current.get().is_some()
    }

    /// Whether the test `run` is still wanted.
    fn wants(&self, run: u64) -> bool {
        self.current.get() == Some(run)
    }

    /// Stops waiting for the test that runs. True when one ran.
    fn cancel(&self) -> bool {
        self.current.take().is_some()
    }

    /// Ends the test `run` once its answer came. True when it is still
    /// wanted, so that its result shows.
    fn finish(&self, run: u64) -> bool {
        let wanted = self.wants(run);
        if wanted {
            self.current.set(None);
        }
        wanted
    }
}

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
    /// The temperature the rows showed when the editor opened. Until the
    /// user changes it, the stored fields stay as they are, also a mode
    /// this version does not know.
    opened_temperature: TemperatureSetting,
    format: adw::ComboRow,
    /// "Press Enter after inserting", with the modes it lists in order.
    auto_enter: adw::ComboRow,
    auto_enter_modes: Vec<AutoEnter>,
    trigger: adw::ToggleGroup,
    trigger_note: gtk::Label,
    apps_group: adw::PreferencesGroup,
    apps: RefCell<Vec<String>>,
    /// The workflow's own hotkey, with an Automatic trigger.
    hotkey_group: adw::PreferencesGroup,
    hotkey: adw::SwitchRow,
    /// What the hotkey does: start a dictation, or run the workflow on the
    /// selected text. Only for a workflow with a prompt.
    hotkey_behavior: adw::ComboRow,
    hotkey_row: adw::ActionRow,
    hotkey_keys: gtk::Box,
    /// "Change…" while the session has the hotkey, else "Set Up".
    hotkey_button: gtk::Button,
    excluded_group: adw::PreferencesGroup,
    excluded: RefCell<Vec<String>>,
    sample: gtk::TextView,
    run: gtk::Button,
    running: adw::Spinner,
    /// Shown instead of Insert Example while a test runs, as on macOS.
    cancel_test: gtk::Button,
    insert_example: gtk::Button,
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
    /// As on macOS, closing the editor cancels the test that runs.
    tests: TestRuns,
    /// What the result shown was made with; the result goes once it
    /// changes.
    tested: RefCell<Option<Tested>>,
    /// The workflow as the editor showed it when it opened, which may
    /// write the stored one in its own way, such as an output format of
    /// "JSON" as `json`. Only a change from this asks before Cancel.
    unchanged: RefCell<Option<Workflow>>,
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

/// Writes the language model the rows show into the workflow. A model and
/// an effort without a provider of their own are not sent, as on macOS: the
/// default language model's own count. Like macOS, the file keeps them while
/// the user leaves the provider alone, as for a workflow that had none,
/// `original`, and the rows cannot change them.
fn set_language_model(
    w: &mut Workflow,
    uses_model: bool,
    original: Option<&str>,
    provider: Option<String>,
    model: Option<String>,
    effort: Option<String>,
) {
    let keeps_model = uses_model && (provider.is_some() || original.is_none());
    w.behavior.cloud_model = model.filter(|_| keeps_model);
    w.behavior.effort_id = effort.filter(|_| keeps_model);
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

fn auto_enter_title(mode: AutoEnter) -> String {
    tr(match mode {
        AutoEnter::Never => n_("Never"),
        AutoEnter::SpokenCommand => n_("When I say “press enter”"),
        AutoEnter::Always => n_("Always"),
        AutoEnter::DuringDictation => n_("When I press Enter during dictation"),
    })
}

/// What the mode does, as macOS explains it below the choice.
fn auto_enter_help(mode: AutoEnter) -> String {
    tr(match mode {
        AutoEnter::Never => n_("TypeWhisper only inserts the dictated text."),
        AutoEnter::SpokenCommand => {
            n_("Presses Enter when the dictation ends with “press enter” or “press return”.")
        }
        AutoEnter::Always => n_("Presses Enter after every inserted dictation."),
        AutoEnter::DuringDictation => n_(
            "Press Enter during recording to stop, insert the text, and submit. Stopping normally only inserts the text.",
        ),
    })
}

/// What a workflow's own shortcut does, as macOS explains it below the
/// choice.
fn hotkey_help(selected_text: bool) -> String {
    if selected_text {
        tr(
            "Opens the workflow palette with this workflow and the selected text, or the clipboard's text when nothing is selected. Return runs it.",
        )
    } else {
        tr(
            "Starts a dictation through this workflow in any app. A short press toggles, holding records until you let go.",
        )
    }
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
            // As on macOS, a new workflow runs from the Workflow Palette,
            // and Dictation Only, which the palette does not list, by its
            // own hotkey.
            let trigger = if template == Template::Dictation {
                let mut trigger = Trigger::apps(Vec::new());
                trigger.set_shortcut(true);
                trigger.kind = TriggerKind::Hotkey.raw().to_owned();
                trigger
            } else {
                Trigger::manual()
            };
            let mut workflow = Workflow::new(
                workflows::new_id(),
                template_name(template),
                template,
                trigger,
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

/// The hotkeys or their keys changed: the open editor shows its hotkey's.
pub(super) fn hotkeys_changed(app: &App) {
    let editor = app.workflow_editor.borrow().clone();
    if let Some(editor) = editor {
        editor.show_hotkey(app);
    }
}

/// The dictation language in use may have changed: the open editor hides
/// a test result made with another one and shows the prompt anew.
pub(super) fn language_changed(app: &App) {
    let editor = app.workflow_editor.borrow().clone();
    if let Some(editor) = editor {
        editor.refresh();
    }
}

/// The dictation language a test names in its prompt, as a dictation would.
fn dictation_language(app: &App) -> Option<String> {
    let asked = app.transcription_options();
    tested_language(asked.options.translate, asked.text_languages.language)
}

/// The language a test's prompt names for a dictation in `language`, as
/// for a dictation: English when the dictation translates.
fn tested_language(translate: bool, language: Option<String>) -> Option<String> {
    super::workflow_languages(translate, None, language.as_deref())
        .1
        .map(str::to_owned)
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

        let (formats, selected) = format_choices(w.output.format.as_deref());
        let format = combo(&tr("Output Format"), "");
        let titles: Vec<String> = formats
            .iter()
            .map(|f| f.as_deref().map_or_else(|| tr("None"), format_title))
            .collect();
        crate::pages::set_choices(&format, &titles, selected as u32);
        format.set_visible(uses_model);
        let stored_enter = w.output.auto_enter_mode();
        let auto_enter_modes = AutoEnter::ALL.to_vec();
        let auto_enter = combo(&tr("Press Enter after inserting"), "");
        crate::pages::show_whole_choices(&auto_enter);
        let enter_titles: Vec<String> = auto_enter_modes
            .iter()
            .map(|mode| auto_enter_title(*mode))
            .collect();
        crate::pages::set_choices(
            &auto_enter,
            &enter_titles,
            auto_enter_modes
                .iter()
                .position(|mode| *mode == stored_enter)
                .unwrap_or(0) as u32,
        );
        let output = adw::PreferencesGroup::builder().title(tr("Output")).build();
        if uses_model {
            output.set_description(Some(&tr(
                "Auto-Detect asks for code in terminals and code editors, Markdown in Markdown editors, and plain text elsewhere.",
            )));
        }
        output.add(&format);
        output.add(&auto_enter);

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
        let hotkey = adw::SwitchRow::builder()
            .title(tr("Use a Hotkey"))
            .active(w.trigger.has_shortcut())
            .build();
        // Dictation Only has no prompt for the selected text.
        let hotkey_behavior = combo(&tr("Shortcut Behavior"), "");
        crate::pages::set_choices(
            &hotkey_behavior,
            &[tr("Start Dictation"), tr("Process Selected Text")],
            u32::from(w.trigger.hotkey_behavior == wf::PROCESS_SELECTED_TEXT && uses_model),
        );
        let hotkey_keys = keys_box();
        let hotkey_button = gtk::Button::builder()
            .valign(gtk::Align::Center)
            .css_classes(["flat"])
            .build();
        let hotkey_row = adw::ActionRow::builder().title(tr("Keys")).build();
        hotkey_row.add_suffix(&hotkey_keys);
        hotkey_row.add_suffix(&hotkey_button);
        let hotkey_group = adw::PreferencesGroup::builder().title(tr("Hotkey")).build();
        hotkey_group.add(&hotkey);
        hotkey_group.add(&hotkey_behavior);
        hotkey_group.add(&hotkey_row);

        let (sample, sample_area) = text_area("", 80);
        let run = gtk::Button::builder()
            .label(tr("Run Test"))
            .css_classes(["suggested-action", "pill"])
            .build();
        let running = adw::Spinner::builder().visible(false).build();
        let cancel_test = gtk::Button::builder()
            .label(tr("Cancel"))
            .css_classes(["pill"])
            .visible(false)
            .build();
        // The header bar has a Cancel button too, which closes the editor.
        // A button is labelled by its label, which would name it first.
        cancel_test.reset_relation(gtk::AccessibleRelation::LabelledBy);
        cancel_test.update_property(&[gtk::accessible::Property::Label(&tr("Cancel Test"))]);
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
        buttons.append(&cancel_test);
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
            &hotkey_group,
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

        let apps = initial_apps(&w.trigger);
        let excluded = initial_excluded(&w.trigger);
        let opened_temperature = temperature_of(temperature_mode.selected(), temperature.value());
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
            opened_temperature,
            format,
            auto_enter,
            auto_enter_modes,
            trigger,
            trigger_note,
            apps_group,
            apps: RefCell::new(apps.clone()),
            hotkey_group,
            hotkey,
            hotkey_behavior,
            hotkey_row,
            hotkey_keys,
            hotkey_button,
            excluded_group,
            excluded: RefCell::new(excluded.clone()),
            sample,
            run,
            running,
            cancel_test,
            insert_example,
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
            tests: TestRuns::default(),
            tested: RefCell::default(),
            unchanged: RefCell::default(),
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
            &editor.auto_enter,
            &editor.hotkey_behavior,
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
        editor.hotkey.connect_active_notify({
            let changed = changed(&editor);
            move |_| changed()
        });
        editor.hotkey_button.connect_clicked(glib::clone!(
            #[weak]
            editor,
            move |_| {
                let Some(app) = editor.app.upgrade() else {
                    return;
                };
                let bound = app.hotkeys.borrow().has_workflow(&editor.original.id);
                if bound {
                    configure_hotkeys(&app);
                } else {
                    set_up_hotkeys(&app);
                }
            }
        ));
        editor.show_prompt.connect_toggled({
            let changed = changed(&editor);
            move |_| changed()
        });
        editor.insert_example.connect_clicked(glib::clone!(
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
        editor.cancel_test.connect_clicked(glib::clone!(
            #[weak]
            editor,
            move |_| editor.cancel_test()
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
                let editor = app.workflow_editor.borrow_mut().take();
                if let Some(editor) = editor {
                    editor.tests.close();
                }
                // A test that waits for its plugin sends no sample.
                language_model::cancelled(&app);
            }
        ));

        editor.show_providers();
        editor.refresh();
        *editor.unchanged.borrow_mut() = Some(editor.draft());
        // The language models may not be known yet, a plugin did not answer
        // a while ago, or it may have fetched its models since.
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
            // The default language model chosen again: as on macOS, a model
            // and an effort of the workflow's own go.
            Some(Some(_)) if provider_id.is_none() => (None, None),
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

        // As on macOS, an enforced language model locks the rows, which
        // keep the workflow's own choice for when it is gone.
        let app = self.app.upgrade();
        let managed = app
            .as_ref()
            .filter(|app| language_model::locked(app))
            .map(|app| match language_model::enforced(app) {
                Some(Err(refusal)) => refusal.text(),
                _ => crate::managed::managed_text(),
            });
        let locked = managed.is_some();
        self.provider.set_sensitive(!locked);
        // Without a provider of the workflow's own, the default language
        // model's model and effort count.
        self.model.set_sensitive(provider_id.is_some() && !locked);
        self.effort.set_sensitive(provider_id.is_some() && !locked);
        let temperature = provider.as_ref().is_none_or(|p| p.info.temperature);
        self.temperature_mode.set_visible(temperature);
        let subtitle = match (managed, &provider_id, &provider) {
            (Some(managed), ..) => managed,
            (None, None, _) => tr("The default language model on Workflows."),
            // A provider the managed settings refuse is not offered; they
            // say why.
            (None, Some(id), None) => app
                .and_then(|app| language_model::chosen_refusal(&app, id))
                .map_or_else(|| tr("Not set up on this computer."), |r| r.text()),
            (None, Some(_), Some(_)) => String::new(),
        };
        self.provider.set_subtitle(&subtitle);
    }

    fn trigger_mode(&self) -> String {
        self.trigger
            .active_name()
            .map(|n| n.to_string())
            .unwrap_or_else(|| AUTOMATIC.to_owned())
    }

    fn temperature_setting(&self) -> TemperatureSetting {
        temperature_of(self.temperature_mode.selected(), self.temperature.value())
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
            if let Some(processor) = translation_processor(processor.as_ref(), self.is_new) {
                w.behavior.set_setting("translationProcessor", &processor);
            }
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
            self.original.language_model().0,
            Self::chosen(&self.providers, &self.provider),
            Self::chosen(&self.models, &self.model),
            Self::chosen(&self.efforts, &self.effort),
        );
        if uses_model {
            keep_or_set_temperature(
                &mut w.behavior,
                self.opened_temperature,
                self.temperature_setting(),
            );
        }
        w.output.format = self
            .formats
            .get(self.format.selected() as usize)
            .cloned()
            .flatten()
            .filter(|_| uses_model);
        let auto_enter = self.chosen_auto_enter();
        // A mode the user leaves alone stays as stored, also without one.
        if auto_enter != self.original.output.auto_enter_mode() {
            w.output.set_auto_enter_mode(auto_enter);
        }

        let original = &self.original.trigger;
        let mut trigger = match self.trigger_mode().as_str() {
            ALWAYS => always_trigger(original, self.excluded.borrow().clone()),
            MANUAL => manual_trigger(original),
            _ => automatic_trigger(
                original,
                self.apps.borrow().clone(),
                Some(self.hotkey.is_active()).filter(|on| *on != original.has_shortcut()),
            ),
        };
        // A behavior the user leaves alone stays as stored.
        let selected_text = self.hotkey_behavior.selected() == 1;
        if self.template.uses_language_model()
            && selected_text != (trigger.hotkey_behavior == wf::PROCESS_SELECTED_TEXT)
        {
            trigger.set_processes_selected_text(selected_text);
        }
        trigger.extra = original.extra.clone();
        w.trigger = trigger;
        w
    }

    fn chosen_auto_enter(&self) -> AutoEnter {
        self.auto_enter_modes
            .get(self.auto_enter.selected() as usize)
            .copied()
            .unwrap_or(AutoEnter::Never)
    }

    /// Why the workflow cannot be saved, as macOS checks it.
    fn problem(&self, draft: &Workflow) -> Option<String> {
        let trigger = &draft.trigger;
        if self.trigger_mode() == AUTOMATIC && !trigger.has_values() {
            return Some(tr("Please select at least one app or use a hotkey."));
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
                "{name} is available as {template} from the Workflow Palette.",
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
            // As on macOS, a workflow with websites runs only on them.
            _ if !trigger.website_patterns.is_empty() => tr_with(
                "{name} runs as {template} only on websites, which Linux does not support yet.",
                &[("name", name), ("template", &template)],
            ),
            _ if trigger.processes_selected_text() && trigger.app_bundle_identifiers.is_empty() => {
                tr_with(
                    "{name} runs as {template} on the selected text with its hotkey.",
                    &[("name", name), ("template", &template)],
                )
            }
            _ if trigger.processes_selected_text() => tr_with(
                "{name} runs as {template} in {apps} and on the selected text with its hotkey.",
                &[
                    ("name", name),
                    ("template", &template),
                    ("apps", &app_names(&trigger.app_bundle_identifiers)),
                ],
            ),
            _ if trigger.starts_dictation_by_shortcut()
                && trigger.app_bundle_identifiers.is_empty() =>
            {
                tr_with(
                    "{name} runs as {template} when you dictate with its hotkey.",
                    &[("name", name), ("template", &template)],
                )
            }
            _ if trigger.starts_dictation_by_shortcut() => tr_with(
                "{name} runs as {template} in {apps} and when you dictate with its hotkey.",
                &[
                    ("name", name),
                    ("template", &template),
                    ("apps", &app_names(&trigger.app_bundle_identifiers)),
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

    /// The prompt the draft sends for a test in the dictation language
    /// `language`, or why it sends none.
    fn test_prompt(&self, draft: &Workflow, language: Option<&str>) -> Result<String, String> {
        let format = wf::resolved_output_format(draft.output.format.as_deref(), None, false);
        let context = PromptContext {
            detected_language: None,
            configured_language: workflows::configured_language(draft, language),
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
        self.hotkey_group.set_visible(mode == AUTOMATIC);
        self.excluded_group.set_visible(mode == ALWAYS);
        let trigger = &draft.trigger;
        let note = match mode.as_str() {
            MANUAL => tr(
                "Available from the Workflow Palette. It never runs automatically after dictation.",
            ),
            ALWAYS => tr("Runs when no workflow for the app in front matches."),
            _ if !trigger.website_patterns.is_empty() => tr(
                "It runs only on its websites from macOS, also in the apps you select. Linux does not support websites yet, so it does not run here.",
            ),
            _ => String::new(),
        };
        self.trigger_note.set_label(&note);
        self.trigger_note.set_visible(!note.is_empty());
        self.temperature.set_visible(
            self.temperature_mode.is_visible() && self.temperature_mode.selected() == 2,
        );
        let auto_enter = self.chosen_auto_enter();
        let mut enter_help = auto_enter_help(auto_enter);
        if auto_enter == AutoEnter::DuringDictation
            && let Some(missing) = submit_key::missing_route(&app)
        {
            enter_help = format!("{enter_help} {missing}");
        }
        self.auto_enter.set_subtitle(&enter_help);
        self.show_hotkey(&app);
        self.review.set_label(&self.review_text(&draft));

        let sample = text_of(&self.sample);
        // A result belongs to the sample and the settings it was made with,
        // also those of the plugins and the managed settings, and to the
        // dictation language its prompt names.
        let generation = language_model::generation(&app);
        let language = dictation_language(&app);
        let current = self.tested.borrow().as_ref().is_some_and(|tested| {
            tested.holds_for(&sample, &draft, generation, language.as_deref())
        });
        if !current {
            self.tested.take();
            self.result.set_visible(false);
        }
        let words =
            wf::short_dictation_words(app.settings.borrow().integer(wf::SHORT_DICTATION_WORDS));
        let testing = self.tests.running();
        // The keyboard focus stays with the test's buttons when Run Test
        // or Cancel gives way to the other.
        let refocus = if testing {
            self.run.is_focus().then_some(&self.cancel_test)
        } else {
            self.cancel_test.is_focus().then_some(&self.run)
        };
        self.short_note
            .set_visible(!testing && wf::is_short_dictation(&sample, words));
        self.running.set_visible(testing);
        self.cancel_test.set_visible(testing);
        self.insert_example.set_visible(!testing);
        self.run
            .set_sensitive(!testing && !sample.trim().is_empty());
        if let Some(button) = refocus
            && !button.grab_focus()
        {
            // Run Test with an empty sample.
            self.sample.grab_focus();
        }
        let showing = self.show_prompt.is_active();
        self.show_prompt.set_label(&if showing {
            tr("Hide Prompt")
        } else {
            tr("Show Prompt")
        });
        self.prompt_box.set_visible(showing);
        if showing {
            self.prompt
                .set_label(&match self.test_prompt(&draft, language.as_deref()) {
                    Ok(prompt) | Err(prompt) => prompt,
                });
        }
    }

    /// Shows the keys of the workflow's hotkey, or why it has none, and what
    /// the button next to them does.
    fn show_hotkey(&self, app: &App) {
        let on = self.hotkey.is_active();
        self.hotkey_row.set_visible(on);
        self.hotkey_behavior
            .set_visible(on && self.template.uses_language_model());
        let selected_text =
            self.hotkey_behavior.is_visible() && self.hotkey_behavior.selected() == 1;
        self.hotkey.set_subtitle(&hotkey_help(selected_text));
        if !on {
            return;
        }
        let id = &self.original.id;
        // The desktop asks for the keys once the hotkey is saved.
        let saved = !self.is_new && self.original.trigger.has_shortcut();
        let hotkeys = app.hotkeys.borrow();
        let (row, button) = if !saved {
            let row = Row {
                keys: Vec::new(),
                missing: tr("Assigned in the desktop's dialog after saving"),
            };
            (row, None)
        } else if hotkeys.has_workflow(id) {
            let change = hotkeys.configurable().then(|| {
                (
                    tr("Change…"),
                    hotkeys.can_configure() && !app.configuring.get(),
                )
            });
            (hotkeys.workflow_row(id), change)
        } else {
            let connected = app.state.borrow().connection.is_some();
            let free = !app.rebind_would_cut_recording() || hotkeys.is_paused();
            let set_up = (tr("Set Up"), connected && !hotkeys.is_binding() && free);
            (hotkeys.workflow_row(id), Some(set_up))
        };
        show_keys(&self.hotkey_keys, &row);
        self.hotkey_button.set_visible(button.is_some());
        if let Some((label, sensitive)) = button {
            self.hotkey_button.set_label(&label);
            self.hotkey_button.set_sensitive(sensitive);
        }
    }

    /// Shows the result of a test made with `tested`, until that changes.
    fn show_result(&self, success: bool, text: &str, tested: Tested) {
        *self.tested.borrow_mut() = Some(tested);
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
        if self.tests.running() || sample.trim().is_empty() {
            return;
        }
        let generation = language_model::generation(&app);
        let language = dictation_language(&app);
        let draft = self.draft();
        let prompt = match self.test_prompt(&draft, language.as_deref()) {
            Ok(prompt) => prompt,
            Err(error) => {
                let tested = Tested {
                    sample,
                    draft,
                    generation,
                    language,
                };
                self.show_result(false, &error, tested);
                return;
            }
        };
        // The editor may have closed while this test waited to start.
        let Some(run) = self.tests.start() else {
            return;
        };
        self.tested.take();
        self.result.set_visible(false);
        self.refresh();
        let request = workflows::request(&draft, prompt, sample.trim());
        let wanted: language_model::Wanted = {
            let editor = Rc::downgrade(&self);
            Rc::new(move || {
                editor
                    .upgrade()
                    .is_some_and(|editor| editor.tests.wants(run))
            })
        };
        let answer = language_model::process(&app, request, wanted).await;
        // A test that was cancelled shows no result, also when another
        // one runs now.
        if !self.tests.finish(run) {
            return;
        }
        // The sample, the settings or the language may have changed
        // meanwhile: then the refresh hides the result. A request starts
        // over with new settings until its text goes out. Once it went
        // out, its answer is kept and shown, although it was made with the
        // settings in use when the sample went out. A failure, such as for
        // a plugin that a change turned off, holds for the settings the
        // test began with.
        let (success, text, generation) = match answer {
            Ok(text) => (
                true,
                draft.finished_result(&text),
                language_model::generation(&app),
            ),
            Err(error) => (false, error.why, generation),
        };
        let tested = Tested {
            sample,
            draft,
            generation,
            language,
        };
        self.show_result(success, &text, tested);
        self.refresh();
    }

    /// Stops waiting for the test that runs, as on macOS: a test that waits
    /// for its plugin sends no sample, and an answer that comes later is
    /// dropped. The result stays empty, and a new test can start.
    fn cancel_test(&self) {
        let Some(app) = self.app.upgrade() else {
            return;
        };
        if self.tests.cancel() {
            language_model::cancelled(&app);
            self.refresh();
        }
    }

    fn is_dirty(&self) -> bool {
        unsaved(self.is_new, self.unchanged.borrow().as_ref(), &self.draft())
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
            if !self.is_new && list.replace(draft.clone()) {
                return Ok(());
            }
            list.add(draft).map_err(|wf::SortOrderFull| {
                tr(
                    "The workflow cannot be added after the workflows from a newer version of TypeWhisper. Reorder the workflows in that version, then try again.",
                )
            })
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
        match workflows::confirm_delete(&app, &self.original.id, Some(&self.dialog)).await {
            Ok(true) => self.dialog.force_close(),
            Ok(false) => {}
            Err(error) => self.toast(&error),
        }
    }
}

/// The output formats the editor offers, `None` first, with the stored one
/// at the end when it is none of them, and the index of the stored one,
/// found without regard to case.
fn format_choices(stored: Option<&str>) -> (Vec<Option<String>>, usize) {
    let mut formats: Vec<Option<String>> = vec![None];
    formats.extend(
        wf::output_formats()
            .iter()
            .map(|(v, _)| Some((*v).to_owned())),
    );
    let stored = stored.map(str::trim).filter(|f| !f.is_empty());
    let position = |formats: &[Option<String>], stored: &str| {
        formats
            .iter()
            .position(|f| f.as_deref().is_some_and(|f| f.eq_ignore_ascii_case(stored)))
    };
    let Some(stored) = stored else {
        return (formats, 0);
    };
    let selected = match position(&formats, stored) {
        Some(index) => index,
        None => {
            formats.push(Some(stored.to_owned()));
            formats.len() - 1
        }
    };
    (formats, selected)
}

/// Whether Cancel asks before it drops the editor's `draft`: for a new
/// workflow, and for one that changed since the editor opened, `unchanged`.
fn unsaved(is_new: bool, unchanged: Option<&Workflow>, draft: &Workflow) -> bool {
    is_new || unchanged.is_none_or(|unchanged| unchanged != draft)
}

/// The apps the editor starts with for an Automatic trigger: those of the
/// workflow's trigger, unless it is Manual. As macOS turns the parts of a
/// Manual trigger off, a Dictation Only workflow that opens as Automatic
/// runs in no app the user did not select, and saving it unchanged asks for
/// one.
fn initial_apps(trigger: &Trigger) -> Vec<String> {
    if trigger.kind() == Some(TriggerKind::Manual) {
        Vec::new()
    } else {
        trigger.app_bundle_identifiers.clone()
    }
}

/// The apps the editor starts with as excluded from an Always trigger:
/// those of the workflow's trigger when it is Always. Only Always uses
/// exclusions, and as macOS opens other kinds with them off, what another
/// kind kept of them does not carry into Always.
fn initial_excluded(trigger: &Trigger) -> Vec<String> {
    if trigger.kind() == Some(TriggerKind::Global) {
        trigger.excluded_app_bundle_identifiers.clone()
    } else {
        Vec::new()
    }
}

/// The trigger an Always choice saves with the excluded `apps`, from the
/// workflow's trigger, `original`, as macOS writes it: only the exclusions,
/// without apps, websites or hotkeys, which Always does not use. An Always
/// trigger keeps the excluded websites, which the editor does not show, and
/// what its shortcut would do; another kind starts without exclusions.
fn always_trigger(original: &Trigger, apps: Vec<String>) -> Trigger {
    let mut trigger = Trigger::always(apps);
    if original.kind() == Some(TriggerKind::Global) {
        trigger
            .excluded_website_patterns
            .clone_from(&original.excluded_website_patterns);
        trigger
            .hotkey_behavior
            .clone_from(&original.hotkey_behavior);
    }
    trigger
}

/// The trigger a Manual choice saves, from the workflow's trigger,
/// `original`, as macOS writes it: nothing but the kind, as Manual uses no
/// apps, websites, exclusions or hotkeys. A Manual trigger keeps what its
/// shortcut would do.
fn manual_trigger(original: &Trigger) -> Trigger {
    let mut trigger = Trigger::manual();
    if original.kind() == Some(TriggerKind::Manual) {
        trigger
            .hotkey_behavior
            .clone_from(&original.hotkey_behavior);
    }
    trigger
}

/// The trigger an Automatic choice saves with the selected `apps`, from the
/// workflow's trigger, `original`, with its own hotkey turned on or off when
/// `hotkey` says. What the editor does not show, such as hotkeys from
/// macOS, stays, except from a Manual trigger, which starts afresh as macOS
/// writes it.
fn automatic_trigger(original: &Trigger, apps: Vec<String>, hotkey: Option<bool>) -> Trigger {
    let mut trigger = if original.kind() == Some(TriggerKind::Manual) {
        Trigger::apps(Vec::new())
    } else {
        original.clone()
    };
    if let Some(on) = hotkey {
        trigger.set_shortcut(on);
    }
    trigger.app_bundle_identifiers = apps;
    trigger.excluded_app_bundle_identifiers.clear();
    trigger.excluded_website_patterns.clear();
    // As macOS picks the kind of an automatic trigger.
    let kind = if !trigger.app_bundle_identifiers.is_empty() {
        TriggerKind::App
    } else if !trigger.website_patterns.is_empty() {
        TriggerKind::Website
    } else if !trigger.hotkeys.is_empty() || trigger.linux_shortcut {
        TriggerKind::Hotkey
    } else {
        TriggerKind::App
    };
    trigger.kind = kind.raw().to_owned();
    trigger
}

/// The temperature the rows show: the mode's position, and the value of a
/// custom one.
fn temperature_of(mode: u32, value: f64) -> TemperatureSetting {
    match mode {
        1 => TemperatureSetting::ProviderDefault,
        2 => TemperatureSetting::Custom(value),
        _ => TemperatureSetting::Inherit,
    }
}

/// Sets the temperature `chosen` in `behavior` when it is not the one the
/// editor `opened` with. Otherwise the stored fields stay, as macOS's
/// editor keeps them: a mode this version does not know, which shows as
/// the provider's setting, or a value outside the rows' range. Choosing
/// another temperature, also the provider's setting, writes it.
fn keep_or_set_temperature(
    behavior: &mut wf::Behavior,
    opened: TemperatureSetting,
    chosen: TemperatureSetting,
) {
    if chosen != opened {
        behavior.set_temperature(chosen);
    }
}

/// The translation processor a Translation workflow saves: its own, else
/// `llmPrompt` for a new one, as Linux translates with the language model.
/// One that has none keeps none, which macOS reads as `llmPrompt` too, so
/// that opening it changes nothing.
fn translation_processor(stored: Option<&serde_json::Value>, is_new: bool) -> Option<String> {
    stored
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned)
        .or_else(|| is_new.then(|| "llmPrompt".to_owned()))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::language_model::tests::of_plugin;
    use super::*;

    #[test]
    fn an_untouched_workflow_with_a_format_in_capitals_closes_without_asking() {
        let mut stored = Workflow::new(
            "A".to_owned(),
            "Export".to_owned(),
            Template::Json,
            Trigger::apps(vec!["org.gnome.TextEditor".to_owned()]),
            "2026-12-04T09:00:00.000Z",
        );
        stored.output.format = Some("JSON".to_owned());
        // The editor selects `json` for it.
        let (formats, selected) = format_choices(stored.output.format.as_deref());
        assert_eq!(formats[selected].as_deref(), Some("json"));
        assert!(!formats.iter().flatten().any(|f| f == "JSON"));
        let mut opened = stored.clone();
        opened.output.format = formats[selected].clone();
        assert_ne!(opened, stored);
        // Untouched, Cancel closes without asking.
        assert!(!unsaved(false, Some(&opened), &opened.clone()));
        // A new name or format asks.
        let mut renamed = opened.clone();
        renamed.name = "JSON Export".to_owned();
        assert!(unsaved(false, Some(&opened), &renamed));
        let mut markdown = opened.clone();
        markdown.output.format = Some("markdown".to_owned());
        assert!(unsaved(false, Some(&opened), &markdown));
        // A new workflow always asks.
        assert!(unsaved(true, Some(&opened), &opened.clone()));
        // A format the editor does not know is offered as it is.
        let (formats, selected) = format_choices(Some(" yaml "));
        assert_eq!(formats[selected].as_deref(), Some("yaml"));
        assert_eq!(format_choices(None).1, 0);
        assert_eq!(format_choices(Some("  ")).1, 0);
    }

    #[test]
    fn a_cancelled_test_shows_no_result() {
        let tests = TestRuns::default();
        assert!(!tests.running());
        let first = tests.start().expect("a test starts");
        assert!(tests.running());
        assert!(tests.wants(first));
        // Cancel, or closing the editor: the test is no longer wanted, so
        // its gate closes and its answer does not show.
        assert!(tests.cancel());
        assert!(!tests.running());
        assert!(!tests.wants(first));
        assert!(!tests.cancel());
        assert!(!tests.finish(first));
        // A new test starts right away. The first one's answer, which
        // comes later, neither shows nor ends it.
        let first = tests.start().expect("a test starts");
        assert!(tests.cancel());
        let second = tests.start().expect("a test starts");
        assert_ne!(first, second);
        assert!(!tests.finish(first));
        assert!(tests.running());
        assert!(tests.wants(second));
        // The new test's answer shows, once.
        assert!(tests.finish(second));
        assert!(!tests.running());
        assert!(!tests.finish(second));
        // Closing the editor ends the test that runs, and no test starts
        // after, also one whose click was queued before the editor closed.
        let third = tests.start().expect("a test starts");
        tests.close();
        assert!(!tests.running());
        assert!(!tests.wants(third));
        assert!(!tests.finish(third));
        assert_eq!(tests.start(), None);
        assert!(!tests.running());
    }

    #[test]
    fn a_test_result_goes_once_the_dictation_language_changes() {
        let draft = Workflow::new(
            "A".to_owned(),
            "Cleaned Text".to_owned(),
            Template::CleanedText,
            Trigger::apps(Vec::new()),
            "2026-12-04T09:00:00.000Z",
        );
        let tested = Tested {
            sample: "Hello".to_owned(),
            draft: draft.clone(),
            generation: 3,
            language: Some("de".to_owned()),
        };
        assert!(tested.holds_for("Hello", &draft, 3, Some("de")));
        // Another language from the status menu: the prompt names it.
        assert!(!tested.holds_for("Hello", &draft, 3, Some("fr")));
        assert!(!tested.holds_for("Hello", &draft, 3, None));
        assert!(!tested.holds_for("Hello!", &draft, 3, Some("de")));
        assert!(!tested.holds_for("Hello", &draft, 4, Some("de")));
    }

    #[test]
    fn a_test_names_english_for_a_dictation_that_translates() {
        let german = || Some("de".to_owned());
        assert_eq!(tested_language(false, german()).as_deref(), Some("de"));
        assert_eq!(tested_language(false, None), None);
        // As a dictation tells the workflow, whatever language was chosen.
        assert_eq!(tested_language(true, german()).as_deref(), Some("en"));
        assert_eq!(tested_language(true, None).as_deref(), Some("en"));
    }

    #[test]
    fn a_temperature_the_user_leaves_alone_stays_as_stored() {
        let stored = |mode: &str, value: Option<f64>| wf::Behavior {
            temperature_mode_raw: Some(mode.to_owned()),
            temperature_value: value,
            ..wf::Behavior::default()
        };
        // From a newer version: the rows show the provider's setting.
        let newer = stored("adaptive", Some(0.7));
        assert_eq!(newer.temperature(), TemperatureSetting::Inherit);
        let mut saved = newer.clone();
        keep_or_set_temperature(&mut saved, newer.temperature(), temperature_of(0, 0.3));
        assert_eq!(saved, newer);
        // Above the rows' range: shown as 2, saved as stored.
        let high = stored("custom", Some(3.5));
        let opened = temperature_of(2, 2.0);
        assert_eq!(high.temperature(), opened);
        let mut saved = high.clone();
        keep_or_set_temperature(&mut saved, opened, temperature_of(2, 2.0));
        assert_eq!(saved, high);
        // The user picks the provider's setting: both fields go.
        let mut saved = high.clone();
        keep_or_set_temperature(&mut saved, opened, temperature_of(0, 2.0));
        assert_eq!(saved.temperature_mode_raw, None);
        assert_eq!(saved.temperature_value, None);
        // Or another value.
        let mut saved = newer.clone();
        keep_or_set_temperature(&mut saved, newer.temperature(), temperature_of(2, 0.5));
        assert_eq!(saved.temperature(), TemperatureSetting::Custom(0.5));
    }

    #[test]
    fn a_manual_trigger_brings_no_apps_into_automatic() {
        // Imported: Dictation Only, Manual, with an app and a website.
        let mut manual = Trigger::manual();
        manual.app_bundle_identifiers = vec!["org.gnome.TextEditor".to_owned()];
        manual.website_patterns = vec!["example.com".to_owned()];
        let apps = initial_apps(&manual);
        assert!(apps.is_empty());
        // Opened as Automatic and saved unchanged: no app or website to run
        // in, which the editor refuses until the user selects an app.
        let saved = automatic_trigger(&manual, apps, None);
        assert_eq!(saved.kind(), Some(TriggerKind::App));
        assert!(saved.app_bundle_identifiers.is_empty() && saved.website_patterns.is_empty());
        // The user selects an app.
        let chosen = automatic_trigger(&manual, vec!["org.gnome.Ptyxis".to_owned()], None);
        assert_eq!(chosen.app_bundle_identifiers, ["org.gnome.Ptyxis"]);
        // An App trigger keeps its apps and what the editor does not show.
        let mut app = Trigger::apps(vec!["org.gnome.TextEditor".to_owned()]);
        app.website_patterns = vec!["example.com".to_owned()];
        assert_eq!(initial_apps(&app), ["org.gnome.TextEditor"]);
        let kept = automatic_trigger(&app, Vec::new(), None);
        assert_eq!(kept.kind(), Some(TriggerKind::Website));
        assert_eq!(kept.website_patterns, ["example.com"]);
    }

    #[test]
    fn only_an_always_trigger_brings_its_exclusions_into_always() {
        // An App trigger with exclusions left over, such as from a file
        // edited by hand: they do not show up when the user picks Always,
        // and saving does not keep them.
        let mut app = Trigger::apps(vec!["org.gnome.TextEditor".to_owned()]);
        app.excluded_app_bundle_identifiers = vec!["org.gnome.Ptyxis".to_owned()];
        app.excluded_website_patterns = vec!["example.com".to_owned()];
        let excluded = initial_excluded(&app);
        assert!(excluded.is_empty());
        let always = always_trigger(&app, excluded);
        assert_eq!(always.kind(), Some(TriggerKind::Global));
        assert!(always.excluded_app_bundle_identifiers.is_empty());
        assert!(always.excluded_website_patterns.is_empty());
        assert!(always.app_bundle_identifiers.is_empty());
        // Manual too.
        let mut manual = Trigger::manual();
        manual.excluded_app_bundle_identifiers = vec!["org.gnome.Ptyxis".to_owned()];
        assert!(initial_excluded(&manual).is_empty());
        // The user excludes an app after picking Always.
        let chosen = always_trigger(&manual, vec!["org.gnome.Console".to_owned()]);
        assert_eq!(
            chosen.excluded_app_bundle_identifiers,
            ["org.gnome.Console"]
        );
        // An Always trigger keeps its exclusions and the websites the
        // editor does not show.
        let mut global = Trigger::always(vec!["org.gnome.Ptyxis".to_owned()]);
        global.excluded_website_patterns = vec!["example.com".to_owned()];
        assert_eq!(initial_excluded(&global), ["org.gnome.Ptyxis"]);
        let kept = always_trigger(&global, initial_excluded(&global));
        assert_eq!(kept, global);
    }

    #[test]
    fn manual_and_always_keep_no_fields_they_do_not_use() {
        // Left over from another kind, such as in a file from macOS.
        let leftovers = |mut trigger: Trigger| {
            trigger.app_bundle_identifiers = vec!["org.gnome.TextEditor".to_owned()];
            trigger.website_patterns = vec!["example.com".to_owned()];
            trigger.hotkeys = vec![json!({"keyCode": 3, "modifierFlags": 1048576})];
            trigger.linux_shortcut = true;
            trigger.set_processes_selected_text(true);
            trigger
        };
        let manual = leftovers(Trigger::manual());
        let mut expected = Trigger::manual();
        expected.set_processes_selected_text(true);
        assert_eq!(manual_trigger(&manual), expected);
        // From another kind, as macOS writes it.
        assert_eq!(
            manual_trigger(&leftovers(Trigger::apps(Vec::new()))),
            Trigger::manual()
        );

        let mut global = leftovers(Trigger::always(vec!["org.gnome.Ptyxis".to_owned()]));
        global.excluded_website_patterns = vec!["mail.example.com".to_owned()];
        let saved = always_trigger(&global, vec!["org.gnome.Console".to_owned()]);
        let mut expected = Trigger::always(vec!["org.gnome.Console".to_owned()]);
        expected.excluded_website_patterns = vec!["mail.example.com".to_owned()];
        expected.set_processes_selected_text(true);
        assert_eq!(saved, expected);
        assert!(!saved.has_shortcut());
    }

    #[test]
    fn a_translation_keeps_its_processor_or_its_lack_of_one() {
        let apple = json!("appleTranslate");
        assert_eq!(
            translation_processor(Some(&apple), false).as_deref(),
            Some("appleTranslate")
        );
        assert_eq!(translation_processor(None, false), None);
        assert_eq!(
            translation_processor(None, true).as_deref(),
            Some("llmPrompt")
        );
    }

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
        set_language_model(&mut draft, true, original.0, claude, model, effort);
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
        // The default language model chosen instead of the workflow's own.
        let mut workflow = from_windows();
        set_language_model(
            &mut workflow,
            true,
            Some("com.typewhisper.claude"),
            None,
            Some("claude-opus-4-8".into()),
            Some("high".into()),
        );
        assert_eq!(workflow.language_model(), (None, None, None));
        // A workflow that had no provider keeps what the file says, as
        // macOS does.
        let mut workflow = from_windows();
        set_language_model(
            &mut workflow,
            true,
            None,
            None,
            Some("claude-opus-4-8".into()),
            Some("high".into()),
        );
        assert_eq!(
            workflow.language_model(),
            (None, Some("claude-opus-4-8"), Some("high"))
        );
        let mut workflow = from_windows();
        set_language_model(
            &mut workflow,
            false,
            Some("com.typewhisper.claude"),
            Some("Groq".into()),
            Some("llama".into()),
            None,
        );
        assert_eq!(workflow.language_model(), (None, None, None));
    }
}
