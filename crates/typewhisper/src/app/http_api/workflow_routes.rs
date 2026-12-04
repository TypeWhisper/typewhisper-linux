//! The local API's routes for workflows and language models, as on macOS:
//! `/v1/workflows` lists the workflows that process text and
//! `/v1/workflows/run` runs one on a text; `/v1/llm/models` and
//! `/v1/llm/process` do the same with a prompt of the client's; `/v1/rules`
//! and `/v1/profiles` list every workflow under the names of earlier
//! versions, and their `/toggle` turns one on or off. Also what
//! `/v1/dictation/start` reads of its workflow.
//!
//! Text goes to a language model through `language_model::process`, as a
//! dictation's does, so the managed settings apply to it, and a refusal gets
//! 403 with its reason. As on macOS, one such request runs at a time and 30
//! a minute, and the answer comes after two minutes at the latest. No
//! managed setting locks the workflows, on macOS either, so a toggle needs
//! only the token.

use std::cell::Cell;
use std::collections::VecDeque;
use std::future::Future;
use std::rc::Rc;
use std::time::{Duration, Instant};

use futures_util::future::{Either, select};
use gtk::glib;
use serde_json::{Map, Value, json};
use tw_workflows::{self as wf, Workflow, Workflows};

use super::object;
use crate::api::discovery;
use crate::api::http::{Request, Response};
use crate::app::language_model::{self, Failure, FailureKind, Wanted};
use crate::app::{App, workflows};
use crate::languages::LanguageSelection;

/// The largest body of a request for text, as on macOS.
const MAX_BODY: usize = 512 * 1024;
const MAX_SYSTEM_PROMPT: usize = 32 * 1024;
const MAX_TEXT: usize = 400 * 1024;
/// The longest answer, as on macOS.
const MAX_RESULT: usize = 1024 * 1024;
/// When a request for text gets 504, as on macOS.
const DEADLINE: Duration = Duration::from_secs(120);
/// The requests for text a minute, as macOS allows a client.
const PER_MINUTE: usize = 30;

/// The requests for text that run and began in the last minute, as macOS's
/// `TextProcessingLimiter` keeps them for a client. Linux serves no paired
/// devices, so all requests come from one client, which may run one at a
/// time.
#[derive(Debug, Default)]
pub(super) struct Limiter {
    running: bool,
    recent: VecDeque<Instant>,
}

#[derive(Debug, PartialEq)]
enum Limited {
    Busy,
    RateLimited,
}

impl Limiter {
    /// Takes the place for a request that begins `now`, unless 30 began in
    /// the last minute or one runs.
    fn acquire(&mut self, now: Instant) -> Result<(), Limited> {
        while self
            .recent
            .front()
            .is_some_and(|began| now.duration_since(*began) >= Duration::from_secs(60))
        {
            self.recent.pop_front();
        }
        if self.recent.len() >= PER_MINUTE {
            return Err(Limited::RateLimited);
        }
        if self.running {
            return Err(Limited::Busy);
        }
        self.running = true;
        self.recent.push_back(now);
        Ok(())
    }

    fn release(&mut self) {
        self.running = false;
    }
}

/// `GET /v1/workflows`: the enabled workflows that process text, which
/// `/v1/workflows/run` runs.
pub(super) fn list(app: &App) -> Response {
    let workflows = app.workflows.borrow();
    let entries: Vec<Value> = workflows
        .all()
        .iter()
        .filter(|w| w.is_enabled && workflows::processes_text(w))
        .map(|w| json!({"id": w.id, "name": w.name, "template": w.template().raw()}))
        .collect();
    Response::json(200, &json!({ "workflows": entries }))
}

/// `GET /v1/rules` and `GET /v1/profiles`: every workflow, as earlier
/// versions named them, under both names.
pub(super) fn rules(app: &App) -> Response {
    let entries = rule_entries(&app.workflows.borrow());
    Response::json(200, &json!({ "rules": entries, "profiles": entries }))
}

