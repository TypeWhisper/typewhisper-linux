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
use tw_platform::settings::Settings;
use tw_plugin_host::InstalledPlugin;

use super::{App, discover, is_transcription};
use crate::catalog::job::{JobState, Problem};
use crate::catalog::store::{self, Store};
use crate::engine_setup::Request;
use crate::window;

#[derive(Default)]
pub(super) struct Installer {
    store: Option<Store>,
    /// The downloads that run, wait to be put in place or failed, by plugin.
    jobs: BTreeMap<String, Job>,
    /// What the next search of the engines does first.
    pending: Vec<Change>,
    /// What the last search did, with how it went, for after it.
    done: Vec<Done>,
    /// Plugins whose removal runs, until their secrets are gone too. They
    /// cannot be installed meanwhile.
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
    /// the models, goes too, and so do all its settings and its secrets.
    Remove {
        id: String,
        name: String,
        dir: PathBuf,
        data: Option<PathBuf>,
    },
    /// What a removal could not remove, to try again.
    Cleanup {
        id: String,
        name: String,
        left: Leftovers,
    },
}

/// What a removal could not remove yet.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Leftovers {
    /// The plugin's folder in `plugin-data`, with its models.
    models: Option<PathBuf>,
    /// Its settings: all of them, or only those the app keeps about it.
    settings: Option<bool>,
    /// Its secrets in the keyring.
    keys: bool,
}

impl Leftovers {
    fn is_empty(&self) -> bool {
        self.models.is_none() && self.settings.is_none() && !self.keys
    }
}

/// A change the search made, with what a removal left.
type Done = (Change, Result<Leftovers, String>);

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
        if busy {
            return;
        }
        if installer.removing.contains(&id) {
            drop(installer);
            app.toast(&tr_with(
                "{plugin} is still being uninstalled.",
                &[("plugin", &entry.name)],
            ));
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

/// Uninstalls the plugin with this ID from the catalog: its folder goes once
/// no dictation runs, and with `data` its models, settings and API key. The
/// plugin is looked up as it is now, as an update since the dialog opened
/// may have moved its folder.
pub(super) fn uninstall(app: &Rc<App>, id: &str, data: bool) {
    let plugins = app.state.borrow().plugins.clone();
    // The ID names its folder in plugin-data, so it must not lead elsewhere.
    let models = if data && store::is_folder_name(id) {
        tw_platform::plugin_data_path(id).ok()
    } else {
        None
    };
    {
        let mut installer = app.installer.borrow_mut();
        let removal = plan_removal(&plugins, installer.store.as_ref(), id, data, models);
        let change = match removal {
            Ok(change) => change,
            // Gone meanwhile, as by another removal.
            Err(None) => return,
            Err(Some(name)) => {
                drop(installer);
                app.toast(&tr_with(
                    "{plugin} could not be uninstalled.",
                    &[("plugin", &name)],
                ));
                return;
            }
        };
        if let Some(job) = installer.jobs.remove(id) {
            job.cancel.store(true, Ordering::Relaxed);
        }
        // An update that waits to be put in place goes too.
        let (dropped, pending): (Vec<Change>, Vec<Change>) = std::mem::take(&mut installer.pending)
            .into_iter()
            .partition(|change| matches!(change, Change::Put { id: put, .. } if put == id));
        installer.pending = pending;
        for change in dropped {
            if let Change::Put { staged, .. } = change {
                drop(gio::spawn_blocking(move || store::remove_tree(&staged)));
            }
        }
        installer.removing.insert(id.to_owned());
        installer.pending.push(change);
    }
    app.request(Request::FindEngines);
    show(app);
}

/// The removal of the plugin with this ID as it is installed now, with
/// `models`, its folder in `plugin-data`, for `data`. Fails with the
/// plugin's name when it is not one of the store's or its ID could lead
/// elsewhere, and with `None` when it is no longer installed.
fn plan_removal(
    plugins: &[InstalledPlugin],
    store: Option<&Store>,
    id: &str,
    data: bool,
    models: Option<PathBuf>,
) -> Result<Change, Option<String>> {
    let plugin = plugins
        .iter()
        .find(|plugin| plugin.manifest.id == id)
        .ok_or(None)?;
    let name = plugin.manifest.name.clone();
    let ours = store.is_some_and(|store| store.holds(&plugin.dir));
    if !ours || !store::is_folder_name(id) || (data && models.is_none()) {
        return Err(Some(name));
    }
    Ok(Change::Remove {
        id: id.to_owned(),
        name,
        dir: plugin.dir.clone(),
        data: models.filter(|_| data),
    })
}

/// For the search of the engines: the plugin folder and what to change in
/// it first.
pub(super) fn take_pending(app: &App) -> (Option<Store>, Vec<Change>) {
    let mut installer = app.installer.borrow_mut();
    let pending = std::mem::take(&mut installer.pending);
    (installer.store.clone(), pending)
}

/// Makes the changes, on the search's worker thread. An update the app left
/// half done when it quit is finished first.
pub(super) fn apply(store: Option<&Store>, changes: Vec<Change>) -> Vec<Done> {
    if let Some(store) = store {
        store.recover();
    }
    changes
        .into_iter()
        .map(|change| {
            let result = match (&change, store) {
                (Change::Cleanup { left, .. }, _) => Ok(remove_models(left.clone())),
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
                    put.map(|_| Leftovers::default())
                        .map_err(|error| error.to_string())
                }
                (Change::Remove { dir, data, .. }, Some(store)) => {
                    let left = Leftovers {
                        models: data.clone(),
                        ..Leftovers::default()
                    };
                    store
                        .remove(dir)
                        .map(|()| remove_models(left))
                        .map_err(|error| error.to_string())
                }
            };
            if let Err(error) = &result {
                let (verb, id) = match &change {
                    Change::Put { id, .. } => ("installing", id),
                    Change::Remove { id, .. } | Change::Cleanup { id, .. } => ("removing", id),
                };
                eprintln!("typewhisper: {verb} the plugin {id}: {error}");
            }
            (change, result)
        })
        .collect()
}

