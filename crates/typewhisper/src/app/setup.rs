//! The setup wizard's flow, as on macOS: it opens by itself at the first
//! start and from the main menu or General later, and shows the app's state
//! as it changes. `crate::setup_wizard` builds its window.

use std::rc::Rc;

use adw::prelude::*;
use gtk::{gio, glib};
use serde_json::{Value, json};
use tw_platform::i18n::{tr, tr_with};
use tw_platform::settings::{self, Settings};

use super::{App, Phase, choose_language, configure_hotkeys};
use super::{is_gnome, microphone, support};
use crate::engine_setup::ModelState;
use crate::hotkeys::Notice;
use crate::languages;
use crate::pages::home::Hero;
use crate::sandbox;
use crate::setup_wizard::{Extension, Readiness, Step};
use crate::window;

/// The TypeWhisper extension for GNOME Shell.
const EXTENSION_UUID: &str = "typewhisper@typewhisper.com";
const SHELL_TIMEOUT_MS: i32 = 3000;

pub(super) struct Wizard {
    /// The wizard opens with the first activation instead of the settings.
    pub(super) due: bool,
    extension: Extension,
    /// A dictation went into the test field since the wizard opened.
    succeeded: bool,
}

impl Wizard {
    pub(super) fn new(settings: &Settings, restart_page: Option<&str>, background: bool) -> Self {
        let completed = match settings.value(settings::SETUP_WIZARD_COMPLETED) {
            Some(Value::Bool(completed)) => Some(*completed),
            _ => None,
        };
        Self {
            due: is_due(
                completed,
                hotkeys_known,
                restart_page.is_some() || background,
            ),
            extension: Extension::NotNeeded,
            succeeded: false,
        }
    }
}

/// Whether the wizard opens at this start: at the first one, and at each
/// start after one that left it unfinished. A version from before the
/// wizard has bound hotkeys, so its users do not see it. A start in the
/// background or after a restart into a page opens no wizard.
fn is_due(completed: Option<bool>, hotkeys_known: impl Fn() -> bool, elsewhere: bool) -> bool {
    if elsewhere {
        return false;
    }
    match completed {
        Some(completed) => !completed,
        None => !hotkeys_known(),
    }
}

/// Whether the hotkeys were ever bound, which only an earlier start did.
fn hotkeys_known() -> bool {
    tw_platform::state_dir()
        .is_ok_and(|dir| dir.join("hotkeys.json").exists() || dir.join("shortcut-bound").exists())
}

/// Connects the wizard's buttons and adds `app.setup`, which opens it. The
/// access and hotkey rows are connected with those on Home, see `startup`.
pub(super) fn start(app: &Rc<App>, application: &adw::Application) {
    let wizard = &app.ui.setup;
    wizard.primary.connect_clicked(glib::clone!(
        #[weak]
        app,
        move |_| {
            let step = app.ui.setup.step();
            if step == Step::TryItOut {
                leave(&app);
            } else {
                go(&app, step.next());
            }
        }
    ));
    wizard.back.connect_clicked(glib::clone!(
        #[weak]
        app,
        move |_| go(&app, app.ui.setup.step().previous())
    ));
    wizard.skip.connect_clicked(glib::clone!(
        #[weak]
        app,
        move |_| leave(&app)
    ));
    // Closing the window counts as "Skip Setup". The settings open, so that
    // the first start does not leave the app out of sight where no status
    // menu shows.
    wizard.window.connect_close_request(glib::clone!(
        #[weak]
        app,
        #[upgrade_or]
        glib::Propagation::Proceed,
        move |_| {
            finish(&app);
            app.present(Some(window::HOME), None);
            glib::Propagation::Proceed
        }
    ));
    wizard.change.connect_clicked(glib::clone!(
        #[weak]
        app,
        move |_| configure_hotkeys(&app)
    ));
    wizard.extension_button.connect_clicked(glib::clone!(
        #[weak]
        app,
        move |_| enable_extension(&app)
    ));
    wizard.language.connect_selected_notify(glib::clone!(
        #[weak]
        app,
        move |_| {
            if let Some(choice) = app.ui.setup.chosen_language() {
                choose_language(&app, choice);
            }
        }
    ));
    wizard.engine.set_up_button.connect_clicked(glib::clone!(
        #[weak]
        app,
        move |_| {
            app.open_engine_page();
            app.present(None, None);
        }
    ));
    wizard.discover.connect_activated(glib::clone!(
        #[weak]
        app,
        move |_| app.present(Some(window::DISCOVER_PLUGINS), None)
    ));
    let open = gio::SimpleAction::new("setup", None);
    open.connect_activate(glib::clone!(
        #[weak]
        app,
        move |_, _| self::open(&app, Step::Welcome)
    ));
    application.add_action(&open);
    app.ui.general.open_setup.connect_clicked(glib::clone!(
        #[weak]
        app,
        move |_| self::open(&app, Step::Welcome)
    ));
}

