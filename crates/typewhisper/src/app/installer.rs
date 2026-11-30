//! Installs, updates and removes the plugins in the user's plugin folder,
//! the ones from the catalog.
//!
//! A download runs on a worker thread while its row shows the progress and
//! Cancel. It checks size and SHA-256 and unpacks the plugin into the
//! staging folder. There the plugin waits until the engine setup looks for
//! the engines again, which it does once no dictation and no other step
//! runs. That search first puts the plugin in place, or removes one that is
//! uninstalled, so a plugin never changes under a dictation, and a plugin
//! whose files changed starts again from the new ones. The app keeps
//! running.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use gtk::{gio, glib};
use tw_platform::i18n::{tr, tr_with};
use tw_plugin_host::InstalledPlugin;

use super::{App, discover, is_transcription};
use crate::catalog::job::{JobState, Problem};
use crate::catalog::store::{self, Store};
use crate::engine_setup::Request;
use crate::window;

pub(super) struct Installer {
    store: Option<Store>,
    /// The downloads that run, wait to be put in place or failed, by plugin.
    jobs: BTreeMap<String, Job>,
    /// What the next search of the engines does first.
    pending: Vec<Change>,
    /// What the last search did, with how it went, for after it.
    done: Vec<(Change, Result<(), String>)>,
    /// Plugins that are about to be removed.
    removing: BTreeSet<String>,
    /// Tells a download from an earlier one of the same plugin.
    #[cfg_attr(not(feature = "plugin-downloads"), allow(dead_code))]
    generation: u64,
}

struct Job {
    generation: u64,
    cancel: Arc<AtomicBool>,
    state: JobState,
}

/// A change of the plugin folder, which the search of the engines makes.
/// Without plugin downloads, only removals.
#[cfg_attr(not(feature = "plugin-downloads"), allow(dead_code))]
pub(super) enum Change {
    /// A downloaded plugin, unpacked in `staged`, replacing the folder
    /// `replaces` of an installed copy.
    Put {
        id: String,
        name: String,
        staged: PathBuf,
        replaces: Option<PathBuf>,
        update: bool,
        generation: u64,
    },
    /// An uninstalled plugin. With `data`, its folder in `plugin-data`,
    /// the models, goes too, and so do its settings and, with `keys`, its
    /// secrets.
    Remove {
        id: String,
        name: String,
        dir: PathBuf,
        data: Option<PathBuf>,
        keys: bool,
    },
}

impl Installer {
    pub(super) fn new() -> Self {
        let store = Store::open()
            .inspect_err(|error| eprintln!("typewhisper: plugin folder: {error}"))
            .ok();
        Self {
            store,
            jobs: BTreeMap::new(),
            pending: Vec::new(),
            done: Vec::new(),
            removing: BTreeSet::new(),
            generation: 0,
        }
    }
}

/// Removes what an earlier run left in the staging and download folders.
pub(super) fn start(app: &App) {
    let store = app.installer.borrow().store.clone();
    let downloads = downloads_dir().ok();
    drop(gio::spawn_blocking(move || {
        if let Some(store) = store {
            store.clean();
        }
        if let Some(downloads) = downloads {
            store::clean_earlier_runs(&downloads);
        }
    }));
}

/// Where downloads land until they are unpacked, in the cache folder.
fn downloads_dir() -> std::io::Result<PathBuf> {
    Ok(tw_platform::cache_dir()?.join("catalog").join("downloads"))
}

/// The downloads that run, wait or failed, by plugin.
pub(super) fn jobs(app: &App) -> HashMap<String, JobState> {
    app.installer
        .borrow()
        .jobs
        .iter()
        .map(|(id, job)| (id.clone(), job.state))
        .collect()
}

/// The plugin is about to be removed.
pub(super) fn removing(app: &App, id: &str) -> bool {
    app.installer.borrow().removing.contains(id)
}