/// Removes the models folder that `left` names, and keeps naming it if that
/// fails.
fn remove_models(mut left: Leftovers) -> Leftovers {
    if let Some(models) = &left.models {
        match store::try_remove_tree(models) {
            Ok(()) => left.models = None,
            Err(error) => eprintln!("typewhisper: removing {}: {error}", models.display()),
        }
    }
    left
}

/// The changes are made, and the search reads the settings next.
pub(super) fn applied(app: &App, done: Vec<Done>) {
    record(
        &mut app.settings.borrow_mut(),
        &mut app.installer.borrow_mut(),
        done,
    );
}

/// Changes the settings after the changes of the plugin folder: a new
/// plugin is on, and a removed one leaves what the app kept about it, or all
/// its settings with its data. Settings that could not be removed, and the
/// secrets of a removal with data, are left for after the search.
fn record(settings: &mut Settings, installer: &mut Installer, done: Vec<Done>) {
    for (change, mut result) in done {
        match (&change, &mut result) {
            (
                Change::Put {
                    id, update: false, ..
                },
                Ok(_),
            ) => {
                let on = settings.set_plugin_value(
                    id,
                    tw_platform::settings::PLUGIN_ENABLED,
                    true.into(),
                );
                if let Err(error) = on {
                    eprintln!("typewhisper: plugin settings: {error}");
                }
            }
            (Change::Remove { id, data, .. }, Ok(left)) => {
                let all = data.is_some();
                if let Err(error) = settings.remove_plugin_values(id, all) {
                    eprintln!("typewhisper: plugin settings: {error}");
                    left.settings = Some(all);
                }
                // With the data, whatever the plugin says about where it
                // runs now: an earlier version may have kept a key.
                left.keys = all;
            }
            (Change::Cleanup { id, .. }, Ok(left)) => {
                if let Some(all) = left.settings {
                    match settings.remove_plugin_values(id, all) {
                        Ok(()) => left.settings = None,
                        Err(error) => eprintln!("typewhisper: plugin settings: {error}"),
                    }
                }
            }
            _ => {}
        }
        installer.done.push((change, result));
    }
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
                            Ok(_) => {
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
            Change::Remove { id, name, .. } => match result {
                Ok(left) => finish_removal(app, id, name, left, false),
                Err(error) => {
                    app.installer.borrow_mut().removing.remove(&id);
                    app.toast(&tr_with(
                        "{plugin} could not be uninstalled: {error}",
                        &[("plugin", &name), ("error", &error)],
                    ));
                }
            },
            Change::Cleanup { id, name, .. } => {
                let left = result.unwrap_or_default();
                finish_removal(app, id, name, left, true);
            }
        }
    }
    show(app);
}