fn rule_entries(workflows: &Workflows) -> Vec<Value> {
    workflows
        .all()
        .iter()
        .map(|w| {
            let trigger = w.active_trigger();
            let (input_language, mode, hints) = input_language(w);
            object(vec![
                ("id", json!(w.id)),
                ("name", json!(w.name)),
                ("is_enabled", json!(w.is_enabled)),
                ("priority", json!(w.sort_order)),
                (
                    "bundle_identifiers",
                    json!(trigger.map_or(&[][..], |t| t.app_bundle_identifiers.as_slice())),
                ),
                (
                    "url_patterns",
                    json!(trigger.map_or(&[][..], |t| t.website_patterns.as_slice())),
                ),
                ("input_language", json!(input_language)),
                ("language_mode", json!(mode)),
                ("language_hints", json!(hints)),
                ("translation_target_language", json!(w.target_language())),
            ])
        })
        .collect()
}

/// A workflow's spoken language as `/v1/rules` gives it on macOS: the
/// language as earlier versions named it, the mode (`inherit`, `auto`,
/// `exact` or `multiple`) and the selected languages. A workflow without
/// one, or with an empty list, uses the language set for dictation.
fn input_language(workflow: &Workflow) -> (Option<String>, &'static str, Vec<String>) {
    let Some(stored) = workflow.behavior.setting(wf::INPUT_LANGUAGE) else {
        return (None, "inherit", Vec::new());
    };
    let empty_list = serde_json::from_str::<Vec<String>>(stored).is_ok();
    match LanguageSelection::from_stored(Some(stored)) {
        LanguageSelection::Auto if empty_list => (None, "inherit", Vec::new()),
        LanguageSelection::Auto => (Some("auto".to_owned()), "auto", Vec::new()),
        LanguageSelection::Exact(code) => (Some(code.clone()), "exact", vec![code]),
        LanguageSelection::Hints(codes) => (None, "multiple", codes),
    }
}

/// `PUT /v1/rules/toggle?id=…` and `PUT /v1/profiles/toggle?id=…`: turns a
/// workflow on or off and saves the workflows, as its switch on Workflows
/// does.
pub(super) fn toggle(app: &Rc<App>, request: &Request) -> Response {
    let Some(id) = request.head.query("id").filter(|id| discovery::is_uuid(id)) else {
        return Response::error(400, "Missing or invalid 'id' query parameter");
    };
    let found = workflows::find(&app.workflows.borrow(), id).map(|w| (w.id.clone(), w.is_enabled));
    let Some((id, enabled)) = found else {
        return Response::error(404, "Rule not found");
    };
    let changed = workflows::change(app, |list| {
        list.set_enabled(&id, !enabled, &workflows::now());
        Ok(())
    });
    if let Err(error) = changed {
        return Response::error(500, &error);
    }
    let workflows = app.workflows.borrow();
    let Some(workflow) = workflows.get(&id) else {
        return Response::error(404, "Rule not found");
    };
    Response::json(
        200,
        &json!({
            "id": workflow.id,
            "name": workflow.name,
            "rule_name": workflow.name,
            "profile_name": workflow.name,
            "is_enabled": workflow.is_enabled,
        }),
    )
}

/// What `/v1/dictation/start` asks for, as macOS reads its body: nothing,
/// or an object whose `workflow_id` is text or null. `Err` for anything
/// else.
pub(super) fn start_body(body: &[u8]) -> Result<Option<String>, ()> {
    if body.is_empty() {
        return Ok(None);
    }
    let body = json_object(body)?;
    Ok(text_field(&body, "workflow_id")?.map(str::to_owned))
}

/// The workflow `/v1/dictation/start` runs for its dictation, by the `id`
/// the request gave: its ID and name, or the answer when it cannot run, as
/// on macOS.
pub(super) fn start_workflow(
    workflows: &Workflows,
    id: &str,
) -> Result<(String, String), Response> {
    let id = id.trim();
    if !discovery::is_uuid(id) {
        return Err(Response::error(400, "Missing or invalid 'workflow_id'"));
    }
    let Some(workflow) = workflows::find(workflows, id) else {
        return Err(Response::error(404, "Workflow not found"));
    };
    if !workflow.is_enabled {
        return Err(Response::error(409, "Workflow is disabled"));
    }
    Ok((workflow.id.clone(), workflow.name.clone()))
}

