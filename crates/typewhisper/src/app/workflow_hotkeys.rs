//! Workflows with a hotkey of their own, as on macOS: each binds its own
//! shortcut in the hotkeys' portal session, and a press starts a dictation
//! through that workflow the way Hybrid does, a short press toggling and a
//! hold recording until the release, or opens the workflow palette with
//! only that workflow for the selected text. The desktop keeps the keys and
//! asks for them in its dialog, as for the app's other hotkeys.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::thread::LocalKey;
use std::time::{Duration, Instant};

use adw::prelude::*;
use gtk::glib;
use tw_platform::i18n::tr_with;
use tw_platform::shortcuts::{Command, ShortcutEvent, Trigger};
use tw_workflows::Workflows;

use super::{
    App, NOTHING_TO_PASTE_FEEDBACK, Phase, bind_hotkeys, palette, start_recording, stop_recording,
    workflow_editor, workflows,
};
use crate::APP_ID;
use crate::hotkeys::{Id, Row, WORKFLOW_PREFIX, WorkflowShortcut};
use crate::kglobalaccel;

thread_local! {
    /// The workflows were read, so that their hotkeys count.
    static LOADED: Cell<bool> = const { Cell::new(false) };
    /// The workflows' shortcuts the desktop's were last cleaned up for, see
    /// [`remove_stale`], with the count of [`BINDS`] then; `None` again once
    /// the hotkeys bind again or that cleanup did not finish.
    static CLEANED: RefCell<Option<(u64, Vec<String>)>> = const { RefCell::new(None) };
    /// Counts the binds that began, so that a cleanup stops at a new one.
    static BINDS: Cell<u64> = const { Cell::new(0) };
    /// The cleanups that run, which a bind waits for.
    static CLEANUPS: Cell<u32> = const { Cell::new(0) };
    /// The binds that wait for them, during which no cleanup begins.
    static WAITING: Cell<u32> = const { Cell::new(0) };
    /// The workflows' hotkeys as Hotkeys and Workflows show them, so that
    /// they are drawn again only when they change.
    static SHOWN: RefCell<Option<Vec<(String, String, Row)>>> = const { RefCell::new(None) };
}

/// The workflows with a hotkey of their own, in the user's order. A
/// workflow whose ID cannot name a shortcut has none.
fn wanted(workflows: &Workflows) -> Vec<WorkflowShortcut> {
    workflows
        .all()
        .iter()
        .filter(|w| w.trigger.has_shortcut() && Id::workflow(&w.id).is_some())
        .map(|w| WorkflowShortcut {
            id: w.id.clone(),
            name: w.name.clone(),
            selected_text: w.trigger.processes_selected_text(),
        })
        .collect()
}

/// The workflows were read at the start.
pub(super) fn start(app: &Rc<App>) {
    LOADED.set(true);
    sync(app);
}

/// The workflows changed, a bind ended or a recording did: the hotkeys take
/// the workflows' shortcuts, and the open session binds again when it lacks
/// one, has one of a workflow that is gone, or a workflow got a new name.
/// The desktop asks for the keys of new ones in its dialog. Not while a
/// recording runs, whose held key's release the session must hear.
pub(super) fn sync(app: &Rc<App>) {
    if !LOADED.get() {
        return;
    }
    let list = wanted(&app.workflows.borrow());
    let (changed, rebind) = {
        let mut hotkeys = app.hotkeys.borrow_mut();
        let before = hotkeys.stored().clone();
        hotkeys.set_workflows(list);
        (*hotkeys.stored() != before, hotkeys.needs_rebind())
    };
    if changed {
        app.save_hotkeys();
    }
    if rebind && !app.rebind_would_cut_recording() {
        let list = app.hotkeys.borrow().target_list();
        glib::spawn_future_local(bind_hotkeys(Rc::clone(app), list));
    } else if !rebind {
        remove_stale(app);
    }
    refresh(app);
}

/// On KDE Plasma from 6.7.4, the shortcut of a workflow that was deleted or
/// lost its own stays in the desktop's settings after the hotkeys bound
/// without it; this removes it, see [`kglobalaccel::remove_stale`]. Once
/// for each list of the workflows' shortcuts, and not while the workflows
/// could not be read, whose shortcuts would all look stale. Not while the
/// hotkeys bind or a bind waits either: the sync at the end of the bind
/// cleans up.
fn remove_stale(app: &App) {
    if app.state.borrow().kglobalaccel.is_none()
        || app.workflows_file.borrow().load_error().is_some()
        || app.hotkeys.borrow().is_binding()
        || WAITING.get() > 0
    {
        return;
    }
    let kept: Vec<String> = app
        .hotkeys
        .borrow()
        .workflows()
        .iter()
        .filter_map(|w| Id::workflow(&w.id))
        .map(|id| id.portal_id())
        .collect();
    if CLEANED.with_borrow(|cleaned| cleaned.as_ref().is_some_and(|(_, list)| *list == kept)) {
        return;
    }
    let Some(connection) = app
        .ui
        .window
        .window
        .application()
        .and_then(|a| a.dbus_connection())
    else {
        return;
    };
    let binds = BINDS.get();
    CLEANED.set(Some((binds, kept.clone())));
    let running = Counted::begin(&CLEANUPS);
    glib::spawn_future_local(async move {
        let _running = running;
        let current = || BINDS.get() == binds;
        let done =
            kglobalaccel::remove_stale(&connection, APP_ID, WORKFLOW_PREFIX, &kept, current).await;
        // A removal without an answer in time may still sit in the
        // connection's queue; out on the bus, it reaches kglobalacceld
        // before a bind that waits for this cleanup.
        if let Err(error) = connection.flush_future().await {
            eprintln!("typewhisper: the shortcut cleanup's calls could not be sent: {error}");
        }
        if !done {
            // Unless a later cleanup took its place.
            CLEANED.with_borrow_mut(|cleaned| {
                if cleaned
                    .as_ref()
                    .is_some_and(|(run, list)| *run == binds && *list == kept)
                {
                    *cleaned = None;
                }
            });
        }
    });
}

