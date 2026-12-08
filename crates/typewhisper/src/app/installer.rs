//! Installs, updates and removes the plugins in the user's plugin folder,
//! the ones from the catalog, and keeps track of the system packages that
//! PackageKit installs and removes for a native install, see `packages`.
//!
//! A download runs on a worker thread while its row shows the progress and
//! Cancel. It checks size and SHA-256 and unpacks the plugin into the
//! staging folder. There the plugin waits until the engine setup looks for
//! the engines again, which it does once no dictation and no other step
//! runs. That search first puts the plugin in place, or removes one that is
//! uninstalled, so a plugin never changes under a dictation, and a plugin
//! whose files changed starts again from the new ones. The app keeps
//! running.
//!
//! At most one operation runs per plugin, from its start to its very end:
//! a download until its plugin is in place, a removal or a retry of what one
//! left until the keyring is cleaned. Anything else for the same plugin is
//! refused meanwhile with a toast, see [`admit`].

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use gtk::{gio, glib};
use tw_platform::i18n::{tr, tr_with};
use tw_platform::settings::Settings;
use tw_plugin_host::InstalledPlugin;

use super::{App, discover, is_transcription, support};
use crate::catalog::job::{JobState, Problem};
use crate::catalog::store::{self, Store};
use crate::diagnostics::error_log::Category;
use crate::engine_setup::Request;
use crate::window;

#[derive(Default)]
pub(super) struct Installer {
    store: Option<Store>,
    /// The one operation that runs for each plugin, by plugin ID.
    running: BTreeMap<String, Operation>,
    /// Why the last download of a plugin failed, until the next operation
    /// for it starts.
    failed: BTreeMap<String, Problem>,
    /// What the next search of the engines does first.
    pending: Vec<Change>,
    /// What the last search did, with how it went, for after it.
    done: Vec<Done>,
    /// Tells a download from an earlier one of the same plugin.
    #[cfg_attr(not(feature = "plugin-downloads"), allow(dead_code))]
    generation: u64,
}

/// What runs for one plugin. Without plugin downloads, only removals.
#[derive(Debug)]
#[cfg_attr(not(feature = "plugin-downloads"), allow(dead_code))]
enum Operation {
    /// The download and unpacking of a version, with the fraction received.
    Download {
        generation: u64,
        cancel: Arc<AtomicBool>,
        fraction: f64,
    },
    /// The unpacked plugin waits for the next search to be put in place.
    Install { generation: u64 },
    /// PackageKit installs the plugin's package, then the plugin waits for
    /// the next search to find it.
    Package {
        generation: u64,
        phase: PackagePhase,
    },
    /// A removal, until the plugin's secrets are gone too.
    Remove,
    /// A retry of what a removal left, until the secrets are gone too.
    Cleanup,
}

/// Where the installation of a package is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PackagePhase {
    /// The desktop asks for the password.
    Authorizing,
    /// PackageKit works, or waits for the package manager.
    Working,
    /// The package is installed; the next search finds the plugin.
    Found,
}

/// What runs, as [`admit`] judges it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Running {
    Download,
    Install,
    Remove,
    Cleanup,
}

impl Operation {
    fn running(&self) -> Running {
        match self {
            Operation::Download { .. } => Running::Download,
            // To the user, a package installs like a download.
            Operation::Install { .. } | Operation::Package { .. } => Running::Install,
            Operation::Remove => Running::Remove,
            Operation::Cleanup => Running::Cleanup,
        }
    }
}

/// What the user asks for one plugin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(feature = "plugin-downloads"), allow(dead_code))]
enum Ask {
    /// Install or update it.
    Download,
    Remove,
    /// Retry what a removal left.
    Cleanup,
    /// Stop its download.
    Cancel,
}

/// Why an operation cannot start for a plugin.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Refusal {
    /// Its download runs, or the downloaded plugin waits to be put in place.
    Installing,
    /// Its download runs, which can be cancelled first.
    Downloading,
    /// Its removal runs, or the retry of what one left.
    Uninstalling,
    /// It is installed again, or being installed, so what an earlier
    /// removal left is its data now.
    InstalledAgain,
    /// No download runs that could be stopped.
    NothingToCancel,
}

