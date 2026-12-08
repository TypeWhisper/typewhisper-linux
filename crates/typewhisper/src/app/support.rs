//! Support diagnostics, as on macOS and Windows: the Error Log, the
//! diagnostic log on Advanced, and the support report that both export.
//! Nothing here holds API keys, dictated text or audio.

use std::rc::Rc;
use std::time::Instant;

use adw::prelude::*;
use gtk::{gio, glib};
use serde_json::{Map, Value, json};
use tw_platform::i18n::{tr, tr_with};
use tw_platform::settings::{self, Settings};
use tw_plugin_host::{Incompatible, Origin};

use super::{App, Phase, http_api, is_gnome, microphone};
use crate::APP_ID;
use crate::diagnostics::error_log::{Category, ErrorLog};
use crate::diagnostics::log::{DiagnosticLog, Preferences};
use crate::diagnostics::{self, report};
use crate::dictionary::Kind;
use crate::engine_setup::ModelState;
use crate::hotkeys::{Action as Hotkey, Notice};

const VERSION: &str = env!("CARGO_PKG_VERSION");
/// The newest lines of the diagnostic log that the report takes.
const REPORT_LOG_LINES: usize = 500;
/// The portals whose versions the report names.
const PORTALS: &[&str] = &[
    "RemoteDesktop",
    "GlobalShortcuts",
    "Clipboard",
    "InputCapture",
    "FileChooser",
    "OpenURI",
    "Background",
    "Settings",
];
const PORTAL_TIMEOUT_MS: i32 = 2000;

pub(super) struct Support {
    errors: ErrorLog,
    log: DiagnosticLog,
    /// The model's state as the log last named it, so that each change
    /// shows once.
    model_state: Option<ModelState>,
    started: Instant,
}

impl Support {
    pub(super) fn new(settings: &Settings) -> Self {
        Self {
            errors: ErrorLog::load(),
            log: DiagnosticLog::open(Preferences::load(settings)),
            model_state: None,
            started: Instant::now(),
        }
    }
}

/// Connects the Error Log window and the rows on Advanced, and notes the
/// start in the diagnostic log.
pub(super) fn start(app: &Rc<App>, application: &adw::Application) {
    let advanced = &app.ui.advanced;
    let preferences = app.support.borrow().log.preferences();
    advanced.show_diagnostic_log(preferences.enabled, preferences.retention_days);
    advanced.keep_log.connect_active_notify(glib::clone!(
        #[weak]
        app,
        move |_| configure_log(&app)
    ));
    advanced.retention.connect_selected_notify(glib::clone!(
        #[weak]
        app,
        move |_| configure_log(&app)
    ));
    advanced.error_log.connect_clicked(glib::clone!(
        #[weak]
        app,
        move |_| show_error_log(&app, None)
    ));
    advanced.export_report.connect_clicked(glib::clone!(
        #[weak]
        app,
        move |_| export_report(&app, Place::Settings)
    ));
    advanced.export_log.connect_clicked(glib::clone!(
        #[weak]
        app,
        move |_| export_log(&app)
    ));
    advanced.delete_log.connect_clicked(glib::clone!(
        #[weak]
        app,
        move |_| delete_log(&app)
    ));
    let error_log = &app.ui.error_log;
    error_log.export.connect_clicked(glib::clone!(
        #[weak]
        app,
        move |_| export_report(&app, Place::ErrorLog)
    ));
    error_log.clear.connect_clicked(glib::clone!(
        #[weak]
        app,
        move |_| clear_errors(&app)
    ));
    let open = gio::SimpleAction::new("error-log", None);
    open.connect_activate(glib::clone!(
        #[weak]
        app,
        move |_, _| show_error_log(&app, None)
    ));
    application.add_action(&open);
    // The retention also applies while nothing is written.
    glib::timeout_add_seconds_local(
        60 * 60,
        glib::clone!(
            #[weak]
            app,
            #[upgrade_or]
            glib::ControlFlow::Break,
            move || {
                app.support.borrow_mut().log.prune_if_due();
                glib::ControlFlow::Continue
            }
        ),
    );
    let executable = std::env::current_exe().ok();
    event(
        app,
        "app.started",
        &[
            ("version", VERSION),
            ("packaging", report::packaging(executable.as_deref())),
            ("arch", std::env::consts::ARCH),
            ("desktop", &desktop()),
            ("session", &session_type()),
        ],
    );
}

