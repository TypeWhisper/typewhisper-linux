//! The local HTTP API in the app: its switches on Advanced, the server that
//! runs while it is on, and the answers to the requests that need the app.
//!
//! Transcriptions for clients use the dictation's engine and model, and the
//! engine's one dictation at a time: no dictation starts while one runs, and
//! none runs while a dictation does, as on Windows. Dictations started
//! through the API run like those of the hotkeys and insert their text,
//! with the workflow the request names in place of the one for the app.
//! The routes for workflows and language models are in [`workflow_routes`],
//! those for History in [`history_routes`].

mod history_routes;
mod workflow_routes;

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

use adw::prelude::*;
use gtk::{gio, glib};
use serde_json::{Map, Value, json};
use tw_platform::decode;
use tw_platform::i18n::{tr, tr_with};
use tw_platform::settings::{self, Settings};
use tw_plugin_protocol::TranscriptionOptions;

use super::{
    App, CallError, Ending, ModelState, Phase, Request as SetupRequest, apply_setup,
    dictation_options, discover, is_cloud, plugin_for_dictation, start_recording, stop_recording,
    support, text_processing, vocabulary, workflows,
};
use crate::api::discovery::{self, API_VERSION, DEFAULT_PORT};
use crate::api::http::{self, Head, MAX_BODY, Part, Request, Response};
use crate::api::server::{Auth, Job, ROUTES, Server, SharedAuth};
use crate::engine_setup::ModelAction;
use crate::languages::{self, LanguageSelection, Task, TextLanguages};
use crate::{postprocessing, sandbox};

/// Dictation sessions kept for `GET /v1/dictation/transcription`.
const KEPT_SESSIONS: usize = 32;
/// The Flatpak's command, for the command line tool there.
const FLATPAK_COMMAND: &str = "flatpak run com.typewhisper.TypeWhisper";
/// Uploads wait here while they are decoded.
const UPLOADS: &str = "api-uploads";
/// The longest form field read as an option; language hints and model IDs
/// are far shorter.
const MAX_FIELD: usize = 4096;
/// How long a transcription with `await_download` waits for the model; the
/// command line tool waits 30 minutes for the answer.
const MODEL_WAIT: Duration = Duration::from_secs(20 * 60);

#[derive(Default)]
pub struct HttpApi {
    server: Option<Server>,
    auth: SharedAuth,
    /// Why the server does not run although it is on.
    error: Option<String>,
    jobs: Option<async_channel::Sender<Job>>,
    sessions: VecDeque<Session>,
    /// A transcription for a client uses the engine.
    pub transcribing: bool,
    /// The requests that send text to a language model.
    limiter: workflow_routes::Limiter,
}

struct Session {
    id: String,
    /// The dictation's number.
    run: u64,
    state: SessionState,
    /// When the recording began, as ISO 8601.
    began: String,
    engine: Option<String>,
    model: Option<String>,
}

enum SessionState {
    Recording,
    Processing,
    Completed(Dictated),
    Failed(String),
}

/// What a dictation gave: the text that went in, the raw text, see
/// `Processing::raw` in the app, and the seconds it recorded.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Dictated {
    pub text: String,
    pub raw_text: String,
    pub duration: f64,
}

impl SessionState {
    fn name(&self) -> &'static str {
        match self {
            SessionState::Recording => "recording",
            SessionState::Processing => "processing",
            SessionState::Completed(_) => "completed",
            SessionState::Failed(_) => "failed",
        }
    }

    fn open(&self) -> bool {
        matches!(self, SessionState::Recording | SessionState::Processing)
    }
}

/// Wires up Advanced and starts the server if the user turned it on.
pub(super) fn start(app: &Rc<App>) {
    let (jobs, inbox) = async_channel::unbounded::<Job>();
    app.http_api.borrow_mut().jobs = Some(jobs);
    glib::spawn_future_local(glib::clone!(
        #[strong]
        app,
        async move {
            while let Ok(job) = inbox.recv().await {
                glib::spawn_future_local(answer(Rc::clone(&app), job));
            }
        }
    ));
    clear_uploads();
    // A crash or a kill leaves the files of the last run behind.
    discovery::remove();
    let page = &app.ui.advanced;
    let (enabled, required) = {
        let settings = app.settings.borrow();
        (
            settings.bool(settings::API_SERVER_ENABLED, false),
            settings.bool(settings::API_SERVER_REQUIRES_AUTHENTICATION, true),
        )
    };
    page.api_enabled.set_active(enabled);
    page.api_token_required.set_active(required);
    page.api_enabled.connect_active_notify(glib::clone!(
        #[weak]
        app,
        move |row| {
            save_bool(&app, settings::API_SERVER_ENABLED, row.is_active());
            apply(&app);
        }
    ));
    page.api_token_required.connect_active_notify(glib::clone!(
        #[weak]
        app,
        move |row| {
            save_bool(
                &app,
                settings::API_SERVER_REQUIRES_AUTHENTICATION,
                row.is_active(),
            );
            set_required(&app, row.is_active());
        }
    ));
    page.copy_token.connect_clicked(glib::clone!(
        #[weak]
        app,
        move |button| {
            let token = app
                .http_api
                .borrow()
                .auth
                .read()
                .ok()
                .map(|a| a.token.clone());
            if let Some(token) = token.filter(|t| !t.is_empty()) {
                button.clipboard().set_text(&token);
                app.notice(&tr("Copied to clipboard"));
            }
        }
    ));
    let (command, location) = command();
    for (button, text) in page.show_cli(&command, location.as_deref()) {
        button.connect_clicked(glib::clone!(
            #[weak]
            app,
            move |button| {
                button.clipboard().set_text(&text);
                app.notice(&tr("Copied to clipboard"));
            }
        ));
    }
    apply(app);
}

/// Stops the server as the app quits, so that no client finds it.
pub(super) fn quit(app: &App) {
    let mut api = app.http_api.borrow_mut();
    if api.server.take().is_some() {
        discovery::remove();
    }
}

fn save_bool(app: &App, key: &str, value: bool) {
    if let Err(error) = app.settings.borrow_mut().set_bool(key, value) {
        app.toast(&tr_with(
            "The setting could not be saved: {error}",
            &[("error", &error.to_string())],
        ));
    }
}

/// The command that runs the command line tool, and where it is installed:
/// `typewhisper` where the shell finds the app as that, else its path; in
/// Flatpak, `flatpak run`, with no place of its own.
fn command() -> (String, Option<String>) {
    if sandbox::in_flatpak() {
        return (FLATPAK_COMMAND.to_owned(), None);
    }
    let Ok(program) = tw_platform::executable() else {
        return ("typewhisper".to_owned(), Some("typewhisper".to_owned()));
    };
    let path = program.display().to_string();
    let in_path = program.parent().is_some_and(|dir| {
        std::env::var_os("PATH").is_some_and(|path| std::env::split_paths(&path).any(|p| p == dir))
    });
    if in_path && program.file_name().is_some_and(|n| n == "typewhisper") {
        return ("typewhisper".to_owned(), Some(path));
    }
    let command = if path.contains(|c: char| c.is_whitespace() || "'\"$\\".contains(c)) {
        format!("'{}'", path.replace('\'', r"'\''"))
    } else {
        path.clone()
    };
    (command, Some(path))
}

/// The port the server listens on: `apiServerPort`, as on macOS.
fn configured_port(settings: &Settings) -> u16 {
    settings
        .integer(settings::API_SERVER_PORT)
        .and_then(|p| u16::try_from(p).ok())
        .filter(|p| *p > 0)
        .unwrap_or(DEFAULT_PORT)
}

/// The API's part of the support report, as on macOS, and whether it asks
/// for the token, as on Windows. Neither the token nor an error message.
pub(super) fn report(app: &App, settings: &Settings) -> Value {
    let api = app.http_api.borrow();
    let port = api
        .server
        .as_ref()
        .map_or_else(|| configured_port(settings), Server::port);
    json!({
        "enabled": settings.bool(settings::API_SERVER_ENABLED, false),
        "running": api.server.is_some(),
        "port": port,
        "loopbackOnly": true,
        "remoteAccessAllowed": false,
        "requiresAuthentication": settings.bool(settings::API_SERVER_REQUIRES_AUTHENTICATION, true),
    })
}

