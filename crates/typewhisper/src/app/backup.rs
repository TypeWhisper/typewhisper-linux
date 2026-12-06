//! Backup & Restore and Your Data on Advanced, and the backups of the HTTP
//! API: a settings backup in the macOS app's format ([`crate::backup`]),
//! the archive of all data, and deleting it all ([`crate::user_data`]).

use std::cell::Cell;
use std::collections::HashSet;
use std::path::PathBuf;
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gio, glib};
use serde_json::Value;
use tw_platform::i18n::{n_, tr, tr_with};
use tw_platform::secrets::{LICENSE_OWNER, SecretError};
use tw_plugin_host::Origin;

use super::license::{self, Released};
use super::{App, Phase, http_api, installer, recorder, usage, workflows};
use crate::APP_ID;
use crate::backup::{self, Backup, Category, Mode, Outcome};
use crate::backup_dialog::{self, Chosen, Purpose};
use crate::history::Timestamp;
use crate::{restart, sounds, user_data, window};

thread_local! {
    /// A backup is made or imported, or the data exported or deleted.
    static BUSY: Cell<bool> = const { Cell::new(false) };
    /// "Delete All Data" runs, and the app quits once it is done.
    static ERASING: Cell<bool> = const { Cell::new(false) };
}

/// Whether "Delete All Data" runs, so that no dictation starts that quitting
/// would cut off, and whose recovery audio would go with the data.
pub(super) fn erasing() -> bool {
    ERASING.get()
}

const README: &str = "TypeWhisper data export

settings-backup.json
  Workflows, dictionary, snippets, installed plugins, transcription history
  and preferences, in the format of the macOS app. Import it under
  Settings > Advanced > Import Settings, on Linux or on a Mac.

config/
  settings.json: every stored preference of the app and its plugins.

data/
  History with saved audio, usage statistics, workflows, dictionary,
  snippets, dictation recovery audio, imported sounds, plugin data such as
  plugin settings, and the error log.

state/
  The diagnostic log and what the app keeps between its starts.

Not included: provider API keys and license keys (stored in the desktop's
keyring), the local API token, downloaded or imported models and installed
plugins.
";

/// The Flatpak's command, which the Background portal runs.
const FLATPAK_COMMAND: &str = "typewhisper";
const AUTOSTART_REASON: &str =
    n_("TypeWhisper starts when you log in, so the dictation hotkeys work right away.");
/// An activation that Polar did not end when the data was deleted. Its key
/// stays in the keyring, so the key entered again takes the same activation.
const LICENSE_NOT_RELEASED: &str = n_(
    "The license could not be released on the license server, so this computer's activation stays on your license account. Remove it in Polar's customer portal, or enter the key under License again and deactivate it there.",
);

pub(super) fn start(app: &Rc<App>) {
    let page = &app.ui.advanced;
    page.export_settings.connect_clicked(glib::clone!(
        #[weak]
        app,
        move |_| export_settings(&app)
    ));
    page.import_settings.connect_clicked(glib::clone!(
        #[weak]
        app,
        move |_| import_settings(&app)
    ));
    page.export_all_data.connect_clicked(glib::clone!(
        #[weak]
        app,
        move |_| export_all_data(&app)
    ));
    page.delete_all_data.connect_activated(glib::clone!(
        #[weak]
        app,
        move |_| confirm_delete(&app)
    ));
}

fn set_busy(app: &App, busy: bool) {
    BUSY.set(busy);
    app.ui.advanced.show_data_busy(busy);
}

