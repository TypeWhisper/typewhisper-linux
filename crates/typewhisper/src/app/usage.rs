//! History and Statistics, as on macOS: what the app keeps of each
//! dictation, the two pages, the History window, and Home's activity and
//! recent transcriptions.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, SystemTime};

use adw::prelude::*;
use gtk::{gio, glib};
use serde_json::json;
use tw_platform::i18n::{tr, tr_with};
use tw_platform::settings;
use tw_plugin_host::InstalledPlugin;

use super::{App, bind_setting, support};
use crate::announce::Urgency;
use crate::backup;
use crate::diagnostics::error_log::Category;
use crate::engine_setup::ModelInfo;
use crate::history::{self, History, Record, Retention, Timestamp};
use crate::history_window::{Entry, HistoryWindow, Request};
use crate::pages::home::Recent;
use crate::shell_bridge::FocusedApp;
use crate::statistics::{self, Day, Report, Statistics, Use};
use crate::window;

/// How often entries past their time are removed while the app runs; it
/// also does so at the start, as on macOS.
const PURGE_INTERVAL: Duration = Duration::from_secs(60 * 60);
/// How many entries Home shows, as on macOS.
const RECENT: usize = 3;
/// The first-party engines, by name, for entries whose plugin is gone.
const ENGINE_NAMES: [(&str, &str); 4] = [
    ("com.typewhisper.parakeet", "NVIDIA Parakeet"),
    ("com.typewhisper.whisper-cpp", "Whisper"),
    ("com.typewhisper.groq", "Groq"),
    ("com.typewhisper.openai-compatible", "OpenAI Compatible"),
];

/// History, the statistics, and the History window once it was opened.
pub struct Usage {
    /// Also read and changed by the local API.
    pub(super) history: RefCell<History>,
    statistics: RefCell<Statistics>,
    window: RefCell<Option<Rc<HistoryWindow>>>,
    /// The day the statistics shown end with.
    shown_day: Cell<Option<Day>>,
}

impl Usage {
    /// Reads both from `dir`, the app's data folder.
    pub fn new(dir: &Path) -> Self {
        Self {
            history: RefCell::new(History::load(dir)),
            statistics: RefCell::new(Statistics::load(dir)),
            window: RefCell::default(),
            shown_day: Cell::default(),
        }
    }
}

/// Where a dictation came from, as History and the statistics keep it:
/// the app it was for and who transcribed it, as they were when it began.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Origin {
    /// The app's desktop ID, without `.desktop`.
    pub app_id: Option<String>,
    pub app_name: Option<String>,
    /// The engine's plugin ID.
    pub engine: String,
    /// The model's name.
    pub model: Option<String>,
}

impl Origin {
    pub fn new(
        focused: &FocusedApp,
        engine: Option<&InstalledPlugin>,
        model: Option<&ModelInfo>,
    ) -> Self {
        let app_id = app_id(&focused.app_id);
        let app_name = app_id.as_deref().map(app_name);
        Self {
            app_id,
            app_name,
            engine: engine.map(|e| e.manifest.id.clone()).unwrap_or_default(),
            model: model.map(|m| m.name.clone()).filter(|n| !n.is_empty()),
        }
    }

    /// A recovery recording transcribed again, which macOS keeps under its
    /// own app, named "Dictation Recovery".
    pub fn recovered(engine: Option<&InstalledPlugin>, model: Option<&ModelInfo>) -> Self {
        Self {
            app_id: Some(crate::APP_ID.to_owned()),
            app_name: Some(tr("Dictation Recovery")),
            ..Self::new(&FocusedApp::default(), engine, model)
        }
    }
}

/// The desktop ID the desktop reports, as History keeps it. GNOME Shell
/// names windows without a desktop file `window:<n>`, which says nothing.
fn app_id(reported: &str) -> Option<String> {
    let id = reported.trim();
    let id = id.strip_suffix(".desktop").unwrap_or(id);
    (!id.is_empty() && !id.starts_with("window:")).then(|| id.to_owned())
}