/// Starts or stops the server as the setting says, and shows its state.
fn apply(app: &Rc<App>) {
    let (enabled, required, port) = {
        let settings = app.settings.borrow();
        (
            settings.bool(settings::API_SERVER_ENABLED, false),
            settings.bool(settings::API_SERVER_REQUIRES_AUTHENTICATION, true),
            configured_port(&settings),
        )
    };
    let mut api = app.http_api.borrow_mut();
    // Withdraw the files first: while the old listener goes, another program
    // may take the port.
    if api.server.take().is_some() {
        discovery::remove();
    }
    api.error = None;
    let mut failure = None;
    if enabled {
        match start_server(&api, port, required) {
            Ok(server) => api.server = Some(server),
            Err((error, reason)) => {
                discovery::remove();
                api.error = Some(error);
                failure = Some(reason);
            }
        }
    }
    drop(api);
    // As on Windows, the diagnostic log notes the failure without its
    // message; the Error Log does not keep it, as on macOS, where Advanced
    // alone shows it.
    if let Some(reason) = failure {
        support::event(app, "api.configure.failed", &[("reason", reason)]);
    }
    refresh(app);
}

/// Starts the server, or says why it did not start, also as a word for the
/// diagnostic log.
fn start_server(
    api: &HttpApi,
    port: u16,
    required: bool,
) -> Result<Server, (String, &'static str)> {
    let failed = |reason: &'static str| {
        move |error: std::io::Error| {
            let text = tr_with(
                "The API server could not start: {error}",
                &[("error", &error.to_string())],
            );
            (text, reason)
        }
    };
    let token = discovery::load_or_create_token().map_err(failed("token"))?;
    if let Ok(mut auth) = api.auth.write() {
        *auth = Auth { required, token };
    }
    let token = api.auth.read().map(|a| a.token.clone()).unwrap_or_default();
    let jobs = api
        .jobs
        .clone()
        .ok_or_else(|| failed("listen")(std::io::Error::other("no app")))?;
    let server = Server::start(port, Arc::clone(&api.auth), jobs, true).map_err(|e| {
        if e.kind() == std::io::ErrorKind::AddrInUse {
            let text = tr_with(
                "Port {port} is in use by another program.",
                &[("port", &port.to_string())],
            );
            (text, "port_in_use")
        } else {
            failed("listen")(e)
        }
    })?;
    discovery::write(server.port(), &token, required).map_err(failed("discovery"))?;
    Ok(server)
}

/// "Require API Token" applies at once, also to a server that runs.
fn set_required(app: &Rc<App>, required: bool) {
    let api = app.http_api.borrow();
    if let Ok(mut auth) = api.auth.write() {
        auth.required = required;
    }
    if let Some(server) = &api.server {
        let token = api.auth.read().map(|a| a.token.clone()).unwrap_or_default();
        if let Err(error) = discovery::write(server.port(), &token, required) {
            eprintln!("typewhisper: updating the API discovery file: {error}");
        }
    }
    drop(api);
    refresh(app);
}

fn refresh(app: &App) {
    let api = app.http_api.borrow();
    let page = &app.ui.advanced;
    let required = page.api_token_required.is_active();
    let status = match (&api.server, &api.error) {
        (Some(server), _) => Ok(tr_with(
            "Running on port {port}",
            &[("port", &server.port().to_string())],
        )),
        (None, Some(error)) => Err(error.clone()),
        (None, None) => Ok(tr("Not running")),
    };
    page.show_api(page.api_enabled.is_active(), required, status);
    page.show_token(api.server.is_some() && required);
}

/// Empties the folder of uploads, which a crash may have left full.
fn clear_uploads() {
    if let Ok(dir) = tw_platform::cache_dir() {
        let _ = std::fs::remove_dir_all(dir.join(UPLOADS));
    }
}

async fn answer(app: Rc<App>, job: Job) {
    let response = route(&app, job.request).await;
    let _ = job.reply.try_send(response);
}

async fn route(app: &Rc<App>, request: Request) -> Response {
    let head = &request.head;
    match (head.method.as_str(), head.path.as_str()) {
        ("GET", "/v1/status") => status(app),
        ("GET", "/v1/models") => models(app),
        ("GET", "/v1/capabilities") => capabilities(app),
        ("POST", "/v1/transcribe") => transcribe_upload(app, request).await,
        ("POST", "/v1/transcribe/local-file") => transcribe_local_file(app, &request).await,
        ("POST", "/v1/dictation/start") => dictation_start(app, &request),
        ("POST", "/v1/dictation/stop") => dictation_stop(app),
        ("GET", "/v1/dictation/status") => dictation_status(app),
        ("GET", "/v1/dictation/transcription") => dictation_transcription(app, &request),
        ("POST", "/v1/recorder/start") => super::recorder::api_start(app, &request).await,
        ("POST", "/v1/recorder/stop") => super::recorder::api_stop(app),
        ("GET", "/v1/recorder/status") => super::recorder::api_status(app),
        ("GET", "/v1/recorder/session") => super::recorder::api_session(app, &request).await,
        ("GET", "/v1/history") => history_routes::list(app, &request),
        ("DELETE", "/v1/history") => history_routes::delete(app, &request),
        ("GET", "/v1/workflows") => workflow_routes::list(app),
        ("POST", "/v1/workflows/run") => workflow_routes::run(app, &request).await,
        ("GET", "/v1/llm/models") => workflow_routes::llm_models(app).await,
        ("POST", "/v1/llm/process") => workflow_routes::llm_process(app, &request).await,
        ("GET", "/v1/rules" | "/v1/profiles") => workflow_routes::rules(app),
        ("PUT", "/v1/rules/toggle" | "/v1/profiles/toggle") => {
            workflow_routes::toggle(app, &request)
        }
        ("GET", "/v1/settings/export") => settings_export(app),
        ("POST", "/v1/settings/import") => settings_import(app, &request),
        (method, path) => Response::error(404, &format!("Not found: {method} {path}")),
    }
}

/// `GET /v1/settings/export`: a settings backup in the macOS app's format.
fn settings_export(app: &App) -> Response {
    Response {
        status: 200,
        content_type: "application/json",
        body: super::backup::export_json(app),
        headers: Vec::new(),
    }
}

/// `POST /v1/settings/import?mode=merge|replace`, as on macOS: the whole
/// backup, answered with what was imported. Nothing restarts; preferences
/// take effect at the next start.
fn settings_import(app: &Rc<App>, request: &Request) -> Response {
    if request.body.is_empty() {
        return Response::error(
            400,
            "Request body must contain a TypeWhisper settings backup",
        );
    }
    let Some(mode) = crate::backup::Mode::parse(request.head.query("mode").unwrap_or("merge"))
    else {
        return Response::error(400, "mode must be merge or replace");
    };
    match super::backup::import_json(app, &request.body, mode) {
        Ok(outcome) => Response::json(200, &json!(outcome)),
        Err(super::backup::ImportError::Invalid) => Response::error(
            400,
            "Request body is not a valid TypeWhisper settings backup",
        ),
        Err(super::backup::ImportError::Busy) => Response::error(
            409,
            "A backup is being made or imported in the app. Try again once that is done.",
        ),
        Err(super::backup::ImportError::Failed) => {
            Response::error(500, "Could not import TypeWhisper settings")
        }
    }
}

/// An object without the members that are `null`, as the macOS app leaves
/// out what it has not got.
fn object(members: Vec<(&str, Value)>) -> Value {
    Value::Object(
        members
            .into_iter()
            .filter(|(_, v)| !v.is_null())
            .map(|(k, v)| (k.to_owned(), v))
            .collect::<Map<_, _>>(),
    )
}

fn engine_and_model(app: &App) -> (Option<String>, Option<String>) {
    let setup = app.setup.borrow();
    (
        setup.engine().map(|e| e.manifest.id.clone()),
        setup.current_model().map(|m| m.id.clone()),
    )
}

/// `GET /v1/status`, as on macOS, which also says so whatever workflows and
/// language models there are. Linux has no browser context.
fn status(app: &App) -> Response {
    let (engine, model) = engine_and_model(app);
    let setup = app.setup.borrow();
    let ready = matches!(setup.state(), ModelState::Ready | ModelState::Unloaded);
    let translation = setup
        .current_model()
        .is_some_and(|m| m.languages.supports_translation);
    Response::json(
        200,
        &object(vec![
            ("status", json!(if ready { "ready" } else { "no_model" })),
            ("engine", json!(engine)),
            ("model", json!(model)),
            ("api_version", json!(API_VERSION)),
            ("supports_workflow_dictation", json!(true)),
            ("supports_streaming", json!(false)),
            ("supports_translation", json!(translation)),
            ("supports_browser_context", json!(false)),
            ("capabilities", json!(["transcribe", "llm", "workflows"])),
            ("remote_writing_allowed", json!(false)),
        ]),
    )
}