/// Opens the wizard where the last start left it, at the first start.
pub(super) fn resume(app: &Rc<App>) {
    let stored = app
        .settings
        .borrow()
        .integer(settings::SETUP_WIZARD_CURRENT_STEP)
        .unwrap_or_default();
    open(app, Step::from_index(stored));
}

/// Opens the wizard on `step`; one that is open stays where it is.
pub(super) fn open(app: &Rc<App>, step: Step) {
    let wizard = &app.ui.setup;
    if !wizard.window.is_visible() {
        app.wizard.borrow_mut().succeeded = false;
        wizard.clear_trial();
        wizard.show_step(step);
        save(app, false, step);
        support::event(app, "setup.shown", &[("step", &step.index().to_string())]);
    }
    wizard.window.present();
    refresh_extension(app);
    app.refresh_hero();
    if wizard.step() == Step::TryItOut {
        wizard.focus_trial();
    }
}

fn go(app: &Rc<App>, step: Step) {
    let wizard = &app.ui.setup;
    wizard.show_step(step);
    save(app, false, step);
    support::event(app, "setup.step", &[("step", &step.index().to_string())]);
    if step == Step::Permissions {
        refresh_extension(app);
    }
    app.refresh_hero();
    if step == Step::TryItOut {
        wizard.focus_trial();
    }
}

/// "Skip Setup", "Finish Later" and "Complete Setup" close the wizard and
/// open Home, as on macOS.
fn leave(app: &Rc<App>) {
    finish(app);
    app.ui.setup.window.set_visible(false);
    app.present(Some(window::HOME), None);
}

/// The wizard counts as done once the app can dictate; otherwise it opens
/// again at the next start, as on macOS, where a past test never stands in
/// for the engine and the permissions as they are now.
fn finish(app: &Rc<App>) {
    let ready = can_dictate(app);
    let step = app.ui.setup.step();
    save(app, ready, if ready { Step::Welcome } else { step });
    support::event(
        app,
        if ready {
            "setup.completed"
        } else {
            "setup.deferred"
        },
        &[("step", &step.index().to_string())],
    );
}

fn save(app: &App, completed: bool, step: Step) {
    let saved = app.settings.borrow_mut().set_values(vec![
        (settings::SETUP_WIZARD_COMPLETED, json!(completed)),
        (settings::SETUP_WIZARD_CURRENT_STEP, json!(step.index())),
    ]);
    if let Err(error) = saved {
        eprintln!("typewhisper: saving the setup wizard's step: {error}");
    }
}

/// A dictation while the wizard is in front on its last step goes into the
/// test field, as on Windows, without the desktop's paste.
pub(super) fn trial(app: &App, text: &str) {
    app.ui.setup.insert_trial(text);
    app.wizard.borrow_mut().succeeded = true;
    support::event(app, "setup.trial", &[]);
}

/// Whether a dictation can run now and paste its text, as Home sees it.
fn can_dictate(app: &App) -> bool {
    let typing = app.typing_approved();
    let state = app.state.borrow();
    let hotkeys = app.hotkeys.borrow();
    is_ready(
        state.connection.is_some() && state.portal_error.is_none(),
        typing,
        !hotkeys.is_paused() && !hotkeys.blocks_dictation(),
        app.setup.borrow().state(),
    )
}

/// The portals are there, the desktop lets the app paste, a hotkey has a
/// key and the model is ready, or loads again when needed. The test field
/// takes a dictation without the desktop's paste, so a test alone does not
/// show that access is missing.
fn is_ready(desktop: bool, typing: bool, hotkey: bool, model: &ModelState) -> bool {
    desktop && typing && hotkey && matches!(model, ModelState::Ready | ModelState::Unloaded)
}