/// The app's name from its desktop file, or else made from its ID. Each
/// app is looked up once while the app runs.
fn app_name(id: &str) -> String {
    thread_local! {
        static NAMES: RefCell<HashMap<String, String>> = RefCell::default();
    }
    NAMES.with_borrow_mut(|names| {
        names
            .entry(id.to_owned())
            .or_insert_with(|| {
                let desktop = format!("{id}.desktop");
                gio::AppInfo::all()
                    .into_iter()
                    .find(|info| info.id().is_some_and(|i| i == desktop.as_str()))
                    .map(|info| info.display_name().to_string())
                    .filter(|name| !name.trim().is_empty())
                    .unwrap_or_else(|| name_from_id(id))
            })
            .clone()
    })
}

/// `org.gnome.TextEditor` gives `TextEditor`, `google-chrome` gives
/// `Google Chrome`.
fn name_from_id(id: &str) -> String {
    let last = id.rsplit('.').next().unwrap_or(id);
    last.split(['-', '_'])
        .filter(|word| !word.is_empty())
        .map(|word| {
            let mut chars = word.chars();
            match chars.next() {
                Some(first) => first.to_uppercase().chain(chars).collect(),
                None => String::new(),
            }
        })
        .collect::<Vec<String>>()
        .join(" ")
}

/// What a dictation gave, for History and the statistics.
pub struct Dictated {
    /// The text as it went out.
    pub text: String,
    /// The engine's text before the steps after it, which macOS keeps as
    /// the original; the text itself when nothing came after the engine.
    pub raw: Option<String>,
    /// The spoken language, as the user chose it or the engine found it.
    pub language: Option<String>,
    pub seconds: f64,
    /// The recording, when History keeps recordings.
    pub audio: Option<Vec<f32>>,
    pub origin: Origin,
}

/// A language code as the engines report it, such as `de` or `pt-BR`, not
/// a name such as `German`.
pub fn language_code(language: &str) -> Option<String> {
    let code = language.trim();
    let (base, region) = match code.split_once(['-', '_']) {
        Some((base, region)) => (base, Some(region)),
        None => (code, None),
    };
    let plain = (2..=3).contains(&base.len()) && base.chars().all(|c| c.is_ascii_lowercase());
    let region_ok = region
        .is_none_or(|r| (2..=4).contains(&r.len()) && r.chars().all(|c| c.is_ascii_alphanumeric()));
    (plain && region_ok).then(|| code.to_owned())
}

/// Whether History keeps dictations.
fn enabled(app: &App) -> bool {
    app.settings.borrow().bool(settings::HISTORY_ENABLED, true)
}

/// How many entries History holds, for the support report.
pub fn history_records(app: &App) -> usize {
    app.usage.history.borrow().records().len()
}

/// History's entries as a settings backup holds them.
pub fn history_for_backup(app: &App) -> Vec<backup::HistoryEntry> {
    app.usage
        .history
        .borrow()
        .records()
        .iter()
        .map(backup::HistoryEntry::from_record)
        .collect()
}

/// Adds the entries of a settings backup that History does not have yet,
/// and counts them in the statistics, as on macOS. Gives how many were
/// added, and how many were skipped for their age or as already there.
pub fn import_history(
    app: &Rc<App>,
    entries: &[backup::HistoryEntry],
) -> std::io::Result<(usize, usize, usize)> {
    let cutoff = backup::retention_cutoff(retention(app), Timestamp::now());
    let changes = backup::history_changes(app.usage.history.borrow().records(), entries, cutoff);
    let skipped = (changes.skipped_by_retention, changes.skipped_as_duplicate);
    let added = changes.added;
    if added.is_empty() {
        return Ok((0, skipped.0, skipped.1));
    }
    app.usage.history.borrow_mut().add_all(added.clone())?;
    let uses: Vec<Use> = added
        .iter()
        .map(|record| Use {
            time: record.timestamp,
            words: record.words_count,
            seconds: record.duration_seconds,
            app_id: record.app_bundle_identifier.as_deref(),
            app_name: record.app_name.as_deref(),
            engine: &record.engine_used,
            model: record.model_used.as_deref(),
        })
        .collect();
    if let Err(error) = app.usage.statistics.borrow_mut().record_all(&uses) {
        eprintln!("typewhisper: saving the usage statistics: {error}");
    }
    refresh_history(app);
    refresh_statistics(app);
    Ok((added.len(), skipped.0, skipped.1))
}