/// `GET /v1/models`: the models of the engine in use, in the macOS format.
/// The app learns another engine's models only from its running plugin.
fn models(app: &App) -> Response {
    let setup = app.setup.borrow();
    let mut models = Vec::new();
    if let Some(engine) = setup.engine() {
        let local = !is_cloud(engine) && engine.manifest.locality != "configurable";
        let configured = *setup.state() != ModelState::NeedsKey;
        for (index, model) in setup.models().iter().enumerate() {
            let selected = setup.model_index() == Some(index);
            let languages = model
                .languages
                .supported_languages
                .as_ref()
                .map_or(0, Vec::len);
            models.push(object(vec![
                ("id", json!(model.id)),
                ("engine", json!(engine.manifest.id)),
                ("engine_name", json!(engine.manifest.name)),
                ("name", json!(model.name)),
                (
                    "size_description",
                    json!(size_description(model.size_bytes)),
                ),
                ("language_count", json!(languages)),
                (
                    "status",
                    json!(if configured {
                        "ready"
                    } else {
                        "not_configured"
                    }),
                ),
                ("selected", json!(selected)),
                (
                    "downloaded",
                    if local {
                        json!(model.installed)
                    } else {
                        Value::Null
                    },
                ),
                (
                    "loaded",
                    if local {
                        json!(selected && *setup.state() == ModelState::Ready)
                    } else {
                        Value::Null
                    },
                ),
            ]));
        }
    }
    Response::json(200, &json!({ "models": models }))
}

fn size_description(bytes: u64) -> String {
    match bytes {
        0 => String::new(),
        b if b >= 1_000_000_000 => format!("{:.1} GB", b as f64 / 1e9),
        b => format!("{} MB", (b as f64 / 1e6).round().max(1.0)),
    }
}

/// `GET /v1/capabilities`, as on Windows.
fn capabilities(app: &App) -> Response {
    let required = app
        .http_api
        .borrow()
        .auth
        .read()
        .map(|a| a.required)
        .unwrap_or(true);
    let mut endpoints: Vec<&str> = ROUTES.iter().map(|(_, path)| *path).collect();
    endpoints.dedup();
    let routes: Vec<Value> = ROUTES
        .iter()
        .map(|(method, path)| json!({"method": method, "path": path}))
        .collect();
    Response::json(
        200,
        &json!({
            "api_version": API_VERSION,
            "endpoints": endpoints,
            "routes": routes,
            "response_formats": ["json", "text"],
            "max_upload_bytes": MAX_BODY,
            "model_selection": "the engine and model in use",
            "saves_history": false,
            "supports_dictation_control": true,
            "requires_authentication": required,
        }),
    )
}

/// What a request asks of a transcription.
#[derive(Debug, Default)]
struct Options {
    language: Option<String>,
    hints: Vec<String>,
    task: Option<Task>,
    text: bool,
    engine: Option<String>,
    model: Option<String>,
    target_language: Option<String>,
    detect_speakers: bool,
    /// Waits for the engine's model, and downloads it if it is missing.
    await_download: bool,
    /// `false` leaves out the dictionary corrections, as on macOS.
    apply_corrections: Option<bool>,
    /// Writes numbers as digits or leaves them words, whatever Dictation
    /// says, as on macOS.
    normalize_numbers: Option<bool>,
}

/// A request's error answer.
type Refusal = Box<Response>;

fn bad_request(message: &str) -> Refusal {
    Box::new(Response::error(400, message))
}

impl Options {
    /// The names [`Options::set`] reads.
    const NAMES: [&str; 12] = [
        "language",
        "language_hint",
        "language_hints",
        "task",
        "response_format",
        "engine",
        "model",
        "target_language",
        "apply_corrections",
        "normalize_numbers",
        "detect_speakers",
        "await_download",
    ];

    /// Sets an option from a form field, a header without its `x-`, or a
    /// query parameter. Options this app ignores, such as `prompt`, pass.
    fn set(&mut self, name: &str, value: &str) -> Result<(), Refusal> {
        let value = value.trim();
        let text = || (!value.is_empty()).then(|| value.to_owned());
        let boolean = |name: &str| {
            http::parse_bool(value).ok_or_else(|| bad_request(&format!("Invalid '{name}' value")))
        };
        match name {
            "language" => self.language = text(),
            "language_hint" => self.hints.extend(text()),
            "language_hints" => self.hints.extend(
                value
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned),
            ),
            "task" if value.is_empty() => {}
            "task" => self.task = Some(parse_task(value)?),
            "response_format" if value.is_empty() => {}
            "response_format" => self.text = parse_format(value)?,
            "engine" => self.engine = text(),
            "model" => self.model = text(),
            "target_language" => self.target_language = text(),
            "apply_corrections" if !value.is_empty() => {
                self.apply_corrections = Some(boolean(name)?);
            }
            "normalize_numbers" if !value.is_empty() => {
                self.normalize_numbers = Some(boolean(name)?);
            }
            "detect_speakers" if !value.is_empty() => self.detect_speakers = boolean(name)?,
            "await_download" if !value.is_empty() => self.await_download = boolean(name)?,
            _ => {}
        }
        Ok(())
    }

    /// The options of `/v1/transcribe/local-file`, in its JSON body.
    fn from_json(body: &Value) -> Result<Self, Refusal> {
        let mut options = Self::default();
        let string = |name: &str| -> Result<Option<String>, Refusal> {
            match &body[name] {
                Value::Null => Ok(None),
                Value::String(s) => Ok(Some(s.trim().to_owned()).filter(|s| !s.is_empty())),
                _ => Err(bad_request(&format!("Invalid '{name}' value"))),
            }
        };
        let boolean = |name: &str| -> Result<Option<bool>, Refusal> {
            match &body[name] {
                Value::Null => Ok(None),
                Value::Bool(b) => Ok(Some(*b)),
                _ => Err(bad_request(&format!("Invalid '{name}' value"))),
            }
        };
        options.language = string("language")?;
        options.hints = match &body["language_hints"] {
            Value::Null => Vec::new(),
            Value::Array(hints) => hints
                .iter()
                .map(|h| h.as_str().map(|s| s.trim().to_owned()))
                .collect::<Option<Vec<_>>>()
                .ok_or_else(|| bad_request("Invalid 'language_hints' value"))?
                .into_iter()
                .filter(|h| !h.is_empty())
                .collect(),
            _ => return Err(bad_request("Invalid 'language_hints' value")),
        };
        options.task = string("task")?.map(|t| parse_task(&t)).transpose()?;
        if let Some(format) = string("response_format")? {
            options.text = parse_format(&format)?;
        }
        options.engine = string("engine")?;
        options.model = string("model")?;
        options.target_language = string("target_language")?;
        options.apply_corrections = boolean("apply_corrections")?;
        options.normalize_numbers = boolean("normalize_numbers")?;
        options.detect_speakers = boolean("detect_speakers")?.unwrap_or(false);
        options.await_download = boolean("await_download")?.unwrap_or(false);
        Ok(options)
    }
}

fn parse_task(value: &str) -> Result<Task, Refusal> {
    match value {
        "transcribe" => Ok(Task::Transcribe),
        "translate" => Ok(Task::Translate),
        _ => Err(bad_request("Invalid 'task' value")),
    }
}

/// Whether the answer is plain text rather than JSON.
fn parse_format(value: &str) -> Result<bool, Refusal> {
    match value {
        "json" => Ok(false),
        "text" => Ok(true),
        _ => Err(bad_request(
            "Unsupported 'response_format'. TypeWhisper for Linux answers with json or text.",
        )),
    }
}

