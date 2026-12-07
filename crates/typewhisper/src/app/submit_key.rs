//! Enter during a dictation, as on macOS: while a dictation records whose
//! workflow presses Enter "When I press Enter during dictation", Return or
//! the keypad's Enter without modifiers stops the recording, the text goes
//! in, and Enter follows when there is text. Shift+Enter and the other
//! combinations still reach the app in front.
//!
//! The keys go the way Esc does: through the GNOME Shell extension, KDE
//! Plasma's KGlobalAccel, or elsewhere a portal session of their own. That
//! session binds only Return, and only while such a dictation records, so
//! the apps keep Return the rest of the time; the Esc session stays open
//! for every dictation.

use std::cell::RefCell;
use std::rc::Rc;

use futures_util::StreamExt;
use gtk::{gio, glib};
use tw_platform::i18n::tr;
use tw_platform::shortcuts::{NewBinding, ShortcutEvent, ShortcutSession, Signal};
use tw_workflows::AutoEnter;

use super::{App, Phase, is_gnome, stop_recording, workflows};
use crate::hotkeys::{EscapeGrab, EscapeMeans, EscapeRoute, GrabStep};
use crate::kglobalaccel::{self, KGlobalAccel};

/// The portal session's shortcut.
const SUBMIT: &str = "submit";

#[derive(Default)]
struct Submit {
    /// kglobalacceld's component for Enter, on KDE Plasma.
    kglobalaccel: Option<Rc<KGlobalAccel>>,
    grab: EscapeGrab,
    /// The portal session that binds Return, and the task that hears it.
    session: Option<(Rc<ShortcutSession>, glib::JoinHandle<()>)>,
    opening: bool,
    /// Binding failed or the user declined it; it is not asked for again
    /// until the recording ends.
    failed: bool,
    /// The dictation whose recording Enter stopped.
    submitted: Option<u64>,
}

thread_local! {
    static SUBMIT_KEY: RefCell<Submit> = RefCell::default();
}

/// Hears Enter from the extension, and on KDE Plasma finds kglobalacceld,
/// removing a shortcut that a run that crashed left behind.
pub(super) async fn start(app: &Rc<App>, bus: Option<&gio::DBusConnection>) {
    if let Some(bridge) = app.state.borrow().bridge.as_ref() {
        bridge.connect_submit_key(glib::clone!(
            #[weak]
            app,
            move || pressed(&app)
        ));
    }
    let Some(bus) = bus else {
        return;
    };
    let heard = glib::clone!(
        #[weak]
        app,
        move || pressed(&app)
    );
    if let Some(found) = KGlobalAccel::find_for(kglobalaccel::SUBMIT, bus, heard).await {
        found.release();
        SUBMIT_KEY.with_borrow_mut(|submit| submit.kglobalaccel = Some(Rc::new(found)));
    }
}

/// Gives Enter back while the app quits.
pub(super) fn quit() {
    SUBMIT_KEY.with_borrow(|submit| {
        if let Some(kglobalaccel) = submit.kglobalaccel.as_ref() {
            kglobalaccel.release_now();
        }
    });
}

/// How Enter reaches the app while a dictation records.
fn route(app: &App) -> EscapeRoute {
    let state = app.state.borrow();
    EscapeRoute::new(EscapeMeans {
        gnome: is_gnome(),
        extension: state.bridge.as_ref().is_some_and(|b| b.takes_submit_key()),
        kglobalaccel: SUBMIT_KEY.with_borrow(|submit| submit.kglobalaccel.is_some()),
        portal: state.connection.is_some(),
    })
}

/// Why Enter during a dictation does not work here, for the workflow
/// editor; `None` when it does.
pub(super) fn missing_route(app: &App) -> Option<String> {
    if route(app) != EscapeRoute::None {
        return None;
    }
    Some(if is_gnome() {
        tr(
            "On GNOME this needs the current TypeWhisper extension. Without it, the text is inserted without Enter.",
        )
    } else {
        tr("This desktop gives TypeWhisper no Enter key, so the text is inserted without Enter.")
    })
}

/// The dictation that records submits with Enter: its workflow, as the app
/// it began in chooses it, says so.
fn wanted(app: &App) -> bool {
    let state = app.state.borrow();
    if state.phase != Phase::Recording || state.recorder.is_none() {
        return false;
    }
    let workflows = app.workflows.borrow();
    workflows::for_dictation(&workflows, &state.destination)
        .is_some_and(|w| w.output.auto_enter_mode() == AutoEnter::DuringDictation)
}