/// Downloads the plugin of `entry` and installs it, or replaces the
/// installed one with `update`.
#[cfg(feature = "plugin-downloads")]
pub(super) fn install(
    app: &Rc<App>,
    entry: &tw_plugin_catalog::Entry,
    download: &tw_plugin_catalog::Download,
    update: bool,
) {
    use crate::catalog::download::{self, Failure};
    use crate::catalog::job::percent;

    let id = entry.id.clone();
    let (store, generation, cancel) = {
        let mut installer = app.installer.borrow_mut();
        let busy = installer.jobs.get(&id).is_some_and(|job| {
            matches!(job.state, JobState::Downloading(_) | JobState::Installing)
        });
        if busy || installer.removing.contains(&id) {
            return;
        }
        let Some(store) = installer.store.clone() else {
            drop(installer);
            app.toast(&tr("The plugin folder cannot be found."));
            return;
        };
        installer.generation += 1;
        let generation = installer.generation;
        let cancel = Arc::new(AtomicBool::new(false));
        installer.jobs.insert(
            id.clone(),
            Job {
                generation,
                cancel: Arc::clone(&cancel),
                state: JobState::Downloading(0.0),
            },
        );
        (store, generation, cancel)
    };
    show(app);
    // A catalog that is a file may name files next to it, for tests.
    let local = crate::catalog::file_path(&discover::url(app))
        .and_then(|path| path.parent().map(PathBuf::from));
    let source = download::source(&download.url, local.as_deref());
    let downloads = downloads_dir();
    let (progress, received) = async_channel::unbounded::<f64>();
    glib::spawn_future_local(glib::clone!(
        #[weak]
        app,
        #[strong]
        id,
        async move {
            while let Ok(fraction) = received.recv().await {
                let shown = {
                    let mut installer = app.installer.borrow_mut();
                    match installer.jobs.get_mut(&id) {
                        Some(job)
                            if job.generation == generation
                                && matches!(job.state, JobState::Downloading(_)) =>
                        {
                            job.state = JobState::Downloading(fraction);
                            true
                        }
                        _ => false,
                    }
                };
                if shown {
                    show(&app);
                }
            }
        }
    ));
    let (version, download) = (entry.version.clone(), download.clone());
    let worker_id = id.clone();
    let work = move || -> Result<PathBuf, Failure> {
        let disk = |error: std::io::Error| Failure::new(Problem::Disk, error.to_string());
        let source = source.ok_or_else(|| {
            Failure::new(
                Problem::Mismatch,
                format!("{} is not an address the app downloads from", download.url),
            )
        })?;
        let downloads = downloads.map_err(disk)?;
        tw_platform::files::create_private_folder(&downloads).map_err(disk)?;
        let staged = store.stage().map_err(disk)?;
        // A name of its own: a cancelled download of the same plugin may
        // still be writing its file until its next read returns.
        let zip = downloads.join(format!("{}.zip", store::unique_name()));
        let mut last = None;
        let fetched = download::fetch(&source, &download, &zip, &cancel, &mut |bytes| {
            let fraction = bytes as f64 / download.size as f64;
            if last != Some(percent(fraction)) {
                last = Some(percent(fraction));
                let _ = progress.send_blocking(fraction);
            }
        });
        let expected = download::Expected {
            id: &worker_id,
            version: &version,
        };
        let unpacked = fetched.and_then(|()| download::unpack(&zip, &staged, &expected, &cancel));
        store::remove_tree(&zip);
        match unpacked {
            Ok(_) => Ok(staged),
            Err(failure) => {
                store::remove_tree(&staged);
                Err(failure)
            }
        }
    };
    let name = entry.name.clone();
    glib::spawn_future_local(glib::clone!(
        #[weak]
        app,
        async move {
            let result = gio::spawn_blocking(work)
                .await
                .unwrap_or_else(|_| Err(Failure::new(Problem::Disk, "the download crashed")));
            downloaded(&app, &id, &name, generation, update, result);
        }
    ));
}