/// `POST /v1/transcribe`: a multipart form with the file in `file`, or the
/// audio as the body with the options in `X-…` headers (macOS) or in the
/// query (Windows).
async fn transcribe_upload(app: &Rc<App>, request: Request) -> Response {
    let Request { head, body } = request;
    let mut options = Options::default();
    let content_type = head.header("content-type").unwrap_or_default();
    let (audio, extension) = if let Some(boundary) = http::boundary(content_type) {
        let parts = http::parse_multipart(&body, boundary);
        drop(body);
        let (file, form) = match read_form(parts, &head) {
            Ok(form) => form,
            Err(refusal) => return *refusal,
        };
        options = form;
        let extension = file
            .filename
            .as_deref()
            .and_then(|name| name.rsplit_once('.'))
            .map(|(_, ext)| ext.to_owned())
            .or_else(|| file.content_type.as_deref().map(extension_of_type));
        (file.data, extension)
    } else {
        for (name, value) in &head.headers {
            if let Some(name) = name.strip_prefix("x-") {
                let name = name.replace('-', "_");
                if let Err(refusal) = options.set(&name, value) {
                    return *refusal;
                }
            }
        }
        for (name, value) in &head.query {
            if let Err(refusal) = options.set(name, value) {
                return *refusal;
            }
        }
        (body, Some(extension_of_type(content_type)))
    };
    if audio.is_empty() {
        return Response::error(400, "No audio data provided");
    }
    let extension = extension
        .map(|e| e.to_ascii_lowercase())
        .filter(|e| !e.is_empty() && e.len() <= 10 && e.chars().all(|c| c.is_ascii_alphanumeric()))
        .unwrap_or_else(|| "wav".to_owned());
    // Writing up to 256 MiB and waiting for the disk would hold up the window.
    let saved = gio::spawn_blocking(move || save_upload(&audio, &extension))
        .await
        .unwrap_or_else(|_| Err(std::io::Error::other("the writer stopped")));
    let upload = match saved {
        Ok(path) => path,
        Err(error) => {
            return Response::error(500, &format!("The upload could not be saved: {error}"));
        }
    };
    let response = transcribe(app, Source::Upload(upload.clone()), options).await;
    let _ = gio::spawn_blocking(move || std::fs::remove_file(&upload)).await;
    response
}

/// The audio of a multipart form, and the options in its other parts, in
/// their order, with `await_download` from the query, where the command line
/// tools of macOS and Linux send it.
fn read_form(mut parts: Vec<Part>, head: &Head) -> Result<(Part, Options), Refusal> {
    let Some(index) = parts.iter().position(|p| p.name == "file") else {
        return Err(bad_request("Missing 'file' part in multipart form data"));
    };
    let file = parts.remove(index);
    let mut options = Options::default();
    for part in &parts {
        if let Some((name, value)) = form_option(part)? {
            options.set(name, &value)?;
        }
    }
    if let Some(value) = head.query("await_download") {
        options.set("await_download", value)?;
    }
    Ok((file, options))
}

/// The option a form field sets, and its value. Other parts, such as
/// `prompt` or a second file, stay unread, since one can hold most of an
/// upload.
fn form_option(part: &Part) -> Result<Option<(&str, String)>, Refusal> {
    let name = part.name.trim_end_matches("[]");
    if !Options::NAMES.contains(&name) {
        return Ok(None);
    }
    if part.data.len() > MAX_FIELD {
        return Err(bad_request(&format!("Invalid '{name}' value")));
    }
    let value = String::from_utf8_lossy(&part.data).into_owned();
    Ok(Some((name, value)))
}

fn extension_of_type(content_type: &str) -> String {
    let kind = content_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    match kind.as_str() {
        "audio/flac" | "audio/x-flac" => "flac",
        "audio/mpeg" | "audio/mp3" => "mp3",
        "audio/ogg" | "audio/opus" => "ogg",
        _ => "wav",
    }
    .to_owned()
}

fn save_upload(audio: &[u8], extension: &str) -> std::io::Result<PathBuf> {
    let dir = tw_platform::cache_dir()?.join(UPLOADS);
    tw_platform::files::create_private_folder(&dir)?;
    let path = dir.join(format!("{}.{extension}", discovery::new_uuid()?));
    tw_platform::files::write_private(&path, audio)?;
    Ok(path)
}

/// `POST /v1/transcribe/local-file` with `{"path": "/absolute/file.wav", …}`.
async fn transcribe_local_file(app: &Rc<App>, request: &Request) -> Response {
    if request.body.is_empty() {
        return Response::error(400, "Missing JSON body");
    }
    let Ok(body) = serde_json::from_slice::<Value>(&request.body) else {
        return Response::error(400, "Invalid JSON body");
    };
    if !body.is_object() {
        return Response::error(400, "Invalid JSON body");
    }
    let options = match Options::from_json(&body) {
        Ok(options) => options,
        Err(refusal) => return *refusal,
    };
    let Some(path) = body["path"].as_str().map(PathBuf::from) else {
        return Response::error(400, "Missing 'path'");
    };
    if !path.is_absolute() {
        return Response::error(400, "Use an absolute file path");
    }
    if !path.is_file() {
        return Response::error(400, "File not found");
    }
    let mut options = options;
    // The query of the macOS app.
    for (name, value) in &request.head.query {
        if let Err(refusal) = options.set(name, value) {
            return *refusal;
        }
    }
    transcribe(app, Source::File(path), options).await
}

enum Source {
    Upload(PathBuf),
    File(PathBuf),
}

impl Source {
    fn path(&self) -> &Path {
        match self {
            Source::Upload(path) | Source::File(path) => path,
        }
    }
}

/// Why the engine cannot transcribe for a client now, if it cannot.
fn engine_refusal(app: &App) -> Option<Response> {
    let busy = {
        let state = app.state.borrow();
        state.phase != Phase::Idle
            || state.busy
            || state.recovering.is_some()
            || app.http_api.borrow().transcribing
    };
    if busy || discover::restarting(app) || app.setup.borrow().dictating() {
        return Some(Response::error(409, "The transcription engine is busy."));
    }
    let setup = app.setup.borrow();
    if setup.can_dictate() {
        return None;
    }
    let Some(engine) = setup.engine() else {
        return Some(Response::error(
            503,
            "No engine selected. Select an engine in TypeWhisper first.",
        ));
    };
    let id = &engine.manifest.id;
    Some(match setup.state() {
        ModelState::NeedsKey => Response::error(
            409,
            &format!(
                "Engine '{id}' is not configured (missing API key). Add the key in TypeWhisper first."
            ),
        ),
        ModelState::NotDownloaded => match app.restrictions().model_downloads() {
            Some(refusal) => policy_error(refusal),
            None => Response::error(
                409,
                &format!(
                    "The model of engine '{id}' is not downloaded. Download it on Dictation in TypeWhisper first."
                ),
            ),
        },
        ModelState::Searching | ModelState::Loading | ModelState::Downloading(_) => {
            Response::error(503, "The model is loading. Try again in a moment.")
        }
        ModelState::Unavailable(error) | ModelState::Failed(error) => {
            Response::error(503, &format!("No model loaded: {error}"))
        }
        _ => Response::error(503, "No model loaded"),
    })
}

/// Why the managed settings do not let audio go to the engine in use and its
/// model, as File Transcription checks before a batch, or leave no engine
/// to use. A model that is not known yet is not refused here: the request
/// waits for it or hears that it loads, and [`dictation_options`] checks it
/// right before the audio is sent.
fn policy_refusal(app: &App) -> Option<Response> {
    let setup = app.setup.borrow();
    let Some(engine) = setup.engine() else {
        // They refuse every installed engine: the setup says why, as
        // Dictation shows it.
        let engines = setup.engines();
        let refused = !engines.is_empty()
            && engines
                .iter()
                .all(|e| app.engine_refusal(&e.manifest.id).is_some());
        return match setup.state() {
            ModelState::Unavailable(reason) if refused => Some(Response::error(403, reason)),
            _ => None,
        };
    };
    let manifest = &engine.manifest;
    let model = setup.current_model().map(|m| m.id.as_str());
    app.restrictions()
        .audio_so_far(
            &manifest.id,
            &manifest.locality,
            &manifest.categories,
            model,
        )
        .map(policy_error)
}

/// A managed setting's refusal, with 403 as on Windows.
fn policy_error(refusal: crate::managed::Refusal) -> Response {
    Response::error(403, &refusal.text())
}