/// Everything there is to back up, before the user picks categories.
pub(super) fn current(app: &App) -> Backup {
    let settings = app.settings.borrow();
    let plugins = app
        .state
        .borrow()
        .plugins
        .iter()
        .filter(|plugin| plugin.origin != Origin::Development)
        .map(|plugin| backup::Plugin {
            id: plugin.manifest.id.clone(),
            name: plugin.manifest.name.clone(),
            version: plugin.manifest.version.clone(),
            was_enabled: settings.plugin_enabled(&plugin.manifest.id),
        })
        .collect();
    let workflows = app.workflows.borrow();
    let dictionary = app.vocabulary.dictionary.borrow();
    let snippets = app.vocabulary.snippets.borrow();
    backup::build(backup::Sources {
        now: Timestamp::now(),
        workflows: workflows.all(),
        dictionary: dictionary.entries(),
        snippets: snippets.all(),
        plugins,
        history: usage::history_for_backup(app),
        settings: &settings,
    })
}

/// Whether a sound of a backup is here, as the Mac checks it.
fn sound_available(stored: &str, available: &sounds::Available) -> bool {
    let choice = sounds::Choice::from_stored(stored);
    if choice.stored() != stored {
        return false;
    }
    match &choice {
        sounds::Choice::None => true,
        sounds::Choice::Bundled(name) => sounds::BUNDLED.iter().any(|b| b.name == name),
        sounds::Choice::System(name) => available.system.contains(name),
        sounds::Choice::Custom(name) => available.custom.contains(name),
    }
}

/// Imports `backup` as the Mac does, with what this app has.
pub(super) fn import(app: &Rc<App>, backup: &Backup, mode: Mode) -> Outcome {
    let mut outcome = Outcome::default();

    if !backup.workflows.is_empty() {
        let now = workflows::now();
        let changes = backup::workflow_changes(
            app.workflows.borrow().all(),
            &backup.workflows,
            mode,
            &now,
            workflows::new_id,
        );
        let updated = changes.updated.len();
        let mut added = 0;
        let mut full = 0;
        let changed = workflows::change(app, |all| {
            for workflow in changes.updated {
                all.replace(workflow);
            }
            for workflow in changes.added {
                match all.add(workflow) {
                    Ok(()) => added += 1,
                    Err(_) => full += 1,
                }
            }
            Ok(())
        });
        match changed {
            Ok(()) => {
                outcome.workflows_imported = added;
                outcome.workflows_updated = updated;
                outcome.workflows_skipped = changes.skipped + full;
            }
            Err(error) => {
                outcome.workflows_skipped = backup.workflows.len();
                outcome.failures.push(error);
            }
        }
    }

    if !backup.dictionary_entries.is_empty() {
        let values: Vec<Value> = backup
            .dictionary_entries
            .iter()
            .map(backup::DictionaryEntry::to_value)
            .collect();
        let imported = app
            .vocabulary
            .dictionary
            .borrow_mut()
            .import_values(&values);
        outcome.dictionary_imported = imported.imported;
        outcome.dictionary_skipped = imported.skipped;
        if imported.imported > 0 {
            if let Err(error) = app.vocabulary.dictionary.borrow().save() {
                outcome.failures.push(tr_with(
                    "The dictionary could not be saved: {error}",
                    &[("error", &error.to_string())],
                ));
            }
            app.ui.dictionary.show_entries();
        }
    }

    if !backup.snippets.is_empty() {
        let values: Vec<Value> = backup
            .snippets
            .iter()
            .map(backup::SnippetEntry::to_value)
            .collect();
        let imported = app.vocabulary.snippets.borrow_mut().import_values(&values);
        outcome.snippets_imported = imported.imported;
        outcome.snippets_skipped = imported.skipped;
        if imported.imported > 0 {
            if let Err(error) = app.vocabulary.snippets.borrow().save() {
                outcome.failures.push(tr_with(
                    "The snippets could not be saved: {error}",
                    &[("error", &error.to_string())],
                ));
            }
            app.ui.snippets.show_snippets();
        }
    }

    // What this app does not have: profiles and prompt actions became
    // workflows, and the desktop assigns the keys of shortcuts.
    outcome.profiles_skipped = backup.profiles.len();
    outcome.prompt_actions_skipped = backup.prompt_actions.len();
    outcome.hotkeys_skipped = backup.hotkeys.len();

    if !backup.plugins.is_empty() {
        let installed: HashSet<String> = app
            .state
            .borrow()
            .plugins
            .iter()
            .map(|p| p.manifest.id.clone())
            .collect();
        let (there, missing) = backup::missing_plugins(backup, &installed);
        outcome.plugins_skipped = there + missing.len();
        outcome.plugins_missing = missing;
    }

    if !backup.history.is_empty() {
        match usage::import_history(app, &backup.history) {
            Ok((added, too_old, there)) => {
                outcome.history_imported = added;
                outcome.history_skipped_by_retention = too_old;
                outcome.history_skipped_as_duplicate = there;
            }
            Err(error) => outcome.failures.push(tr_with(
                "History could not be saved: {error}",
                &[("error", &error.to_string())],
            )),
        }
    }

    if !backup.preferences.is_empty() || backup.update_channel.is_some() {
        let available = sounds::Library::new().available();
        let changes = {
            let settings = app.settings.borrow();
            backup::preference_changes(backup, &settings, |stored| {
                sound_available(stored, &available)
            })
        };
        if !changes.values.is_empty() {
            match app.settings.borrow_mut().set_values(changes.values) {
                Ok(()) => {
                    outcome.preferences_applied = changes.applied;
                    outcome.preferences_kept = changes.kept;
                }
                Err(error) => outcome.failures.push(tr_with(
                    "The preferences could not be saved: {error}",
                    &[("error", &error.to_string())],
                )),
            }
        }
    }
    outcome
}