/// The download ended: the plugin waits to be put in place, or the row
/// says why it failed.
#[cfg(feature = "plugin-downloads")]
fn downloaded(
    app: &Rc<App>,
    id: &str,
    name: &str,
    generation: u64,
    update: bool,
    result: Result<PathBuf, crate::catalog::download::Failure>,
) {
    let mut installer = app.installer.borrow_mut();
    let Some(job) = installer
        .jobs
        .get_mut(id)
        .filter(|job| job.generation == generation)
    else {
        // Cancelled, and maybe started again since.
        if let Ok(staged) = result {
            drop(gio::spawn_blocking(move || store::remove_tree(&staged)));
        }
        return;
    };
    match result {
        Ok(staged) => {
            job.state = JobState::Installing;
            // An installed copy in the plugin folder goes, whatever its
            // folder is called.
            let replaces = app
                .state
                .borrow()
                .plugins
                .iter()
                .find(|plugin| plugin.manifest.id == id)
                .map(|plugin| plugin.dir.clone());
            installer.pending.push(Change::Put {
                id: id.to_owned(),
                name: name.to_owned(),
                staged,
                replaces,
                update,
                generation,
            });
            drop(installer);
            app.request(Request::FindEngines);
        }
        Err(failure) if failure.problem == Problem::Cancelled => {
            installer.jobs.remove(id);
            drop(installer);
        }
        Err(failure) => {
            eprintln!("typewhisper: downloading the plugin {id}: {failure}");
            job.state = JobState::Failed(failure.problem);
            drop(installer);
        }
    }
    show(app);
}

/// Stops the download of a plugin.
pub(super) fn cancel(app: &Rc<App>, id: &str) {
    {
        let mut installer = app.installer.borrow_mut();
        let downloading = installer
            .jobs
            .get(id)
            .is_some_and(|job| matches!(job.state, JobState::Downloading(_)));
        if !downloading {
            return;
        }
        if let Some(job) = installer.jobs.remove(id) {
            job.cancel.store(true, Ordering::Relaxed);
        }
    }
    show(app);
}

/// Uninstalls a plugin from the catalog: its folder goes once no dictation
/// runs, and with `data` its models, settings and API key.
pub(super) fn uninstall(app: &Rc<App>, plugin: &InstalledPlugin, data: bool) {
    let id = plugin.manifest.id.clone();
    {
        let mut installer = app.installer.borrow_mut();
        let ours = installer
            .store
            .as_ref()
            .is_some_and(|store| store.holds(&plugin.dir));
        // The ID names its folder in plugin-data, so it must not lead
        // elsewhere.
        let models = if data {
            tw_platform::plugin_data_path(&id).ok()
        } else {
            None
        };
        if !ours || !store::is_folder_name(&id) || (data && models.is_none()) {
            drop(installer);
            app.toast(&tr_with(
                "{plugin} could not be uninstalled.",
                &[("plugin", &plugin.manifest.name)],
            ));
            return;
        }
        if let Some(job) = installer.jobs.remove(&id) {
            job.cancel.store(true, Ordering::Relaxed);
        }
        // An update that waits to be put in place goes too.
        let (dropped, pending): (Vec<Change>, Vec<Change>) = std::mem::take(&mut installer.pending)
            .into_iter()
            .partition(|change| matches!(change, Change::Put { id: put, .. } if *put == id));
        installer.pending = pending;
        for change in dropped {
            if let Change::Put { staged, .. } = change {
                drop(gio::spawn_blocking(move || store::remove_tree(&staged)));
            }
        }
        installer.removing.insert(id.clone());
        installer.pending.push(Change::Remove {
            id,
            name: plugin.manifest.name.clone(),
            dir: plugin.dir.clone(),
            data: models,
            // A local engine has no API key, and its keyring is left closed.
            keys: plugin.manifest.locality != "local",
        });
    }
    app.request(Request::FindEngines);
    show(app);
}

/// For the search of the engines: the plugin folder and what to change in
/// it first.
pub(super) fn take_pending(app: &App) -> (Option<Store>, Vec<Change>) {
    let mut installer = app.installer.borrow_mut();
    let pending = std::mem::take(&mut installer.pending);
    (installer.store.clone(), pending)
}

/// Makes the changes, on the search's worker thread.
pub(super) fn apply(
    store: Option<&Store>,
    changes: Vec<Change>,
) -> Vec<(Change, Result<(), String>)> {
    changes
        .into_iter()
        .map(|change| {
            let result = match (&change, store) {
                (_, None) => Err("the plugin folder cannot be found".to_owned()),
                (
                    Change::Put {
                        id,
                        staged,
                        replaces,
                        ..
                    },
                    Some(store),
                ) => {
                    let put = store.put(id, staged, replaces.as_deref());
                    if put.is_err() {
                        store::remove_tree(staged);
                    }
                    put.map(drop).map_err(|error| error.to_string())
                }
                (Change::Remove { dir, data, .. }, Some(store)) => {
                    let removed = store.remove(dir).map_err(|error| error.to_string());
                    if removed.is_ok()
                        && let Some(models) = data
                    {
                        store::remove_tree(models);
                    }
                    removed
                }
            };
            if let Err(error) = &result {
                let (verb, id) = match &change {
                    Change::Put { id, .. } => ("installing", id),
                    Change::Remove { id, .. } => ("removing", id),
                };
                eprintln!("typewhisper: {verb} the plugin {id}: {error}");
            }
            (change, result)
        })
        .collect()
}