/// Whether History keeps a dictation's recording with it.
pub fn keeps_audio(app: &App) -> bool {
    let settings = app.settings.borrow();
    settings.bool(settings::HISTORY_ENABLED, true)
        && settings.bool(settings::SAVE_AUDIO_WITH_HISTORY, false)
}

fn retention(app: &App) -> Retention {
    Retention::from_value(
        app.settings
            .borrow()
            .integer(settings::HISTORY_RETENTION_DAYS),
    )
}

/// Counts a dictation in the statistics, and keeps it in History while it
/// is on. As on macOS, the statistics count it either way.
pub fn record_dictation(app: &Rc<App>, dictated: Dictated) {
    let Some(record) = count(app, &dictated) else {
        return;
    };
    match dictated.audio {
        None => {
            add(app, record);
        }
        Some(samples) => {
            // Before the work waits: History deleted meanwhile drops it.
            let begun = begin(app);
            let app = Rc::clone(app);
            glib::spawn_future_local(async move {
                add_with_audio(&app, record, samples, begun).await;
            });
        }
    }
}

/// Counts a recovery recording that was transcribed again, and keeps it in
/// History while it is on, as macOS does with the step "Recovered
/// recording". Recovery then says so, as on macOS, and opens the entry.
/// `recorded_at` is when the recording ended. False when History could
/// not save the entry, so the recording stays for another try.
pub async fn record_recovered(
    app: &Rc<App>,
    mut dictated: Dictated,
    recorded_at: SystemTime,
) -> bool {
    // History is off: as on macOS, the recording has served its purpose.
    let Some(mut record) = count(app, &dictated) else {
        return true;
    };
    record
        .extra
        .insert(PIPELINE_STEPS.into(), json!([tr("Recovered recording")]));
    let id = record.id.clone();
    let added = match dictated.audio.take() {
        None => add(app, record),
        Some(samples) => {
            let begun = begin(app);
            add_with_audio(app, record, samples, begun).await
        }
    };
    if matches!(added, Added::Kept | Added::WithoutAudio) {
        app.ui.recovery.show_saved(&id, recorded_at);
        app.announce(&tr("Saved to History"), Urgency::Normal);
    }
    // The recording stays when History could not save the text or the
    // recording it was to keep; History deleted meanwhile lets it go.
    matches!(added, Added::Kept | Added::Dropped)
}

/// The field of an entry that names the steps after the engine, as macOS
/// writes it.
const PIPELINE_STEPS: &str = "pipelineSteps";

/// Counts a dictation in the statistics and gives its History entry, while
/// History is on and the dictation has text.
fn count(app: &Rc<App>, dictated: &Dictated) -> Option<Record> {
    let time = Timestamp::now();
    let text = dictated.text.trim();
    if text.is_empty() {
        return None;
    }
    let origin = &dictated.origin;
    let counted = app.usage.statistics.borrow_mut().record(&Use {
        time,
        words: history::word_count(text),
        seconds: dictated.seconds,
        app_id: origin.app_id.as_deref(),
        app_name: origin.app_name.as_deref(),
        engine: &origin.engine,
        model: origin.model.as_deref(),
    });
    if let Err(error) = counted {
        eprintln!("typewhisper: saving the usage statistics: {error}");
    }
    refresh_statistics(app);
    if !enabled(app) {
        return None;
    }
    let raw = dictated.raw.as_deref().map_or(text, str::trim);
    let mut record = Record::new(time, raw, text, &origin.engine);
    record.app_name = origin.app_name.clone();
    record.app_bundle_identifier = origin.app_id.clone();
    record.duration_seconds = dictated.seconds;
    record.language = dictated.language.clone();
    record.model_used = origin.model.clone();
    Some(record)
}

/// Where History keeps recordings, and its generation: an entry begun now
/// is dropped when History is deleted before it is added.
fn begin(app: &App) -> (PathBuf, u64) {
    let history = app.usage.history.borrow();
    (history.audio_dir().to_path_buf(), history.generation())
}