/// "Export Settings": the categories, then the file.
fn export_settings(app: &Rc<App>) {
    if BUSY.get() {
        return;
    }
    let all = Rc::new(current(app));
    let window = app.ui.window.window.clone();
    backup_dialog::present(
        &window,
        &Rc::clone(&all),
        Purpose::Export,
        glib::clone!(
            #[weak]
            app,
            move |chosen: Chosen| {
                let backup = backup::filtered(&all, &chosen.categories);
                glib::spawn_future_local(save_backup(app, backup));
            }
        ),
    );
}

async fn save_backup(app: Rc<App>, backup: Backup) {
    let window = app.ui.window.window.clone().upcast::<gtk::Window>();
    let name = backup::file_name(&today());
    let Some(path) = save_as(&window, &tr("Export Settings"), &name, &tr("JSON files")).await
    else {
        return;
    };
    set_busy(&app, true);
    let text = backup::to_json(&backup);
    let target = path.clone();
    let written = gio::spawn_blocking(move || tw_platform::files::write_private(&target, &text))
        .await
        .unwrap_or_else(|_| Err(std::io::Error::other("the export stopped")));
    set_busy(&app, false);
    match written {
        Ok(()) => app.toast(&tr_with(
            "Settings exported to {file}",
            &[("file", &file_name(&path))],
        )),
        Err(error) => failed(
            &app,
            &tr("Backup Failed"),
            &tr_with(
                "The backup could not be saved: {error}",
                &[("error", &error.to_string())],
            ),
        ),
    }
}

/// "Import Settings": the file, the categories and Replace, then the
/// result.
fn import_settings(app: &Rc<App>) {
    if BUSY.get() {
        return;
    }
    glib::spawn_future_local(choose_backup(Rc::clone(app)));
}

