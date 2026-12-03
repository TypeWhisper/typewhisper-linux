//! General: the app language, which applies after a restart as on macOS,
//! and Launch at Login.
//!
//! Outside Flatpak, Launch at Login writes the XDG autostart file and the
//! switch shows whether it is there. A Flatpak asks the Background portal,
//! and the switch shows what the portal last confirmed, as the sandbox
//! cannot see the file. Either way the app then starts at login without its
//! window, see `reveal_without_status_menu`.
//!
//! The managed settings may enforce Launch at Login, which locks the switch,
//! or recommend it to a user who has not chosen, as on macOS.

use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;
use serde_json::Value;
use tw_platform::autostart::{self, AutostartFile, BACKGROUND_OPTION, BackgroundError};
use tw_platform::i18n::{self, n_, tr, tr_with};
use tw_platform::settings;

use super::App;
use crate::managed::{self, LaunchState};
use crate::pages::general::LanguageNote;
use crate::{APP_ID, restart, window};

/// Why the app asks to start at login, which the desktop's dialog shows.
const REASON: &str =
    n_("TypeWhisper starts when you log in, so the dictation hotkeys work right away.");
/// The Flatpak's command, which the portal runs with `flatpak run`.
const FLATPAK_COMMAND: &str = "typewhisper";

pub(super) fn start(app: &Rc<App>) {
    let page = &app.ui.general;
    let saved = app
        .settings
        .borrow()
        .string(settings::PREFERRED_APP_LANGUAGE);
    page.show_language(saved.as_deref());
    show_language_note(app);
    page.language.connect_selected_notify(glib::clone!(
        #[weak]
        app,
        move |_| {
            if !app.ui.general.showing() {
                choose_language(&app);
            }
        }
    ));
    show_launch_at_login(app);
    page.launch_at_login.connect_active_notify(glib::clone!(
        #[weak]
        app,
        move |row| {
            if !app.ui.general.showing() {
                change_launch_at_login(&app, row.is_active());
            }
        }
    ));
}

/// Shows the state anew when General opens, as the desktop's settings may
/// have changed the autostart file meanwhile.
pub(super) fn refresh(app: &App) {
    show_launch_at_login(app);
}

/// What follows the pick of an app language, once saving it was tried.
#[derive(Debug, PartialEq, Eq)]
enum AfterPick {
    Nothing,
    /// As on macOS, the app offers to restart for the new language.
    AskToRestart,
    /// The language could not be saved, so the picker goes back to the
    /// saved one: a restart would not apply it.
    GoBack,
}

fn after_pick(saved: bool, picked: Option<&str>, at_start: Option<&str>) -> AfterPick {
    if !saved {
        AfterPick::GoBack
    } else if picked != at_start {
        AfterPick::AskToRestart
    } else {
        AfterPick::Nothing
    }
}

/// Saves the language and, as on macOS, offers to restart for it.
fn choose_language(app: &Rc<App>) {
    let code = app.ui.general.language();
    let before = app
        .settings
        .borrow()
        .string(settings::PREFERRED_APP_LANGUAGE);
    let stored = |code: Option<&str>| code.map_or(Value::Null, Value::from);
    let saved = app
        .settings
        .borrow_mut()
        .set_values(vec![(settings::PREFERRED_APP_LANGUAGE, stored(code))]);
    if let Err(error) = &saved {
        app.toast(&tr_with(
            "The setting could not be saved: {error}",
            &[("error", &error.to_string())],
        ));
    }
    match after_pick(saved.is_ok(), code, i18n::app_language_at_start()) {
        AfterPick::Nothing => {
            show_language_note(app);
        }
        AfterPick::AskToRestart => {
            show_language_note(app);
            ask_to_restart(app);
        }
        AfterPick::GoBack => {
            // The settings keep the new value in memory; a later save of
            // another setting would write it.
            let _ = app.settings.borrow_mut().set_values(vec![(
                settings::PREFERRED_APP_LANGUAGE,
                stored(before.as_deref()),
            )]);
            // The picker keeps the pick while it reports it.
            glib::idle_add_local_once(glib::clone!(
                #[weak]
                app,
                move || {
                    app.ui.general.show_language(before.as_deref());
                    show_language_note(&app);
                }
            ));
        }
    }
}

/// Notes on the row that the picked language waits for a restart, or that
/// the system cannot show the language the app started with.
fn show_language_note(app: &App) -> LanguageNote {
    let picked = app.ui.general.language();
    let note = if picked != i18n::app_language_at_start() {
        LanguageNote::Restart
    } else if i18n::app_language_unavailable() {
        LanguageNote::Unavailable
    } else {
        LanguageNote::None
    };
    app.ui.general.show_language_note(note);
    note
}