/// Notes an event in the diagnostic log, if it is kept.
pub(super) fn event(app: &App, event: &str, data: &[(&str, &str)]) {
    app.support.borrow_mut().log.write(event, None, data);
}

/// Notes an event with how long it took.
pub(super) fn timed(app: &App, event: &str, elapsed: std::time::Duration, data: &[(&str, &str)]) {
    let elapsed = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
    app.support
        .borrow_mut()
        .log
        .write(event, Some(elapsed), data);
}

/// Adds an error to the Error Log, as the macOS app does with each error it
/// shows.
pub(super) fn record_error(app: &App, message: &str, category: Category) {
    {
        let mut support = app.support.borrow_mut();
        if let Err(error) = support.errors.add(message, category, None) {
            eprintln!("typewhisper: writing the error log: {error}");
        }
        support
            .log
            .write("error.recorded", None, &[("category", category.value())]);
    }
    if app.ui.error_log.window.is_visible() {
        app.ui.error_log.show(app.support.borrow().errors.entries());
    }
}

/// Notes a change of the model's state; a failure goes to the Error Log.
pub(super) fn model_changed(app: &App, model: &ModelState) {
    let seen = app
        .support
        .borrow()
        .model_state
        .as_ref()
        .is_some_and(|seen| same_state(seen, model));
    if seen {
        return;
    }
    let token = state_token(model);
    let (engine, model_id) = {
        let setup = app.setup.borrow();
        (
            setup.engine().map(|e| e.manifest.id.clone()),
            setup.current_model().map(|m| m.id.clone()),
        )
    };
    {
        let mut support = app.support.borrow_mut();
        support.model_state = Some(model.clone());
        support.log.write(
            "model.state",
            None,
            &[
                ("state", token),
                ("engine", engine.as_deref().unwrap_or_default()),
                ("model", model_id.as_deref().unwrap_or_default()),
            ],
        );
    }
    match model {
        ModelState::Failed(error) | ModelState::Unavailable(error) => {
            record_error(app, error, Category::Plugin);
        }
        ModelState::Lost => record_error(
            app,
            &tr("The speech model stopped unexpectedly."),
            Category::Plugin,
        ),
        _ => {}
    }
}

/// Opens the Error Log window. `token` comes with a click in the status
/// menu and lets the window take the focus.
pub(super) fn show_error_log(app: &App, token: Option<String>) {
    super::setup::window_opened(app);
    app.ui.error_log.show(app.support.borrow().errors.entries());
    let window = &app.ui.error_log.window;
    if let Some(token) = token {
        window.set_startup_id(&token);
    }
    window.present();
}

fn clear_errors(app: &Rc<App>) {
    let cleared = app.support.borrow_mut().errors.clear();
    if let Err(error) = cleared {
        app.ui.error_log.toast(&tr_with(
            "The error log could not be cleared: {error}",
            &[("error", &error.to_string())],
        ));
    }
    app.ui.error_log.show(app.support.borrow().errors.entries());
}

/// Saves the switch and the retention on Advanced and applies them: turning
/// the log off deletes it.
fn configure_log(app: &Rc<App>) {
    let advanced = &app.ui.advanced;
    let preferences = Preferences {
        enabled: advanced.keep_log.is_active(),
        retention_days: advanced.retention_days(),
    };
    if preferences == app.support.borrow().log.preferences() {
        return;
    }
    let saved = app.settings.borrow_mut().set_values(vec![
        (settings::DIAGNOSTIC_LOG_ENABLED, json!(preferences.enabled)),
        (
            settings::DIAGNOSTIC_LOG_RETENTION_DAYS,
            json!(preferences.retention_days),
        ),
    ]);
    if let Err(error) = saved {
        app.toast(&tr_with(
            "The setting could not be saved: {error}",
            &[("error", &error.to_string())],
        ));
    }
    let applied = app.support.borrow_mut().log.configure(preferences);
    if let Err(error) = applied {
        app.toast(&tr_with(
            "The diagnostic log could not be cleaned up: {error}",
            &[("error", &error.to_string())],
        ));
    }
    advanced.show_diagnostic_log(preferences.enabled, preferences.retention_days);
}