/// `POST /v1/workflows/run` with `{"workflow_id": …, "text": …}` and an
/// optional `language`: the workflow's result for the text, which goes
/// nowhere else.
pub(super) async fn run(app: &Rc<App>, request: &Request) -> Response {
    if let Some(refusal) = size_refusal(request) {
        return refusal;
    }
    let read = json_object(&request.body).and_then(|body| {
        let id = text_field(&body, "workflow_id")?.ok_or(())?.to_owned();
        let text = text_field(&body, "text")?.ok_or(())?.to_owned();
        let language = text_field(&body, "language")?.and_then(non_empty);
        Ok((id, text, language))
    });
    let Ok((id, text, language)) = read else {
        return Response::error(400, "Expected JSON with workflow_id and text");
    };
    if !discovery::is_uuid(&id) {
        return Response::error(400, "Invalid workflow_id");
    }
    if let Some(refusal) = validate(&text, None) {
        return refusal;
    }
    let held = Rc::clone(app);
    limited(app, move |wanted| async move {
        let workflow = workflows::find(&held.workflows.borrow(), &id).cloned();
        let workflow = match runnable(workflow) {
            Ok(workflow) => workflow,
            Err(refusal) => return refusal,
        };
        match workflows::run_on_text(&held, &workflow, &text, language.as_deref(), wanted).await {
            Ok(result) => capped(&result, |text| {
                json!({"text": text, "workflow_id": workflow.id, "workflow_name": workflow.name})
            }),
            Err(failure) => failure_response(&failure),
        }
    })
    .await
}

/// The workflow when `/v1/workflows/run` can run it, else the answer.
fn runnable(workflow: Option<Workflow>) -> Result<Workflow, Response> {
    let Some(workflow) = workflow else {
        return Err(Response::coded_error(
            404,
            "workflow_not_found",
            "Workflow not found",
        ));
    };
    if !workflow.is_enabled {
        return Err(Response::coded_error(
            409,
            "workflow_disabled",
            "Workflow is disabled",
        ));
    }
    if !workflows::processes_text(&workflow) {
        return Err(Response::coded_error(
            409,
            "workflow_not_runnable",
            "Workflow does not process text",
        ));
    }
    Ok(workflow)
}

/// `GET /v1/llm/models`: the language models the managed settings offer,
/// also under an enforced one, one entry per model, or one for a provider
/// that lists none.
pub(super) async fn llm_models(app: &Rc<App>) -> Response {
    let providers = language_model::offered_providers(app).await;
    let mut entries = Vec::new();
    for provider in &providers {
        let info = &provider.info;
        let entry = |model_id: Option<&str>, name: &str| {
            object(vec![
                ("provider_id", json!(info.id)),
                ("provider_name", json!(info.name)),
                ("model_id", json!(model_id)),
                ("name", json!(name)),
                ("ready", json!(info.ready)),
            ])
        };
        if info.models.is_empty() {
            entries.push(entry(None, &info.name));
        }
        for model in &info.models {
            entries.push(entry(Some(&model.id), &model.name));
        }
    }
    Response::json(200, &json!({ "models": entries }))
}

/// `POST /v1/llm/process` with `{"system_prompt": …, "text": …}` and an
/// optional `provider_id` and `model_id`: the language model's answer. The
/// default language model of Workflows answers without a provider, and the
/// provider's temperature setting counts, as on macOS.
pub(super) async fn llm_process(app: &Rc<App>, request: &Request) -> Response {
    if let Some(refusal) = size_refusal(request) {
        return refusal;
    }
    let read = json_object(&request.body).and_then(|body| {
        let prompt = text_field(&body, "system_prompt")?.ok_or(())?.to_owned();
        let text = text_field(&body, "text")?.ok_or(())?.to_owned();
        let provider = text_field(&body, "provider_id")?.and_then(non_empty);
        let model = text_field(&body, "model_id")?.and_then(non_empty);
        Ok((prompt, text, provider, model))
    });
    let Ok((system_prompt, text, provider_id, model)) = read else {
        return Response::error(400, "Expected JSON with system_prompt and text");
    };
    if let Some(refusal) = validate(&text, Some(&system_prompt)) {
        return refusal;
    }
    if model.is_some() && provider_id.is_none() {
        return Response::error(400, "model_id requires provider_id");
    }
    let held = Rc::clone(app);
    limited(app, move |wanted| async move {
        let request = language_model::Request {
            provider_id,
            model,
            effort: None,
            temperature: None,
            system_prompt,
            user_text: text,
        };
        match language_model::process(&held, request, wanted).await {
            Ok(output) => capped(&output, |text| json!({ "text": text })),
            Err(failure) => failure_response(&failure),
        }
    })
    .await
}