fn ask_to_restart(app: &Rc<App>) {
    let dialog = adw::AlertDialog::new(
        Some(&tr("Restart Required")),
        Some(&tr(
            "The language change will take effect after restarting TypeWhisper.",
        )),
    );
    dialog.add_responses(&[("later", &tr("Later")), ("restart", &tr("Restart Now"))]);
    dialog.set_response_appearance("restart", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("restart"));
    dialog.set_close_response("later");
    dialog.connect_response(
        Some("restart"),
        glib::clone!(
            #[weak]
            app,
            move |_, _| restart(&app)
        ),
    );
    dialog.present(Some(&app.ui.window.window));
}

/// Quits, and starts again on General.
fn restart(app: &App) {
    if let Err(error) = restart::request(window::GENERAL) {
        app.toast(&tr_with(
            "TypeWhisper could not restart: {error}",
            &[("error", &error.to_string())],
        ));
        return;
    }
    if let Some(application) = app.ui.window.window.application() {
        application.quit();
    }
}

/// The managed settings enforce Launch at Login, or it waits for them.
fn launch_locked(app: &App) -> bool {
    managed::launch_plan(&app.managed.borrow().snapshot, LaunchState::default()).locked
}

/// Whether TypeWhisper starts at login, as far as the app can tell. Earlier
/// versions of the Flatpak kept the portal's answer as the user's choice.
fn starts_at_login(app: &App) -> bool {
    if autostart::sandboxed() {
        let settings = app.settings.borrow();
        settings
            .value(settings::LAUNCH_AT_LOGIN_PORTAL_STATE)
            .or_else(|| settings.value(settings::LAUNCH_AT_LOGIN_USER_CHOICE))
            .and_then(Value::as_bool)
            .unwrap_or(false)
    } else {
        AutostartFile::new(APP_ID).is_ok_and(|file| file.enabled())
    }
}

/// Who changes Launch at Login.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Change {
    /// The user, on General: the new state is saved as the user's choice.
    User,
    /// The managed settings enforce or recommend a state.
    Policy,
    /// The state kept before the managed settings enforced one comes back.
    /// It is forgotten once that worked, so a failure tries again later.
    Restore,
}

fn show_launch_at_login(app: &App) {
    let locked = launch_locked(app);
    app.ui
        .general
        .show_launch_at_login(starts_at_login(app), locked);
}

/// Applies Launch at Login from the managed settings, at the start and when
/// they change: an enforced value is set after the state before it is kept,
/// and that state comes back once the value is gone. A recommendation is
/// set once, for a user who has not chosen.
pub(super) fn apply_policy(app: &Rc<App>) {
    let current = starts_at_login(app);
    let plan = {
        let settings = app.settings.borrow();
        let state = LaunchState {
            current,
            retained: settings
                .value(settings::MANAGED_LAUNCH_AT_LOGIN_RETAINED_STATE)
                .and_then(Value::as_bool),
            // Outside Flatpak, an autostart file is there only when the user
            // switched it on.
            user_chose: settings
                .value(settings::LAUNCH_AT_LOGIN_USER_CHOICE)
                .is_some()
                || (current && !autostart::sandboxed()),
            setup_completed: settings.bool(settings::SETUP_WIZARD_COMPLETED, false),
            recommendation_applied: settings.bool(
                settings::MANAGED_LAUNCH_AT_LOGIN_RECOMMENDATION_APPLIED,
                false,
            ),
        };
        managed::launch_plan(&app.managed.borrow().snapshot, state)
    };
    let mut values = Vec::new();
    if let Some(retain) = plan.retain {
        values.push((
            settings::MANAGED_LAUNCH_AT_LOGIN_RETAINED_STATE,
            Value::Bool(retain),
        ));
    }
    if plan.recommendation_applied {
        values.push((
            settings::MANAGED_LAUNCH_AT_LOGIN_RECOMMENDATION_APPLIED,
            Value::Bool(true),
        ));
    }
    if !values.is_empty()
        && let Err(error) = app.settings.borrow_mut().set_values(values)
    {
        app.toast(&tr_with(
            "The setting could not be saved: {error}",
            &[("error", &error.to_string())],
        ));
    }
    match plan.set {
        Some(enable) if enable != current => {
            let change = if plan.restores {
                Change::Restore
            } else {
                Change::Policy
            };
            set_launch_at_login(app, enable, change);
        }
        _ => {
            if plan.restores {
                forget_retained(app);
            }
            show_launch_at_login(app);
        }
    }
}

