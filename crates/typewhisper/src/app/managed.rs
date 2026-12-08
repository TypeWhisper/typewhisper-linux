//! The managed settings: read at the start before any other setting is
//! used, read again when the file changes, every 30 seconds, when the window
//! becomes active and on Refresh, and applied to the engines, the plugins,
//! the language models of workflows, the downloads and Launch at Login.
//! Advanced lists them.

use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use gtk::{gio, glib};
use tw_platform::policy::{self, Snapshot, Status};
use tw_plugin_host::InstalledPlugin;

use super::{App, Request, general};
use crate::managed::{self, Refusal, Restrictions};

/// How often the file is read again, as on macOS and Windows. A change
/// notice comes sooner where the file system sends one.
const RECHECK: Duration = Duration::from_secs(30);

pub(super) struct Managed {
    pub snapshot: Snapshot,
    pub restrictions: Restrictions,
    /// When the values in use were read, for "Last checked". It changes only
    /// when they change.
    read_at: Option<glib::DateTime>,
    /// The reads that changed the values, from 1 for the first, as on macOS,
    /// for the support report.
    revision: u64,
    /// The next search for engines takes the enforced or the user's engine
    /// anew, as the managed settings changed what may run.
    pub reselect: bool,
    /// The next search for engines also starts the engine that runs again,
    /// as the managed settings changed the model it must use.
    pub restart: bool,
    monitor: Option<gio::FileMonitor>,
}

impl Managed {
    /// Reads the file, before anything else is set up.
    pub(super) fn load() -> Self {
        let snapshot = policy::load();
        Self {
            restrictions: Restrictions::new(&snapshot),
            snapshot,
            read_at: glib::DateTime::now_local().ok(),
            revision: 1,
            reselect: false,
            restart: false,
            monitor: None,
        }
    }
}

pub(super) fn start(app: &Rc<App>) {
    let file = gio::File::for_path(policy::path());
    // Watching a file whose folder is missing still works: GIO checks for it.
    match file.monitor_file(gio::FileMonitorFlags::WATCH_MOVES, gio::Cancellable::NONE) {
        Ok(monitor) => {
            monitor.connect_changed(glib::clone!(
                #[weak]
                app,
                move |_, _, _, event| {
                    if event != gio::FileMonitorEvent::Changed {
                        refresh(&app);
                    }
                }
            ));
            app.managed.borrow_mut().monitor = Some(monitor);
        }
        Err(error) => eprintln!("typewhisper: the managed settings are not watched: {error}"),
    }
    let weak = Rc::downgrade(app);
    glib::timeout_add_local(RECHECK, move || {
        let Some(app) = weak.upgrade() else {
            return glib::ControlFlow::Break;
        };
        refresh(&app);
        glib::ControlFlow::Continue
    });
    app.ui.window.window.connect_is_active_notify(glib::clone!(
        #[weak]
        app,
        move |window| {
            if window.is_active() {
                refresh(&app);
            }
        }
    ));
    app.ui
        .advanced
        .managed
        .refresh
        .connect_clicked(glib::clone!(
            #[weak]
            app,
            move |_| refresh(&app)
        ));
    general::apply_policy(app);
    show(app);
}

/// Reads the file again and applies what changed.
pub(super) fn refresh(app: &Rc<App>) {
    let (chosen, applied) = super::recommendation_state(app);
    let changed = {
        let mut managed = app.managed.borrow_mut();
        let snapshot = policy::load().retaining(&managed.snapshot);
        // "Last checked" says when the values in use were read, as on macOS,
        // so an unchanged file leaves it.
        if snapshot == managed.snapshot {
            false
        } else {
            let restrictions = Restrictions::new(&snapshot);
            // Only a change of what may run moves the engine.
            if restrictions.engines_differ(&managed.restrictions) {
                managed.reselect = true;
            }
            if restrictions.pairs_differ(&managed.restrictions, chosen, applied) {
                managed.restart = true;
            }
            managed.restrictions = restrictions;
            managed.snapshot = snapshot;
            managed.read_at = glib::DateTime::now_local().ok();
            managed.revision += 1;
            true
        }
    };
    if !changed {
        return;
    }
    let engines = {
        let managed = app.managed.borrow();
        managed.reselect || managed.restart
    };
    if engines {
        app.request(Request::FindEngines);
    }
    apply(app);
}

