//! Workflows, as on macOS: kept in `workflows.json` in the format of the
//! macOS backup, listed and edited on Workflows, and run after a dictation
//! as the macOS pipeline's language model step (300), with the dictionary
//! pass before it (250), between the rules (`postprocessing::apply_rules`)
//! and the snippets (`postprocessing::apply_vocabulary`).

use std::path::PathBuf;
use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;
use tw_platform::i18n::{n_, tr, tr_with};
use tw_platform::settings::{self, Settings};
use tw_plugin_protocol::Temperature;
use tw_workflows::{
    self as wf, ModelChoice, PromptContext, TemperatureSetting, Template, TriggerKind, Workflow,
    Workflows,
};

use super::language_model::{self, Provider};
use super::{App, submit_key, support, workflow_editor, workflow_hotkeys};
use crate::diagnostics::error_log::Category;
use crate::dictionary::{self, Storage};
use crate::hotkeys::Hotkeys;
use crate::pages::workflows::{Request, RowView};
use crate::terminals;

/// Where a dictation goes, as it was when its recording began.
#[derive(Clone, Debug, Default)]
pub(super) struct Destination {
    /// The desktop file ID of the app in front, when the desktop reports it.
    pub app_id: Option<String>,
    pub terminal: bool,
    /// The ID of the workflow the local API or the workflow's own hotkey
    /// chose for the dictation, which runs in place of the one for the app,
    /// as on macOS.
    pub workflow: Option<String>,
}

impl Destination {
    /// The app in front, and `workflow` for the dictation.
    pub(super) fn now(app: &App, workflow: Option<String>) -> Self {
        let focused = app.focused_window();
        Self {
            app_id: Some(focused.app_id).filter(|id| !id.is_empty()),
            terminal: app.focused_app_is_terminal(),
            workflow,
        }
    }
}

/// The workflow with the ID `id`, which the local API compares as macOS and
/// Windows compare UUIDs, without regard to case.
pub(super) fn find<'a>(workflows: &'a Workflows, id: &str) -> Option<&'a Workflow> {
    workflows
        .all()
        .iter()
        .find(|w| w.id.eq_ignore_ascii_case(id))
}

/// The workflow for a dictation into `destination`: the one the local API
/// or a workflow's hotkey chose while it is enabled, as macOS forces it
/// whatever its trigger, else the one [`Workflows::matching`] finds for the
/// app.
pub(super) fn for_dictation<'a>(
    workflows: &'a Workflows,
    destination: &Destination,
) -> Option<&'a Workflow> {
    destination
        .workflow
        .as_deref()
        .and_then(|id| find(workflows, id))
        .filter(|w| w.is_enabled)
        .or_else(|| {
            workflows
                .matching(destination.app_id.as_deref())
                .map(|found| found.workflow)
        })
}

/// Whether a workflow processes text without a dictation, which the local
/// API offers to run: it has a prompt, as macOS's `processesTextHeadlessly`.
/// Linux translates with the language model also where macOS would use
/// Apple Translate, so such a workflow runs here too.
pub(super) fn processes_text(workflow: &Workflow) -> bool {
    workflow.system_prompt(&PromptContext::default()).is_some()
}

/// What the workflow step made of a dictation.
pub(super) struct Processed {
    pub text: String,
    /// The language model failed, so the text is the dictation without it.
    pub failed: bool,
    /// The IDs of the dictionary corrections that changed the text before
    /// the language model, which count once the dictation is done.
    pub previewed: Vec<String>,
    /// The language model wrote code, which goes into the field as it is:
    /// app-aware formatting would change the case of its first word or
    /// drop a final period to fit the text around the cursor.
    pub as_written: bool,
}

/// The saved workflows in `dir`, the app's data folder or why there is
/// none, and their file. A damaged file is moved aside to
/// `workflows.json.damaged`, or `-2` and so on, so that an earlier copy
/// stays. A file that cannot be read or moved aside is never written over:
/// saving fails until the app reads it at the next start.
fn open(dir: Result<PathBuf, String>) -> (Storage, Workflows) {
    let (storage, workflows) = Storage::open::<Workflows>(dir, wf::FILE);
    if let Some(error) = storage.load_error() {
        eprintln!(
            "typewhisper: {} could not be read: {:?}",
            error.path.display(),
            error.problem
        );
    }
    (storage, workflows.unwrap_or_default())
}

/// Why the workflows could not be saved, in the app's language.
fn not_saved(error: &str) -> String {
    tr_with(
        "The workflows could not be saved: {error}",
        &[("error", error)],
    )
}

/// Changes the workflows with `edit` and saves them. A change that cannot
/// be made or saved is taken back, and the error says why. The hotkeys
/// follow a change of the workflows' own, and Enter follows a change of the
/// recording dictation's workflow.
fn try_change(
    app: &Rc<App>,
    edit: impl FnOnce(&mut Workflows) -> Result<(), String>,
) -> Result<(), String> {
    let changed = {
        let file = app.workflows_file.borrow();
        app.workflows.borrow_mut().change(edit, |workflows| {
            file.write(&workflows.to_json())
                .map_err(|error| not_saved(&error.to_string()))
        })
    };
    if changed.is_ok() {
        workflow_hotkeys::sync(app);
        submit_key::refresh(app);
    }
    changed
}

/// Changes the workflows with `edit`, saves and shows them. A change that
/// cannot be made or saved is taken back, and the error says why.
pub(super) fn change(
    app: &Rc<App>,
    edit: impl FnOnce(&mut Workflows) -> Result<(), String>,
) -> Result<(), String> {
    let result = try_change(app, edit);
    refresh(app);
    result
}

/// An ID as macOS gives workflows.
pub(super) fn new_id() -> String {
    glib::uuid_string_random().to_uppercase()
}

/// The time in the ISO 8601 form the macOS app writes.
pub(super) fn now() -> String {
    let Ok(now) = glib::DateTime::now_utc() else {
        return String::new();
    };
    let seconds = now.format("%Y-%m-%dT%H:%M:%S").unwrap_or_default();
    format!("{seconds}.{:03}Z", now.microsecond() / 1000)
}