/// The state kept before enforcement is back, so it is no longer kept.
fn forget_retained(app: &App) {
    let forgotten = app.settings.borrow_mut().set_values(vec![(
        settings::MANAGED_LAUNCH_AT_LOGIN_RETAINED_STATE,
        Value::Null,
    )]);
    if let Err(error) = forgotten {
        app.toast(&tr_with(
            "The setting could not be saved: {error}",
            &[("error", &error.to_string())],
        ));
    }
}

fn change_launch_at_login(app: &Rc<App>, enable: bool) {
    if launch_locked(app) {
        // The switch is locked; this only guards against a late change.
        show_launch_at_login(app);
        return;
    }
    set_launch_at_login(app, enable, Change::User);
}

/// Turns Launch at Login on or off and shows the outcome. A change by the
/// user is also saved as the user's choice, so a recommendation leaves it
/// alone; one by the managed settings is not.
fn set_launch_at_login(app: &Rc<App>, enable: bool, change: Change) {
    if autostart::sandboxed() {
        glib::spawn_future_local(ask_portal(Rc::clone(app), enable, change));
        return;
    }
    let changed = AutostartFile::new(APP_ID).and_then(|file| {
        if enable {
            file.enable(&tw_platform::executable()?)
        } else {
            file.disable()
        }
    });
    match changed {
        Ok(()) if change == Change::User => {
            let _ = app
                .settings
                .borrow_mut()
                .set_bool(settings::LAUNCH_AT_LOGIN_USER_CHOICE, enable);
        }
        Ok(()) if change == Change::Restore => forget_retained(app),
        Ok(()) => {}
        Err(error) => app.toast(&tr_with(
            "Launch at Login could not be changed: {error}",
            &[("error", &error.to_string())],
        )),
    }
    // The switch keeps the user's change while it reports it, so the state
    // shows once that is done.
    glib::idle_add_local_once(glib::clone!(
        #[weak]
        app,
        move || show_launch_at_login(&app)
    ));
}

/// What the user hears about a change of Launch at Login that the
/// Background portal did not make.
#[derive(Debug, PartialEq, Eq)]
enum PortalNotice {
    /// TypeWhisper was to start at login, and does not.
    NotStarted,
    /// TypeWhisper was no longer to start at login, and still does.
    StillStarts,
    Failed(String),
}

/// Whether TypeWhisper starts at login after the portal answered a request
/// to turn it on or off, and what to tell the user. `confirmed` is the state
/// the portal confirmed last. A declined or failed request leaves the
/// autostart file on the host as it was, so that state stays.
fn portal_outcome(
    confirmed: bool,
    requested: bool,
    answer: Result<bool, BackgroundError>,
) -> (bool, Option<PortalNotice>) {
    let (enabled, error) = match answer {
        Ok(enabled) => (enabled, None),
        Err(BackgroundError::Declined) => (confirmed, None),
        Err(BackgroundError::Failed(error)) => (confirmed, Some(error)),
    };
    let notice = match error {
        Some(error) => Some(PortalNotice::Failed(error)),
        None if enabled == requested => None,
        None if requested => Some(PortalNotice::NotStarted),
        None => Some(PortalNotice::StillStarts),
    };
    (enabled, notice)
}

/// Asks the Background portal for the Flatpak, and remembers what it
/// confirms. The switch waits for it.
async fn ask_portal(app: Rc<App>, enable: bool, change: Change) {
    let row = app.ui.general.launch_at_login.clone();
    row.set_sensitive(false);
    let connection = app.state.borrow().connection.clone();
    let connection = match connection {
        Some(connection) => Ok(connection),
        None => tw_platform::portal::connection(APP_ID).await,
    };
    let answer = match connection {
        Ok(connection) => {
            autostart::request_from_portal(
                &connection,
                enable,
                &[FLATPAK_COMMAND, BACKGROUND_OPTION],
                &tr(REASON),
            )
            .await
        }
        Err(error) => Err(BackgroundError::Failed(error.to_string())),
    };
    row.set_sensitive(!launch_locked(&app));
    let confirmed = starts_at_login(&app);
    let answered = answer.is_ok();
    let (enabled, notice) = portal_outcome(confirmed, enable, answer);
    match notice {
        None => {}
        Some(PortalNotice::NotStarted) => app.toast_long(&tr(
            "The desktop did not allow TypeWhisper to start at login.",
        )),
        Some(PortalNotice::StillStarts) => app.toast_long(&tr(
            "The desktop did not allow the change, so TypeWhisper still starts at login. Remove it in the desktop's autostart or background app settings.",
        )),
        Some(PortalNotice::Failed(error)) => app.toast_long(&tr_with(
            "Launch at Login could not be changed: {error}",
            &[("error", &error)],
        )),
    }
    let values = portal_saves(change, answered.then_some(enabled), enable);
    if !values.is_empty() {
        let saved = app.settings.borrow_mut().set_values(values);
        if let Err(error) = saved {
            app.toast(&tr_with(
                "The setting could not be saved: {error}",
                &[("error", &error.to_string())],
            ));
        }
    }
    show_launch_at_login(&app);
}