/// Writes the entry's recording off the main thread, then adds the entry,
/// unless History was deleted since `begun`.
async fn add_with_audio(
    app: &Rc<App>,
    mut record: Record,
    samples: Vec<f32>,
    (audio_dir, generation): (PathBuf, u64),
) -> Added {
    let id = record.id.clone();
    let written = gio::spawn_blocking(move || History::write_audio(&audio_dir, &id, &samples))
        .await
        .unwrap_or_else(|_| Err(std::io::Error::other("the audio writer stopped")));
    let with_audio = match written {
        Ok(name) => {
            record.audio_file_name = Some(name);
            true
        }
        // The text counts more than its recording.
        Err(error) => {
            eprintln!("typewhisper: saving a recording for History: {error}");
            false
        }
    };
    // History may have been deleted while the recording was written.
    let added = app.usage.history.borrow_mut().add_begun(record, generation);
    match added_to_history(app, added) {
        Added::Kept if !with_audio => Added::WithoutAudio,
        added => added,
    }
}

/// Adds the entry.
fn add(app: &Rc<App>, record: Record) -> Added {
    let added = app.usage.history.borrow_mut().add(record).map(|()| true);
    added_to_history(app, added)
}

/// What became of an entry for History.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Added {
    Kept,
    /// Kept without the recording, which could not be written.
    WithoutAudio,
    /// History was deleted while the recording was written.
    Dropped,
    /// History could not be saved.
    Failed,
}

/// Says when History could not keep an entry, and shows History anew.
fn added_to_history(app: &Rc<App>, added: std::io::Result<bool>) -> Added {
    let kept = match &added {
        Ok(true) => Added::Kept,
        Ok(false) => Added::Dropped,
        Err(_) => Added::Failed,
    };
    if let Err(error) = &added {
        eprintln!("typewhisper: saving History: {error}");
    }
    if let Some(text) = not_added(&added) {
        app.notice(&text);
        // The dictation goes on, so no other entry names this failure. The
        // macOS app keeps only failed dictations in the Error Log.
        support::record_error(app, &text, Category::General);
    }
    // Not when History was deleted while the recording was written.
    if !matches!(added, Ok(false)) {
        refresh_history(app);
    }
    kept
}

/// What the toast and the Error Log say about a dictation that History
/// could not keep. Nothing when it did, or when History was deleted
/// meanwhile.
fn not_added(added: &std::io::Result<bool>) -> Option<String> {
    let error = added.as_ref().err()?;
    Some(tr_with(
        "The transcription could not be saved to History: {error}",
        &[("error", &error.to_string())],
    ))
}