async fn choose_backup(app: Rc<App>) {
    let window = app.ui.window.window.clone().upcast::<gtk::Window>();
    let filter = gtk::FileFilter::new();
    filter.set_name(Some(&tr("JSON files")));
    filter.add_suffix("json");
    let filters = gio::ListStore::new::<gtk::FileFilter>();
    filters.append(&filter);
    let dialog = gtk::FileDialog::builder()
        .title(tr("Import Settings"))
        .modal(true)
        .filters(&filters)
        .default_filter(&filter)
        .build();
    let Ok(file) = dialog.open_future(Some(&window)).await else {
        return;
    };
    let Some(path) = file.path() else {
        return;
    };
    set_busy(&app, true);
    let read = gio::spawn_blocking(move || read_backup(&path))
        .await
        .unwrap_or_else(|_| Err(tr("The file could not be read.")));
    set_busy(&app, false);
    let backup = match read {
        Ok(backup) => backup,
        Err(text) => {
            failed(&app, &tr("Backup Failed"), &text);
            return;
        }
    };
    backup_dialog::present(
        &window,
        &backup.clone(),
        Purpose::Import,
        glib::clone!(
            #[weak]
            app,
            move |chosen: Chosen| {
                let mode = if chosen.replace {
                    Mode::Replace
                } else {
                    Mode::Merge
                };
                let chosen_backup = backup::filtered(&backup, &chosen.categories);
                set_busy(&app, true);
                let outcome = import(&app, &chosen_backup, mode);
                set_busy(&app, false);
                show_outcome(&app, &outcome, &chosen.categories);
            }
        ),
    );
}

/// Reads a backup file, or says why it is none.
fn read_backup(path: &std::path::Path) -> Result<Backup, String> {
    use std::io::Read;
    let mut bytes = Vec::new();
    std::fs::File::open(path)
        .and_then(|file| {
            file.take(backup::MAX_BYTES as u64 + 1)
                .read_to_end(&mut bytes)
        })
        .map_err(|error| {
            tr_with(
                "The file could not be read: {error}",
                &[("error", &error.to_string())],
            )
        })?;
    backup::parse(&bytes).map_err(|invalid| match invalid {
        backup::Invalid::TooLarge => tr("The file is too large for a TypeWhisper settings backup."),
        backup::Invalid::Format(reason) => {
            eprintln!(
                "typewhisper: {} is not a settings backup: {reason}",
                path.display()
            );
            tr("The file is not a valid TypeWhisper settings backup.")
        }
    })
}

/// The lines of "Import Complete", for the categories the user chose.
fn summary(outcome: &Outcome, chosen: &HashSet<Category>) -> String {
    let n = |count: usize| count.to_string();
    let mut lines = Vec::new();
    if chosen.contains(&Category::Workflows) {
        lines.push(tr_with(
            "Workflows: {count} imported",
            &[("count", &n(outcome.workflows_imported))],
        ));
        if outcome.workflows_updated + outcome.workflows_skipped > 0 {
            lines.push(tr_with(
                "Workflows: {updated} updated, {skipped} skipped (already present)",
                &[
                    ("updated", &n(outcome.workflows_updated)),
                    ("skipped", &n(outcome.workflows_skipped)),
                ],
            ));
        }
    }
    if chosen.contains(&Category::Dictionary) {
        lines.push(tr_with(
            "Dictionary: {imported} imported, {skipped} skipped (already present)",
            &[
                ("imported", &n(outcome.dictionary_imported)),
                ("skipped", &n(outcome.dictionary_skipped)),
            ],
        ));
    }
    if chosen.contains(&Category::Snippets) {
        lines.push(tr_with(
            "Snippets: {imported} imported, {skipped} skipped (already present)",
            &[
                ("imported", &n(outcome.snippets_imported)),
                ("skipped", &n(outcome.snippets_skipped)),
            ],
        ));
    }
    if chosen.contains(&Category::Plugins) {
        let there = outcome.plugins_skipped - outcome.plugins_missing.len();
        if there > 0 {
            lines.push(tr_with(
                "Plugins: {count} already installed",
                &[("count", &n(there))],
            ));
        }
        if !outcome.plugins_missing.is_empty() {
            lines.push(tr_with(
                "Plugins to install from Discover Plugins: {names}",
                &[("names", &outcome.plugins_missing.join(", "))],
            ));
        }
    }
    if chosen.contains(&Category::History) {
        lines.push(tr_with(
            "History: {count} imported",
            &[("count", &n(outcome.history_imported))],
        ));
        if outcome.history_skipped_by_retention > 0 {
            lines.push(tr_with(
                "History: {count} skipped (older than your retention setting)",
                &[("count", &n(outcome.history_skipped_by_retention))],
            ));
        }
        if outcome.history_skipped_as_duplicate > 0 {
            lines.push(tr_with(
                "History: {count} skipped (already present)",
                &[("count", &n(outcome.history_skipped_as_duplicate))],
            ));
        }
    }
    if chosen.contains(&Category::Preferences) {
        lines.push(tr_with(
            "Preferences: {count} applied",
            &[("count", &n(outcome.preferences_applied))],
        ));
        if outcome.preferences_kept > 0 {
            lines.push(tr_with(
                "Preferences: {count} not used on Linux, kept for your next export",
                &[("count", &n(outcome.preferences_kept))],
            ));
        }
    }
    lines.extend(outcome.failures.iter().cloned());
    lines.join("\n")
}