/// The changes are made, and the search reads the settings next: a new
/// plugin is on, and a removed one leaves what the app kept about it, or
/// all its settings with its data.
pub(super) fn applied(app: &App, done: Vec<(Change, Result<(), String>)>) {
    for (change, result) in &done {
        if result.is_err() {
            continue;
        }
        let saved = match change {
            Change::Put {
                id, update: false, ..
            } => app.settings.borrow_mut().set_plugin_value(
                id,
                tw_platform::settings::PLUGIN_ENABLED,
                true.into(),
            ),
            Change::Put { .. } => Ok(()),
            Change::Remove { id, data, .. } => app
                .settings
                .borrow_mut()
                .remove_plugin_values(id, data.is_some()),
        };
        if let Err(error) = saved {
            eprintln!("typewhisper: plugin settings: {error}");
        }
    }
    app.installer.borrow_mut().done.extend(done);
}

/// The search failed before it reported what it changed. What waited for
/// it shows as failed, so it can be tried again.
pub(super) fn lost(app: &App) {
    let mut installer = app.installer.borrow_mut();
    installer.removing.clear();
    for job in installer.jobs.values_mut() {
        if job.state == JobState::Installing {
            job.state = JobState::Failed(Problem::Disk);
        }
    }
}

/// The engines are found and the pages show the plugins as they are now:
/// says what changed, and removes the secrets of a plugin that went with
/// its data.
pub(super) fn after_search(app: &Rc<App>) {
    let done = std::mem::take(&mut app.installer.borrow_mut().done);
    for (change, result) in done {
        match change {
            Change::Put {
                id,
                name,
                update,
                generation,
                ..
            } => {
                {
                    let mut installer = app.installer.borrow_mut();
                    let ours = installer
                        .jobs
                        .get(&id)
                        .is_some_and(|job| job.generation == generation);
                    if ours {
                        match &result {
                            Ok(()) => {
                                installer.jobs.remove(&id);
                            }
                            Err(_) => {
                                if let Some(job) = installer.jobs.get_mut(&id) {
                                    job.state = JobState::Failed(Problem::Disk);
                                }
                            }
                        }
                    }
                }
                if result.is_ok() {
                    installed(app, &id, &name, update);
                }
            }
            Change::Remove {
                id,
                name,
                data,
                keys,
                ..
            } => {
                app.installer.borrow_mut().removing.remove(&id);
                match result {
                    Ok(()) => {
                        app.toast(&tr_with("{plugin} is uninstalled.", &[("plugin", &name)]));
                        if data.is_some() && keys {
                            remove_secrets(app, id);
                        }
                    }
                    Err(error) => app.toast(&tr_with(
                        "{plugin} could not be uninstalled: {error}",
                        &[("plugin", &name), ("error", &error)],
                    )),
                }
            }
        }
    }
    show(app);
}

/// Says that a plugin is installed, with a button to its page, or to
/// Dictation for the first speech engine, as macOS does.
fn installed(app: &Rc<App>, id: &str, name: &str, update: bool) {
    if update {
        app.toast(&tr_with("{plugin} is updated.", &[("plugin", name)]));
        return;
    }
    let first_engine = {
        let state = app.state.borrow();
        let engines: Vec<&InstalledPlugin> = state
            .plugins
            .iter()
            .filter(|p| is_transcription(p) && p.is_compatible())
            .collect();
        engines.len() == 1 && engines[0].manifest.id == id
    };
    let page = if first_engine {
        window::DICTATION.to_owned()
    } else {
        window::plugin_page(id)
    };
    let opens = glib::clone!(
        #[weak]
        app,
        move || app.ui.window.show(&page)
    );
    app.ui.window.toast_with_button(
        &tr_with("{plugin} is installed.", &[("plugin", name)]),
        &tr("Open"),
        opens,
    );
}