/// Shows the app's state in the open wizard; Home's card stands for what
/// still keeps the app from dictating.
pub(super) fn refresh(app: &App, hero: &Hero) {
    let wizard = &app.ui.setup;
    if !wizard.window.is_visible() {
        return;
    }
    let (default, microphones) = microphone::menu(app);
    let name = microphones
        .iter()
        .find(|m| m.selected)
        .map(|m| m.label.clone())
        .or(default);
    wizard.show_microphone(name.as_deref());
    wizard.show_extension(app.wizard.borrow().extension);
    let key = {
        let hotkeys = app.hotkeys.borrow();
        wizard.show_notice(hotkeys.notice() != Notice::None);
        wizard.show_hotkeys(|action| hotkeys.row(action));
        wizard.show_change(
            hotkeys.configurable(),
            hotkeys.can_configure() && !app.configuring.get(),
        );
        hotkeys.dictation_key()
    };
    wizard.show_key(&key);
    let supported = languages::choices(&app.spoken_languages().unwrap_or_default());
    wizard.show_languages(&app.language_selection(), &supported);
    wizard.show_readiness(&readiness(app, hero, &key));
}

fn readiness(app: &App, hero: &Hero, key: &str) -> Readiness {
    let ready = can_dictate(app);
    let succeeded = app.wizard.borrow().succeeded;
    let phase = app.state.borrow().phase;
    let card = |icon, tone, title: String, text: String| Readiness {
        ready,
        icon,
        tone,
        title,
        text,
    };
    match Card::of(phase, succeeded, ready) {
        Card::Recording => card(
            Some("media-record-symbolic"),
            "error",
            tr("Recording"),
            String::new(),
        ),
        Card::Transcribing => card(None, "", tr("Transcribing…"), String::new()),
        Card::Done => card(
            Some("object-select-symbolic"),
            "success",
            tr("You're all set!"),
            tr("TypeWhisper is ready to help you work faster."),
        ),
        Card::Invitation => card(
            Some("audio-input-microphone-symbolic"),
            "accent",
            tr("Try it out"),
            tr_with(
                "Press {key} and say something. The text appears in the field above.",
                &[("key", key)],
            ),
        ),
        Card::Missing => card(hero.icon, hero.tone, hero.title.clone(), hero.text.clone()),
    }
}

/// What the last step's card says.
#[derive(Debug, PartialEq)]
enum Card {
    Recording,
    Transcribing,
    /// A test went into the field and the app can dictate.
    Done,
    /// The app can dictate and waits for a test.
    Invitation,
    /// Home's card: what still keeps the app from dictating, such as the
    /// access to paste.
    Missing,
}

impl Card {
    fn of(phase: Phase, succeeded: bool, ready: bool) -> Self {
        match phase {
            Phase::Recording => Card::Recording,
            Phase::Transcribing => Card::Transcribing,
            // A test in the field needs neither the desktop's paste nor,
            // after it, a model that still loads.
            Phase::Idle if succeeded && ready => Card::Done,
            Phase::Idle if ready => Card::Invitation,
            Phase::Idle => Card::Missing,
        }
    }
}

/// The extension's state and version, as GNOME Shell reports them.
#[derive(Default)]
pub(super) struct ExtensionInfo {
    /// GNOME Shell's number for it: 1 on, 2 off, 3 failed, 4 out of date,
    /// 6 installed but not loaded yet; `None` when it is not installed.
    pub(super) state: Option<u32>,
    pub(super) version: Option<String>,
}

pub(super) async fn extension_info(bus: &gio::DBusConnection) -> ExtensionInfo {
    let reply = bus
        .call_future(
            Some("org.gnome.Shell.Extensions"),
            "/org/gnome/Shell/Extensions",
            "org.gnome.Shell.Extensions",
            "GetExtensionInfo",
            Some(&(EXTENSION_UUID,).to_variant()),
            Some(glib::VariantTy::new("(a{sv})").expect("a valid type")),
            gio::DBusCallFlags::NONE,
            SHELL_TIMEOUT_MS,
        )
        .await;
    let Ok(reply) = reply else {
        return ExtensionInfo::default();
    };
    let info = glib::VariantDict::new(Some(&reply.child_value(0)));
    let state = info
        .lookup_value("state", Some(glib::VariantTy::DOUBLE))
        .and_then(|v| v.get::<f64>())
        .map(|state| state as u32);
    let version = info
        .lookup_value("version-name", Some(glib::VariantTy::STRING))
        .and_then(|v| v.get::<String>())
        .or_else(|| {
            info.lookup_value("version", Some(glib::VariantTy::DOUBLE))
                .and_then(|v| v.get::<f64>())
                .map(|v| v.to_string())
        });
    ExtensionInfo { state, version }
}