impl Refusal {
    /// What the toast says, if anything.
    fn text(self, plugin: &str) -> Option<String> {
        let plugin = [("plugin", plugin)];
        Some(match self {
            Refusal::Installing => tr_with(
                "{plugin} is being installed. Try again once that is done.",
                &plugin,
            ),
            Refusal::Downloading => tr_with("Cancel the download of {plugin} first.", &plugin),
            Refusal::Uninstalling => tr_with("{plugin} is still being uninstalled.", &plugin),
            Refusal::InstalledAgain => {
                tr_with("{plugin} is installed again, so its data stays.", &plugin)
            }
            Refusal::NothingToCancel => return None,
        })
    }
}

/// Whether `ask` may start for a plugin while `running` runs for it, which
/// is `installed` or not. One operation runs per plugin, so nothing else for
/// it starts while one runs; only Cancel stops a download. What a removal
/// left belongs to a new installation once one starts, so a retry never
/// takes it.
fn admit(ask: Ask, running: Option<Running>, installed: bool) -> Result<(), Refusal> {
    match (ask, running) {
        (Ask::Cancel, Some(Running::Download)) => Ok(()),
        (Ask::Cancel, _) => Err(Refusal::NothingToCancel),
        (_, Some(Running::Remove | Running::Cleanup)) => Err(Refusal::Uninstalling),
        (Ask::Download, Some(Running::Download | Running::Install)) => Err(Refusal::Installing),
        (Ask::Remove, Some(Running::Download)) => Err(Refusal::Downloading),
        (Ask::Remove, Some(Running::Install)) => Err(Refusal::Installing),
        (Ask::Cleanup, Some(Running::Download | Running::Install)) => Err(Refusal::InstalledAgain),
        (Ask::Cleanup, None) if installed => Err(Refusal::InstalledAgain),
        (_, None) => Ok(()),
    }
}

impl Installer {
    /// Starts `operation` for the plugin if [`admit`] lets `ask` start. The
    /// failure the plugin's row showed goes.
    fn begin(
        &mut self,
        id: &str,
        ask: Ask,
        installed: bool,
        operation: Operation,
    ) -> Result<(), Refusal> {
        admit(ask, self.running(id), installed)?;
        self.failed.remove(id);
        self.running.insert(id.to_owned(), operation);
        Ok(())
    }

    fn running(&self, id: &str) -> Option<Running> {
        self.running.get(id).map(Operation::running)
    }

    /// The plugin's operation is over.
    fn end(&mut self, id: &str) -> Option<Operation> {
        self.running.remove(id)
    }

    /// Nothing runs for any plugin and nothing waits for the next search, so
    /// quitting the app now drops no download and leaves no removal half
    /// done.
    fn idle(&self) -> bool {
        self.running.is_empty() && self.pending.is_empty()
    }

    /// Stops the plugin's download, if one runs. Its worker may still be
    /// reading, but it writes only its own files, and its result counts no
    /// more.
    fn cancel(&mut self, id: &str) -> bool {
        if admit(Ask::Cancel, self.running(id), false).is_err() {
            return false;
        }
        if let Some(Operation::Download { cancel, .. }) = self.end(id) {
            cancel.store(true, Ordering::Relaxed);
        }
        true
    }

    /// Whether the download with this generation is the plugin's operation.
    #[cfg_attr(not(feature = "plugin-downloads"), allow(dead_code))]
    fn downloads(&self, id: &str, generation: u64) -> bool {
        matches!(self.running.get(id), Some(Operation::Download { generation: g, .. }) if *g == generation)
    }
}

/// Whether a plugin with this ID is installed, from wherever.
fn is_installed(app: &App, id: &str) -> bool {
    app.state
        .borrow()
        .plugins
        .iter()
        .any(|plugin| plugin.manifest.id == id)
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
    /// A plugin whose package PackageKit installed, for the search to find.
    Adopt { id: String, name: String },
    /// A plugin whose package PackageKit removed. With `data`, its folder in
    /// `plugin-data` goes too, and so do its settings and its secrets.
    Forget {
        id: String,
        name: String,
        data: Option<PathBuf>,
    },
    /// What a removal could not remove, to try again.
    Cleanup {
        id: String,
        name: String,
        left: Leftovers,
    },
}