/// Takes Enter while the dictation that records submits with it, and gives
/// it back afterwards. Called whenever the dictation's phase changes.
pub(super) fn refresh(app: &Rc<App>) {
    let wanted = wanted(app);
    let route = route(app);
    if let Some(bridge) = app.state.borrow().bridge.as_ref() {
        bridge.set_submit_key(wanted && route == EscapeRoute::Extension);
    }
    grab(app, wanted && route == EscapeRoute::KGlobalAccel);
    if wanted && route == EscapeRoute::Portal {
        open_session(app);
    } else {
        SUBMIT_KEY.with_borrow_mut(|submit| submit.failed = false);
        close_session();
    }
}

/// Whether Enter stopped the recording of the dictation `run`.
pub(super) fn submitted(run: u64) -> bool {
    SUBMIT_KEY.with_borrow(|submit| submit.submitted == Some(run))
}

/// Enter went down while the app held it: the recording stops, and its
/// text is submitted once it is in.
fn pressed(app: &Rc<App>) {
    if !wanted(app) {
        return;
    }
    let run = {
        let mut state = app.state.borrow_mut();
        // A hotkey still held from this recording must not end the next one.
        state.interpreter.reset();
        state.recorder.as_ref().map(|recording| recording.run)
    };
    SUBMIT_KEY.with_borrow_mut(|submit| submit.submitted = run);
    stop_recording(Rc::clone(app), false);
}

/// Takes Enter through KGlobalAccel while `wanted`, on KDE Plasma.
fn grab(app: &Rc<App>, wanted: bool) {
    let found = SUBMIT_KEY.with_borrow_mut(|submit| {
        let kglobalaccel = submit.kglobalaccel.clone()?;
        Some((kglobalaccel, submit.grab.want(wanted)))
    });
    if let Some((kglobalaccel, step)) = found {
        take_grab_step(app, &kglobalaccel, step);
    }
}

fn take_grab_step(app: &Rc<App>, kglobalaccel: &Rc<KGlobalAccel>, step: GrabStep) {
    match step {
        GrabStep::Grab(grab) => kglobalaccel.grab(glib::clone!(
            #[weak]
            app,
            #[strong]
            kglobalaccel,
            move |answer| {
                let step = SUBMIT_KEY.with_borrow_mut(|submit| submit.grab.answered(grab, answer));
                take_grab_step(&app, &kglobalaccel, step);
            }
        )),
        GrabStep::Release => kglobalaccel.release(),
        GrabStep::Nothing => {}
    }
}

/// Opens the session that takes Return, unless it is open or opening.
fn open_session(app: &Rc<App>) {
    let opening = SUBMIT_KEY.with_borrow_mut(|submit| {
        if submit.session.is_some() || submit.opening || submit.failed {
            return false;
        }
        submit.opening = true;
        true
    });
    if !opening {
        return;
    }
    let Some(connection) = app.state.borrow().connection.clone() else {
        SUBMIT_KEY.with_borrow_mut(|submit| submit.opening = false);
        return;
    };
    glib::spawn_future_local(glib::clone!(
        #[strong]
        app,
        async move {
            let binding = NewBinding {
                id: SUBMIT.to_owned(),
                description: tr("Stop the dictation, insert its text and press Enter"),
                trigger: Some("Return"),
            };
            let bound = ShortcutSession::bind(&connection, &[binding]).await;
            SUBMIT_KEY.with_borrow_mut(|submit| submit.opening = false);
            match bound {
                Ok((session, bindings, _))
                    if !bindings
                        .iter()
                        .any(|b| b.id == SUBMIT && !b.trigger_description.is_empty()) =>
                {
                    // The user cleared the key, or another app holds Return
                    // in an X11 session.
                    let _ = session.close().await;
                    SUBMIT_KEY.with_borrow_mut(|submit| submit.failed = true);
                }
                Ok((session, _, mut signals)) => {
                    let heard = glib::clone!(
                        #[strong]
                        app,
                        async move {
                            while let Some(signal) = signals.next().await {
                                if signal == Signal::Key(SUBMIT.into(), ShortcutEvent::Pressed) {
                                    pressed(&app);
                                }
                            }
                        }
                    );
                    let listener = glib::spawn_future_local(heard);
                    SUBMIT_KEY.with_borrow_mut(|submit| {
                        submit.session = Some((Rc::new(session), listener));
                    });
                }
                Err(error) => {
                    SUBMIT_KEY.with_borrow_mut(|submit| submit.failed = true);
                    eprintln!("typewhisper: no Enter while dictating: {error}");
                }
            }
            // The recording may have ended meanwhile.
            refresh(&app);
        }
    ));
}

/// Gives Return back to the other apps.
fn close_session() {
    let Some((session, listener)) = SUBMIT_KEY.with_borrow_mut(|submit| submit.session.take())
    else {
        return;
    };
    listener.abort();
    glib::spawn_future_local(async move {
        let _ = session.close().await;
    });
}