/// Wires up History & Sync, Statistics, Home's activity and recent
/// transcriptions, and removes entries past their time, now and every hour.
pub fn start(app: &Rc<App>) {
    purge(app);
    let weak = Rc::downgrade(app);
    glib::timeout_add_local(PURGE_INTERVAL, move || {
        let Some(app) = weak.upgrade() else {
            return glib::ControlFlow::Break;
        };
        purge(&app);
        glib::ControlFlow::Continue
    });
    // Week, Month and the current streak end today.
    refresh_at_midnight(app);
    app.ui.window.window.connect_is_active_notify(glib::clone!(
        #[weak]
        app,
        move |window| {
            if window.is_active() {
                refresh_on_new_day(&app);
            }
        }
    ));

    let page = &app.ui.history;
    {
        let settings = app.settings.borrow();
        page.show(
            settings.bool(settings::HISTORY_ENABLED, true),
            settings.bool(settings::SAVE_AUDIO_WITH_HISTORY, false),
            retention(app),
        );
    }
    bind_setting(app, &page.enabled, settings::HISTORY_ENABLED, true);
    bind_setting(
        app,
        &page.save_audio,
        settings::SAVE_AUDIO_WITH_HISTORY,
        false,
    );
    page.enabled.connect_active_notify(glib::clone!(
        #[weak]
        app,
        move |row| app.ui.history.show_enabled(row.is_active())
    ));
    page.retention.connect_selected_notify(glib::clone!(
        #[weak]
        app,
        move |_| {
            let chosen = app.ui.history.chosen_retention();
            if chosen == retention(&app) {
                return;
            }
            let saved = app
                .settings
                .borrow_mut()
                .set_integer(settings::HISTORY_RETENTION_DAYS, chosen.value());
            match saved {
                // As on macOS, older entries go as soon as the choice is made.
                Ok(()) => purge(&app),
                Err(error) => app.notice(&tr_with(
                    "The setting could not be saved: {error}",
                    &[("error", &error.to_string())],
                )),
            }
        }
    ));
    page.open.connect_clicked(glib::clone!(
        #[weak]
        app,
        move |_| open_window(&app, None, None)
    ));
    page.delete.connect_activated(glib::clone!(
        #[weak]
        app,
        move |_| {
            glib::spawn_future_local(delete_all(app));
        }
    ));

    app.ui
        .statistics
        .period
        .connect_active_name_notify(glib::clone!(
            #[weak]
            app,
            move |_| refresh_statistics(&app)
        ));
    app.ui
        .advanced
        .clear_statistics
        .connect_activated(glib::clone!(
            #[weak]
            app,
            move |_| {
                glib::spawn_future_local(clear_statistics(app));
            }
        ));

    let home = &app.ui.home;
    home.view_statistics.connect_clicked(glib::clone!(
        #[weak]
        app,
        move |_| app.present(Some(window::STATISTICS), None)
    ));
    home.view_history.connect_clicked(glib::clone!(
        #[weak]
        app,
        move |_| open_window(&app, None, None)
    ));
    let weak = Rc::downgrade(app);
    home.connect_recent(move |recent| {
        let Some(app) = weak.upgrade() else {
            return;
        };
        match recent {
            Recent::Open(id) => open_window(&app, Some(&id), None),
            Recent::Copy(id) => {
                let text = app
                    .usage
                    .history
                    .borrow()
                    .get(&id)
                    .map(|r| r.final_text.clone());
                if let Some(text) = text {
                    app.ui.window.window.clipboard().set_text(&text);
                    app.notice(&tr("Copied to clipboard"));
                }
            }
        }
    });

    app.ui.recovery.open_saved.connect_clicked(glib::clone!(
        #[weak]
        app,
        move |_| {
            let id = app.ui.recovery.saved_entry();
            open_window(&app, id.as_deref(), None);
        }
    ));

    let open = gio::SimpleAction::new("open-history", None);
    open.connect_activate(glib::clone!(
        #[weak]
        app,
        move |_, _| open_window(&app, None, None)
    ));
    if let Some(application) = app.ui.window.window.application() {
        application.add_action(&open);
    }

    refresh_history(app);
    refresh_statistics(app);
}

/// Removes the entries older than the retention allows.
fn purge(app: &Rc<App>) {
    let removed = app
        .usage
        .history
        .borrow_mut()
        .purge(retention(app), Timestamp::now());
    match removed {
        Ok(0) => {}
        Ok(_) => refresh_history(app),
        Err(error) => eprintln!("typewhisper: removing old History entries: {error}"),
    }
}

/// Opens the History window, with the entry `id` if it is given.
pub fn open_window(app: &Rc<App>, id: Option<&str>, token: Option<String>) {
    super::setup::window_opened(app);
    let window = app.usage.window.borrow().clone();
    let window = match window {
        Some(window) => window,
        None => {
            let Some(application) = app.ui.window.window.application() else {
                return;
            };
            let Ok(application) = application.downcast::<adw::Application>() else {
                return;
            };
            let window = HistoryWindow::new(&application);
            let weak = Rc::downgrade(app);
            window.connect_requests(move |request| {
                weak.upgrade().is_some_and(|app| handle(&app, request))
            });
            window.update(entries(app));
            *app.usage.window.borrow_mut() = Some(Rc::clone(&window));
            window
        }
    };
    window.present(id, token);
}