/// Brings everything the managed settings touch up to date.
fn apply(app: &Rc<App>) {
    // A dictation's stream stops before anything else changes.
    super::live::recheck(app);
    app.refresh_pickers();
    app.refresh_model();
    app.refresh_managed_pages();
    super::language_model::changed(app);
    super::discover::refresh(app);
    general::apply_policy(app);
    // `SuppressOptionalPrompts` hides Home's hint on commercial terms.
    super::license::show(app);
    show(app);
}

/// The managed settings in the support report.
pub(super) fn report(app: &App) -> serde_json::Value {
    let managed = app.managed.borrow();
    let read_at = managed
        .read_at
        .as_ref()
        .and_then(|time| time.to_utc().ok())
        .and_then(|time| time.format_iso8601().ok());
    crate::diagnostics::report::policy(
        &managed.snapshot,
        managed.revision,
        read_at.as_deref(),
        managed.monitor.is_some(),
    )
}

/// Advanced › Managed Settings.
fn show(app: &App) {
    let managed = app.managed.borrow();
    let snapshot = &managed.snapshot;
    let mut problems = managed::problems(snapshot);
    // An unreadable file blocks the pairs too, which the summary says.
    if snapshot.status != Status::Unreadable {
        if let Some(problem) = pair_problem(app) {
            problems.push(format!("{}: {problem}", policy::TRANSCRIPTION_PROVIDER_ID));
        }
        if let Some(Err(refusal)) = super::language_model::enforced(app) {
            problems.push(format!("{}: {}", policy::LLM_PROVIDER_ID, refusal.text()));
        }
    }
    let checked = managed
        .read_at
        .as_ref()
        .and_then(|time| time.format("%X").ok())
        .map(|time| managed::last_checked(&time));
    app.ui.advanced.managed.show(
        managed::is_visible(snapshot),
        &managed::summary(snapshot),
        &managed::rows(snapshot),
        &problems,
        checked.as_deref(),
    );
}

/// Why the enforced engine cannot be used, from the engines found.
fn pair_problem(app: &App) -> Option<String> {
    let setup = app.setup.borrow();
    pair_problem_of(app, setup.engines()).map(Refusal::text)
}

/// Why the enforced engine cannot be used, from these engines.
pub(super) fn pair_problem_of(app: &App, engines: &[InstalledPlugin]) -> Option<Refusal> {
    let restrictions = app.restrictions();
    let settings = app.settings.borrow();
    let engines = engines.iter().map(|e| {
        (
            e.manifest.id.as_str(),
            e.manifest.locality.as_str(),
            settings.plugin_enabled(&e.manifest.id),
        )
    });
    restrictions.pair_problem(engines)
}

/// Called when the engines were found or a plugin was turned on or off, as
/// the pair's problem depends on them.
pub(super) fn engines_changed(app: &App) {
    show(app);
}

/// Called when the language models were listed or changed, as the problem
/// of the enforced language model depends on them.
pub(super) fn language_models_changed(app: &App) {
    show(app);
}

/// Whether Managed Settings needs the language models listed: Advanced
/// shows it, and an enforced language model may be the reason for a
/// problem there.
pub(super) fn needs_language_models(app: &App) -> bool {
    app.ui.window.showing(crate::window::ADVANCED) && super::language_model::locked(app)
}

/// Advanced opened: the language models are asked for if Managed Settings
/// needs them, as they are listed only when something uses them.
pub(super) fn shown(app: &Rc<App>) {
    if needs_language_models(app) {
        super::language_model::refresh(app);
    }
}