/// Finds out whether GNOME has the extension on, and whether the app can
/// turn it on: only outside Flatpak, whose sandbox may not ask GNOME Shell.
pub(super) fn refresh_extension(app: &Rc<App>) {
    if !is_gnome() {
        set_extension(app, Extension::NotNeeded);
        return;
    }
    let shown = app
        .state
        .borrow()
        .bridge
        .as_ref()
        .is_some_and(|b| b.extension_shown());
    if shown {
        set_extension(app, Extension::On);
        return;
    }
    let bus = app
        .ui
        .window
        .window
        .application()
        .and_then(|a| a.dbus_connection());
    let Some(bus) = bus.filter(|_| !sandbox::in_flatpak()) else {
        set_extension(app, Extension::Off);
        return;
    };
    glib::spawn_future_local(glib::clone!(
        #[strong]
        app,
        async move {
            let info = extension_info(&bus).await;
            let extension = match info.state {
                Some(1) => Extension::On,
                Some(2 | 6) => Extension::CanEnable,
                _ => Extension::Off,
            };
            set_extension(&app, extension);
        }
    ));
}

fn set_extension(app: &App, extension: Extension) {
    app.wizard.borrow_mut().extension = extension;
    app.ui.setup.show_extension(extension);
}

/// Turns the extension on through GNOME Shell, as the Extensions app does.
fn enable_extension(app: &Rc<App>) {
    let bus = app
        .ui
        .window
        .window
        .application()
        .and_then(|a| a.dbus_connection());
    let Some(bus) = bus else {
        return;
    };
    app.ui.setup.extension_button.set_sensitive(false);
    glib::spawn_future_local(glib::clone!(
        #[strong]
        app,
        async move {
            let enabled = bus
                .call_future(
                    Some("org.gnome.Shell.Extensions"),
                    "/org/gnome/Shell/Extensions",
                    "org.gnome.Shell.Extensions",
                    "EnableExtension",
                    Some(&(EXTENSION_UUID,).to_variant()),
                    Some(glib::VariantTy::new("(b)").expect("a valid type")),
                    gio::DBusCallFlags::NONE,
                    SHELL_TIMEOUT_MS,
                )
                .await
                .ok()
                .and_then(|reply| reply.get::<(bool,)>())
                .is_some_and(|(enabled,)| enabled);
            app.ui.setup.extension_button.set_sensitive(true);
            support::event(
                &app,
                "setup.extension",
                &[("enabled", if enabled { "true" } else { "false" })],
            );
            if !enabled {
                eprintln!("typewhisper: GNOME Shell did not turn the extension on");
            }
            refresh_extension(&app);
        }
    ));
}

#[cfg(test)]
mod tests {
    use super::{Card, ModelState, Phase, is_due, is_ready};

    #[test]
    fn opens_at_the_first_start_and_until_it_is_done() {
        // A new install.
        assert!(is_due(None, || false, false));
        // An install from before the wizard, which bound hotkeys.
        assert!(!is_due(None, || true, false));
        // Left unfinished, or done.
        assert!(is_due(Some(false), || true, false));
        assert!(!is_due(Some(true), || false, false));
        // Started in the background, or restarted into a page.
        assert!(!is_due(None, || false, true));
        assert!(!is_due(Some(false), || false, true));
    }

    #[test]
    fn setup_is_not_done_without_access_to_paste() {
        assert!(is_ready(true, true, true, &ModelState::Ready));
        assert!(is_ready(true, true, true, &ModelState::Unloaded));
        assert!(!is_ready(true, false, true, &ModelState::Ready));
        assert!(!is_ready(false, true, true, &ModelState::Ready));
        assert!(!is_ready(true, true, false, &ModelState::Ready));
        assert!(!is_ready(true, true, true, &ModelState::Loading));
    }

    #[test]
    fn a_test_without_access_still_shows_what_is_missing() {
        assert_eq!(Card::of(Phase::Idle, true, true), Card::Done);
        assert_eq!(Card::of(Phase::Idle, true, false), Card::Missing);
        assert_eq!(Card::of(Phase::Idle, false, true), Card::Invitation);
        assert_eq!(Card::of(Phase::Idle, false, false), Card::Missing);
        assert_eq!(Card::of(Phase::Recording, true, false), Card::Recording);
    }
}