/// Checks the request's engine and model against those in use. Stage 1
/// transcribes only with them.
fn engine_choice_refusal(app: &App, options: &Options) -> Option<Response> {
    let setup = app.setup.borrow();
    let current = setup.engine().map(|e| e.manifest.id.as_str());
    if let Some(engine) = options.engine.as_deref() {
        let installed = setup.engines().iter().any(|e| e.manifest.id == engine);
        if !installed {
            return Some(Response::error(400, &format!("Unknown engine '{engine}'")));
        }
        // As on macOS, an engine the managed settings refuse gets 403.
        if let Some(refusal) = app.engine_refusal(engine) {
            return Some(policy_error(refusal));
        }
        if current != Some(engine) {
            return Some(Response::error(
                409,
                &format!(
                    "Engine '{engine}' is not the engine in use. TypeWhisper for Linux transcribes with the engine chosen on Dictation."
                ),
            ));
        }
    }
    if let Some(model) = options.model.as_deref() {
        let engine = current.unwrap_or_default();
        if !setup.models().iter().any(|m| m.id == model) {
            return Some(Response::error(
                400,
                &format!("Model '{model}' is not offered by engine '{engine}'"),
            ));
        }
        if let Some(refusal) = setup
            .engine()
            .and_then(|engine| app.audio_refusal(engine, Some(model)))
        {
            return Some(policy_error(refusal));
        }
        if setup.current_model().is_none_or(|m| m.id != model) {
            return Some(Response::error(
                409,
                &format!(
                    "Model '{model}' is not the model in use. TypeWhisper for Linux transcribes with the model chosen on Dictation."
                ),
            ));
        }
    }
    None
}

/// The options for the engine: the request's language and task, else those
/// of Dictation, as on Windows, and the dictionary terms, as on macOS, which
/// [`dictation_options`] may leave out where the audio goes; with the
/// languages of the text for the steps after the engine.
fn engine_options(
    app: &App,
    options: &Options,
) -> Result<(TranscriptionOptions, TextLanguages), Response> {
    let selection = if let Some(language) = &options.language {
        LanguageSelection::Exact(language.clone())
    } else {
        match options.hints.as_slice() {
            [] => app.language_selection(),
            [only] => LanguageSelection::Exact(only.clone()),
            hints => LanguageSelection::Hints(hints.to_vec()),
        }
    };
    let task = options.task.unwrap_or_else(|| app.task());
    let Some(support) = app.spoken_languages() else {
        return Ok(Default::default());
    };
    if options.task == Some(Task::Translate) && !support.supports_translation {
        return Err(Response::error(422, "The model in use cannot translate"));
    }
    let mut sent = languages::options(&selection, task, &support);
    sent.prompt = vocabulary::terms_prompt(app);
    let text_languages = languages::text_languages(&selection, &support, &sent);
    Ok((sent, text_languages))
}

/// The steps of the text, as on macOS: numbers, dates and times as in every
/// transcription, with `normalize_numbers` in place of the setting.
/// Snippets and the other steps of a dictation do not apply.
fn text_steps(app: &App, options: &Options) -> postprocessing::Options {
    let mut steps = text_processing::options(app);
    match options.normalize_numbers {
        Some(false) => steps.numbers = None,
        Some(true) if steps.numbers.is_none() => {
            steps.numbers = Some(postprocessing::minimum_number(&app.settings.borrow()));
        }
        _ => {}
    }
    steps
}

/// The engine's text after the steps of [`text_steps`].
fn normalized_text(
    result: &Value,
    sent: &TranscriptionOptions,
    text_languages: &TextLanguages,
    steps: &postprocessing::Options,
) -> String {
    let source = postprocessing::Source {
        language: text_languages.language.as_deref(),
        language_hints: &text_languages.candidates,
        detected_language: result["language"].as_str().filter(|l| !l.is_empty()),
        translate: sent.translate,
        ..postprocessing::Source::default()
    };
    let text = result["text"].as_str().unwrap_or_default();
    postprocessing::normalize_transcription(text, &source, steps)
        .trim()
        .to_owned()
}

async fn transcribe(app: &Rc<App>, source: Source, options: Options) -> Response {
    if options.language.is_some() && !options.hints.is_empty() {
        return Response::error(400, "Use either 'language' or 'language_hint', not both");
    }
    if options.target_language.is_some() {
        return Response::error(
            501,
            "Translation into other languages is not available in TypeWhisper for Linux yet",
        );
    }
    if options.detect_speakers {
        return Response::error(503, "Speaker detection is not available");
    }
    if let Some(refusal) = engine_choice_refusal(app, &options) {
        return refusal;
    }
    if let Some(refusal) = policy_refusal(app) {
        return refusal;
    }
    if options.await_download {
        await_model(app).await;
        // The user may have chosen another engine or model meanwhile.
        if let Some(refusal) = engine_choice_refusal(app, &options) {
            return refusal;
        }
    }
    if let Some(refusal) = engine_refusal(app).or_else(|| policy_refusal(app)) {
        return refusal;
    }
    // Refuses what the model cannot do before the file is read; the options
    // are worked out again for the model that transcribes.
    if let Err(refusal) = engine_options(app, &options) {
        return refusal;
    }
    // Holds the engine while the file is read, so no dictation starts.
    app.http_api.borrow_mut().transcribing = true;
    let response = transcribe_held(app, source, &options).await;
    app.http_api.borrow_mut().transcribing = false;
    response
}

/// What a transcription with `await_download` does next about the model.
#[derive(Debug, PartialEq)]
enum ModelWait {
    /// Goes on; the engine's refusal says why, if it cannot transcribe.
    Go,
    Wait,
    /// Starts the download, as the model row's button does.
    Download,
}

/// Whether the download that [`ModelWait::Download`] asked for has begun.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Press {
    Unsent,
    Sent,
    Taken,
}

/// With `await_download`, a transcription waits while the engine's model is
/// found, downloaded or loaded, or the engine takes new settings, and
/// downloads a model that is missing, as on macOS and Windows. It does not
/// wait for a key, a failed model or a dictation.
fn model_wait(
    state: &ModelState,
    button: Option<ModelAction>,
    press: Press,
    settled: bool,
) -> ModelWait {
    match state {
        ModelState::Searching | ModelState::Downloading(_) | ModelState::Loading => ModelWait::Wait,
        ModelState::Ready | ModelState::Unloaded if !settled => ModelWait::Wait,
        ModelState::NotDownloaded => match press {
            Press::Unsent if button == Some(ModelAction::Download) => ModelWait::Download,
            // The setup has not taken the press in yet.
            Press::Sent => ModelWait::Wait,
            _ => ModelWait::Go,
        },
        _ => ModelWait::Go,
    }
}

/// Waits, for at most [`MODEL_WAIT`], until the engine's model can
/// transcribe or cannot be had without the user.
async fn await_model(app: &Rc<App>) {
    let deadline = Instant::now() + MODEL_WAIT;
    let mut chosen = engine_and_model(app);
    let mut press = Press::Unsent;
    loop {
        let changed = app.setup_changed();
        // Another engine or model, once they were known: the request's
        // choice is checked again, and its press was for the other model.
        let now = engine_and_model(app);
        let other = |was: &Option<String>, is: &Option<String>| was.is_some() && was != is;
        if other(&chosen.0, &now.0) || other(&chosen.1, &now.1) {
            return;
        }
        chosen = now;
        let (next, request) = {
            let setup = app.setup.borrow();
            if setup.can_dictate() || setup.dictating() {
                return;
            }
            if press == Press::Sent && *setup.state() != ModelState::NotDownloaded {
                press = Press::Taken;
            }
            // A download the managed settings refuse is not asked for.
            let button = setup
                .button()
                .filter(|_| app.restrictions().model_downloads().is_none());
            let next = model_wait(setup.state(), button, press, setup.settled());
            let request = (next == ModelWait::Download)
                .then(|| setup.press_button())
                .flatten();
            (next, request)
        };
        match next {
            ModelWait::Go => return,
            ModelWait::Download => {
                let Some(request) = request else { return };
                press = Press::Sent;
                app.request(request);
            }
            ModelWait::Wait => {}
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return;
        }
        let changed = std::pin::pin!(changed.recv());
        futures_util::future::select(changed, glib::timeout_future(left)).await;
    }
}

/// Reads the audio of a file as the engines take it, through GStreamer as on
/// File Transcription. It blocks until the whole file is read, so it runs on
/// a worker thread. Audio it cannot read gets the answer of the macOS app.
fn read_audio(path: &Path) -> Result<Vec<f32>, Response> {
    match decode::decode(path, &AtomicBool::new(false), |_| {}) {
        Ok(samples) if samples.is_empty() => Err(Response::error(400, "Empty audio data")),
        Ok(samples) => Ok(samples),
        Err(error) => Err(Response::error(
            500,
            &format!("Transcription failed: {error}"),
        )),
    }
}