fn delete_log(app: &Rc<App>) {
    let deleted = app.support.borrow_mut().log.delete();
    match deleted {
        Ok(()) => app.toast(&tr("Diagnostic log deleted.")),
        Err(error) => app.toast(&tr_with(
            "The diagnostic log could not be deleted: {error}",
            &[("error", &error.to_string())],
        )),
    }
}

/// Where an export was started, which shows how it went.
#[derive(Clone, Copy)]
enum Place {
    Settings,
    ErrorLog,
}

impl Place {
    fn window(self, app: &App) -> gtk::Window {
        match self {
            Place::Settings => app.ui.window.window.clone().upcast(),
            Place::ErrorLog => app.ui.error_log.window.clone().upcast(),
        }
    }

    fn toast(self, app: &App, text: &str) {
        match self {
            Place::Settings => app.toast(text),
            Place::ErrorLog => app.ui.error_log.toast(text),
        }
    }
}

/// Asks where to save, with `name` offered.
async fn save_as(window: &gtk::Window, title: &str, name: &str, kind: &str) -> Option<gio::File> {
    let filter = gtk::FileFilter::new();
    filter.set_name(Some(kind));
    filter.add_suffix(name.rsplit('.').next().unwrap_or_default());
    let filters = gio::ListStore::new::<gtk::FileFilter>();
    filters.append(&filter);
    let dialog = gtk::FileDialog::builder()
        .title(title)
        .modal(true)
        .initial_name(name)
        .filters(&filters)
        .default_filter(&filter)
        .build();
    // Closing the dialog is no error.
    dialog.save_future(Some(window)).await.ok()
}

/// "Export Diagnostics": a JSON report for support, as on macOS.
fn export_report(app: &Rc<App>, place: Place) {
    let window = place.window(app);
    glib::spawn_future_local(glib::clone!(
        #[strong]
        app,
        async move {
            let name = report::file_name(&diagnostics::now_iso8601());
            let Some(file) =
                save_as(&window, &tr("Export Diagnostics"), &name, &tr("JSON files")).await
            else {
                return;
            };
            let Some(path) = file.path() else {
                return;
            };
            let contents = build_report(&app).await;
            let target = path.clone();
            let written = gio::spawn_blocking(move || report::write(&target, &contents))
                .await
                .unwrap_or_else(|_| Err(std::io::Error::other("the export stopped")));
            let file_name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            match written {
                Ok(()) => {
                    event(&app, "diagnostics.exported", &[("kind", "report")]);
                    place.toast(
                        &app,
                        &tr_with("Diagnostics exported to {file}", &[("file", &file_name)]),
                    );
                }
                Err(error) => place.toast(
                    &app,
                    &tr_with(
                        "The diagnostics could not be exported: {error}",
                        &[("error", &error.to_string())],
                    ),
                ),
            }
        }
    ));
}

/// "Export…" on the diagnostic log: its lines within the retention, after a
/// line that names the app and the desktop.
fn export_log(app: &Rc<App>) {
    let window = app.ui.window.window.clone().upcast::<gtk::Window>();
    glib::spawn_future_local(glib::clone!(
        #[strong]
        app,
        async move {
            let now = diagnostics::now_iso8601();
            let name = report::file_name(&now)
                .replace("typewhisper-diagnostics-", "typewhisper-diagnostic-log-")
                .replace(".json", ".jsonl");
            let Some(file) = save_as(
                &window,
                &tr("Export Diagnostic Log"),
                &name,
                &tr("Log files"),
            )
            .await
            else {
                return;
            };
            let Some(path) = file.path() else {
                return;
            };
            let executable = std::env::current_exe().ok();
            let header = json!({
                "time": now,
                "event": "log.exported",
                "data": {
                    "version": VERSION,
                    "packaging": report::packaging(executable.as_deref()),
                    "arch": std::env::consts::ARCH,
                    "desktop": desktop(),
                    "session": session_type(),
                },
            });
            let exported = app.support.borrow().log.export(&path, &header);
            let file_name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            match exported {
                Ok(_) => {
                    event(&app, "diagnostics.exported", &[("kind", "log")]);
                    app.toast(&tr_with(
                        "Diagnostic log exported to {file}",
                        &[("file", &file_name)],
                    ));
                }
                Err(error) => app.toast(&tr_with(
                    "The diagnostic log could not be exported: {error}",
                    &[("error", &error.to_string())],
                )),
            }
        }
    ));
}