/// The template names and descriptions of the macOS app.
pub(super) fn template_name(template: Template) -> String {
    tr(match template {
        Template::CleanedText => n_("Cleaned Text"),
        Template::Translation => n_("Translation"),
        Template::EmailReply => n_("Email Reply"),
        Template::MeetingNotes => n_("Meeting Notes"),
        Template::Checklist => n_("Checklist"),
        Template::Json => return "JSON".to_owned(),
        Template::Summary => n_("Summary"),
        Template::Dictation => n_("Dictation Only"),
        Template::Custom => n_("Custom Workflow"),
    })
}

pub(super) fn template_description(template: Template) -> String {
    tr(match template {
        Template::CleanedText => n_("Clean up dictated text for readability and punctuation."),
        Template::Translation => n_("Translate dictated text into the target language."),
        Template::EmailReply => n_("Turn dictated notes into a reply email."),
        Template::MeetingNotes => n_("Structure dictated notes into a meeting summary."),
        Template::Checklist => n_("Extract action items into a checklist."),
        Template::Json => n_("Extract structured data as JSON."),
        Template::Summary => n_("Condense dictated text into a concise summary."),
        Template::Dictation => n_("Transcribe and insert without a language model."),
        Template::Custom => n_("Start with a flexible workflow draft."),
    })
}

pub(super) fn template_icon(template: Template) -> &'static str {
    match template {
        Template::CleanedText => "document-edit-symbolic",
        Template::Translation => "preferences-desktop-locale-symbolic",
        Template::EmailReply => "mail-reply-sender-symbolic",
        Template::MeetingNotes => "x-office-document-symbolic",
        Template::Checklist => "object-select-symbolic",
        Template::Json => "text-x-generic-symbolic",
        Template::Summary => "format-justify-left-symbolic",
        Template::Dictation => "audio-input-microphone-symbolic",
        Template::Custom => "applications-engineering-symbolic",
    }
}

/// The names of installed apps, else their IDs, joined for a sentence.
pub(super) fn app_names(app_ids: &[String]) -> String {
    let names: Vec<String> = app_ids
        .iter()
        .map(|id| terminals::describe(id).0.unwrap_or_else(|| id.clone()))
        .collect();
    names.join(", ")
}

/// When a workflow runs, for its row.
/// What the list says of a workflow's own hotkey, if it has one.
fn hotkey_summary(hotkeys: &Hotkeys, workflow: &Workflow) -> Option<String> {
    let trigger = &workflow.trigger;
    if !trigger.has_shortcut() {
        return None;
    }
    let keys = hotkeys.workflow_keys(&workflow.id);
    let selected_text = trigger.processes_selected_text();
    Some(match (keys.is_empty(), selected_text) {
        (true, false) => tr("Hotkey without a key yet"),
        (true, true) => tr("Hotkey for selected text, without a key yet"),
        // {keys} is a key combination such as Ctrl+Alt+M.
        (false, false) => tr_with("Hotkey {keys}", &[("keys", &keys.join(" / "))]),
        (false, true) => tr_with(
            "Hotkey {keys} for selected text",
            &[("keys", &keys.join(" / "))],
        ),
    })
}

fn trigger_summary(hotkeys: &Hotkeys, workflow: &Workflow) -> String {
    let trigger = &workflow.trigger;
    match trigger.kind() {
        Some(TriggerKind::Global) if trigger.excluded_app_bundle_identifiers.is_empty() => {
            tr("Always")
        }
        Some(TriggerKind::Global) => tr_with(
            "Always, except in {apps}",
            &[("apps", &app_names(&trigger.excluded_app_bundle_identifiers))],
        ),
        Some(TriggerKind::Manual) => tr("Manual"),
        Some(TriggerKind::App) if !trigger.website_patterns.is_empty() => {
            tr("Websites, not supported on Linux yet")
        }
        Some(TriggerKind::Website) => tr("Websites, not supported on Linux yet"),
        // As macOS joins the parts of an automatic trigger.
        Some(TriggerKind::App | TriggerKind::Hotkey) => {
            let apps = &trigger.app_bundle_identifiers;
            let apps = (!apps.is_empty()).then(|| app_names(apps));
            match (apps, hotkey_summary(hotkeys, workflow)) {
                (Some(apps), Some(hotkey)) => format!("{apps} + {hotkey}"),
                (Some(apps), None) => apps,
                (None, Some(hotkey)) => hotkey,
                (None, None) => tr("No apps selected yet"),
            }
        }
        None => trigger.kind.clone(),
    }
}

/// A workflow's template and when it runs, for its row on Workflows and in
/// the workflow palette.
pub(super) fn subtitle(hotkeys: &Hotkeys, workflow: &Workflow) -> String {
    format!(
        "{} · {}",
        template_name(workflow.template()),
        trigger_summary(hotkeys, workflow)
    )
}

/// Shows the workflows on Workflows.
pub(super) fn refresh(app: &App) {
    let workflows = app.workflows.borrow();
    let hotkeys = app.hotkeys.borrow();
    let all = workflows.all();
    let rows: Vec<RowView> = all
        .iter()
        .enumerate()
        .map(|(index, workflow)| RowView {
            id: workflow.id.clone(),
            name: workflow.name.clone(),
            subtitle: subtitle(&hotkeys, workflow),
            icon: template_icon(workflow.template()),
            enabled: workflow.is_enabled,
            first: index == 0,
            last: index + 1 == all.len(),
        })
        .collect();
    drop(hotkeys);
    app.ui.workflows.show(&rows);
}