/// Saves an edit or deletion from the window. False when that failed.
fn handle(app: &Rc<App>, request: Request) -> bool {
    let changed = match &request {
        Request::SaveText { id, text } => app
            .usage
            .history
            .borrow_mut()
            .set_text(id, text, Timestamp::now())
            .map(|_| ()),
        Request::Delete(ids) => app.usage.history.borrow_mut().delete(ids),
    };
    let saved = match changed {
        Ok(()) => true,
        Err(error) => {
            eprintln!("typewhisper: saving History: {error}");
            let text = tr_with(
                "History could not be saved: {error}",
                &[("error", &error.to_string())],
            );
            app.notice(&text);
            false
        }
    };
    refresh_history(app);
    saved
}

/// Asks, then deletes every entry, as "Delete History" does on macOS.
async fn delete_all(app: Rc<App>) {
    let dialog = adw::AlertDialog::builder()
        .heading(tr("Delete All History?"))
        .body(tr(
            "This deletes all history stored on this computer. This cannot be undone.",
        ))
        .default_response("cancel")
        .close_response("cancel")
        .build();
    dialog.add_responses(&[("cancel", &tr("Cancel")), ("delete", &tr("Delete"))]);
    dialog.set_response_appearance("delete", adw::ResponseAppearance::Destructive);
    let response = dialog.choose_future(Some(&app.ui.window.window)).await;
    if response != "delete" {
        return;
    }
    let cleared = app.usage.history.borrow_mut().clear();
    match cleared {
        Ok(()) => app.notice(&tr("History deleted.")),
        Err(error) => {
            eprintln!("typewhisper: deleting History: {error}");
            app.notice(&tr("History could not be deleted."));
        }
    }
    refresh_history(&app);
}

/// Asks, then clears the statistics, as on macOS. History stays.
async fn clear_statistics(app: Rc<App>) {
    let dialog = adw::AlertDialog::builder()
        .heading(tr("Clear Usage Statistics?"))
        .body(tr(
            "This will permanently delete aggregate word, app, time-saved, and activity statistics. Transcription history entries are unchanged.",
        ))
        .default_response("cancel")
        .close_response("cancel")
        .build();
    dialog.add_responses(&[
        ("cancel", &tr("Cancel")),
        ("clear", &tr("Clear Statistics")),
    ]);
    dialog.set_response_appearance("clear", adw::ResponseAppearance::Destructive);
    let response = dialog.choose_future(Some(&app.ui.window.window)).await;
    if response != "clear" {
        return;
    }
    let cleared = app.usage.statistics.borrow_mut().clear();
    if let Err(error) = cleared {
        eprintln!("typewhisper: clearing the usage statistics: {error}");
        app.notice(&tr_with(
            "The statistics could not be cleared: {error}",
            &[("error", &error.to_string())],
        ));
    }
    refresh_statistics(&app);
}

/// The engine's name: its plugin's, or a first-party engine's, or its ID.
fn engine_name(plugins: &[InstalledPlugin], id: &str) -> String {
    if let Some(plugin) = plugins.iter().find(|p| p.manifest.id == id) {
        return plugin.manifest.name.clone();
    }
    ENGINE_NAMES
        .iter()
        .find(|(known, _)| *known == id)
        .map(|(_, name)| (*name).to_owned())
        .unwrap_or_else(|| id.to_owned())
}

fn entries(app: &App) -> Vec<Entry> {
    let plugins = app.state.borrow().plugins.clone();
    let history = app.usage.history.borrow();
    history
        .records()
        .iter()
        .map(|record| Entry {
            audio: history.audio_path(record),
            engine: engine_name(&plugins, &record.engine_used),
            record: record.clone(),
        })
        .collect()
}

/// Shows History as it is now, on Home and in the window.
pub fn refresh_history(app: &Rc<App>) {
    {
        let history = app.usage.history.borrow();
        let recent: Vec<&Record> = history.records().iter().take(RECENT).collect();
        app.ui.home.show_recent(&recent);
        // Recovery no longer points to an entry that went.
        let saved = app.ui.recovery.saved_entry();
        if saved.is_some_and(|id| history.get(&id).is_none()) {
            app.ui.recovery.forget_saved();
        }
    }
    let window = app.usage.window.borrow().clone();
    if let Some(window) = window {
        window.update(entries(app));
    }
}