/// One of [`CLEANUPS`] or [`WAITING`], counted until it is dropped.
struct Counted(&'static LocalKey<Cell<u32>>);

impl Counted {
    fn begin(count: &'static LocalKey<Cell<u32>>) -> Self {
        count.set(count.get() + 1);
        Counted(count)
    }
}

impl Drop for Counted {
    fn drop(&mut self) {
        self.0.set(self.0.get().saturating_sub(1));
    }
}

/// How often a bind looks whether the cleanups ended.
const CLEANUP_CHECK: Duration = Duration::from_millis(20);

/// A bind waits in [`binding`]. Until it begins, the hotkeys do not pause
/// and no other bind starts.
pub(super) fn bind_waits() -> bool {
    WAITING.get() > 0
}

/// A bind is about to begin. The bind may bring back a shortcut that a
/// running cleanup found stale, so the cleanup stops before its next call
/// to the desktop, and the bind waits until it has. A removal on its way
/// has its answer by then, or after a timeout is at least out on the bus,
/// before the portal, which talks to kglobalacceld over another
/// connection, binds. That is one call at most. No cleanup begins
/// meanwhile; the sync at the end of the bind cleans up again. Without a
/// cleanup that runs, this returns without waiting.
pub(super) async fn binding() {
    BINDS.set(BINDS.get().wrapping_add(1));
    CLEANED.set(None);
    let _waiting = Counted::begin(&WAITING);
    while CLEANUPS.get() > 0 {
        glib::timeout_future(CLEANUP_CHECK).await;
    }
}

/// The hotkey of the workflow with the ID `workflow` went down or up. Like
/// any dictation hotkey, a press ends the recording that runs. A workflow
/// that is turned off starts nothing, and the indicator says why. A hotkey
/// for the selected text opens the palette with its workflow on the press.
pub(super) fn pressed(app: &Rc<App>, workflow: &str, event: ShortcutEvent) {
    let selected_text = app
        .workflows
        .borrow()
        .get(workflow)
        .is_some_and(|w| w.trigger.processes_selected_text());
    if selected_text {
        if event == ShortcutEvent::Pressed {
            palette::open_for_workflow(app, workflow);
        }
        return;
    }
    let recording = app.state.borrow().phase == Phase::Recording;
    if event == ShortcutEvent::Pressed && !recording {
        let found = app
            .workflows
            .borrow()
            .get(workflow)
            .filter(|w| w.trigger.starts_dictation_by_shortcut())
            .map(|w| (w.is_enabled, w.name.clone()));
        match found {
            Some((true, _)) => {}
            Some((false, name)) => {
                app.indicator_feedback(
                    "error",
                    &tr_with("The workflow “{name}” is turned off.", &[("name", &name)]),
                    NOTHING_TO_PASTE_FEEDBACK,
                );
                return;
            }
            // Removed, or its hotkey turned off, before the session bound
            // again.
            None => return,
        }
    }
    let command = app.state.borrow_mut().interpreter.on_event(
        Trigger::Hybrid,
        event,
        recording,
        Instant::now(),
    );
    match command {
        Some(Command::Start) => {
            let _ = start_recording(app, Some(workflow.to_owned()));
        }
        Some(Command::Stop) => stop_recording(Rc::clone(app), false),
        None => {}
    }
}

/// Shows the workflows' hotkeys on Hotkeys, in the list of workflows and in
/// the editor.
pub(super) fn refresh(app: &App) {
    let shown: Vec<(String, String, Row)> = {
        let hotkeys = app.hotkeys.borrow();
        hotkeys
            .workflows()
            .iter()
            .map(|w| (w.id.clone(), w.name.clone(), hotkeys.workflow_row(&w.id)))
            .collect()
    };
    let changed = SHOWN.with_borrow_mut(|last| {
        let changed = last.as_ref() != Some(&shown);
        if changed {
            *last = Some(shown.clone());
        }
        changed
    });
    if changed {
        app.ui.hotkeys.show_workflows(
            shown
                .into_iter()
                .map(|(_, name, row)| (name, row))
                .collect(),
        );
        workflows::refresh(app);
    }
    workflow_editor::hotkeys_changed(app);
}