/// Runs `work` under the [`Limiter`], and answers with its answer, or with
/// 504 after [`DEADLINE`]. The work keeps its place until it ends, as on
/// macOS. From the deadline on it is no longer wanted, so text that has not
/// gone to the language model yet does not.
async fn limited<W, F>(app: &Rc<App>, work: W) -> Response
where
    W: FnOnce(Wanted) -> F + 'static,
    F: Future<Output = Response> + 'static,
{
    match app.http_api.borrow_mut().limiter.acquire(Instant::now()) {
        Ok(()) => {}
        Err(Limited::Busy) => {
            return Response::coded_error(
                429,
                "busy",
                "TypeWhisper is already processing a request",
            );
        }
        Err(Limited::RateLimited) => {
            return Response::coded_error(
                429,
                "rate_limited",
                "Too many requests, try again in a minute",
            );
        }
    }
    let late = Rc::new(Cell::new(false));
    let wanted: Wanted = {
        let late = Rc::clone(&late);
        Rc::new(move || !late.get())
    };
    let (reply, answer) = async_channel::bounded(1);
    let held = Rc::clone(app);
    glib::spawn_future_local(async move {
        let response = work(wanted).await;
        held.http_api.borrow_mut().limiter.release();
        let _ = reply.try_send(response);
    });
    let answered = std::pin::pin!(answer.recv());
    let deadline = std::pin::pin!(glib::timeout_future(DEADLINE));
    match select(answered, deadline).await {
        Either::Left((Ok(response), _)) => response,
        Either::Left((Err(_), _)) => Response::error(500, "The request stopped unexpectedly"),
        Either::Right(_) => {
            late.set(true);
            language_model::cancelled(app);
            Response::coded_error(504, "timeout", "TypeWhisper did not finish in time")
        }
    }
}

/// The answer for a language model's failure: 403 with the reason for a
/// refusal of the managed settings, as the API's other refusals, and the
/// codes of the macOS app for the others. Unlike macOS, which serves paired
/// devices, the answer names the reason.
fn failure_response(failure: &Failure) -> Response {
    match failure.kind {
        FailureKind::Refused => Response::error(403, &failure.why),
        FailureKind::Unavailable => Response::coded_error(503, "llm_not_configured", &failure.why),
        FailureKind::Failed => {
            eprintln!("typewhisper: a language model failed for the API: {failure}");
            Response::coded_error(
                502,
                "llm_failed",
                &format!("The language model failed: {failure}"),
            )
        }
    }
}

/// The answer `answer` makes of `text`, unless the text is larger than
/// macOS answers with.
fn capped(text: &str, answer: impl FnOnce(&str) -> Value) -> Response {
    if text.len() > MAX_RESULT {
        return Response::coded_error(502, "llm_failed", "The result is larger than 1 MiB");
    }
    Response::json(200, &answer(text))
}

fn size_refusal(request: &Request) -> Option<Response> {
    (request.body.len() > MAX_BODY).then(|| {
        Response::coded_error(
            413,
            "payload_too_large",
            "The request is larger than 512 KiB",
        )
    })
}