/// "Import Complete". Preferences take effect at the next start, so the
/// dialog offers it when the import changed some.
fn show_outcome(app: &Rc<App>, outcome: &Outcome, chosen: &HashSet<Category>) {
    let mut body = summary(outcome, chosen);
    let restart = outcome.preferences_applied > 0;
    if restart {
        body.push_str("\n\n");
        body.push_str(&tr(
            "The preferences take effect after restarting TypeWhisper.",
        ));
    }
    let dialog = adw::AlertDialog::new(Some(&tr("Import Complete")), Some(&body));
    // One line per category reads better wide.
    dialog.set_prefer_wide_layout(true);
    if restart {
        dialog.add_responses(&[("later", &tr("Later")), ("restart", &tr("Restart Now"))]);
        dialog.set_response_appearance("restart", adw::ResponseAppearance::Suggested);
        dialog.set_default_response(Some("restart"));
        dialog.set_close_response("later");
        dialog.connect_response(
            Some("restart"),
            glib::clone!(
                #[weak]
                app,
                move |_, _| restart_on_advanced(&app)
            ),
        );
    } else {
        dialog.add_response("ok", &tr("OK"));
        dialog.set_default_response(Some("ok"));
        dialog.set_close_response("ok");
    }
    dialog.present(Some(&app.ui.window.window));
}

/// Nothing runs that quitting would cut off: no dictation, no recovery
/// transcription, no plugin install.
fn idle(app: &App) -> bool {
    let state = app.state.borrow();
    state.phase == Phase::Idle && !state.busy && state.recovering.is_none() && installer::idle(app)
}

fn restart_on_advanced(app: &App) {
    if !idle(app) {
        app.notice(&tr("Restart TypeWhisper once the dictation is done."));
        return;
    }
    if !recorder::idle(app) {
        app.notice(&tr(
            "Restart TypeWhisper once the recording is stopped and saved.",
        ));
        return;
    }
    if let Err(error) = restart::request(window::ADVANCED) {
        app.notice(&tr_with(
            "TypeWhisper could not restart: {error}",
            &[("error", &error.to_string())],
        ));
        return;
    }
    if let Some(application) = app.ui.window.window.application() {
        application.quit();
    }
}

/// "Export All Data": the archive of the app's folders, with a settings
/// backup in it.
fn export_all_data(app: &Rc<App>) {
    if BUSY.get() {
        return;
    }
    glib::spawn_future_local(save_all_data(Rc::clone(app)));
}

async fn save_all_data(app: Rc<App>) {
    let window = app.ui.window.window.clone().upcast::<gtk::Window>();
    let root = user_data::archive_name(&today());
    let name = format!("{root}.zip");
    let Some(path) = save_as(&window, &tr("Export All Data"), &name, &tr("ZIP archives")).await
    else {
        return;
    };
    set_busy(&app, true);
    let progress = app
        .ui
        .window
        .toast_until_dismissed(&tr("Exporting all data…"));
    let settings_backup = backup::to_json(&current(&app));
    let target = path.clone();
    let written = gio::spawn_blocking(move || {
        let folders = user_data::archived_folders()?;
        user_data::export(
            &target,
            &root,
            &[
                ("README.txt", README.as_bytes()),
                ("settings-backup.json", &settings_backup),
            ],
            &folders,
        )
    })
    .await
    .unwrap_or_else(|_| Err(std::io::Error::other("the export stopped")));
    set_busy(&app, false);
    progress.dismiss();
    match written {
        Ok(()) => app.toast(&tr_with(
            "All data exported to {file}",
            &[("file", &file_name(&path))],
        )),
        Err(error) => failed(
            &app,
            &tr("Export Failed"),
            &tr_with(
                "The data could not be exported: {error}",
                &[("error", &error.to_string())],
            ),
        ),
    }
}