impl Change {
    /// The plugin the change is about.
    pub(super) fn id(&self) -> &str {
        match self {
            Self::Put { id, .. }
            | Self::Remove { id, .. }
            | Self::Adopt { id, .. }
            | Self::Forget { id, .. }
            | Self::Cleanup { id, .. } => id,
        }
    }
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
            ..Self::default()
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

/// The downloads that run, wait or failed, by plugin, for their rows.
pub(super) fn jobs(app: &App) -> HashMap<String, JobState> {
    let installer = app.installer.borrow();
    let mut jobs: HashMap<String, JobState> = installer
        .failed
        .iter()
        .map(|(id, problem)| (id.clone(), JobState::Failed(*problem)))
        .collect();
    for (id, operation) in &installer.running {
        let state = match operation {
            Operation::Download { fraction, .. } => JobState::Downloading(*fraction),
            Operation::Install { .. } => JobState::Installing,
            Operation::Package {
                phase: PackagePhase::Authorizing,
                ..
            } => JobState::Authorizing,
            Operation::Package { .. } => JobState::Installing,
            Operation::Remove | Operation::Cleanup => continue,
        };
        jobs.insert(id.clone(), state);
    }
    jobs
}

/// An operation runs for the plugin, so its page offers no other.
pub(super) fn busy(app: &App, id: &str) -> bool {
    app.installer.borrow().running.contains_key(id)
}

/// No plugin is being downloaded, installed or removed, so the app may quit
/// for a restart.
pub(super) fn idle(app: &App) -> bool {
    app.installer.borrow().idle()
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
    let installed = is_installed(app, &id);
    let (store, generation, cancel) = {
        let mut installer = app.installer.borrow_mut();
        let Some(store) = installer.store.clone() else {
            drop(installer);
            app.notice(&tr("The plugin folder cannot be found."));
            return;
        };
        let generation = installer.generation + 1;
        let cancel = Arc::new(AtomicBool::new(false));
        let operation = Operation::Download {
            generation,
            cancel: Arc::clone(&cancel),
            fraction: 0.0,
        };
        if let Err(refusal) = installer.begin(&id, Ask::Download, installed, operation) {
            drop(installer);
            if let Some(text) = refusal.text(&entry.name) {
                app.notice(&text);
            }
            return;
        }
        installer.generation = generation;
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
            while let Ok(received) = received.recv().await {
                let shown = {
                    let mut installer = app.installer.borrow_mut();
                    match installer.running.get_mut(&id) {
                        Some(Operation::Download {
                            generation: g,
                            fraction,
                            ..
                        }) if *g == generation => {
                            *fraction = received;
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
        let unpacked = fetched.and_then(|file| download::unpack(file, &staged, &expected, &cancel));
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
    if !installer.downloads(id, generation) {
        // Cancelled, and maybe started again since.
        if let Ok(staged) = result {
            drop(gio::spawn_blocking(move || store::remove_tree(&staged)));
        }
        return;
    }
    match result {
        Ok(staged) => {
            installer
                .running
                .insert(id.to_owned(), Operation::Install { generation });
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
            installer.end(id);
            drop(installer);
        }
        Err(failure) => {
            eprintln!("typewhisper: downloading the plugin {id}: {failure}");
            installer.end(id);
            installer.failed.insert(id.to_owned(), failure.problem);
            drop(installer);
            record_failure(app, name, failure.problem);
        }
    }
    show(app);
}

/// Stops the download of a plugin.
pub(super) fn cancel(app: &Rc<App>, id: &str) {
    let cancelled = app.installer.borrow_mut().cancel(id);
    if cancelled {
        show(app);
    }
}

/// Uninstalls the plugin with this ID from the catalog: its folder goes once
/// no dictation runs, and with `data` its models, settings and API key. The
/// plugin is looked up as it is now, as an update since the dialog opened
/// may have moved its folder.
pub(super) fn uninstall(app: &Rc<App>, id: &str, data: bool) {
    let plugins = app.state.borrow().plugins.clone();
    let models = if data { data_folder(id) } else { None };
    {
        let mut installer = app.installer.borrow_mut();
        let removal = plan_removal(&plugins, installer.store.as_ref(), id, data, models);
        let change = match removal {
            Ok(change) => change,
            // Gone meanwhile, as by another removal.
            Err(None) => return,
            Err(Some(name)) => {
                drop(installer);
                uninstall_failed(
                    app,
                    &tr_with("{plugin} could not be uninstalled.", &[("plugin", &name)]),
                );
                return;
            }
        };
        let name = match &change {
            Change::Remove { name, .. } => name.clone(),
            _ => id.to_owned(),
        };
        if let Err(refusal) = installer.begin(id, Ask::Remove, true, Operation::Remove) {
            drop(installer);
            if let Some(text) = refusal.text(&name) {
                app.notice(&text);
            }
            return;
        }
        installer.pending.push(change);
    }
    app.request(Request::FindEngines);
    show(app);
}

/// The plugin's folder in plugin-data. The ID names it, so an ID that could
/// lead elsewhere has none.
pub(super) fn data_folder(id: &str) -> Option<PathBuf> {
    store::is_folder_name(id)
        .then(|| tw_platform::plugin_data_path(id).ok())
        .flatten()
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
                // PackageKit put the plugin in place, or removed it.
                (Change::Adopt { .. }, _) => Ok(Leftovers::default()),
                (Change::Forget { data, .. }, _) => Ok(remove_models(Leftovers {
                    models: data.clone(),
                    ..Leftovers::default()
                })),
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
                    Change::Put { id, .. } | Change::Adopt { id, .. } => ("installing", id),
                    Change::Remove { id, .. }
                    | Change::Forget { id, .. }
                    | Change::Cleanup { id, .. } => ("removing", id),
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
                }
                | Change::Adopt { id, .. },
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
            (Change::Remove { id, data, .. } | Change::Forget { id, data, .. }, Ok(left)) => {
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
    // A download and a package that PackageKit still installs are not
    // waiting for the search.
    let lost: Vec<String> = installer
        .running
        .iter()
        .filter(|(_, operation)| match operation {
            Operation::Download { .. } => false,
            Operation::Package { phase, .. } => *phase == PackagePhase::Found,
            _ => true,
        })
        .map(|(id, _)| id.clone())
        .collect();
    for id in lost {
        // An installed package is found by the next search that works.
        if let Some(Operation::Install { .. }) = installer.end(&id) {
            installer.failed.insert(id, Problem::Disk);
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
                let failed = {
                    let mut installer = app.installer.borrow_mut();
                    let ours = matches!(
                        installer.running.get(&id),
                        Some(Operation::Install { generation: g }) if *g == generation
                    );
                    if ours {
                        installer.end(&id);
                        if result.is_err() {
                            installer.failed.insert(id.clone(), Problem::Disk);
                        }
                    }
                    ours && result.is_err()
                };
                if result.is_ok() {
                    installed(app, &id, &name, update);
                } else if failed {
                    record_failure(app, &name, Problem::Disk);
                }
            }
            Change::Remove { id, name, dir, .. } => match result {
                Ok(left) => finish_removal(app, id, name, left, false),
                Err(error) => {
                    app.installer.borrow_mut().end(&id);
                    let text = tr_with(
                        "{plugin} could not be uninstalled: {error}",
                        &[("plugin", &name), ("error", &error)],
                    );
                    app.notice(&text);
                    let entry = without_folders(&text, &dir, &glib::home_dir());
                    support::record_error(app, &entry, Category::Plugin);
                }
            },
            Change::Cleanup { id, name, .. } => {
                let left = result.unwrap_or_default();
                finish_removal(app, id, name, left, true);
            }
            Change::Adopt { id, name } => {
                let found = is_installed(app, &id);
                let ours = {
                    let mut installer = app.installer.borrow_mut();
                    let ours = matches!(
                        installer.running.get(&id),
                        Some(Operation::Package {
                            phase: PackagePhase::Found,
                            ..
                        })
                    );
                    if ours {
                        installer.end(&id);
                        if !found {
                            installer.failed.insert(id.clone(), Problem::Damaged);
                        }
                    }
                    ours
                };
                if found {
                    installed(app, &id, &name, false);
                } else {
                    eprintln!("typewhisper: the package of {id} holds no plugin the app finds");
                    if ours {
                        record_failure(app, &name, Problem::Damaged);
                    }
                }
            }
            Change::Forget { id, name, .. } => {
                let left = result.unwrap_or_default();
                finish_removal(app, id, name, left, false);
            }
        }
    }
    show(app);
}

/// Starts the installation of a plugin's package, unless another operation
/// runs for the plugin. Returns the generation that tells this one apart.
pub(super) fn begin_package(app: &App, id: &str, name: &str) -> Option<u64> {
    let installed = is_installed(app, id);
    let mut installer = app.installer.borrow_mut();
    installer.generation += 1;
    let generation = installer.generation;
    let operation = Operation::Package {
        generation,
        phase: PackagePhase::Working,
    };
    if let Err(refusal) = installer.begin(id, Ask::Download, installed, operation) {
        drop(installer);
        if let Some(text) = refusal.text(name) {
            app.notice(&text);
        }
        return None;
    }
    drop(installer);
    show(app);
    Some(generation)
}

/// The installation of the package with this generation moved on.
pub(super) fn package_phase(app: &App, id: &str, generation: u64, phase: PackagePhase) {
    {
        let mut installer = app.installer.borrow_mut();
        match installer.running.get_mut(id) {
            Some(Operation::Package {
                generation: g,
                phase: current,
            }) if *g == generation && *current != phase => *current = phase,
            _ => return,
        }
    }
    show(app);
}

/// PackageKit installed the package: the next search finds the plugin.
pub(super) fn package_installed(app: &Rc<App>, id: &str, name: &str, generation: u64) {
    {
        let mut installer = app.installer.borrow_mut();
        match installer.running.get_mut(id) {
            Some(Operation::Package {
                generation: g,
                phase,
            }) if *g == generation => *phase = PackagePhase::Found,
            _ => return,
        }
        installer.pending.push(Change::Adopt {
            id: id.to_owned(),
            name: name.to_owned(),
        });
    }
    app.request(Request::FindEngines);
    show(app);
}

/// The installation of the package of the plugin `name` failed; its row
/// says why.
pub(super) fn package_failed(app: &App, id: &str, name: &str, generation: u64, problem: Problem) {
    {
        let mut installer = app.installer.borrow_mut();
        let ours = matches!(
            installer.running.get(id),
            Some(Operation::Package { generation: g, .. }) if *g == generation
        );
        if !ours {
            return;
        }
        installer.end(id);
        if problem != Problem::Cancelled {
            installer.failed.insert(id.to_owned(), problem);
        }
    }
    record_failure(app, name, problem);
    show(app);
}

/// Starts the removal of a plugin's package, unless another operation runs
/// for the plugin.
pub(super) fn begin_package_removal(app: &App, id: &str, name: &str) -> bool {
    let mut installer = app.installer.borrow_mut();
    if let Err(refusal) = installer.begin(id, Ask::Remove, true, Operation::Remove) {
        drop(installer);
        if let Some(text) = refusal.text(name) {
            app.notice(&text);
        }
        return false;
    }
    drop(installer);
    show(app);
    true
}

/// PackageKit removed the package: the next search forgets the plugin, and
/// with `models`, its folder in plugin-data, removes its models, settings
/// and secrets.
pub(super) fn package_removed(app: &Rc<App>, id: &str, name: &str, models: Option<PathBuf>) {
    app.installer.borrow_mut().pending.push(Change::Forget {
        id: id.to_owned(),
        name: name.to_owned(),
        data: models,
    });
    app.request(Request::FindEngines);
}

/// The removal of the package did not happen.
pub(super) fn package_removal_failed(app: &App, id: &str) {
    let ended = matches!(app.installer.borrow_mut().end(id), Some(Operation::Remove));
    if ended {
        show(app);
    }
}

/// Ends a removal: the secrets go if they are to, and only then does the
/// operation end, so a new installation cannot save a key that the cleanup
/// would take. What could not be removed can be tried again from the toast.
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
            app.installer.borrow_mut().end(&id);
            show(&app);
            if left.is_empty() {
                app.notice(&if cleanup {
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
            app.notice_with_button(&text, &tr("Retry"), move || {
                if let Some(app) = weak.upgrade() {
                    retry_cleanup(&app, &id, &name, &left);
                }
            });
        }
    ));
}

/// Tries again to remove what a removal left, unless the plugin is
/// installed again or being installed: then the data is the new
/// installation's. See [`admit`].
fn retry_cleanup(app: &Rc<App>, id: &str, name: &str, left: &Leftovers) {
    let installed = is_installed(app, id);
    {
        let mut installer = app.installer.borrow_mut();
        if let Err(refusal) = installer.begin(id, Ask::Cleanup, installed, Operation::Cleanup) {
            drop(installer);
            if let Some(text) = refusal.text(name) {
                app.notice(&text);
            }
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
        app.notice(&tr_with("{plugin} is updated.", &[("plugin", name)]));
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
        move || app.present(Some(&page), None)
    );
    app.notice_with_button(
        &tr_with("{plugin} is installed.", &[("plugin", name)]),
        &tr("Open"),
        opens,
    );
}

/// Keeps a failed download or installation of the plugin `name` in the
/// Error Log, which on macOS keeps only dictations.
fn record_failure(app: &App, name: &str, problem: Problem) {
    if let Some(entry) = failure_entry(name, problem) {
        support::record_error(app, &entry, Category::Plugin);
    }
}

/// The Error Log's entry for a failed download or installation of the
/// plugin `name`: the sentence its row shows, as the details may name
/// folders. None when the user cancelled it, also by dismissing the
/// password dialog.
fn failure_entry(name: &str, problem: Problem) -> Option<String> {
    match problem {
        Problem::Cancelled | Problem::NotAuthorized => None,
        problem => Some(format!("{name}: {}", problem.text())),
    }
}

/// Says `text`, why a plugin could not be uninstalled, and keeps it in the
/// Error Log.
pub(super) fn uninstall_failed(app: &App, text: &str) {
    app.notice(text);
    support::record_error(app, text, Category::Plugin);
}

/// The Error Log's entry for `text`, a plugin's failed removal, with the
/// plugin's folder `dir` by its name and other folders in `home` from `~`:
/// the support report shows no folders, as for a file that File
/// Transcription could not transcribe. A rare error names the folder, such
/// as one that is not in the plugin folder.
fn without_folders(text: &str, dir: &Path, home: &Path) -> String {
    let mut entry = text.to_owned();
    if let Some(name) = dir.file_name() {
        entry = entry.replace(&*dir.to_string_lossy(), &name.to_string_lossy());
    }
    let home = home.to_string_lossy();
    if home.len() > 1 {
        entry = entry.replace(&*home, "~");
    }
    entry
}

/// Shows the downloads and removals on Discover Plugins and the plugins'
/// pages.
pub(super) fn show(app: &App) {
    discover::show_jobs(app);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_error_log_names_no_folder_of_a_failed_removal() {
        let home = Path::new("/home/someone");
        let dir = Path::new("/home/someone/.local/share/typewhisper/plugins/groq");
        assert_eq!(
            without_folders(
                "Groq could not be uninstalled: /home/someone/.local/share/typewhisper/plugins/groq is not in the plugin folder",
                dir,
                home,
            ),
            "Groq could not be uninstalled: groq is not in the plugin folder"
        );
        assert_eq!(
            without_folders(
                "Groq could not be uninstalled: /home/someone/.local/share/typewhisper/plugins/.staging is not a folder",
                dir,
                home,
            ),
            "Groq could not be uninstalled: ~/.local/share/typewhisper/plugins/.staging is not a folder"
        );
        assert_eq!(
            without_folders(
                "Groq could not be uninstalled: Permission denied (os error 13)",
                dir,
                home
            ),
            "Groq could not be uninstalled: Permission denied (os error 13)"
        );
        // A home of "/" would replace every slash.
        assert_eq!(
            without_folders("a /b/c d", Path::new("/x"), Path::new("/")),
            "a /b/c d"
        );
    }

    #[test]
    fn every_change_names_its_plugin() {
        let id = "com.typewhisper.whisper";
        let changes = [
            Change::Put {
                id: id.into(),
                name: "Whisper".into(),
                staged: PathBuf::new(),
                replaces: None,
                update: true,
                generation: 1,
            },
            Change::Remove {
                id: id.into(),
                name: "Whisper".into(),
                dir: PathBuf::new(),
                data: Some(PathBuf::new()),
            },
            Change::Adopt {
                id: id.into(),
                name: "Whisper".into(),
            },
            Change::Forget {
                id: id.into(),
                name: "Whisper".into(),
                data: None,
            },
            Change::Cleanup {
                id: id.into(),
                name: "Whisper".into(),
                left: Leftovers::default(),
            },
        ];
        for change in &changes {
            assert_eq!(change.id(), id);
        }
    }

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
        let groq = "com.typewhisper.groq";
        installer
            .begin(groq, Ask::Remove, true, Operation::Remove)
            .unwrap();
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
        // The removal still runs until the keys are gone, which happens
        // after the search, so a new installation cannot start.
        assert_eq!(installer.running(groq), Some(Running::Remove));
        assert_eq!(
            installer.begin(groq, Ask::Download, false, download(1)),
            Err(Refusal::Uninstalling)
        );
        let _ = std::fs::remove_dir_all(data);
    }

    fn download(generation: u64) -> Operation {
        Operation::Download {
            generation,
            cancel: Arc::new(AtomicBool::new(false)),
            fraction: 0.0,
        }
    }

    type Outcome = Result<(), Refusal>;

    /// Every pair of what runs for a plugin and what the user asks for it.
    #[test]
    fn one_operation_runs_per_plugin() {
        use Refusal::{Downloading, InstalledAgain, Installing, NothingToCancel, Uninstalling};
        const ASKS: [Ask; 4] = [Ask::Download, Ask::Remove, Ask::Cleanup, Ask::Cancel];
        let ok = Ok(());
        #[rustfmt::skip]
        let table: [(Option<Running>, [Outcome; 4]); 5] = [
            // runs                    Download            Remove              Cleanup              Cancel
            (None,                    [ok,                ok,                 ok,                  Err(NothingToCancel)]),
            (Some(Running::Download), [Err(Installing),   Err(Downloading),   Err(InstalledAgain), ok]),
            (Some(Running::Install),  [Err(Installing),   Err(Installing),    Err(InstalledAgain), Err(NothingToCancel)]),
            (Some(Running::Remove),   [Err(Uninstalling), Err(Uninstalling),  Err(Uninstalling),   Err(NothingToCancel)]),
            (Some(Running::Cleanup),  [Err(Uninstalling), Err(Uninstalling),  Err(Uninstalling),   Err(NothingToCancel)]),
        ];
        for (running, expected) in table {
            for (ask, want) in ASKS.into_iter().zip(expected) {
                assert_eq!(
                    admit(ask, running, false),
                    want,
                    "{ask:?} while {running:?}"
                );
            }
        }
        // What a removal left belongs to an installed plugin; the rest does
        // not depend on whether it is installed.
        assert_eq!(admit(Ask::Cleanup, None, true), Err(InstalledAgain));
        for (running, _) in table {
            for ask in [Ask::Download, Ask::Remove, Ask::Cancel] {
                assert_eq!(
                    admit(ask, running, true),
                    admit(ask, running, false),
                    "{ask:?} while {running:?}"
                );
            }
        }
    }

    #[test]
    fn a_retry_never_takes_the_data_of_a_reinstall() {
        let id = "com.typewhisper.groq";
        let mut installer = Installer::default();
        // A removal left data; its keyring cleanup still runs.
        installer
            .begin(id, Ask::Remove, true, Operation::Remove)
            .unwrap();
        assert_eq!(
            installer.begin(id, Ask::Download, false, download(1)),
            Err(Refusal::Uninstalling)
        );
        installer.end(id);
        // A reinstall downloads, then waits to be put in place, then is
        // installed: Retry is refused all along.
        installer
            .begin(id, Ask::Download, false, download(2))
            .unwrap();
        let retry = |installer: &mut Installer, installed| {
            installer.begin(id, Ask::Cleanup, installed, Operation::Cleanup)
        };
        assert_eq!(retry(&mut installer, false), Err(Refusal::InstalledAgain));
        installer
            .running
            .insert(id.into(), Operation::Install { generation: 2 });
        assert_eq!(retry(&mut installer, false), Err(Refusal::InstalledAgain));
        installer.end(id);
        assert_eq!(retry(&mut installer, true), Err(Refusal::InstalledAgain));
        // Uninstalled again, the retry runs, and nothing starts beside it.
        assert_eq!(retry(&mut installer, false), Ok(()));
        assert_eq!(
            installer.begin(id, Ask::Download, false, download(3)),
            Err(Refusal::Uninstalling)
        );
        // Another plugin is not held up.
        assert_eq!(
            installer.begin(
                "com.typewhisper.whisper-cpp",
                Ask::Download,
                false,
                download(4)
            ),
            Ok(())
        );
    }

    #[test]
    fn cancel_stops_only_a_download_and_clears_the_way() {
        let id = "com.typewhisper.groq";
        let mut installer = Installer::default();
        installer.failed.insert(id.into(), Problem::Mismatch);
        let flag = Arc::new(AtomicBool::new(false));
        let running = Operation::Download {
            generation: 7,
            cancel: Arc::clone(&flag),
            fraction: 0.3,
        };
        installer.begin(id, Ask::Download, true, running).unwrap();
        // A new operation clears the failure the row showed.
        assert!(!installer.failed.contains_key(id));
        assert!(installer.downloads(id, 7));
        assert!(!installer.downloads(id, 6));
        assert_eq!(
            installer.begin(id, Ask::Remove, true, Operation::Remove),
            Err(Refusal::Downloading)
        );
        assert!(installer.cancel(id));
        assert!(flag.load(Ordering::Relaxed));
        // The cancelled download's result counts no more.
        assert!(!installer.downloads(id, 7));
        assert!(!installer.cancel(id));
        installer
            .begin(id, Ask::Remove, true, Operation::Remove)
            .unwrap();
        assert!(!installer.cancel(id));
        assert_eq!(installer.running(id), Some(Running::Remove));
    }

    #[test]
    fn is_idle_only_while_nothing_runs_or_waits() {
        let id = "com.typewhisper.groq";
        let mut installer = Installer::default();
        assert!(installer.idle());
        // A failed download is over.
        installer.failed.insert(id.into(), Problem::Disk);
        assert!(installer.idle());
        installer
            .begin(id, Ask::Download, false, download(1))
            .unwrap();
        assert!(!installer.idle());
        // The unpacked plugin waits for the next search.
        installer
            .running
            .insert(id.into(), Operation::Install { generation: 1 });
        assert!(!installer.idle());
        installer.end(id);
        assert!(installer.idle());
        // A removal runs on until the keyring is cleaned, after the search
        // took what was pending.
        installer
            .begin(id, Ask::Remove, true, Operation::Remove)
            .unwrap();
        installer.pending.push(Change::Remove {
            id: id.into(),
            name: "Groq".into(),
            dir: PathBuf::from("plugins").join(id),
            data: None,
        });
        assert!(!installer.idle());
        installer.pending.clear();
        assert!(!installer.idle());
        installer.end(id);
        assert!(installer.idle());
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

    #[test]
    fn the_error_log_keeps_failures_but_not_cancellations() {
        assert_eq!(
            failure_entry("Whisper", Problem::Interrupted).as_deref(),
            Some("Whisper: The download was interrupted.")
        );
        assert_eq!(
            failure_entry("Whisper", Problem::Disk).as_deref(),
            Some("Whisper: The plugin could not be saved.")
        );
        assert_eq!(
            failure_entry("Groq", Problem::Unreachable).as_deref(),
            Some("Groq: The package repository could not be reached.")
        );
        // Cancel on the row, or a dismissed password dialog.
        assert_eq!(failure_entry("Whisper", Problem::Cancelled), None);
        assert_eq!(failure_entry("Groq", Problem::NotAuthorized), None);
    }
}