pub(super) fn start(app: &Rc<App>) {
    let (file, workflows) = open(dictionary::data_dir());
    *app.workflows_file.borrow_mut() = file;
    *app.workflows.borrow_mut() = workflows;
    workflow_hotkeys::start(app);
    refresh(app);
    let weak = Rc::downgrade(app);
    app.ui.workflows.connect(move |request| {
        if let Some(app) = weak.upgrade() {
            handle(&app, request);
        }
    });
    let page = &app.ui.workflows;
    page.default_provider.connect_selected_notify(glib::clone!(
        #[weak]
        app,
        move |_| choose_default(&app, false)
    ));
    page.default_model.connect_selected_notify(glib::clone!(
        #[weak]
        app,
        move |_| choose_default(&app, true)
    ));
    show_default_model(app);

    let short = &app.ui.advanced.short_dictation;
    short.set_value(f64::from(short_dictation_words(app)));
    short.connect_value_notify(glib::clone!(
        #[weak]
        app,
        move |row| {
            let words = row.value().round() as i64;
            let saved = app
                .settings
                .borrow_mut()
                .set_integer(wf::SHORT_DICTATION_WORDS, words);
            if let Err(error) = saved {
                app.notice(&tr_with(
                    "The setting could not be saved: {error}",
                    &[("error", &error.to_string())],
                ));
            }
        }
    ));
}

/// Workflows or the editor opened: the language models are asked for again,
/// as a plugin may have fetched its models since it last answered.
pub(super) fn shown(app: &Rc<App>) {
    language_model::refresh(app);
}

/// The language models changed, or are being asked for again.
pub(super) fn providers_changed(app: &Rc<App>) {
    apply_recommendation(app);
    show_default_model(app);
    workflow_editor::providers_changed(app);
    // Managed Settings says why an enforced language model cannot be used.
    super::managed::language_models_changed(app);
    // Workflows shows them, and Managed Settings may say why the enforced
    // one cannot be used, so either asks the plugins again at once.
    if language_model::known_providers(app).is_none()
        && (app.ui.window.showing(crate::window::WORKFLOWS)
            || super::managed::needs_language_models(app))
    {
        shown(app);
    }
}

fn handle(app: &Rc<App>, request: Request) {
    match request {
        Request::New => workflow_editor::choose_template(app),
        Request::Edit(id) => {
            let workflow = app.workflows.borrow().get(&id).cloned();
            if let Some(workflow) = workflow {
                workflow_editor::open(app, workflow, false);
            }
        }
        Request::Enable(id, enabled) => {
            let unchanged = app
                .workflows
                .borrow()
                .get(&id)
                .is_none_or(|w| w.is_enabled == enabled);
            if unchanged {
                return;
            }
            // The switch shows the change already. One that could not be
            // saved is taken back, and the list shows it again once the
            // switch is done.
            if let Err(error) = try_change(app, |list| {
                list.set_enabled(&id, enabled, &now());
                Ok(())
            }) {
                app.notice(&error);
                glib::idle_add_local_once(glib::clone!(
                    #[weak]
                    app,
                    move || refresh(&app)
                ));
            }
        }
        Request::Move(id, offset) => {
            if let Err(error) = change(app, |list| {
                list.move_by(&id, offset, &now());
                Ok(())
            }) {
                app.notice(&error);
            }
        }
        Request::Delete(id) => {
            let app = Rc::clone(app);
            glib::spawn_future_local(async move {
                if let Err(error) = confirm_delete(&app, &id, None).await {
                    app.notice(&error);
                }
            });
        }
    }
}

/// Asks before a workflow is deleted, over `parent` or the window. Returns
/// whether it was, or why it could not be saved without it; it stays then.
pub(super) async fn confirm_delete(
    app: &Rc<App>,
    id: &str,
    parent: Option<&adw::Dialog>,
) -> Result<bool, String> {
    let Some(name) = app.workflows.borrow().get(id).map(|w| w.name.clone()) else {
        return Ok(false);
    };
    let alert = adw::AlertDialog::new(
        Some(&tr("Delete Workflow?")),
        Some(&tr_with(
            "“{name}” is removed from the workflows.",
            &[("name", &name)],
        )),
    );
    alert.add_responses(&[("cancel", &tr("Cancel")), ("delete", &tr("Delete"))]);
    alert.set_response_appearance("delete", adw::ResponseAppearance::Destructive);
    alert.set_default_response(Some("cancel"));
    alert.set_close_response("cancel");
    let answer = match parent {
        Some(dialog) => alert.choose_future(Some(dialog)).await,
        None => alert.choose_future(Some(&app.ui.window.window)).await,
    };
    if answer != "delete" {
        return Ok(false);
    }
    change(app, |list| {
        list.remove(id);
        Ok(())
    })
    .map(|()| true)
}

/// The language model that workflows use when they choose none; `None` for
/// Automatic.
pub(super) fn default_model(app: &App) -> Option<ModelChoice> {
    let settings = app.settings.borrow();
    wf::default_model(
        settings.value(wf::DEFAULT_MODELS),
        settings.value(wf::DEFAULT_MODEL_AUTOMATIC),
    )
}

/// The providers as the default model rows list them: the known ones, and a
/// chosen one that is gone, so the choice stays.
fn listed_providers(app: &App) -> Vec<(String, String)> {
    let known = language_model::known_providers(app).unwrap_or_default();
    let default = default_model(app);
    let saved: Vec<&str> = default.iter().map(|d| d.provider_id.as_str()).collect();
    language_model::choices(&known, &saved)
}

/// The default entry that picking the provider `id` in the rows keeps:
/// `previous` when `id` names its provider, under either of its IDs, so
/// that an entry saved by the plugin's ID, as Windows saves it, keeps that
/// ID, its model and its effort.
fn kept_by_choice<'a>(
    known: &[Provider],
    previous: Option<&'a ModelChoice>,
    id: &str,
) -> Option<&'a ModelChoice> {
    previous.filter(|p| language_model::same(known, &p.provider_id, id))
}

fn provider(app: &App, id: &str) -> Option<Provider> {
    language_model::find(&language_model::known_providers(app)?, id).cloned()
}