/// Ends a removal: the secrets go if they are to, and only then may the
/// plugin be installed again, as the keyring cleanup would also take a key
/// saved for a new installation. What could not be removed can be tried
/// again from the toast.
fn finish_removal(app: &Rc<App>, id: String, name: String, mut left: Leftovers, cleanup: bool) {
    glib::spawn_future_local(glib::clone!(
        #[strong]
        app,
        async move {
            if left.keys {
                let removed = match super::secret_store(&app).await {
                    Ok(store) => store.delete_all(&id).await,
                    Err(error) => Err(error),
                };
                match removed {
                    Ok(()) => left.keys = false,
                    Err(error) => eprintln!("typewhisper: removing the keys of {id}: {error}"),
                }
            }
            app.installer.borrow_mut().removing.remove(&id);
            show(&app);
            if left.is_empty() {
                app.toast(&if cleanup {
                    tr_with("The data of {plugin} is removed.", &[("plugin", &name)])
                } else {
                    tr_with("{plugin} is uninstalled.", &[("plugin", &name)])
                });
                return;
            }
            let text = if cleanup {
                tr_with(
                    "Some of the data of {plugin} could not be removed.",
                    &[("plugin", &name)],
                )
            } else {
                tr_with(
                    "{plugin} is uninstalled, but some of its data could not be removed.",
                    &[("plugin", &name)],
                )
            };
            let weak = Rc::downgrade(&app);
            app.ui
                .window
                .toast_with_button(&text, &tr("Retry"), move || {
                    if let Some(app) = weak.upgrade() {
                        retry_cleanup(&app, &id, &name, &left);
                    }
                });
        }
    ));
}