/// "Delete All Data…": asks first, as on macOS.
fn confirm_delete(app: &Rc<App>) {
    if BUSY.get() {
        return;
    }
    if !idle(app) {
        app.toast(&tr(
            "Delete the data once the dictation and plugin installs are done.",
        ));
        return;
    }
    // The app quits at once, without stopping a recording first.
    if !recorder::idle(app) {
        app.toast(&tr(
            "Delete the data once the recording is stopped and saved.",
        ));
        return;
    }
    let body = if license::holds_activation(app) {
        tr(
            "TypeWhisper first releases this computer's license activation, so you can use the license on another computer. Then it deletes its history and audio, dictionary, snippets, workflows, settings, plugins, downloaded and imported models, API keys and license keys on this computer and quits. Exported files, data on other devices and the shortcuts your desktop keeps stay untouched. This cannot be undone.",
        )
    } else {
        tr(
            "TypeWhisper deletes its history and audio, dictionary, snippets, workflows, settings, plugins, downloaded and imported models, API keys and license keys on this computer, then quits. Exported files, data on other devices and the shortcuts your desktop keeps stay untouched. This cannot be undone.",
        )
    };
    let dialog = adw::AlertDialog::new(Some(&tr("Delete All Data?")), Some(&body));
    dialog.add_responses(&[
        ("cancel", &tr("Cancel")),
        ("delete", &tr("Delete All Data and Quit")),
    ]);
    dialog.set_response_appearance("delete", adw::ResponseAppearance::Destructive);
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");
    dialog.set_prefer_wide_layout(true);
    dialog.connect_response(
        Some("delete"),
        glib::clone!(
            #[weak]
            app,
            move |_, _| {
                glib::spawn_future_local(delete_all_data(Rc::clone(&app)));
            }
        ),
    );
    dialog.present(Some(&app.ui.window.window));
}

/// Ends this device's license activations in Polar, removes the keyring
/// items, Launch at Login and the folders, then quits at once, so that
/// nothing the app holds is written back. An activation Polar did not end
/// keeps the license entries in the keyring, as on macOS, so that this
/// device can still end it. What could not be removed or ended is told in a
/// desktop notification.
async fn delete_all_data(app: Rc<App>) {
    if !idle(&app) {
        app.toast(&tr(
            "Delete the data once the dictation and plugin installs are done.",
        ));
        return;
    }
    if !recorder::idle(&app) {
        app.toast(&tr(
            "Delete the data once the recording is stopped and saved.",
        ));
        return;
    }
    set_busy(&app, true);
    // Before the first wait, which can be long while Polar does not answer.
    stop_new_work(&app);
    // Shows until the app quits.
    app.ui
        .window
        .toast_until_dismissed(&tr("Deleting all data…"));
    let mut failures = Vec::new();
    let activated = license::holds_activation(&app);
    let released = license::release_for_erase(&app).await;
    let told = match released {
        Released::All => false,
        Released::NotAll => true,
        // The keyring's own error follows; an activation is named only if
        // the settings knew of one.
        Released::Unknown => activated,
    };
    if told {
        failures.push(tr(LICENSE_NOT_RELEASED));
    }
    let kept: &[&str] = if released == Released::All {
        &[]
    } else {
        &[LICENSE_OWNER]
    };
    let secrets: Result<(), SecretError> = async {
        super::secret_store(&app)
            .await?
            .delete_everything(kept)
            .await
    }
    .await;
    if let Err(error) = secrets {
        failures.push(tr_with(
            "The keyring: {error}",
            &[("error", &error.to_string())],
        ));
    }
    if let Err(error) = stop_launch_at_login().await {
        failures.push(tr_with("Launch at Login: {error}", &[("error", &error)]));
    }
    let folders: Vec<PathBuf> = user_data::all_folders();
    failures.extend(user_data::erase(&folders));
    let application = app.ui.window.window.application();
    if !failures.is_empty() {
        for failure in &failures {
            eprintln!("typewhisper: deleting all data: {failure}");
        }
        if let Some(application) = &application {
            let notification = gio::Notification::new(&tr("Not all data could be deleted"));
            notification.set_body(Some(&failures.join("\n")));
            application.send_notification(Some("delete-all-data"), &notification);
            if let Some(connection) = application.dbus_connection() {
                let _ = connection.flush_future().await;
            }
        }
    }
    std::process::exit(0);
}