/// The models of a provider as the rows list them, with a chosen one that it
/// does not list.
pub(super) fn listed_models(
    provider: Option<&Provider>,
    chosen: Option<&str>,
) -> Vec<(String, String)> {
    let mut listed: Vec<(String, String)> = provider
        .map(|p| {
            p.info
                .models
                .iter()
                .map(|m| (m.id.clone(), m.name.clone()))
                .collect()
        })
        .unwrap_or_default();
    if let Some(chosen) = chosen
        && !listed.iter().any(|(id, _)| id == chosen)
    {
        listed.push((chosen.to_owned(), chosen.to_owned()));
    }
    listed
}

fn show_default_model(app: &App) {
    let known = language_model::known_providers(app);
    let default = default_model(app);
    let providers = listed_providers(app);
    let chosen = default.as_ref().and_then(|d| {
        providers
            .iter()
            .position(|(id, _)| *id == d.provider_id)
            .map(|i| i as u32 + 1)
    });
    let current = default.as_ref().and_then(|d| provider(app, &d.provider_id));
    let models = listed_models(
        current.as_ref(),
        default.as_ref().and_then(|d| d.model_id.as_deref()),
    );
    let model = default
        .as_ref()
        .and_then(|d| d.model_id.as_deref())
        .and_then(|m| models.iter().position(|(id, _)| id == m))
        .map_or(0, |i| i as u32 + 1);
    // As on macOS, the providers the managed settings refuse are not
    // listed; the page says why.
    let refused = language_model::managed_refusal(app).map(|refusal| refusal.text());
    let description = match (&known, refused) {
        (None, _) => tr("Looking for language models…"),
        (Some(list), Some(refused)) if list.is_empty() => refused,
        (Some(list), None) if list.is_empty() => tr(
            "No language models found. Install a plugin with language models, such as Claude or Groq, from Discover Plugins, or add a server profile with a language model on the OpenAI Compatible page.",
        ),
        (Some(_), refused) => {
            let description = tr(
                "Workflows that choose no language model use this one. Automatic uses the first one that is set up.",
            );
            match refused {
                Some(refused) => format!("{description} {refused}"),
                None => description,
            }
        }
    };
    // As on macOS, an enforced language model locks the rows, which keep
    // the user's choice for when it is gone, and they say why it cannot be
    // used.
    let managed = language_model::locked(app).then(|| match language_model::enforced(app) {
        Some(Err(refusal)) => refusal.text(),
        _ => crate::managed::managed_text(),
    });
    let names: Vec<String> = providers.into_iter().map(|(_, name)| name).collect();
    let model_names: Vec<String> = models.into_iter().map(|(_, name)| name).collect();
    app.filling_pickers.set(true);
    app.ui.workflows.show_models(
        &names,
        chosen.unwrap_or(0),
        &model_names,
        model,
        &description,
        managed.as_deref(),
    );
    app.filling_pickers.set(false);
}

/// The language models were listed, also for a request that then picks
/// one: the recommended language model may become the default one now, as
/// macOS applies it once the plugins are loaded, so that the request
/// already uses it. The rows show it when it did.
pub(super) fn providers_listed(app: &App) {
    if apply_recommendation(app) {
        show_default_model(app);
    }
}

/// Saves the recommended language model as the default one, once, as on
/// macOS: see [`recommendation_values`]. True when it did.
fn apply_recommendation(app: &App) -> bool {
    if !recommendation_pending(&app.settings.borrow()) {
        return false;
    }
    let recommended = language_model::recommended(app);
    let Some(values) =
        recommendation_values(&app.settings.borrow(), recommended, new_id(), |default| {
            language_model::picked_by_default(app, default)
        })
    else {
        return false;
    };
    save_recommendation(&mut app.settings.borrow_mut(), values)
}

/// Saves `values`, which make the recommended language model the default
/// one. If the file cannot be written, the settings keep what they had,
/// also in memory: the recommendation is neither used until the app quits
/// nor marked applied, so a later list of the language models tries again.
/// True when it was saved.
fn save_recommendation(settings: &mut Settings, values: Vec<(&str, serde_json::Value)>) -> bool {
    match settings.set_values_if_saved(values) {
        Ok(()) => true,
        Err(error) => {
            eprintln!("typewhisper: the recommended language model could not be saved: {error}");
            false
        }
    }
}

/// Whether the recommended language model may still become the default
/// one: it never did, and the user kept the app's own default, see
/// [`wf::keeps_built_in_default`].
fn recommendation_pending(settings: &Settings) -> bool {
    !settings.bool(settings::MANAGED_LLM_RECOMMENDATION_APPLIED, false)
        && wf::keeps_built_in_default(
            settings.value(wf::DEFAULT_MODELS),
            settings.value(wf::DEFAULT_MODEL_AUTOMATIC),
        )
}

/// The settings that make the recommended language model, `recommended` as
/// it resolves among the providers listed, the default one with the entry
/// ID `id`, as on macOS: once, for a user who kept the app's own default,
/// and once its provider is set up, as one that is not would fail every
/// request. The user can change it then. The default names its provider
/// only by the provider's ID, which another plugin's provider may have
/// too, so it is saved only when a request would use the recommended
/// provider and model with it: `picks` tells which provider, of which
/// plugin, and model a request would use with a default language model.
/// `None` when it does not apply now; a later list of the language models
/// tries again.
fn recommendation_values(
    settings: &Settings,
    recommended: Option<Result<(Provider, String), crate::managed::Refusal>>,
    id: String,
    picks: impl Fn(&ModelChoice) -> Option<(Provider, Option<String>)>,
) -> Option<Vec<(&'static str, serde_json::Value)>> {
    if !recommendation_pending(settings) {
        return None;
    }
    let (provider, model) = recommended?.ok()?;
    if !provider.info.ready {
        return None;
    }
    let choice = ModelChoice {
        id,
        provider_id: provider.info.id.clone(),
        model_id: Some(model),
        effort_id: None,
    };
    let (picked, picked_model) = picks(&choice)?;
    if picked.plugin_id != provider.plugin_id
        || picked.info.id != provider.info.id
        || picked_model != choice.model_id
    {
        return None;
    }
    Some(vec![
        (
            wf::DEFAULT_MODELS,
            wf::with_default_model(settings.value(wf::DEFAULT_MODELS), choice),
        ),
        (wf::DEFAULT_MODEL_AUTOMATIC, serde_json::Value::Null),
        (
            settings::MANAGED_LLM_RECOMMENDATION_APPLIED,
            serde_json::Value::Bool(true),
        ),
    ])
}