/// The desktop, such as `GNOME` or `KDE`.
fn desktop() -> String {
    std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default()
}

/// `wayland` or `x11`.
fn session_type() -> String {
    std::env::var("XDG_SESSION_TYPE").unwrap_or_default()
}

/// Whether the log already named `model`: a failure with another message
/// is a change, a download's progress is not.
fn same_state(seen: &ModelState, model: &ModelState) -> bool {
    match (seen, model) {
        (ModelState::Downloading(_), ModelState::Downloading(_)) => true,
        _ => seen == model,
    }
}

/// The model's state as one word, for the log and the report.
fn state_token(state: &ModelState) -> &'static str {
    match state {
        ModelState::Searching => "searching",
        ModelState::Loading => "loading",
        ModelState::Downloading(_) => "downloading",
        ModelState::NotDownloaded => "notDownloaded",
        ModelState::Unavailable(_) => "unavailable",
        ModelState::Failed(_) => "failed",
        ModelState::Lost => "lost",
        ModelState::NeedsKey => "needsKey",
        ModelState::Ready => "ready",
        ModelState::Unloaded => "unloaded",
    }
}

fn notice_token(notice: &Notice) -> &'static str {
    match notice {
        Notice::None => "none",
        Notice::Waiting => "waiting",
        Notice::NotSetUp => "notSetUp",
        Notice::Failed(_) => "failed",
        Notice::Missing => "missing",
        Notice::NoKey => "noKey",
        Notice::Taken(_) => "taken",
        Notice::Paused(_) => "paused",
    }
}

fn origin_token(origin: Origin) -> &'static str {
    match origin {
        Origin::Development => "development",
        Origin::Catalog => "catalog",
        Origin::AddOn => "addOn",
        Origin::Package => "package",
    }
}

fn incompatible_token(incompatible: &Incompatible) -> &'static str {
    match incompatible {
        Incompatible::Protocol(_) => "protocol",
        Incompatible::HostVersion(_) => "hostVersion",
        Incompatible::Architecture(_) => "architecture",
    }
}

/// The version of each portal the desktop offers; `null` for one it lacks.
async fn portal_versions(bus: &gio::DBusConnection) -> Value {
    let mut versions = Map::new();
    for portal in PORTALS {
        let interface = format!("org.freedesktop.portal.{portal}");
        let reply = bus
            .call_future(
                Some("org.freedesktop.portal.Desktop"),
                "/org/freedesktop/portal/desktop",
                "org.freedesktop.DBus.Properties",
                "Get",
                Some(&(interface.as_str(), "version").to_variant()),
                Some(glib::VariantTy::new("(v)").expect("a valid type")),
                gio::DBusCallFlags::NONE,
                PORTAL_TIMEOUT_MS,
            )
            .await;
        let version = reply
            .ok()
            .and_then(|reply| reply.child_value(0).as_variant())
            .and_then(|value| value.get::<u32>());
        versions.insert((*portal).to_owned(), json!(version));
    }
    Value::Object(versions)
}

/// GNOME Shell's version and the TypeWhisper extension's state, as GNOME
/// Shell reports them. The Flatpak sandbox may not ask.
async fn gnome_shell(bus: &gio::DBusConnection) -> Value {
    let version = bus
        .call_future(
            Some("org.gnome.Shell"),
            "/org/gnome/Shell",
            "org.freedesktop.DBus.Properties",
            "Get",
            Some(&("org.gnome.Shell", "ShellVersion").to_variant()),
            Some(glib::VariantTy::new("(v)").expect("a valid type")),
            gio::DBusCallFlags::NONE,
            PORTAL_TIMEOUT_MS,
        )
        .await
        .ok()
        .and_then(|reply| reply.child_value(0).as_variant())
        .and_then(|value| value.get::<String>());
    let extension = super::setup::extension_info(bus).await;
    json!({
        "version": version,
        "extensionState": extension.state,
        "extensionVersion": extension.version,
    })
}