/// What the Flatpak saves once the portal answered a request to turn Launch
/// at Login to `requested`: the state the portal `confirmed`, if it
/// answered; the user's choice only for the user's own change; and a state
/// kept before enforcement is forgotten only once it is back.
fn portal_saves(
    change: Change,
    confirmed: Option<bool>,
    requested: bool,
) -> Vec<(&'static str, Value)> {
    let Some(enabled) = confirmed else {
        return Vec::new();
    };
    let mut values = vec![(settings::LAUNCH_AT_LOGIN_PORTAL_STATE, Value::Bool(enabled))];
    match change {
        Change::User => values.push((settings::LAUNCH_AT_LOGIN_USER_CHOICE, Value::Bool(enabled))),
        Change::Restore if enabled == requested => {
            values.push((
                settings::MANAGED_LAUNCH_AT_LOGIN_RETAINED_STATE,
                Value::Null,
            ));
        }
        Change::Restore | Change::Policy => {}
    }
    values
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_portal_saves_the_users_choice_only_for_the_user() {
        let state = |on| (settings::LAUNCH_AT_LOGIN_PORTAL_STATE, Value::Bool(on));
        assert_eq!(
            portal_saves(Change::User, Some(true), true),
            [
                state(true),
                (settings::LAUNCH_AT_LOGIN_USER_CHOICE, Value::Bool(true))
            ]
        );
        // The managed settings' change is the portal's state, not a choice.
        assert_eq!(
            portal_saves(Change::Policy, Some(false), false),
            [state(false)]
        );
        // The kept state is forgotten only once the portal brought it back.
        assert_eq!(
            portal_saves(Change::Restore, Some(true), true),
            [
                state(true),
                (
                    settings::MANAGED_LAUNCH_AT_LOGIN_RETAINED_STATE,
                    Value::Null
                )
            ]
        );
        assert_eq!(
            portal_saves(Change::Restore, Some(false), true),
            [state(false)]
        );
        assert!(portal_saves(Change::Restore, None, true).is_empty());
        assert!(portal_saves(Change::User, None, true).is_empty());
    }

    #[test]
    fn offers_a_restart_only_for_a_saved_new_language() {
        assert_eq!(after_pick(true, Some("de"), None), AfterPick::AskToRestart);
        assert_eq!(after_pick(true, None, Some("de")), AfterPick::AskToRestart);
        assert_eq!(after_pick(true, Some("de"), Some("de")), AfterPick::Nothing);
        // Not saved: a restart would start in the old language.
        assert_eq!(after_pick(false, Some("de"), None), AfterPick::GoBack);
        assert_eq!(after_pick(false, Some("de"), Some("de")), AfterPick::GoBack);
    }

    #[test]
    fn keeps_the_confirmed_state_when_the_portal_declines() {
        // Turning it off while the desktop denies the background: the
        // autostart file stays, and so does the switch.
        assert_eq!(
            portal_outcome(true, false, Err(BackgroundError::Declined)),
            (true, Some(PortalNotice::StillStarts))
        );
        assert_eq!(
            portal_outcome(false, true, Err(BackgroundError::Declined)),
            (false, Some(PortalNotice::NotStarted))
        );
    }

    #[test]
    fn keeps_the_confirmed_state_when_the_portal_fails() {
        let failed = || Err(BackgroundError::Failed("no portal".to_owned()));
        assert_eq!(
            portal_outcome(true, false, failed()),
            (true, Some(PortalNotice::Failed("no portal".to_owned())))
        );
        assert_eq!(
            portal_outcome(false, true, failed()),
            (false, Some(PortalNotice::Failed("no portal".to_owned())))
        );
    }

    #[test]
    fn takes_what_the_portal_confirms() {
        assert_eq!(portal_outcome(false, true, Ok(true)), (true, None));
        assert_eq!(portal_outcome(true, false, Ok(false)), (false, None));
        // Allowed in the background, but the autostart was not written.
        assert_eq!(
            portal_outcome(false, true, Ok(false)),
            (false, Some(PortalNotice::NotStarted))
        );
        assert_eq!(
            portal_outcome(true, false, Ok(true)),
            (true, Some(PortalNotice::StillStarts))
        );
    }
}