/// Saves the default model the rows show. `model` when only its model changed.
fn choose_default(app: &Rc<App>, model: bool) {
    if app.filling_pickers.get() {
        return;
    }
    let page = &app.ui.workflows;
    let providers = listed_providers(app);
    // The entry a choice replaces, also while Automatic is chosen: picking
    // its provider again keeps its model and effort.
    let previous = wf::default_models(app.settings.borrow().value(wf::DEFAULT_MODELS))
        .into_iter()
        .next();
    let known = language_model::known_providers(app).unwrap_or_default();
    let choice = (page.default_provider.selected() as usize)
        .checked_sub(1)
        .and_then(|i| providers.get(i))
        .map(|(id, _)| {
            let kept = kept_by_choice(&known, previous.as_ref(), id);
            let same = kept.is_some();
            let current = provider(app, id);
            let models = listed_models(current.as_ref(), kept.and_then(|p| p.model_id.as_deref()));
            let model_id = if model && same {
                (page.default_model.selected() as usize)
                    .checked_sub(1)
                    .and_then(|i| models.get(i))
                    .map(|(id, _)| id.clone())
            } else {
                kept.and_then(|p| p.model_id.clone())
            };
            ModelChoice {
                id: new_id(),
                provider_id: kept.map_or_else(|| id.clone(), |p| p.provider_id.clone()),
                model_id,
                effort_id: kept.and_then(|p| p.effort_id.clone()),
            }
        });
    // Automatic keeps the macOS entries, so that the next one does not
    // become the default.
    let values = match choice {
        Some(choice) => {
            let list = {
                let settings = app.settings.borrow();
                wf::with_default_model(settings.value(wf::DEFAULT_MODELS), choice)
            };
            vec![
                (wf::DEFAULT_MODELS, list),
                (wf::DEFAULT_MODEL_AUTOMATIC, serde_json::Value::Null),
            ]
        }
        None => vec![(wf::DEFAULT_MODEL_AUTOMATIC, serde_json::Value::Bool(true))],
    };
    let saved = app.settings.borrow_mut().set_values(values);
    if let Err(error) = saved {
        app.notice(&tr_with(
            "The setting could not be saved: {error}",
            &[("error", &error.to_string())],
        ));
    }
    if !model {
        show_default_model(app);
    }
}

fn short_dictation_words(app: &App) -> u32 {
    wf::short_dictation_words(app.settings.borrow().integer(wf::SHORT_DICTATION_WORDS))
}

/// Whether a dictation's text, as the dictionary corrected it, skips the
/// language model: it is short, as on macOS, or the corrections left nothing
/// of it. macOS sends such empty text to the model, which can then write
/// something from nothing; here the dictation counts as no speech.
fn skips_model(corrected: &str, short_words: u32) -> bool {
    corrected.trim().is_empty() || wf::is_short_dictation(corrected, short_words)
}

/// A workflow's temperature as the plugin takes it; `None` leaves it to the
/// provider's setting.
pub(super) fn temperature(workflow: &Workflow) -> Option<Temperature> {
    match workflow.behavior.temperature() {
        TemperatureSetting::Inherit => None,
        TemperatureSetting::ProviderDefault => Some(Temperature::ProviderDefault),
        TemperatureSetting::Custom(value) => Some(Temperature::Custom { value }),
    }
}

/// The language model's request for a workflow and its prompt.
pub(super) fn request(
    workflow: &Workflow,
    system_prompt: String,
    text: &str,
) -> language_model::Request {
    let (provider, model, effort) = workflow.language_model();
    language_model::Request {
        provider_id: provider.map(str::to_owned),
        model: model.map(str::to_owned),
        effort: effort.map(str::to_owned),
        temperature: temperature(workflow),
        system_prompt,
        user_text: text.to_owned(),
    }
}

/// The language a workflow's prompt names when the engine reported none:
/// the workflow's own input language, else the one set for dictation.
pub(super) fn configured_language<'a>(
    workflow: &'a Workflow,
    dictation: Option<&'a str>,
) -> Option<&'a str> {
    workflow
        .behavior
        .setting(wf::INPUT_LANGUAGE)
        .filter(|l| !l.eq_ignore_ascii_case("auto") && !l.eq_ignore_ascii_case("inherit"))
        .or(dictation)
}

/// Whether a workflow's output format, as resolved for the app, is code.
fn is_code(format: Option<&str>) -> bool {
    format.is_some_and(|format| format.trim().eq_ignore_ascii_case("code"))
}