/// From here until the app quits nothing new starts: no dictation by a
/// hotkey, a workflow's shortcut or the menu (see [`erasing`]), no
/// transcription from Recovery and no paste of the last dictation (the app
/// counts as busy), no request of the local API or the command line tool,
/// whose server stops as on macOS, and nothing in the window.
fn stop_new_work(app: &App) {
    ERASING.set(true);
    app.state.borrow_mut().busy = true;
    http_api::quit(app);
    app.ui.window.window.set_sensitive(false);
    app.refresh_picker_sensitivity();
    app.refresh_status_menu();
}

/// Turns Launch at Login off: the autostart file, or inside Flatpak the
/// Background portal's.
async fn stop_launch_at_login() -> Result<(), String> {
    use tw_platform::autostart::{self, AutostartFile, BACKGROUND_OPTION};
    if autostart::sandboxed() {
        let connection = tw_platform::bus::session()
            .await
            .map_err(|e| e.to_string())?;
        return autostart::request_from_portal(
            &connection,
            false,
            &[FLATPAK_COMMAND, BACKGROUND_OPTION],
            &tr(AUTOSTART_REASON),
        )
        .await
        .map(drop)
        .map_err(|e| e.to_string());
    }
    AutostartFile::new(APP_ID)
        .and_then(|file| file.disable())
        .map_err(|e| e.to_string())
}

fn failed(app: &App, heading: &str, body: &str) {
    let dialog = adw::AlertDialog::new(Some(heading), Some(body));
    dialog.add_response("ok", &tr("OK"));
    dialog.present(Some(&app.ui.window.window));
}

/// Today in local time, `2026-12-06`.
fn today() -> String {
    glib::DateTime::now_local()
        .and_then(|now| now.format("%Y-%m-%d"))
        .map(|text| text.to_string())
        .unwrap_or_default()
}

fn file_name(path: &std::path::Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Asks where to save, with `name` offered.
async fn save_as(window: &gtk::Window, title: &str, name: &str, kind: &str) -> Option<PathBuf> {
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
    dialog.save_future(Some(window)).await.ok()?.path()
}

/// `GET /v1/settings/export`: the whole backup.
pub(super) fn export_json(app: &App) -> Vec<u8> {
    backup::to_json(&current(app))
}

/// `POST /v1/settings/import`: the whole file, as on macOS.
pub(super) fn import_json(app: &Rc<App>, bytes: &[u8], mode: Mode) -> Result<Outcome, ImportError> {
    if BUSY.get() {
        return Err(ImportError::Busy);
    }
    let backup = backup::parse(bytes).map_err(|_| ImportError::Invalid)?;
    set_busy(app, true);
    let outcome = import(app, &backup, mode);
    set_busy(app, false);
    for failure in &outcome.failures {
        eprintln!("typewhisper: importing settings: {failure}");
    }
    if outcome.failures.is_empty() {
        Ok(outcome)
    } else {
        Err(ImportError::Failed)
    }
}

pub(super) enum ImportError {
    Invalid,
    Busy,
    Failed,
}