/// Removes the plugin's secrets, such as its API key, from the keyring.
fn remove_secrets(app: &Rc<App>, id: String) {
    glib::spawn_future_local(glib::clone!(
        #[strong]
        app,
        async move {
            let removed = match super::secret_store(&app).await {
                Ok(store) => store.delete_all(&id).await,
                Err(error) => Err(error),
            };
            if let Err(error) = removed {
                app.toast(&tr_with(
                    "The API key could not be removed from the keyring: {error}",
                    &[("error", &error.to_string())],
                ));
            }
        }
    ));
}

/// Shows the downloads and removals on Discover Plugins and the plugins'
/// pages.
pub(super) fn show(app: &App) {
    discover::show_jobs(app);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temporary(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tw-installer-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A plugin unpacked in the staging folder, as a download leaves it.
    fn staged(store: &Store, version: &str) -> PathBuf {
        let dir = store.stage().unwrap();
        std::fs::write(dir.join("manifest.json"), version).unwrap();
        dir
    }

    fn put(store: &Store, version: &str, replaces: Option<PathBuf>) -> Change {
        Change::Put {
            id: "com.typewhisper.groq".into(),
            name: "Groq".into(),
            staged: staged(store, version),
            replaces,
            update: true,
            generation: 1,
        }
    }

    fn remove(dir: &std::path::Path, models: Option<&std::path::Path>) -> Change {
        Change::Remove {
            id: "com.typewhisper.groq".into(),
            name: "Groq".into(),
            dir: dir.to_path_buf(),
            data: models.map(PathBuf::from),
            keys: true,
        }
    }

    fn outcomes(done: &[(Change, Result<(), String>)]) -> Vec<bool> {
        done.iter().map(|(_, result)| result.is_ok()).collect()
    }

    #[test]
    fn an_update_replaces_the_plugin_and_keeps_its_data() {
        let data = temporary("update");
        let store = Store::at(&data);
        let done = apply(Some(&store), vec![put(&store, "0.1.0", None)]);
        assert_eq!(outcomes(&done), [true]);
        let dir = data.join("plugins/com.typewhisper.groq");
        let models = data.join("plugin-data/com.typewhisper.groq/models");
        std::fs::create_dir_all(&models).unwrap();
        let done = apply(Some(&store), vec![put(&store, "0.1.1", Some(dir.clone()))]);
        assert_eq!(outcomes(&done), [true]);
        assert_eq!(
            std::fs::read_to_string(dir.join("manifest.json")).unwrap(),
            "0.1.1"
        );
        assert!(models.exists());
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn removes_a_plugin_with_or_without_its_data() {
        let data = temporary("remove");
        let store = Store::at(&data);
        let mut plugins = Vec::new();
        for id in ["com.typewhisper.groq", "com.typewhisper.whisper-cpp"] {
            let dir = store.put(id, &staged(&store, "0.1.0"), None).unwrap();
            let models = data.join("plugin-data").join(id);
            std::fs::create_dir_all(&models).unwrap();
            plugins.push((dir, models));
        }
        let done = apply(
            Some(&store),
            vec![
                remove(&plugins[0].0, None),
                remove(&plugins[1].0, Some(&plugins[1].1)),
            ],
        );
        assert_eq!(outcomes(&done), [true, true]);
        assert!(!plugins[0].0.exists() && !plugins[1].0.exists());
        // Kept without the switch, removed with it.
        assert!(plugins[0].1.exists());
        assert!(!plugins[1].1.exists());
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn touches_nothing_outside_the_plugin_folder() {
        let data = temporary("outside");
        let store = Store::at(&data);
        let system = data.join("usr/lib/typewhisper/plugins/com.typewhisper.groq");
        std::fs::create_dir_all(&system).unwrap();
        let models = data.join("plugin-data/com.typewhisper.groq");
        std::fs::create_dir_all(&models).unwrap();
        let done = apply(Some(&store), vec![remove(&system, Some(&models))]);
        assert_eq!(outcomes(&done), [false]);
        // Neither the plugin nor its data went.
        assert!(system.exists() && models.exists());
        // Without a plugin folder nothing happens at all.
        let done = apply(None, vec![put(&store, "0.1.0", None)]);
        assert_eq!(outcomes(&done), [false]);
        let _ = std::fs::remove_dir_all(data);
    }
}