/// Tries again to remove what a removal left, unless the plugin is
/// installed again: then the data is the new installation's.
fn retry_cleanup(app: &Rc<App>, id: &str, name: &str, left: &Leftovers) {
    let installed = app
        .state
        .borrow()
        .plugins
        .iter()
        .any(|plugin| plugin.manifest.id == id);
    if installed {
        app.toast(&tr_with(
            "{plugin} is installed again, so its data stays.",
            &[("plugin", name)],
        ));
        return;
    }
    {
        let mut installer = app.installer.borrow_mut();
        if !installer.removing.insert(id.to_owned()) {
            return;
        }
        installer.pending.push(Change::Cleanup {
            id: id.to_owned(),
            name: name.to_owned(),
            left: left.clone(),
        });
    }
    app.request(Request::FindEngines);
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
        }
    }

    fn outcomes(done: &[Done]) -> Vec<bool> {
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

    /// The outcome of the one change in `done`.
    fn left(done: &[Done]) -> Leftovers {
        done[0].1.clone().expect("the change succeeded")
    }

    #[test]
    fn names_models_it_could_not_remove_and_removes_them_on_retry() {
        let data = temporary("models");
        let store = Store::at(&data);
        let dir = store
            .put("com.typewhisper.groq", &staged(&store, "0.1.0"), None)
            .unwrap();
        // A file where a folder of the path should be fails even for root.
        let blocker = data.join("plugin-data");
        std::fs::write(&blocker, "").unwrap();
        let models = blocker.join("com.typewhisper.groq");
        let done = apply(Some(&store), vec![remove(&dir, Some(&models))]);
        // The plugin is gone; its models are left, by name.
        assert!(!dir.exists());
        assert_eq!(left(&done).models.as_deref(), Some(models.as_path()));
        std::fs::remove_file(&blocker).unwrap();
        std::fs::create_dir_all(&models).unwrap();
        let retry = Change::Cleanup {
            id: "com.typewhisper.groq".into(),
            name: "Groq".into(),
            left: left(&done),
        };
        let again = apply(Some(&store), vec![retry]);
        assert!(left(&again).is_empty());
        assert!(!models.exists());
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn keeps_settings_it_could_not_remove_for_a_retry() {
        let data = temporary("settings");
        let folder = data.join("config");
        std::fs::create_dir_all(&folder).unwrap();
        let saved = r#"{"plugin.com.typewhisper.groq.selectedModel": "a"}"#;
        std::fs::write(folder.join("settings.json"), saved).unwrap();
        let mut broken = Settings::load_from(folder.join("settings.json"));
        // A file where the settings' folder was: nothing can be saved, even
        // as root.
        std::fs::remove_dir_all(&folder).unwrap();
        std::fs::write(&folder, "").unwrap();
        let mut installer = Installer::default();
        let removed = Change::Remove {
            id: "com.typewhisper.groq".into(),
            name: "Groq".into(),
            dir: data.join("plugins/com.typewhisper.groq"),
            data: Some(data.join("plugin-data/com.typewhisper.groq")),
        };
        record(
            &mut broken,
            &mut installer,
            vec![(removed, Ok(Leftovers::default()))],
        );
        let left = left(&installer.done);
        assert_eq!(left.settings, Some(true));
        // A retry with settings that can be saved removes them.
        let path = data.join("settings.json");
        std::fs::write(&path, saved).unwrap();
        let mut settings = Settings::load_from(path.clone());
        let mut installer = Installer::default();
        let retry = Change::Cleanup {
            id: "com.typewhisper.groq".into(),
            name: "Groq".into(),
            left: left.clone(),
        };
        record(&mut settings, &mut installer, vec![(retry, Ok(left))]);
        assert_eq!(installer.done[0].1.as_ref().unwrap().settings, None);
        assert!(
            Settings::load_from(path)
                .plugin_values("com.typewhisper.groq")
                .is_empty()
        );
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn a_removal_with_data_takes_the_keys_before_a_reinstall() {
        let data = temporary("keys");
        let path = data.join("settings.json");
        let mut settings = Settings::load_from(path);
        let mut installer = Installer::default();
        installer.removing.insert("com.typewhisper.groq".into());
        let with_data = Change::Remove {
            id: "com.typewhisper.groq".into(),
            name: "Groq".into(),
            dir: data.join("plugins/com.typewhisper.groq"),
            data: Some(data.join("plugin-data/com.typewhisper.groq")),
        };
        let without = Change::Remove {
            id: "com.typewhisper.whisper-cpp".into(),
            name: "Whisper".into(),
            dir: data.join("plugins/com.typewhisper.whisper-cpp"),
            data: None,
        };
        record(
            &mut settings,
            &mut installer,
            vec![
                (with_data, Ok(Leftovers::default())),
                (without, Ok(Leftovers::default())),
            ],
        );
        // The keys go with the data, whatever the plugin's locality is now,
        // and stay without it.
        assert!(installer.done[0].1.as_ref().unwrap().keys);
        assert!(!installer.done[1].1.as_ref().unwrap().keys);
        // The plugin stays out of reach of a new installation until the
        // keys are gone, which happens after the search.
        assert!(installer.removing.contains("com.typewhisper.groq"));
        let _ = std::fs::remove_dir_all(data);
    }

    fn installed(id: &str, dir: PathBuf) -> InstalledPlugin {
        let manifest = serde_json::json!({
            "id": id, "name": "Groq", "version": "0.1.1", "protocolVersion": 1,
            "minHostVersion": "0.1.0", "executable": "bin/tw-plugin-groq",
            "categories": ["transcription"], "locality": "cloud",
            "architectures": ["x64", "arm64"]
        });
        InstalledPlugin {
            manifest: serde_json::from_value(manifest).unwrap(),
            dir,
            origin: tw_plugin_host::Origin::Catalog,
            incompatible: None,
        }
    }

    #[test]
    fn an_uninstall_takes_the_plugins_folder_as_it_is_now() {
        let data = temporary("plan");
        let store = Store::at(&data);
        let id = "com.typewhisper.groq";
        // The dialog opened while the plugin was in plugins/groq; an update
        // since moved it to plugins/<id>.
        let now = vec![installed(id, data.join("plugins").join(id))];
        let Ok(Change::Remove {
            dir, data: models, ..
        }) = plan_removal(&now, Some(&store), id, false, None)
        else {
            panic!("no removal");
        };
        assert_eq!(dir, data.join("plugins").join(id));
        assert_eq!(models, None);
        let models_dir = data.join("plugin-data").join(id);
        let Ok(Change::Remove { data: models, .. }) =
            plan_removal(&now, Some(&store), id, true, Some(models_dir.clone()))
        else {
            panic!("no removal");
        };
        assert_eq!(models, Some(models_dir));
        // Removed meanwhile: nothing to do, and nothing to say.
        assert!(matches!(
            plan_removal(&[], Some(&store), id, false, None),
            Err(None)
        ));
        // Not one of the store's, or data without a models folder: refused.
        let system = vec![installed(
            id,
            PathBuf::from("/usr/lib/typewhisper/plugins").join(id),
        )];
        assert!(matches!(
            plan_removal(&system, Some(&store), id, false, None),
            Err(Some(_))
        ));
        assert!(matches!(
            plan_removal(&now, None, id, false, None),
            Err(Some(_))
        ));
        assert!(matches!(
            plan_removal(&now, Some(&store), id, true, None),
            Err(Some(_))
        ));
        let _ = std::fs::remove_dir_all(data);
    }
}
