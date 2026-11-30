//! General: the app language, which applies after a restart as on macOS,
//! and Launch at Login.
//!
//! Outside Flatpak, Launch at Login writes the XDG autostart file and the
//! switch shows whether it is there. A Flatpak asks the Background portal,
//! and the switch shows what the portal last answered, as the sandbox cannot
//! see the file. Either way the app then starts at login without its window,
//! see `start_in_background`.

use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;
use serde_json::Value;
use tw_platform::autostart::{self, AutostartFile, BACKGROUND_OPTION, BackgroundError};
use tw_platform::i18n::{self, n_, tr, tr_with};
use tw_platform::settings;

use super::App;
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
        move |_| choose_language(&app)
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

/// Saves the language and, as on macOS, offers to restart for it.
fn choose_language(app: &Rc<App>) {
    let code = app.ui.general.language();
    let saved = app.settings.borrow_mut().set_values(vec![(
        settings::PREFERRED_APP_LANGUAGE,
        code.map_or(Value::Null, Value::from),
    )]);
    if let Err(error) = saved {
        app.toast(&tr_with(
            "The setting could not be saved: {error}",
            &[("error", &error.to_string())],
        ));
    }
    if show_language_note(app) == LanguageNote::Restart {
        ask_to_restart(app);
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

fn show_launch_at_login(app: &App) {
    let enabled = if autostart::sandboxed() {
        app.settings
            .borrow()
            .bool(settings::LAUNCH_AT_LOGIN_USER_CHOICE, false)
    } else {
        AutostartFile::new(APP_ID).is_ok_and(|file| file.enabled())
    };
    app.ui.general.show_launch_at_login(enabled);
}

fn change_launch_at_login(app: &Rc<App>, enable: bool) {
    if autostart::sandboxed() {
        glib::spawn_future_local(ask_portal(Rc::clone(app), enable));
        return;
    }
    let changed = AutostartFile::new(APP_ID).and_then(|file| {
        if enable {
            file.enable(&tw_platform::executable()?)
        } else {
            file.disable()
        }
    });
    if let Err(error) = changed {
        app.toast(&tr_with(
            "Launch at Login could not be changed: {error}",
            &[("error", &error.to_string())],
        ));
    }
    // The switch keeps the user's change while it reports it, so the state
    // shows once that is done.
    glib::idle_add_local_once(glib::clone!(
        #[weak]
        app,
        move || show_launch_at_login(&app)
    ));
}

/// Asks the Background portal for the Flatpak, and remembers its answer.
/// The switch waits for it.
async fn ask_portal(app: Rc<App>, enable: bool) {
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
    row.set_sensitive(true);
    let enabled = match answer {
        Ok(enabled) => Some(enabled),
        // The portal turns the autostart off when the desktop does not allow
        // the app in the background.
        Err(BackgroundError::Declined) => Some(false),
        Err(BackgroundError::Failed(error)) => {
            app.toast(&tr_with(
                "Launch at Login could not be changed: {error}",
                &[("error", &error)],
            ));
            None
        }
    };
    if let Some(enabled) = enabled {
        if enable && !enabled {
            app.toast(&tr(
                "The desktop did not allow TypeWhisper to start at login.",
            ));
        }
        let saved = app
            .settings
            .borrow_mut()
            .set_bool(settings::LAUNCH_AT_LOGIN_USER_CHOICE, enabled);
        if let Err(error) = saved {
            app.toast(&tr_with(
                "The setting could not be saved: {error}",
                &[("error", &error.to_string())],
            ));
        }
    }
    show_launch_at_login(&app);
}