/// The support report: the app, the system and desktop, the portals, the
/// permissions, hotkeys, the engine, the API server, plugins, the
/// microphones, the known settings, the managed settings, counts of History,
/// the dictionary and the snippets, the Error Log and the diagnostic log.
async fn build_report(app: &Rc<App>) -> Value {
    let bus = app
        .ui
        .window
        .window
        .application()
        .and_then(|a| a.dbus_connection());
    let (portals, shell) = match &bus {
        Some(bus) => (
            portal_versions(bus).await,
            if is_gnome() {
                gnome_shell(bus).await
            } else {
                Value::Null
            },
        ),
        None => (Value::Null, Value::Null),
    };
    let home = glib::home_dir();
    let executable = std::env::current_exe().ok();
    let packaging = report::packaging(executable.as_deref());
    let typing_approved = app.typing_approved();
    let (default_microphone, microphones) = microphone::menu(app);
    let state = app.state.borrow();
    let hotkeys = app.hotkeys.borrow();
    let setup = app.setup.borrow();
    let support = app.support.borrow();
    let settings = app.settings.borrow();

    let bridge = state.bridge.as_ref();
    let notice = hotkeys.notice();
    let actions: Map<String, Value> = Hotkey::ALL
        .iter()
        .map(|action| (action.id().to_owned(), json!(hotkeys.row(*action).keys)))
        .collect();
    let model = setup.state();
    let engine = setup.engine().map(|e| e.manifest.id.clone());
    let plugins: Vec<Value> = state
        .plugins
        .iter()
        .map(|plugin| {
            let manifest = &plugin.manifest;
            json!({
                "id": manifest.id,
                "name": manifest.name,
                "version": manifest.version,
                "enabled": settings.plugin_enabled(&manifest.id),
                "compatible": plugin.is_compatible(),
                "incompatibility": plugin.incompatible.as_ref().map(incompatible_token),
                "origin": origin_token(plugin.origin),
                "categories": manifest.categories,
                "locality": manifest.locality,
                "selectedEngine": engine.as_deref() == Some(manifest.id.as_str()),
            })
        })
        .collect();
    let selected_microphone = microphones
        .iter()
        .find(|m| m.selected)
        .map(|m| m.label.clone());
    let inputs: Vec<Value> = microphones
        .iter()
        .map(|m| json!({"name": m.label, "connected": m.connected, "selected": m.selected}))
        .collect();
    let errors: Vec<Value> = support
        .errors
        .entries()
        .iter()
        .map(|e| e.to_json())
        .collect();
    let lines = support.log.snapshot();
    let log_lines = &lines[lines.len().saturating_sub(REPORT_LOG_LINES)..];
    let history_records = super::usage::history_records(app);
    let policy = super::managed::report(app);
    // `null` while a file cannot be read, as on Windows, so that a count of
    // nothing is not taken for an empty dictionary.
    let (dictionary_terms, dictionary_corrections) = {
        let dictionary = app.vocabulary.dictionary.borrow();
        let count = |kind| {
            dictionary.load_error().is_none().then(|| {
                dictionary
                    .entries()
                    .iter()
                    .filter(|e| e.kind() == kind)
                    .count()
            })
        };
        (count(Kind::Term), count(Kind::Correction))
    };
    let (snippet_count, enabled_snippets) = {
        let snippets = app.vocabulary.snippets.borrow();
        let readable = snippets.load_error().is_none();
        let all = snippets.all();
        (
            readable.then_some(all.len()),
            readable.then(|| all.iter().filter(|s| s.enabled()).count()),
        )
    };
    let locale = std::env::var("LC_ALL")
        .ok()
        .filter(|v| !v.is_empty())
        .or_else(|| std::env::var("LANG").ok())
        .filter(|v| diagnostics::log::is_token(v));

    json!({
        "schemaVersion": report::SCHEMA_VERSION,
        "exportedAt": diagnostics::now_iso8601(),
        "app": {
            "version": VERSION,
            "appId": APP_ID,
            "packaging": packaging,
            "isDevelopment": packaging == "development",
            "debugBuild": cfg!(debug_assertions),
            "uptimeSeconds": support.started.elapsed().as_secs(),
            "dataFolder": tw_platform::data_dir().ok().map(|p| report::path_hint(&p, &home)),
            "stateFolder": tw_platform::state_dir().ok().map(|p| report::path_hint(&p, &home)),
        },
        "system": {
            "release": report::system_release(),
            "kernel": report::kernel(),
            "architecture": std::env::consts::ARCH,
            "locale": locale,
            "timeZone": glib::TimeZone::local().identifier().to_string(),
        },
        "session": report::session(),
        "portals": portals,
        "gnomeShell": shell,
        "permissions": {
            "portalConnected": state.connection.is_some(),
            "portalError": state.portal_error,
            "typingApproved": typing_approved,
            "accessibilityBus": state.focused_field.is_some(),
        },
        "desktopIntegration": {
            "extensionShown": bridge.is_some_and(|b| b.extension_shown()),
            "extensionShowsMenu": bridge.is_some_and(|b| b.extension_shows_menu()),
            "kwinScript": state.kwin_script,
            "kglobalaccel": state.kglobalaccel.is_some(),
            "trayIcon": state.tray.is_some(),
            "overlay": state.overlay.is_some(),
        },
        "hotkeys": {
            "paused": hotkeys.is_paused(),
            "notice": notice_token(&notice),
            "configurable": hotkeys.configurable(),
            "dictationKey": hotkeys.dictation_key(),
            "actions": actions,
        },
        "model": {
            "selectedProviderId": engine,
            "selectedModelId": setup.current_model().map(|m| m.id.clone()),
            "state": state_token(model),
            "isModelReady": matches!(model, ModelState::Ready | ModelState::Unloaded),
            "error": match model {
                ModelState::Failed(error) | ModelState::Unavailable(error) => Some(error.clone()),
                _ => None,
            },
            "dictating": state.phase != Phase::Idle,
        },
        "api": http_api::report(app, &settings),
        "processMemory": {
            "residentSizeBytes": report::resident_memory(),
        },
        "audio": {
            "defaultInputName": default_microphone,
            "selectedInputName": selected_microphone,
            "inputs": inputs,
        },
        "plugins": plugins,
        "workflows": report::workflows(
            &app.workflows.borrow(),
            super::workflows::default_model(app).as_ref(),
        ),
        "settings": report::settings(&settings),
        "policy": policy,
        "counts": {
            "historyRecords": history_records,
            "dictionaryTerms": dictionary_terms,
            "dictionaryCorrections": dictionary_corrections,
            "snippets": snippet_count,
            "enabledSnippets": enabled_snippets,
            "errorEntries": errors.len(),
            "recoveryRecordings": state.recordings.len(),
            "diagnosticLogLines": lines.len(),
        },
        "errors": errors,
        "diagnosticLog": log_lines,
    })
}

#[cfg(test)]
mod tests {
    use super::{ModelState, same_state};

    #[test]
    fn a_new_failure_message_is_a_change() {
        let unavailable = |m: &str| ModelState::Unavailable(m.to_owned());
        assert!(!same_state(&unavailable("first"), &unavailable("second")));
        assert!(same_state(&unavailable("first"), &unavailable("first")));
        let failed = |m: &str| ModelState::Failed(m.to_owned());
        assert!(!same_state(&failed("first"), &failed("second")));
        assert!(!same_state(&unavailable("first"), &failed("first")));
        assert!(same_state(
            &ModelState::Downloading(Some(0.1)),
            &ModelState::Downloading(None)
        ));
        assert!(same_state(&ModelState::Ready, &ModelState::Ready));
        assert!(!same_state(&ModelState::Ready, &ModelState::Unloaded));
    }
}