async fn transcribe_held(app: &Rc<App>, source: Source, options: &Options) -> Response {
    let path = source.path().to_owned();
    let samples = gio::spawn_blocking(move || read_audio(&path))
        .await
        .unwrap_or_else(|_| {
            Err(Response::error(
                500,
                "Transcription failed: the audio could not be read",
            ))
        });
    let samples = match samples {
        Ok(samples) => samples,
        Err(refusal) => return refusal,
    };
    // The engine may have changed while the file was read.
    if !app.setup.borrow().can_dictate() {
        return engine_refusal_after_read(app);
    }
    // The user may have chosen another engine or model meanwhile: the
    // request's choice still has to hold, and the options are those of the
    // model that transcribes.
    if let Some(refusal) = engine_choice_refusal(app, options) {
        return refusal;
    }
    let (engine_options, text_languages) = match engine_options(app, options) {
        Ok(chosen) => chosen,
        Err(refusal) => return refusal,
    };
    let steps = text_steps(app, options);
    let (engine, model) = engine_and_model(app);
    let duration = samples.len() as f64 / f64::from(tw_platform::audio::SAMPLE_RATE);
    let source = app.source();
    let effects = app.setup.borrow_mut().begin_dictation();
    apply_setup(app, effects);
    let plugin = plugin_for_dictation(app, None, false).await;
    // The managed settings may have changed while the file was read or the
    // model loaded. As for a dictation, they apply right before the audio
    // goes to the engine, also to the dictionary terms that go with it.
    let engine_options = match &plugin {
        Ok(_) => match dictation_options(app, engine_options) {
            Ok(sent) => sent,
            Err(refusal) => {
                app.request(SetupRequest::DictationEnded(Ending::Done));
                return policy_error(refusal);
            }
        },
        // Nothing goes to the engine; its error answers.
        Err(_) => engine_options,
    };
    let began = Instant::now();
    let transcribed = gio::spawn_blocking(move || -> Result<(Value, String), CallError> {
        let (plugin, _) = plugin?;
        let mut process = plugin.lock().map_err(|_| CallError::Lost)?;
        let result = process
            .transcribe_with(&samples, &engine_options)
            .map_err(|e| CallError::from_plugin(e, &source))?;
        drop(process);
        let text = normalized_text(&result, &engine_options, &text_languages, &steps);
        Ok((result, text))
    })
    .await
    .unwrap_or(Err(CallError::Lost));
    let processing_time = began.elapsed().as_secs_f64();
    let ending = match &transcribed {
        Err(CallError::NeedsKey) => Ending::NeedsKey,
        Err(CallError::Lost) => Ending::Lost,
        _ => Ending::Done,
    };
    app.request(SetupRequest::DictationEnded(ending));
    let (result, mut text) = match transcribed {
        Ok(transcribed) => transcribed,
        Err(CallError::Failed(error)) => {
            return Response::error(500, &format!("Transcription failed: {error}"));
        }
        Err(CallError::NeedsKey) => {
            return Response::error(409, "An API key is required for transcription.");
        }
        Err(CallError::Lost) => {
            return Response::error(
                500,
                "Transcription failed: the speech model stopped unexpectedly",
            );
        }
    };
    if options.apply_corrections != Some(false) {
        vocabulary::correct(app, std::slice::from_mut(&mut text));
    }
    if options.text {
        return Response::text(200, &text);
    }
    let language = result["language"]
        .as_str()
        .map(str::to_owned)
        .or(engine_options_language(&options.language, &options.hints));
    Response::json(
        200,
        &object(vec![
            ("text", json!(text)),
            ("language", json!(language)),
            ("duration", json!(duration)),
            ("processing_time", json!(processing_time)),
            ("engine", json!(engine)),
            ("model", json!(model)),
        ]),
    )
}

fn engine_options_language(language: &Option<String>, hints: &[String]) -> Option<String> {
    language.clone().or_else(|| match hints {
        [only] => Some(only.clone()),
        _ => None,
    })
}

fn engine_refusal_after_read(app: &App) -> Response {
    // The hold of this request is not the reason.
    app.http_api.borrow_mut().transcribing = false;
    let refusal = engine_refusal(app)
        .unwrap_or_else(|| Response::error(409, "The transcription engine is busy."));
    app.http_api.borrow_mut().transcribing = true;
    refusal
}

/// `POST /v1/dictation/start`, with an optional `{"workflow_id": …}`: that
/// workflow runs for the dictation, whatever its trigger, in place of the
/// one for the app, as on macOS.
fn dictation_start(app: &Rc<App>, request: &Request) -> Response {
    let Ok(requested) = workflow_routes::start_body(&request.body) else {
        return Response::error(400, "Invalid JSON body");
    };
    let idle = {
        let state = app.state.borrow();
        state.phase == Phase::Idle && !state.busy && state.recovering.is_none()
    };
    if !idle || app.http_api.borrow().transcribing {
        return Response::error(409, "Dictation is not idle");
    }
    let workflow = match requested
        .map(|id| workflow_routes::start_workflow(&app.workflows.borrow(), &id))
        .transpose()
    {
        Ok(workflow) => workflow,
        Err(refusal) => return refusal,
    };
    // As on Windows, before the recording starts. The dictation checks again
    // right before its audio goes to the engine, as one of the hotkeys does.
    if let Some(refusal) = policy_refusal(app) {
        return refusal;
    }
    let Ok(id) = discovery::new_uuid() else {
        return Response::error(500, "Failed to reserve dictation session");
    };
    let (engine, model) = engine_and_model(app);
    let (workflow_id, workflow_name) = workflow.unzip();
    match start_recording(app, workflow_id.clone()) {
        Ok(run) => {
            add_session(app, id.clone(), run, engine, model);
            Response::json(
                200,
                &object(vec![
                    ("id", json!(id)),
                    ("status", json!("recording")),
                    ("workflow_id", json!(workflow_id)),
                    ("workflow_name", json!(workflow_name)),
                ]),
            )
        }
        Err(error) => Response::error(409, &error),
    }
}

fn add_session(app: &App, id: String, run: u64, engine: Option<String>, model: Option<String>) {
    let began = glib::DateTime::now_utc()
        .and_then(|now| now.format("%Y-%m-%dT%H:%M:%SZ"))
        .map(|s| s.to_string())
        .unwrap_or_default();
    let mut api = app.http_api.borrow_mut();
    api.sessions.push_back(Session {
        id,
        run,
        state: SessionState::Recording,
        began,
        engine,
        model,
    });
    while api.sessions.len() > KEPT_SESSIONS {
        api.sessions.pop_front();
    }
}

/// `POST /v1/dictation/stop`. It also stops a dictation of the hotkeys,
/// which gets a session then.
fn dictation_stop(app: &Rc<App>) -> Response {
    let run = {
        let state = app.state.borrow();
        if state.phase != Phase::Recording {
            return Response::error(409, "Not recording");
        }
        state.recorder.as_ref().map(|r| r.run)
    };
    let Some(run) = run else {
        return Response::error(409, "Not recording");
    };
    let existing = app
        .http_api
        .borrow()
        .sessions
        .iter()
        .find(|s| s.run == run)
        .map(|s| s.id.clone());
    let id = match existing {
        Some(id) => id,
        None => {
            let Ok(id) = discovery::new_uuid() else {
                return Response::error(500, "Missing active dictation session");
            };
            let (engine, model) = engine_and_model(app);
            add_session(app, id.clone(), run, engine, model);
            id
        }
    };
    stop_recording(Rc::clone(app), false);
    Response::json(200, &json!({"id": id, "status": "stopped"}))
}

/// `GET /v1/dictation/status`, with the workflow for the dictation that
/// runs, as on macOS.
fn dictation_status(app: &App) -> Response {
    let phase = app.state.borrow().phase;
    let state = match phase {
        Phase::Idle => "idle",
        Phase::Recording => "recording",
        Phase::Transcribing => "processing",
    };
    let (_, model) = engine_and_model(app);
    let workflow = (phase != Phase::Idle)
        .then(|| {
            let destination = app.state.borrow().destination.clone();
            let list = app.workflows.borrow();
            workflows::for_dictation(&list, &destination).map(|w| (w.id.clone(), w.name.clone()))
        })
        .flatten();
    let (workflow_id, workflow_name) = workflow.unzip();
    Response::json(
        200,
        &object(vec![
            ("state", json!(state)),
            ("is_recording", json!(phase == Phase::Recording)),
            ("active_model", json!(model)),
            ("active_workflow", json!(workflow_name)),
            ("active_workflow_id", json!(workflow_id)),
        ]),
    )
}