/// Runs the workflow for a dictation into `destination` on its text, as
/// macOS does after its steps before the language model: the one the local
/// API chose, else the first enabled workflow for the app, else the first
/// that runs always, see [`for_dictation`]. A workflow with a
/// language model first corrects the text with the dictionary, without its
/// regular expressions (250). Dictation Only, short dictations and text that
/// the corrections left empty then keep the text. When the language model
/// fails or the managed settings refuse it, the text stays as it was before
/// both steps and the Error Log keeps the reason, as on macOS. `run` is the
/// dictation, which may be cancelled meanwhile: then no text goes to the
/// language model.
pub(super) async fn process(
    app: &Rc<App>,
    text: String,
    destination: &Destination,
    detected_language: Option<&str>,
    dictation_language: Option<&str>,
    run: u64,
) -> Processed {
    let unchanged = |text: String| Processed {
        text,
        failed: false,
        previewed: Vec::new(),
        as_written: false,
    };
    if text.trim().is_empty() {
        return unchanged(text);
    }
    let workflow = {
        let workflows = app.workflows.borrow();
        match for_dictation(&workflows, destination) {
            Some(found) => found.clone(),
            None => return unchanged(text),
        }
    };
    if !workflow.template().uses_language_model() {
        return unchanged(text);
    }
    let format = wf::resolved_output_format(
        workflow.output.format.as_deref(),
        destination.app_id.as_deref(),
        destination.terminal,
    );
    let (corrected, previewed, vocabulary) = {
        let dictionary = app.vocabulary.dictionary.borrow();
        let (corrected, previewed) = dictionary.preview_corrections(&text);
        let vocabulary = dictionary.prompt_vocabulary(dictionary::PROMPT_VOCABULARY_MAX);
        (corrected, previewed, vocabulary)
    };
    let context = PromptContext {
        detected_language,
        configured_language: configured_language(&workflow, dictation_language),
        output_format: format.as_deref(),
        vocabulary: &vocabulary,
    };
    let Some(prompt) = workflow.system_prompt(&context) else {
        return unchanged(text);
    };
    if skips_model(&corrected, short_dictation_words(app)) {
        return Processed {
            text: corrected,
            failed: false,
            previewed,
            as_written: false,
        };
    }
    let wanted: language_model::Wanted = {
        let app = Rc::downgrade(app);
        Rc::new(move || {
            app.upgrade()
                .is_some_and(|app| app.state.borrow().runs.is_current(run))
        })
    };
    if !wanted() {
        return unchanged(text);
    }
    app.show_step(&tr("Processing…"));
    let request = request(&workflow, prompt, &corrected);
    match language_model::process(app, request, Rc::clone(&wanted)).await {
        Ok(result) => Processed {
            text: workflow.finished_result(&result),
            failed: false,
            previewed,
            as_written: is_code(format.as_deref()),
        },
        // Cancelled meanwhile: the dictation goes nowhere.
        Err(_) if !wanted() => unchanged(text),
        Err(error) => {
            eprintln!(
                "typewhisper: the workflow “{}” failed: {error}",
                workflow.name
            );
            // As on macOS, the Error Log keeps the failure with its reason,
            // while the dictation goes on.
            support::record_error(
                app,
                &tr_with(
                    "Workflow post-processing failed. The text was used without AI processing. {reason}",
                    &[("reason", &error.why)],
                ),
                Category::Prompt,
            );
            Processed {
                text,
                failed: true,
                previewed: Vec::new(),
                as_written: false,
            }
        }
    }
}

/// Runs `workflow` on `text` for the local API, as macOS runs one for a
/// local tool: its prompt names `language` as the detected language, and
/// the text goes to no app, so an automatic output format resolves without
/// one. The prompt keeps the dictionary's words, as for a dictation, but
/// the dictionary does not correct the text first and short text is not
/// skipped, as on macOS. A workflow without a prompt keeps the text.
pub(super) async fn run_on_text(
    app: &Rc<App>,
    workflow: &Workflow,
    text: &str,
    language: Option<&str>,
    wanted: language_model::Wanted,
) -> Result<String, language_model::Failure> {
    let format = wf::resolved_output_format(workflow.output.format.as_deref(), None, false);
    run(
        app,
        workflow,
        text,
        language,
        None,
        format.as_deref(),
        wanted,
    )
    .await
}

/// Runs `workflow` from the workflow palette on `text`, whose result goes
/// back into `destination`'s app, as macOS does: an automatic output
/// format resolves for that app, and the prompt names the workflow's own
/// input language. As for the local API, the dictionary does not correct
/// the text first and short text is not skipped.
pub(super) async fn run_on_selection(
    app: &Rc<App>,
    workflow: &Workflow,
    text: &str,
    destination: &Destination,
    wanted: language_model::Wanted,
) -> Result<String, language_model::Failure> {
    let format = wf::resolved_output_format(
        workflow.output.format.as_deref(),
        destination.app_id.as_deref(),
        destination.terminal,
    );
    let language = configured_language(workflow, None);
    run(
        app,
        workflow,
        text,
        None,
        language,
        format.as_deref(),
        wanted,
    )
    .await
}