/// The limits of macOS on the text and the prompt.
fn validate(text: &str, system_prompt: Option<&str>) -> Option<Response> {
    let too_large = |message| Response::coded_error(413, "payload_too_large", message);
    if system_prompt.is_some_and(|p| p.len() > MAX_SYSTEM_PROMPT) {
        return Some(too_large("system_prompt is larger than 32 KiB"));
    }
    if text.len() > MAX_TEXT {
        return Some(too_large("text is larger than 400 KiB"));
    }
    if text.trim().is_empty() {
        return Some(Response::error(400, "text is empty"));
    }
    None
}

/// A JSON body that is an object; `Err` for anything else.
fn json_object(body: &[u8]) -> Result<Map<String, Value>, ()> {
    match serde_json::from_slice(body) {
        Ok(Value::Object(object)) => Ok(object),
        _ => Err(()),
    }
}

/// A text field of a JSON object: `None` when it is missing or null, and
/// `Err` when it holds something else, which macOS's decoder refuses.
fn text_field<'a>(object: &'a Map<String, Value>, name: &str) -> Result<Option<&'a str>, ()> {
    match object.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text)),
        Some(_) => Err(()),
    }
}

fn non_empty(text: &str) -> Option<String> {
    Some(text.trim().to_owned()).filter(|t| !t.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::managed::Refusal;

    const ID: &str = "5F0C1C8E-2B8E-4C5A-9D55-0A1B2C3D4E5F";

    fn workflows(entries: Value) -> Workflows {
        Workflows::from_json(
            json!({"schemaVersion": 1, "workflows": entries})
                .to_string()
                .as_bytes(),
        )
        .unwrap()
    }

    fn workflow(id: &str, name: &str, enabled: bool, template: &str, settings: Value) -> Value {
        json!({
            "id": id,
            "name": name,
            "isEnabled": enabled,
            "sortOrder": 0,
            "template": template,
            "trigger": {"kind": "manual", "appBundleIdentifiers": [], "websitePatterns": [], "hotkeys": [], "hotkeyBehavior": "startDictation"},
            "behavior": {"settings": settings, "fineTuning": ""},
            "output": {"autoEnter": false},
        })
    }

    fn message(response: &Response) -> (u16, String, String) {
        let body: Value = serde_json::from_slice(&response.body).unwrap();
        (
            response.status,
            body["error"]["code"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
            body["error"]["message"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
        )
    }

    #[test]
    fn limits_requests_for_text_as_macos_limits_a_client() {
        let mut limiter = Limiter::default();
        let start = Instant::now();
        assert_eq!(limiter.acquire(start), Ok(()));
        assert_eq!(limiter.acquire(start), Err(Limited::Busy));
        limiter.release();
        for second in 1..PER_MINUTE as u64 {
            assert_eq!(limiter.acquire(start + Duration::from_secs(second)), Ok(()));
            limiter.release();
        }
        // 30 began within the minute.
        let later = start + Duration::from_secs(59);
        assert_eq!(limiter.acquire(later), Err(Limited::RateLimited));
        // The first is a minute old.
        let minute = start + Duration::from_secs(60);
        assert_eq!(limiter.acquire(minute), Ok(()));
    }

    #[test]
    fn reads_the_start_of_a_dictation_as_macos_decodes_it() {
        assert_eq!(start_body(b""), Ok(None));
        assert_eq!(start_body(b"{}"), Ok(None));
        assert_eq!(start_body(br#"{"workflow_id": null}"#), Ok(None));
        assert_eq!(
            start_body(format!(r#"{{"workflow_id": "{ID}"}}"#).as_bytes()),
            Ok(Some(ID.to_owned()))
        );
        // Not text, no object or no JSON: "Invalid JSON body".
        for body in [&br#"{"workflow_id": 5}"#[..], b"[]", b"\"x\"", b"{"] {
            assert_eq!(start_body(body), Err(()), "{body:?}");
        }
    }

    #[test]
    fn forces_only_a_workflow_that_exists_and_is_enabled() {
        let list = workflows(json!([
            workflow(ID, "Notes", true, "meetingNotes", json!({})),
            workflow(
                "0E0B0F1A-0000-4000-8000-000000000001",
                "Off",
                false,
                "summary",
                json!({})
            ),
        ]));
        // Found without regard to case, and named as it is stored.
        assert_eq!(
            start_workflow(&list, &ID.to_lowercase()),
            Ok((ID.to_owned(), "Notes".to_owned()))
        );
        let refusal = |id: &str| message(&start_workflow(&list, id).unwrap_err());
        assert_eq!(
            refusal("0e0b0f1a-0000-4000-8000-000000000001"),
            (409, "conflict".into(), "Workflow is disabled".into())
        );
        assert_eq!(
            refusal("11111111-2222-4333-8444-555555555555"),
            (404, "not_found".into(), "Workflow not found".into())
        );
        for id in ["", "  ", "nope"] {
            assert_eq!(
                refusal(id),
                (
                    400,
                    "bad_request".into(),
                    "Missing or invalid 'workflow_id'".into()
                )
            );
        }
    }

    #[test]
    fn runs_only_enabled_workflows_with_a_prompt() {
        let runnable_in = |entry: Value| {
            let list = workflows(json!([entry]));
            runnable(list.all().first().cloned()).map_err(|r| message(&r))
        };
        assert!(runnable_in(workflow(ID, "Clean", true, "cleanedText", json!({}))).is_ok());
        assert_eq!(
            runnable_in(workflow(ID, "Off", false, "cleanedText", json!({}))).unwrap_err(),
            (
                409,
                "workflow_disabled".into(),
                "Workflow is disabled".into()
            )
        );
        for (template, settings) in [
            ("dictation", json!({})),
            // A custom workflow without an instruction sends nothing.
            ("custom", json!({})),
        ] {
            assert_eq!(
                runnable_in(workflow(ID, "None", true, template, settings)).unwrap_err(),
                (
                    409,
                    "workflow_not_runnable".into(),
                    "Workflow does not process text".into()
                ),
                "{template}"
            );
        }
        assert!(
            runnable_in(workflow(
                ID,
                "Own",
                true,
                "custom",
                json!({"instruction": "Shorten"})
            ))
            .is_ok()
        );
        assert_eq!(
            runnable(None).map_err(|r| message(&r)).unwrap_err(),
            (
                404,
                "workflow_not_found".into(),
                "Workflow not found".into()
            )
        );
    }

    #[test]
    fn lists_rules_with_the_language_fields_of_macos() {
        let list = workflows(json!([
            workflow(ID, "Inherit", true, "summary", json!({})),
            workflow(
                "00000000-0000-4000-8000-000000000002",
                "Auto",
                true,
                "summary",
                json!({"inputLanguage": "auto"})
            ),
            workflow(
                "00000000-0000-4000-8000-000000000003",
                "German",
                false,
                "translation",
                json!({"inputLanguage": "de", "targetLanguage": " en "})
            ),
            workflow(
                "00000000-0000-4000-8000-000000000004",
                "Both",
                true,
                "summary",
                json!({"inputLanguage": "[\"de\",\"en\"]"})
            ),
            workflow(
                "00000000-0000-4000-8000-000000000005",
                "Empty",
                true,
                "summary",
                json!({"inputLanguage": "[]"})
            ),
        ]));
        let entries = rule_entries(&list);
        let by_name = |name: &str| entries.iter().find(|e| e["name"] == name).unwrap().clone();
        let inherit = by_name("Inherit");
        assert_eq!(inherit["language_mode"], "inherit");
        assert!(inherit.get("input_language").is_none());
        assert!(inherit.get("translation_target_language").is_none());
        assert_eq!(inherit["language_hints"], json!([]));
        assert_eq!(inherit["bundle_identifiers"], json!([]));
        assert_eq!(inherit["priority"], 0);
        let auto = by_name("Auto");
        assert_eq!(
            (
                auto["input_language"].clone(),
                auto["language_mode"].clone()
            ),
            (json!("auto"), json!("auto"))
        );
        let german = by_name("German");
        assert_eq!(german["input_language"], "de");
        assert_eq!(german["language_mode"], "exact");
        assert_eq!(german["language_hints"], json!(["de"]));
        assert_eq!(german["translation_target_language"], "en");
        assert_eq!(german["is_enabled"], false);
        let both = by_name("Both");
        assert!(both.get("input_language").is_none());
        assert_eq!(both["language_mode"], "multiple");
        assert_eq!(both["language_hints"], json!(["de", "en"]));
        assert_eq!(by_name("Empty")["language_mode"], "inherit");
    }

    #[test]
    fn lists_apps_and_websites_only_of_a_trigger_that_can_start() {
        let mut app_workflow = workflow(ID, "Mail", true, "emailReply", json!({}));
        app_workflow["trigger"]["kind"] = json!("app");
        app_workflow["trigger"]["appBundleIdentifiers"] = json!(["org.gnome.Evolution"]);
        let mut empty = workflow(
            "00000000-0000-4000-8000-000000000002",
            "Empty",
            true,
            "summary",
            json!({}),
        );
        empty["trigger"]["kind"] = json!("app");
        let entries = rule_entries(&workflows(json!([app_workflow, empty])));
        let apps = |name: &str| {
            let entry = entries.iter().find(|e| e["name"] == name).unwrap();
            entry["bundle_identifiers"].clone()
        };
        assert_eq!(apps("Mail"), json!(["org.gnome.Evolution"]));
        // An app trigger without apps cannot start the workflow.
        assert_eq!(apps("Empty"), json!([]));
    }

    #[test]
    fn checks_text_and_bodies_as_macos() {
        let code = |response: Option<Response>| response.map(|r| message(&r));
        assert_eq!(code(validate("Hello", Some("Be brief"))), None);
        assert_eq!(
            code(validate(" \n", None)),
            Some((400, "bad_request".into(), "text is empty".into()))
        );
        assert_eq!(
            code(validate(&"a".repeat(MAX_TEXT + 1), None)).map(|c| c.1),
            Some("payload_too_large".into())
        );
        assert_eq!(
            code(validate("Hello", Some(&"p".repeat(MAX_SYSTEM_PROMPT + 1)))).map(|c| c.2),
            Some("system_prompt is larger than 32 KiB".into())
        );
        let large = Request {
            body: vec![b' '; MAX_BODY + 1],
            ..Request::default()
        };
        assert_eq!(code(size_refusal(&large)).map(|c| c.0), Some(413));
        let object = json_object(br#"{"text": "a", "language": null, "n": 1}"#).unwrap();
        assert_eq!(text_field(&object, "text"), Ok(Some("a")));
        assert_eq!(text_field(&object, "language"), Ok(None));
        assert_eq!(text_field(&object, "missing"), Ok(None));
        assert_eq!(text_field(&object, "n"), Err(()));
    }

    #[test]
    fn answers_a_refusal_with_403_and_its_reason() {
        let answer = |why: &str, kind| {
            message(&failure_response(&Failure {
                why: why.into(),
                kind,
            }))
        };
        assert_eq!(
            answer("Not allowed.", FailureKind::Refused),
            (403, "forbidden".into(), "Not allowed.".into())
        );
        assert_eq!(
            answer("No language model is set up.", FailureKind::Unavailable),
            (
                503,
                "llm_not_configured".into(),
                "No language model is set up.".into()
            )
        );
        assert_eq!(
            answer("Timed out.", FailureKind::Failed),
            (
                502,
                "llm_failed".into(),
                "The language model failed: Timed out.".into()
            )
        );
        // Every refusal of the language model policy, as macOS answers it.
        for refusal in [
            Refusal::CloudText,
            Refusal::Plugin,
            Refusal::LlmProvider,
            Refusal::LlmProviderMissing,
            Refusal::LlmProviderOff,
            Refusal::LlmProviderUnnamed,
            Refusal::LlmModelMissing,
            Refusal::Blocked,
        ] {
            for unavailable in [false, true] {
                let failure = Failure::new(refusal.text(), unavailable);
                assert_eq!(
                    message(&failure_response(&failure)),
                    (403, "forbidden".into(), refusal.text())
                );
            }
        }
        assert_eq!(
            capped(&"x".repeat(MAX_RESULT + 1), |t| json!(t)).status,
            502
        );
        assert_eq!(
            capped("ok", |t| json!({ "text": t })).body,
            br#"{"text":"ok"}"#
        );
    }
}