/// `GET /v1/dictation/transcription?id=…`.
fn dictation_transcription(app: &App, request: &Request) -> Response {
    let Some(id) = request
        .head
        .query("id")
        .map(str::trim)
        .filter(|id| discovery::is_uuid(id))
    else {
        return Response::error(400, "Missing or invalid 'id' query parameter");
    };
    let api = app.http_api.borrow();
    let Some(session) = api.sessions.iter().find(|s| s.id.eq_ignore_ascii_case(id)) else {
        return Response::error(404, "Dictation session not found");
    };
    let transcription = match &session.state {
        SessionState::Completed(dictated) => object(vec![
            ("text", json!(dictated.text)),
            ("raw_text", json!(dictated.raw_text)),
            ("timestamp", json!(session.began)),
            ("duration", json!(dictated.duration)),
            ("engine", json!(session.engine.clone().unwrap_or_default())),
            ("model", json!(session.model)),
            (
                "words_count",
                json!(dictated.text.split_whitespace().count()),
            ),
        ]),
        _ => Value::Null,
    };
    let error = match &session.state {
        SessionState::Failed(error) => json!(error),
        _ => Value::Null,
    };
    Response::json(
        200,
        &object(vec![
            ("id", json!(session.id)),
            ("status", json!(session.state.name())),
            ("transcription", transcription),
            ("error", error),
        ]),
    )
}

/// The recording of dictation `run` stopped; its text is on the way.
pub(super) fn recording_stopped(app: &App, run: u64) {
    let mut api = app.http_api.borrow_mut();
    if let Some(session) = api.sessions.iter_mut().find(|s| s.run == run)
        && session.state.open()
    {
        session.state = SessionState::Processing;
    }
}

/// Dictation `run` ended: with what it gave, or why it has no text.
pub(super) fn dictation_finished(app: &App, run: u64, outcome: Result<Dictated, String>) {
    let mut api = app.http_api.borrow_mut();
    if let Some(session) = api.sessions.iter_mut().find(|s| s.run == run)
        && session.state.open()
    {
        session.state = match outcome {
            Ok(dictated) => SessionState::Completed(dictated),
            Err(error) => SessionState::Failed(error),
        };
    }
}