async fn run(
    app: &Rc<App>,
    workflow: &Workflow,
    text: &str,
    detected_language: Option<&str>,
    configured_language: Option<&str>,
    output_format: Option<&str>,
    wanted: language_model::Wanted,
) -> Result<String, language_model::Failure> {
    let vocabulary = app
        .vocabulary
        .dictionary
        .borrow()
        .prompt_vocabulary(dictionary::PROMPT_VOCABULARY_MAX);
    let context = PromptContext {
        detected_language,
        configured_language,
        output_format,
        vocabulary: &vocabulary,
    };
    let Some(prompt) = workflow.system_prompt(&context) else {
        return Ok(text.to_owned());
    };
    let request = request(workflow, prompt, text);
    let result = language_model::process(app, request, wanted).await?;
    Ok(workflow.finished_result(&result))
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    #[test]
    fn choosing_the_default_provider_again_keeps_an_entry_saved_by_plugin_id() {
        use super::language_model::tests::of_plugin;
        let known = [
            of_plugin("Claude", "com.typewhisper.claude"),
            of_plugin("Groq", "com.typewhisper.groq"),
        ];
        // Saved by Windows, under the plugin's ID.
        let previous = ModelChoice {
            id: "1".into(),
            provider_id: "com.typewhisper.claude".into(),
            model_id: Some("claude-haiku-4-5".into()),
            effort_id: Some("low".into()),
        };
        // Automatic lists the row under the provider's own ID.
        assert_eq!(
            kept_by_choice(&known, Some(&previous), "Claude"),
            Some(&previous)
        );
        assert_eq!(
            kept_by_choice(&known, Some(&previous), "com.typewhisper.claude"),
            Some(&previous)
        );
        assert_eq!(kept_by_choice(&known, Some(&previous), "Groq"), None);
        assert_eq!(kept_by_choice(&known, None, "Claude"), None);
    }

    #[test]
    fn text_the_dictionary_left_empty_skips_the_model() {
        assert!(skips_model("", 0));
        assert!(skips_model(" \n", 3));
        assert!(skips_model("Thanks", 3));
        assert!(!skips_model("Thanks", 0));
        assert!(!skips_model("Thanks for the files", 3));
    }

    #[test]
    fn only_code_goes_in_as_the_model_wrote_it() {
        assert!(is_code(Some("code")));
        assert!(is_code(Some("Code")));
        // As a terminal or a code editor resolves "auto".
        let resolved = wf::resolved_output_format(Some("auto"), None, true);
        assert!(is_code(resolved.as_deref()));
        assert!(!is_code(Some("plainText")));
        assert!(!is_code(Some("markdown")));
        assert!(!is_code(None));
    }

    fn workflow(id: &str, name: &str, enabled: bool, kind: &str) -> serde_json::Value {
        serde_json::json!({
            "id": id,
            "name": name,
            "isEnabled": enabled,
            "sortOrder": 0,
            "template": "summary",
            "trigger": {"kind": kind, "appBundleIdentifiers": [], "websitePatterns": [], "hotkeys": [], "hotkeyBehavior": "startDictation"},
            "behavior": {"settings": {}, "fineTuning": ""},
            "output": {"autoEnter": false},
        })
    }

    fn destination(workflow: Option<&str>) -> Destination {
        Destination {
            app_id: Some("org.gnome.TextEditor".into()),
            terminal: false,
            workflow: workflow.map(str::to_owned),
        }
    }

    #[test]
    fn the_api_workflow_runs_in_place_of_the_matching_one() {
        let always = "0E0B0F1A-0000-4000-8000-000000000001";
        let manual = "0E0B0F1A-0000-4000-8000-000000000002";
        let off = "0E0B0F1A-0000-4000-8000-000000000003";
        let json = serde_json::json!({"schemaVersion": 1, "workflows": [
            workflow(always, "Always", true, "global"),
            workflow(manual, "Manual", true, "manual"),
            workflow(off, "Off", false, "manual"),
        ]});
        let workflows = Workflows::from_json(json.to_string().as_bytes()).unwrap();
        let chosen =
            |id: Option<&str>| for_dictation(&workflows, &destination(id)).map(|w| w.name.clone());
        assert_eq!(chosen(None).as_deref(), Some("Always"));
        // A Manual workflow, which never starts by itself, as macOS forces it.
        assert_eq!(chosen(Some(manual)).as_deref(), Some("Manual"));
        assert_eq!(
            chosen(Some(&manual.to_lowercase())).as_deref(),
            Some("Manual")
        );
        // Turned off or removed since the dictation began: the usual one.
        assert_eq!(chosen(Some(off)).as_deref(), Some("Always"));
        assert_eq!(
            chosen(Some("0E0B0F1A-0000-4000-8000-0000000000FF")).as_deref(),
            Some("Always")
        );
    }

    /// A folder of its own for a test: made only where no folder is, and
    /// removed once the test ends, also when it fails.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            static COUNT: AtomicUsize = AtomicUsize::new(0);
            loop {
                let count = COUNT.fetch_add(1, Ordering::Relaxed);
                let dir = std::env::temp_dir().join(format!(
                    "tw-workflows-{name}-{}-{count}",
                    std::process::id()
                ));
                match fs::create_dir(&dir) {
                    Ok(()) => return Self(dir),
                    // Another test run's: the next name.
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(error) => panic!("{}: {error}", dir.display()),
                }
            }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// [`recommendation_values`] with the providers a request picks from,
    /// `providers`, none of them refused.
    fn values_among(
        providers: &[Provider],
        settings: &Settings,
        recommended: Option<Result<(Provider, String), crate::managed::Refusal>>,
        id: String,
    ) -> Option<Vec<(&'static str, serde_json::Value)>> {
        values_refusing(providers, settings, recommended, id, |_| None)
    }

    /// [`recommendation_values`] with the providers a request picks from,
    /// `providers`, of which the managed settings refuse those `refused`
    /// names a reason for.
    fn values_refusing(
        providers: &[Provider],
        settings: &Settings,
        recommended: Option<Result<(Provider, String), crate::managed::Refusal>>,
        id: String,
        refused: impl Fn(&Provider) -> Option<crate::managed::Refusal> + Copy,
    ) -> Option<Vec<(&'static str, serde_json::Value)>> {
        recommendation_values(settings, recommended, id, |default| {
            language_model::pick(providers, None, (None, None), Some(default), refused)
                .ok()
                .map(|(provider, model, _)| (provider, model))
        })
    }

    #[test]
    fn a_recommendation_another_provider_would_take_is_not_saved() {
        use super::language_model::tests::of_plugin;
        use crate::managed::Refusal;
        let temp = TempDir::new("ambiguous");
        let settings = Settings::load_from(temp.0.join("settings.json"));
        // Two plugins list a provider with the same ID, and the managed
        // settings recommend the second plugin's. A saved default names the
        // first one listed.
        let first = of_plugin("shared", "com.example.first");
        let second = of_plugin("shared", "com.example.second");
        let providers = [first.clone(), second.clone()];
        let recommended = Some(Ok((second.clone(), "second-model".to_owned())));
        assert_eq!(
            values_among(&providers, &settings, recommended.clone(), "1".into()),
            None
        );
        // Also when the first is refused: the default then falls back to the
        // second one, but without the recommended model.
        let refused =
            |p: &Provider| (p.plugin_id == "com.example.first").then_some(Refusal::LlmProvider);
        assert_eq!(
            values_refusing(
                &providers,
                &settings,
                recommended.clone(),
                "1".into(),
                refused
            ),
            None
        );
        // Neither saved nor marked applied, so a later list tries again.
        assert!(recommendation_pending(&settings));
        assert_eq!(settings.value(wf::DEFAULT_MODELS), None);
        // Once the second plugin's provider is the one the ID names, it is.
        let values = values_among(&[second], &settings, recommended, "1".into()).unwrap();
        assert!(values.iter().any(|(key, value)| {
            *key == settings::MANAGED_LLM_RECOMMENDATION_APPLIED && *value == true
        }));
        // The first plugin's recommended provider is the one the ID names.
        let values = values_among(
            &providers,
            &settings,
            Some(Ok((first, "first-model".to_owned()))),
            "2".into(),
        );
        assert!(values.is_some());
    }

    #[test]
    fn a_recommendation_that_could_not_be_saved_is_tried_again() {
        use super::language_model::tests::of_plugin;
        let temp = TempDir::new("unsaved");
        // A file where the settings' folder should be.
        let blocker = temp.0.join("blocker");
        fs::write(&blocker, "").unwrap();
        let mut settings = Settings::load_from(blocker.join("settings.json"));
        let groq = of_plugin("Groq", "com.typewhisper.groq");
        let providers = [of_plugin("Claude", "com.typewhisper.claude"), groq.clone()];
        let recommended = Some(Ok((groq, "llama-3.3-70b-versatile".to_owned())));
        let values = values_among(&providers, &settings, recommended.clone(), "1".into());
        assert!(!save_recommendation(&mut settings, values.unwrap()));
        // Not used until the app quits, nor marked applied.
        assert_eq!(settings.value(wf::DEFAULT_MODELS), None);
        assert!(recommendation_pending(&settings));
        assert!(values_among(&providers, &settings, recommended, "2".into()).is_some());
    }

    #[test]
    fn the_recommended_language_model_is_saved_before_a_request_picks_one() {
        use super::language_model::tests::of_plugin;
        use crate::managed::Refusal;
        let temp = TempDir::new("recommended");
        let open_settings = |name: &str| Settings::load_from(temp.0.join(name));
        let claude = of_plugin("Claude", "com.typewhisper.claude");
        let groq = of_plugin("Groq", "com.typewhisper.groq");
        let providers = [claude, groq.clone()];
        let model = "llama-3.3-70b-versatile";
        let recommended = |provider: &Provider| Some(Ok((provider.clone(), model.to_owned())));
        let default_of = |settings: &Settings| {
            wf::default_model(
                settings.value(wf::DEFAULT_MODELS),
                settings.value(wf::DEFAULT_MODEL_AUTOMATIC),
            )
        };
        let picked = |settings: &Settings| {
            let default = default_of(settings);
            let default = default.as_ref().map(|d| d.provider_id.as_str());
            language_model::choose(&providers, None, default, |_| None)
                .ok()
                .map(|p| p.info.id)
        };
        // Without a default of the user's, Automatic picks the first
        // provider that is ready.
        let mut fresh = open_settings("fresh.json");
        assert_eq!(picked(&fresh), Some("Claude".to_owned()));
        // Once the providers are listed, the recommendation is saved, so
        // the request picks it, with its model.
        let values = values_among(&providers, &fresh, recommended(&groq), "1".to_owned()).unwrap();
        fresh.set_values(values).unwrap();
        assert_eq!(picked(&fresh), Some("Groq".to_owned()));
        let default = default_of(&fresh).unwrap();
        assert_eq!(default.model_id.as_deref(), Some(model));
        assert!(fresh.bool(settings::MANAGED_LLM_RECOMMENDATION_APPLIED, false));
        assert!(!recommendation_pending(&fresh));
        // Saved to disk, so a later start keeps it.
        let reread = open_settings("fresh.json");
        assert_eq!(picked(&reread), Some("Groq".to_owned()));
        // Once only, also after the user goes back to the app's default.
        fresh
            .set_values(vec![(wf::DEFAULT_MODELS, serde_json::json!([]))])
            .unwrap();
        assert_eq!(
            values_among(&providers, &fresh, recommended(&groq), "2".to_owned()),
            None
        );
        // Not while its provider is not set up, nor for a pair that cannot
        // be used or providers that are not listed yet: a later list tries
        // again.
        let waiting = open_settings("waiting.json");
        let mut unready = groq.clone();
        unready.info.ready = false;
        assert_eq!(
            values_among(&providers, &waiting, recommended(&unready), "3".to_owned()),
            None
        );
        assert_eq!(
            values_among(
                &providers,
                &waiting,
                Some(Err(Refusal::LlmModelMissing)),
                "3".to_owned()
            ),
            None
        );
        assert_eq!(
            values_among(&providers, &waiting, None, "3".to_owned()),
            None
        );
        assert!(recommendation_pending(&waiting));
        // Not for a user who chose Automatic.
        let mut automatic = open_settings("automatic.json");
        automatic
            .set_values(vec![(
                wf::DEFAULT_MODEL_AUTOMATIC,
                serde_json::Value::Bool(true),
            )])
            .unwrap();
        assert_eq!(
            values_among(&providers, &automatic, recommended(&groq), "4".to_owned()),
            None
        );
    }

    #[test]
    fn a_damaged_file_is_kept_beside_earlier_ones() {
        let temp = TempDir::new("damaged");
        let dir = temp.0.clone();
        let file = dir.join(wf::FILE);
        fs::write(&file, "{ first").unwrap();
        let (_, first) = open(Ok(dir.clone()));
        fs::write(&file, "{ second").unwrap();
        let (storage, second) = open(Ok(dir.clone()));
        let earlier = fs::read_to_string(dir.join("workflows.json.damaged"));
        let later = fs::read_to_string(dir.join("workflows.json.damaged-2"));
        let saved = storage.write(&Workflows::default().to_json());
        assert!(first.all().is_empty() && second.all().is_empty());
        assert_eq!(earlier.unwrap(), "{ first");
        assert_eq!(later.unwrap(), "{ second");
        assert!(saved.is_ok());
    }

    #[test]
    fn a_file_that_cannot_be_read_is_not_written_over() {
        let temp = TempDir::new("unread");
        let dir = temp.0.clone();
        // A folder in the file's place cannot be read, by root either.
        let file = dir.join(wf::FILE);
        fs::create_dir(&file).unwrap();
        let (storage, workflows) = open(Ok(dir.clone()));
        let saved = storage.write(&workflows.to_json());
        let kept = file.is_dir();
        assert_eq!(
            saved.map_err(|error| error.to_string()),
            Err(format!(
                "{} could not be read, so it is not written over",
                file.display()
            ))
        );
        assert!(kept);
    }
}