/// Shows the statistics of the chosen period, on Statistics and Home.
pub fn refresh_statistics(app: &Rc<App>) {
    let (today, _) = statistics::local(Timestamp::now());
    let report = report(app, today);
    app.ui.statistics.show(&report);
    app.ui
        .home
        .show_activity(report.has_any_data, &report.summary);
    app.usage.shown_day.set(Some(today));
}

/// Shows the statistics anew once the date has changed since they were
/// shown.
fn refresh_on_new_day(app: &Rc<App>) {
    let (today, _) = statistics::local(Timestamp::now());
    if app.usage.shown_day.get() != Some(today) {
        refresh_statistics(app);
    }
}

/// Shows the statistics anew after each midnight while the app runs. The
/// timer does not count the time the computer sleeps, so the window also
/// checks the date when it is activated.
fn refresh_at_midnight(app: &Rc<App>) {
    let weak = Rc::downgrade(app);
    glib::timeout_add_local_once(statistics::until_next_day(Timestamp::now()), move || {
        if let Some(app) = weak.upgrade() {
            refresh_on_new_day(&app);
            // Today and Yesterday move in the History window too.
            let window = app.usage.window.borrow().clone();
            if let Some(window) = window {
                window.refresh();
            }
            refresh_at_midnight(&app);
        }
    });
}

fn report(app: &App, today: Day) -> Report {
    let plugins = app.state.borrow().plugins.clone();
    let period = app.ui.statistics.chosen_period();
    app.usage.statistics.borrow().report(
        period,
        today,
        |id, name| match (name, id) {
            (Some(name), _) => name.to_owned(),
            (None, Some(id)) => app_name(id),
            (None, None) => tr("Unknown"),
        },
        |engine, model| match model {
            Some(model) => model.to_owned(),
            None => engine_name(&plugins, engine),
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_ids_lose_their_suffix() {
        assert_eq!(
            app_id("org.gnome.TextEditor.desktop").as_deref(),
            Some("org.gnome.TextEditor")
        );
        assert_eq!(app_id("firefox").as_deref(), Some("firefox"));
        assert_eq!(app_id("window:12"), None);
        assert_eq!(app_id("  "), None);
    }

    #[test]
    fn names_come_from_the_id_without_a_desktop_file() {
        assert_eq!(name_from_id("org.gnome.TextEditor"), "TextEditor");
        assert_eq!(name_from_id("google-chrome"), "Google Chrome");
        assert_eq!(name_from_id("firefox"), "Firefox");
    }

    #[test]
    fn only_language_codes_count() {
        assert_eq!(language_code("de").as_deref(), Some("de"));
        assert_eq!(language_code("pt-BR").as_deref(), Some("pt-BR"));
        assert_eq!(language_code("yue").as_deref(), Some("yue"));
        assert_eq!(language_code("German"), None);
        assert_eq!(language_code("german"), None);
        assert_eq!(language_code(""), None);
    }

    #[test]
    fn engines_are_named_after_their_plugin_or_known_name() {
        assert_eq!(engine_name(&[], "com.typewhisper.groq"), "Groq");
        assert_eq!(engine_name(&[], "org.example.engine"), "org.example.engine");
    }

    #[test]
    fn a_dictation_history_could_not_keep_is_named_once() {
        let dir =
            std::env::temp_dir().join(format!("tw-usage-{}", gtk::glib::uuid_string_random()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut history = History::load(&dir);
        // A folder in place of the temporary file stops the write, as a
        // read-only folder does.
        std::fs::create_dir(dir.join(format!("{}.tmp", history::FILE))).unwrap();
        let added = history
            .add(Record::new(Timestamp::now(), "Hello", "Hello", "engine"))
            .map(|()| true);
        let error = added.as_ref().unwrap_err().to_string();
        assert_eq!(
            not_added(&added),
            Some(format!(
                "The transcription could not be saved to History: {error}"
            ))
        );
        assert!(history.records().is_empty());
        // Kept, or History was deleted meanwhile.
        assert_eq!(not_added(&Ok(true)), None);
        assert_eq!(not_added(&Ok(false)), None);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