/// Whether a client's transcription holds the engine, so that no dictation
/// may start.
pub(super) fn holds_engine(app: &App) -> bool {
    app.http_api.borrow().transcribing
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_options_of_both_apps() {
        let mut options = Options::default();
        for (name, value) in [
            ("language_hint", "de"),
            ("language_hint", " en "),
            ("task", "translate"),
            ("response_format", "text"),
            ("prompt", "ignored"),
            ("apply_corrections", "false"),
        ] {
            options.set(name, value).unwrap();
        }
        assert_eq!(options.hints, ["de", "en"]);
        assert_eq!(options.task, Some(Task::Translate));
        assert!(options.text);
        assert_eq!(options.apply_corrections, Some(false));
        assert_eq!(options.normalize_numbers, None);
        options.set("normalize_numbers", "0").unwrap();
        assert_eq!(options.normalize_numbers, Some(false));
        assert!(options.set("apply_corrections", "maybe").is_err());
        assert!(options.set("response_format", "srt").is_err());
        assert!(options.set("task", "summarize").is_err());

        let body =
            json!({"path": "/a.wav", "language_hints": ["de", "en"], "apply_corrections": false});
        let options = Options::from_json(&body).unwrap();
        assert_eq!(options.hints, ["de", "en"]);
        assert_eq!(options.apply_corrections, Some(false));
        assert_eq!(
            Options::from_json(&json!({"normalize_numbers": true}))
                .unwrap()
                .normalize_numbers,
            Some(true)
        );
        assert!(Options::from_json(&json!({"apply_corrections": "no"})).is_err());
        assert!(Options::from_json(&json!({"language_hints": "de"})).is_err());
        assert!(
            Options::from_json(&json!({"detect_speakers": true}))
                .unwrap()
                .detect_speakers
        );
    }

    #[test]
    fn writes_numbers_as_the_steps_say_in_the_languages_of_the_text() {
        let result = json!({"text": "  twenty three apples  ", "language": "en"});
        let steps = |numbers| postprocessing::Options {
            numbers,
            keep_short_phrase_punctuation: true,
            punctuation: Default::default(),
            native_punctuation: false,
        };
        let languages = TextLanguages::default();
        let sent = TranscriptionOptions::default();
        let digits = steps(Some(postprocessing::DEFAULT_MINIMUM_NUMBER));
        assert_eq!(
            normalized_text(&result, &sent, &languages, &digits),
            "23 apples"
        );
        assert_eq!(
            normalized_text(&result, &sent, &languages, &steps(None)),
            "twenty three apples"
        );
        // Without a language from the engine, the request's counts.
        let german = TextLanguages {
            language: Some("de".to_owned()),
            candidates: Vec::new(),
        };
        let result = json!({"text": "dreiundzwanzig Äpfel"});
        assert_eq!(
            normalized_text(&result, &sent, &german, &digits),
            "23 Äpfel"
        );
    }

    #[test]
    fn reads_await_download_from_the_query_form_and_json() {
        let mut options = Options::default();
        options.set("await_download", "1").unwrap();
        assert!(options.await_download);
        assert!(options.set("await_download", "later").is_err());
        assert!(
            Options::from_json(&json!({"await_download": true}))
                .unwrap()
                .await_download
        );
        assert!(!Options::from_json(&json!({})).unwrap().await_download);
    }

    #[test]
    fn reads_a_form_with_the_audio_first_in_its_order() {
        // As the command line tool sends it.
        let mut body = Vec::new();
        for (name, value) in [
            ("file", "RIFF"),
            ("language_hint", "de"),
            ("language_hint", "en"),
        ] {
            body.extend(
                format!(
                    "--b\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
                )
                .as_bytes(),
            );
        }
        body.extend(b"--b--\r\n");
        let head = Head {
            query: vec![("await_download".to_owned(), "1".to_owned())],
            ..Head::default()
        };
        let (file, options) = read_form(http::parse_multipart(&body, "b"), &head).unwrap();
        assert_eq!(file.data, b"RIFF");
        assert_eq!(options.hints, ["de", "en"]);
        assert!(options.await_download);
        let no_file = http::parse_multipart(&body[..0], "b");
        assert_eq!(read_form(no_file, &head).unwrap_err().status, 400);
    }

    #[test]
    fn reads_only_the_form_fields_that_set_options() {
        let part = |name: &str, data: Vec<u8>| Part {
            name: name.to_owned(),
            filename: None,
            content_type: None,
            data,
        };
        // A large binary part under another name, or a second file, is
        // passed over without turning it into text.
        let binary = vec![0xff; MAX_FIELD * 4];
        for name in ["prompt", "file"] {
            let unread = part(name, binary.clone());
            assert_eq!(form_option(&unread).unwrap(), None, "{name}");
        }
        // An option's field is short.
        let refused = form_option(&part("language", binary)).unwrap_err();
        assert_eq!(refused.status, 400);
        let hints = part("language_hints[]", b"de,en".to_vec());
        assert_eq!(
            form_option(&hints).unwrap(),
            Some(("language_hints", "de,en".to_owned()))
        );
        let longest = part("model", vec![b'm'; MAX_FIELD]);
        assert!(form_option(&longest).unwrap().is_some());

        // Each name sets its option or refuses a value that does not fit.
        for name in Options::NAMES {
            let mut options = Options::default();
            let before = format!("{options:?}");
            let set = options.set(name, "x");
            assert!(set.is_err() || format!("{options:?}") != before, "{name}");
        }
    }

    #[test]
    fn waits_for_a_model_that_comes_and_downloads_a_missing_one() {
        use ModelState::*;
        let download = Some(ModelAction::Download);
        let wait = |state: ModelState, press, settled| model_wait(&state, download, press, settled);
        for state in [
            Searching,
            Loading,
            Downloading(Some(0.5)),
            Downloading(None),
        ] {
            assert_eq!(wait(state, Press::Unsent, false), ModelWait::Wait);
        }
        // A missing model downloads once; the press takes a moment to arrive.
        assert_eq!(
            wait(NotDownloaded, Press::Unsent, true),
            ModelWait::Download
        );
        assert_eq!(wait(NotDownloaded, Press::Sent, true), ModelWait::Wait);
        // A download that stopped is not repeated.
        assert_eq!(wait(NotDownloaded, Press::Taken, true), ModelWait::Go);
        // The engine takes new settings.
        assert_eq!(wait(Ready, Press::Unsent, false), ModelWait::Wait);
        assert_eq!(wait(Ready, Press::Unsent, true), ModelWait::Go);
        // Nothing to wait for without the user.
        for state in [NeedsKey, Lost, Failed("x".into()), Unavailable("x".into())] {
            assert_eq!(wait(state, Press::Unsent, true), ModelWait::Go);
        }
        // A server engine's setup repeats rather than downloads.
        assert_eq!(
            model_wait(
                &NotDownloaded,
                Some(ModelAction::TryAgain),
                Press::Unsent,
                true
            ),
            ModelWait::Go
        );
    }

    #[test]
    fn names_upload_types_and_sizes() {
        assert_eq!(extension_of_type("audio/flac"), "flac");
        assert_eq!(extension_of_type("application/octet-stream"), "wav");
        assert_eq!(size_description(0), "");
        assert_eq!(size_description(75_000_000), "75 MB");
        assert_eq!(size_description(1_600_000_000), "1.6 GB");
    }

    /// A WAV file with a format chunk in `code` and `bits`, as the macOS and
    /// Windows apps write them, with a list chunk before the samples.
    fn wav(code: u16, bits: u16, channels: u16, rate: u32, data: &[u8]) -> Vec<u8> {
        let block = channels * bits / 8;
        let mut bytes = b"RIFF".to_vec();
        bytes.extend((4 + 24 + 12 + 8 + data.len() as u32).to_le_bytes());
        bytes.extend(b"WAVEfmt \x10\0\0\0");
        bytes.extend(code.to_le_bytes());
        bytes.extend(channels.to_le_bytes());
        bytes.extend(rate.to_le_bytes());
        bytes.extend((rate * u32::from(block)).to_le_bytes());
        bytes.extend(block.to_le_bytes());
        bytes.extend(bits.to_le_bytes());
        bytes.extend(b"LIST\x04\0\0\0abcd");
        bytes.extend(b"data");
        bytes.extend((data.len() as u32).to_le_bytes());
        bytes.extend(data);
        bytes
    }

    fn le<const N: usize>(samples: impl IntoIterator<Item = [u8; N]>) -> Vec<u8> {
        samples.into_iter().flatten().collect()
    }

    /// Reads `bytes` as an upload named `name`.
    fn read_upload(name: &str, bytes: &[u8]) -> Result<Vec<f32>, Response> {
        let dir = std::env::temp_dir().join(format!("tw-api-audio-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(name);
        std::fs::write(&path, bytes).unwrap();
        let read = read_audio(&path);
        let _ = std::fs::remove_file(&path);
        read
    }

    #[track_caller]
    fn assert_samples(read: Result<Vec<f32>, Response>, expected: &[f32]) {
        let Ok(samples) = read else {
            panic!("not read");
        };
        assert_eq!(samples.len(), expected.len(), "{samples:?}");
        for (sample, expected) in samples.iter().zip(expected) {
            assert!((sample - expected).abs() < 1e-4, "{samples:?}");
        }
    }

    #[test]
    fn reads_the_files_and_sample_formats_it_read_before_gstreamer() {
        let i16s = |s: &[i16]| le(s.iter().map(|s| s.to_le_bytes()));
        assert_samples(
            read_upload("16.wav", &wav(1, 16, 1, 16_000, &i16s(&[0, 16384, -16384]))),
            &[0.0, 0.5, -0.5],
        );
        // 8-bit samples are unsigned.
        assert_samples(
            read_upload("8.wav", &wav(1, 8, 1, 16_000, &[128, 192])),
            &[0.0, 0.5],
        );
        let s24 = [0x00, 0x00, 0x40, 0x00, 0x00, 0xC0];
        assert_samples(
            read_upload("24.wav", &wav(1, 24, 1, 16_000, &s24)),
            &[0.5, -0.5],
        );
        let s32 = le([1i32 << 30, -(1 << 30)].map(i32::to_le_bytes));
        assert_samples(
            read_upload("32.wav", &wav(1, 32, 1, 16_000, &s32)),
            &[0.5, -0.5],
        );
        let f64s = le([0.25f64, -0.25].map(f64::to_le_bytes));
        assert_samples(
            read_upload("f64.wav", &wav(3, 64, 1, 16_000, &f64s)),
            &[0.25, -0.25],
        );
        // Stereo is mixed down: left 0.5, right 0.25.
        let stereo = le([0.5f32, 0.25, 0.5, 0.25].map(f32::to_le_bytes));
        assert_samples(
            read_upload("stereo.wav", &wav(3, 32, 2, 16_000, &stereo)),
            &[0.375, 0.375],
        );

        // The extensible format names the real one at the start of its
        // subformat GUID.
        let mut extensible = b"RIFF\x3e\0\0\0WAVEfmt \x28\0\0\0".to_vec();
        extensible.extend(0xFFFEu16.to_le_bytes());
        extensible.extend(1u16.to_le_bytes());
        extensible.extend(16_000u32.to_le_bytes());
        extensible.extend(32_000u32.to_le_bytes());
        extensible.extend(2u16.to_le_bytes());
        extensible.extend(16u16.to_le_bytes());
        extensible.extend(22u16.to_le_bytes());
        extensible.extend(16u16.to_le_bytes());
        extensible.extend(4u32.to_le_bytes());
        extensible.extend(b"\x01\0\0\0\0\0\x10\0\x80\0\0\xaa\0\x38\x9b\x71");
        extensible.extend(b"data\x02\0\0\0");
        extensible.extend(16384i16.to_le_bytes());
        assert_samples(read_upload("extensible.wav", &extensible), &[0.5]);

        // Files written while recording may give no size for their samples,
        // or a wrong one; the samples run to the end of the file.
        let halves = le([16384i16; 2].map(i16::to_le_bytes));
        for size in [0, u32::MAX] {
            let mut unknown = wav(1, 16, 1, 16_000, &halves);
            let at = unknown.len() - halves.len() - 4;
            unknown[at..at + 4].copy_from_slice(&size.to_le_bytes());
            assert_samples(read_upload("recording.wav", &unknown), &[0.5, 0.5]);
        }

        // A Sun AU file, as libsndfile read it: 16-bit big-endian samples.
        let mut au = b".snd".to_vec();
        for field in [24u32, 8, 3, 16_000, 1] {
            au.extend(field.to_be_bytes());
        }
        for sample in [0i16, 16384, -16384, 16384] {
            au.extend(sample.to_be_bytes());
        }
        assert_samples(read_upload("tone.au", &au), &[0.0, 0.5, -0.5, 0.5]);
    }

    #[track_caller]
    fn assert_refused(read: Result<Vec<f32>, Response>, status: u16, message: &str) {
        let Err(response) = read else {
            panic!("read");
        };
        let body: Value = serde_json::from_slice(&response.body).unwrap();
        assert_eq!(response.status, status, "{body}");
        let text = body["error"]["message"].as_str().unwrap_or_default();
        assert!(text.starts_with(message), "{text}");
    }

    #[test]
    fn answers_audio_it_cannot_read_as_the_macos_app_does() {
        let failed = "Transcription failed: ";
        let words = "These are no sounds, only words in a file.\n".repeat(50);
        assert_refused(read_upload("words.wav", words.as_bytes()), 500, failed);
        assert_refused(read_upload("cut.wav", b"RIFF\x04\0\0\0WAVE"), 500, failed);
        // A WAV file cut off in its samples keeps what is there.
        let mut cut = wav(1, 16, 1, 16_000, &le([16384i16; 4].map(i16::to_le_bytes)));
        cut.truncate(cut.len() - 3);
        assert_samples(read_upload("short.wav", &cut), &[0.5, 0.5]);
        // A format chunk that claims 4 GiB is not read into memory.
        let mut huge = wav(1, 16, 1, 16_000, &[0; 8]);
        huge[16..20].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_refused(read_upload("huge.wav", &huge), 500, failed);
        assert_refused(
            read_upload("silent.wav", &wav(1, 16, 1, 16_000, &[])),
            400,
            "Empty audio data",
        );
        assert_refused(read_upload("empty.wav", &[]), 500, failed);
        assert_refused(read_audio(Path::new("/nonexistent/gone.wav")), 500, failed);
    }

    #[test]
    fn leaves_out_what_is_missing() {
        assert_eq!(
            object(vec![("a", json!(1)), ("b", Value::Null)]),
            json!({"a": 1})
        );
    }
}
