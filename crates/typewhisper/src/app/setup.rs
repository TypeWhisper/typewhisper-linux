//! The setup wizard's flow, as on macOS: it opens by itself at the first
//! start and from the main menu or General later, and shows the app's state
//! as it changes. `crate::setup_wizard` builds its window.

use std::rc::Rc;
use std::time::{Duration, Instant};

use adw::prelude::*;
use gtk::{gio, glib};
use serde_json::{Value, json};
use tw_platform::i18n::{tr, tr_with};
use tw_platform::settings::{self, Settings};

use super::{App, Phase, choose_language, configure_hotkeys};
use super::{is_gnome, license, microphone, support};
use crate::engine_setup::ModelState;
use crate::hotkeys::Notice;
use crate::languages;
use crate::managed;
use crate::pages::home::Hero;
use crate::sandbox;
use crate::setup_wizard::{Extension, Readiness, Step, UsageIntent};
use crate::window;

/// The TypeWhisper extension for GNOME Shell.
const EXTENSION_UUID: &str = "typewhisper@typewhisper.com";
const SHELL_TIMEOUT_MS: i32 = 3000;
/// How long a start under `SkipOnboardingWhenReady` waits for the portals,
/// the hotkeys and the model to be ready, as on Windows.
const READY_WAIT: Duration = Duration::from_secs(20);
const READY_CHECK: Duration = Duration::from_millis(250);
/// How much longer that start waits once the app is activated again. The
/// portals and the hotkeys are done in about a second.
const HURRY_WAIT: Duration = Duration::from_millis(2500);

pub(super) struct Wizard {
    /// The wizard opens with the first activation instead of the settings.
    pub(super) due: bool,
    /// A start under `SkipOnboardingWhenReady` waits for the app to be
    /// ready, see [`resume_when_ready`]. The wizard opened from General
    /// meanwhile ends the wait.
    waiting: bool,
    /// Another activation came while it waits: once this passes before the
    /// app is settled, Home opens and the wait goes on.
    hurry: Option<Instant>,
    /// A window showed while it waits, which the user opened or Home for
    /// another activation. The wait then opens none at its end.
    shown: bool,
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
            waiting: false,
            hurry: None,
            shown: false,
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
            let intent = app.ui.setup.usage_intent();
            let stored = license::stored_usage_intent(&app);
            if step == Step::Welcome && saves_usage_intent(stored.as_deref(), intent) {
                license::set_usage_intent(&app, intent);
            }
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

/// Whether "Continue" on Welcome saves the answer `chosen`: when none is
/// stored, or the user chose another than the wizard showed. A stored
/// answer the user leaves as it is stays, such as macOS's `enterprise`,
/// which shows as a team, or one this version does not know, which shows
/// as GPLv3 / OSS.
fn saves_usage_intent(stored: Option<&str>, chosen: UsageIntent) -> bool {
    stored.is_none_or(|raw| chosen != UsageIntent::shown(UsageIntent::parse(raw)))
}

/// Opens the wizard where the last start left it, at the first start.
/// Under `SkipOnboardingWhenReady`, see [`resume_when_ready`].
pub(super) fn resume(app: &Rc<App>) {
    let stored = app
        .settings
        .borrow()
        .integer(settings::SETUP_WIZARD_CURRENT_STEP)
        .unwrap_or_default();
    let stored = Step::from_index(stored);
    if managed::skips_onboarding_when_ready(&app.managed.borrow().snapshot) {
        // `typewhisper --setup` opened the wizard before the first
        // activation: the user goes through it, so nothing waits to decide,
        // and its end saves what the user did.
        if app.ui.setup.window.is_visible() {
            return;
        }
        app.wizard.borrow_mut().waiting = true;
        // The activations while it waits come here, see [`activated`].
        super::SETUP_DUE.set(Some(Rc::downgrade(app)));
        glib::spawn_future_local(resume_when_ready(Rc::clone(app), stored));
    } else {
        open(app, stored);
    }
}

/// The first activation at the first start, and each one while that start
/// waits under `SkipOnboardingWhenReady`. As macOS decides on every reopen
/// of the app, another activation shortens the wait to [`HURRY_WAIT`]: the
/// app decides once it is settled, or shows Home after that and waits on
/// in the background. Once a window showed meanwhile, the wait opens none
/// at its end, so this activation opens the settings, as any later one.
pub(super) fn activated(app: &Rc<App>) {
    if !app.wizard.borrow().waiting {
        resume(app);
        return;
    }
    super::SETUP_DUE.set(Some(Rc::downgrade(app)));
    let shown = {
        let mut wizard = app.wizard.borrow_mut();
        wizard
            .hurry
            .get_or_insert_with(|| Instant::now() + HURRY_WAIT);
        wizard.shown
    };
    if shown || window_shown(app) {
        app.present(None, None);
    }
}

/// A window the user opens while the start waits under
/// `SkipOnboardingWhenReady` keeps the wait from opening one at its end,
/// also once the user closed it again. The wait's own window at its end
/// comes after it.
pub(super) fn window_opened(app: &App) {
    let mut wizard = app.wizard.borrow_mut();
    if wizard.waiting {
        wizard.shown = true;
    }
}

/// Whether a window of the app other than the wizard shows, as macOS's
/// `hasVisibleManagedWindow`.
fn window_shown(app: &App) -> bool {
    let wizard = app.ui.setup.window.upcast_ref::<gtk::Window>();
    app.ui
        .window
        .window
        .application()
        .is_some_and(|application| {
            application
                .windows()
                .iter()
                .any(|window| window != wizard && window.is_visible())
        })
}

/// `SkipOnboardingWhenReady`, as on macOS: the settings open in place of
/// the wizard when the app can dictate. The portals, the hotkeys and the
/// model need a moment after the start, so the app waits for them up to
/// [`READY_WAIT`], as Windows does, and less once none of them is still on
/// its way. Nothing is saved as done: the wizard comes back
/// at a later start when something is missing then, or once the policy is
/// gone. A wizard that was not begun opens at the first step that is
/// missing, past Welcome.
async fn resume_when_ready(app: Rc<App>, stored: Step) {
    let start = Instant::now();
    let deadline = start + READY_WAIT;
    let parts = loop {
        let parts = parts(&app);
        let (waiting, hurry, shown) = {
            let wizard = app.wizard.borrow();
            (wizard.waiting, wizard.hurry, wizard.shown)
        };
        // The wizard opened from General meanwhile stays on the user's step.
        if !waiting {
            return;
        }
        match tick(parts.settled(), Instant::now(), deadline, hurry) {
            Tick::Decide => break parts,
            // Home answers the activation, and counts as a window shown
            // meanwhile.
            Tick::Hurry if !shown => app.present(Some(window::HOME), None),
            Tick::Hurry | Tick::Wait => {}
        }
        glib::timeout_future(READY_CHECK).await;
    };
    let (hurried, shown) = {
        let wizard = app.wizard.borrow();
        (wizard.hurry.is_some(), wizard.shown)
    };
    let shown = shown || window_shown(&app);
    stop_waiting(&app);
    let missing = parts.first_missing();
    let flag = |on: bool| if on { "true" } else { "false" };
    support::timed(
        &app,
        "setup.waited",
        start.elapsed(),
        &[
            ("ready", flag(missing.is_none())),
            ("hurried", flag(hurried)),
        ],
    );
    match ending(missing, stored, shown) {
        Ending::Skipped { home } => {
            save(&app, false, stored);
            support::event(&app, "setup.skipped", &[]);
            if home {
                app.present(Some(window::HOME), None);
            }
        }
        Ending::Later => save(&app, false, stored),
        Ending::Wizard(step) => open(&app, step),
    }
}

/// What the start under `SkipOnboardingWhenReady` does after a check.
#[derive(Debug, PartialEq)]
enum Tick {
    Wait,
    /// Another activation waited [`HURRY_WAIT`] for the app in vain: Home
    /// opens, and the wait goes on.
    Hurry,
    /// The app is settled, or the time is up.
    Decide,
}

/// The app decides once it is settled, never on what is still on its way,
/// and at the latest at `deadline`. `hurry` is when another activation
/// stops waiting for that.
fn tick(settled: bool, now: Instant, deadline: Instant, hurry: Option<Instant>) -> Tick {
    if settled || now >= deadline {
        Tick::Decide
    } else if hurry.is_some_and(|hurry| now >= hurry) {
        Tick::Hurry
    } else {
        Tick::Wait
    }
}

/// How the start under `SkipOnboardingWhenReady` ends.
#[derive(Debug, PartialEq)]
enum Ending {
    /// The app can dictate. Home opens unless a window showed meanwhile.
    Skipped { home: bool },
    /// Something is missing, but a window showed meanwhile, as macOS opens
    /// the wizard on a reopen only while none shows. It opens at the next
    /// start then.
    Later,
    /// The wizard opens on this step.
    Wizard(Step),
}

fn ending(missing: Option<Step>, stored: Step, shown: bool) -> Ending {
    match missing {
        None => Ending::Skipped { home: !shown },
        Some(_) if shown => Ending::Later,
        Some(missing) if stored == Step::Welcome => Ending::Wizard(missing),
        Some(_) => Ending::Wizard(stored),
    }
}

/// The start no longer waits under `SkipOnboardingWhenReady`, and
/// activations open the settings again.
fn stop_waiting(app: &App) {
    let mut wizard = app.wizard.borrow_mut();
    if wizard.waiting {
        wizard.waiting = false;
        wizard.hurry = None;
        wizard.shown = false;
        super::SETUP_DUE.set(None);
    }
}

/// Opens the wizard on `step`; one that is open stays where it is.
pub(super) fn open(app: &Rc<App>, step: Step) {
    stop_waiting(app);
    let wizard = &app.ui.setup;
    if !wizard.window.is_visible() {
        app.wizard.borrow_mut().succeeded = false;
        wizard.clear_trial();
        wizard.show_usage_intent(license::usage_intent(app));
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
    parts(app).first_missing().is_none()
}

/// What a dictation needs, as Home sees it.
struct Parts {
    /// The portals are there and the desktop lets the app paste.
    access: bool,
    /// The portals and the hotkeys are still starting, as Home sees it: a
    /// dialog of the desktop for the hotkeys waits for the user instead.
    starting: bool,
    /// A hotkey has a key.
    hotkey: bool,
    model: ModelState,
}

impl Parts {
    /// The first step whose part is missing, in the wizard's order, as
    /// macOS's `ManagedOnboardingPolicy.initialStep`; `None` when the app
    /// can dictate. The model is ready, or loads again when needed. The
    /// test field takes a dictation without the desktop's paste, so a test
    /// alone does not show that access is missing.
    fn first_missing(&self) -> Option<Step> {
        if !self.access {
            Some(Step::Permissions)
        } else if !self.hotkey {
            Some(Step::Hotkey)
        } else if !matches!(self.model, ModelState::Ready | ModelState::Unloaded) {
            Some(Step::Engine)
        } else {
            None
        }
    }

    /// The app can dictate, or will not without the user: the portals and
    /// the hotkeys are done starting and the model is not on its way. A
    /// missing access or hotkey then waits for the user. A start that looks
    /// ready waits too, as a bind that runs may still end without a key.
    fn settled(&self) -> bool {
        !self.starting && self.model.is_settled()
    }
}

fn parts(app: &App) -> Parts {
    let typing = app.typing_approved();
    let state = app.state.borrow();
    let hotkeys = app.hotkeys.borrow();
    Parts {
        access: state.connection.is_some() && state.portal_error.is_none() && typing,
        starting: state.starting && hotkeys.notice() != Notice::Waiting,
        hotkey: !hotkeys.is_paused() && !hotkeys.blocks_dictation(),
        model: app.setup.borrow().state().clone(),
    }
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
    use std::time::{Duration, Instant};

    use super::{
        Card, Ending, HURRY_WAIT, ModelState, Parts, Phase, READY_WAIT, Step, Tick, UsageIntent,
        ending, is_due, saves_usage_intent, tick,
    };

    fn parts(access: bool, hotkey: bool, model: ModelState) -> Parts {
        Parts {
            access,
            starting: false,
            hotkey,
            model,
        }
    }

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
        assert_eq!(parts(true, true, ModelState::Ready).first_missing(), None);
        assert_eq!(
            parts(true, true, ModelState::Unloaded).first_missing(),
            None
        );
        // In the order of the wizard's steps, as macOS's initial step under
        // `SkipOnboardingWhenReady`.
        assert_eq!(
            parts(false, false, ModelState::Loading).first_missing(),
            Some(Step::Permissions)
        );
        assert_eq!(
            parts(true, false, ModelState::Loading).first_missing(),
            Some(Step::Hotkey)
        );
        assert_eq!(
            parts(true, true, ModelState::Loading).first_missing(),
            Some(Step::Engine)
        );
    }

    #[test]
    fn a_start_under_the_policy_waits_only_while_the_app_may_get_ready() {
        let starting = |parts: Parts| Parts {
            starting: true,
            ..parts
        };
        // Ready once the start is over.
        assert!(parts(true, true, ModelState::Ready).settled());
        assert!(parts(true, true, ModelState::Unloaded).settled());
        // While the hotkeys bind, they show no notice and count as there.
        // The bind may still end without a key, so the start waits for it.
        assert!(!starting(parts(true, true, ModelState::Unloaded)).settled());
        assert!(!starting(parts(true, true, ModelState::Ready)).settled());
        // It ended without one: the wizard opens on the hotkey step.
        let unbound = parts(true, false, ModelState::Ready);
        assert!(unbound.settled());
        assert_eq!(unbound.first_missing(), Some(Step::Hotkey));
        // The model is on its way.
        assert!(!parts(true, true, ModelState::Searching).settled());
        assert!(!parts(false, false, ModelState::Loading).settled());
        assert!(!parts(true, true, ModelState::Downloading(None)).settled());
        // The portals or the hotkeys are still starting.
        assert!(!starting(parts(false, true, ModelState::Ready)).settled());
        assert!(!starting(parts(true, false, ModelState::NeedsKey)).settled());
        // Done starting: what is missing waits for the user, as access to
        // paste, a hotkey or a model to download.
        assert!(parts(false, true, ModelState::Ready).settled());
        assert!(parts(true, false, ModelState::Ready).settled());
        assert!(parts(true, true, ModelState::NotDownloaded).settled());
        assert!(parts(false, false, ModelState::NeedsKey).settled());
    }

    #[test]
    fn another_activation_waits_briefly_but_not_on_what_is_on_its_way() {
        let second = Duration::from_secs(1);
        let start = Instant::now();
        let deadline = start + READY_WAIT;
        // Alone, the start waits until the app is settled or the time is up.
        assert_eq!(tick(false, start + second, deadline, None), Tick::Wait);
        assert_eq!(tick(true, start + second, deadline, None), Tick::Decide);
        assert_eq!(tick(false, deadline, deadline, None), Tick::Decide);
        // Another activation after a second does not decide while the
        // portals, the hotkeys or the model are still on their way.
        let hurry = Some(start + second + HURRY_WAIT);
        assert_eq!(tick(false, start + 2 * second, deadline, hurry), Tick::Wait);
        // Settled in time, the app decides as it would have.
        assert_eq!(
            tick(true, start + 2 * second, deadline, hurry),
            Tick::Decide
        );
        // Otherwise Home opens, and the wait goes on.
        let late = start + second + HURRY_WAIT;
        assert_eq!(tick(false, late, deadline, hurry), Tick::Hurry);
        assert_eq!(tick(false, late + second, deadline, hurry), Tick::Hurry);
        assert_eq!(tick(true, late + second, deadline, hurry), Tick::Decide);
        // Never past the whole wait.
        let hurry = Some(deadline - second + HURRY_WAIT);
        assert_eq!(tick(false, deadline, deadline, hurry), Tick::Decide);
    }

    #[test]
    fn a_window_shown_while_it_waits_gets_none_over_it() {
        // Ready: Home opens, unless a window showed meanwhile.
        assert_eq!(
            ending(None, Step::Welcome, false),
            Ending::Skipped { home: true }
        );
        assert_eq!(
            ending(None, Step::Hotkey, true),
            Ending::Skipped { home: false }
        );
        // Something missing: the wizard opens on it, or where the user left
        // it, unless a window showed meanwhile. Then it waits for the next
        // start.
        assert_eq!(
            ending(Some(Step::Engine), Step::Welcome, false),
            Ending::Wizard(Step::Engine)
        );
        assert_eq!(
            ending(Some(Step::Engine), Step::Hotkey, false),
            Ending::Wizard(Step::Hotkey)
        );
        assert_eq!(
            ending(Some(Step::Permissions), Step::Welcome, true),
            Ending::Later
        );
        assert_eq!(
            ending(Some(Step::Engine), Step::Hotkey, true),
            Ending::Later
        );
    }

    #[test]
    fn keeps_a_stored_usage_intent_the_user_leaves_as_it_is() {
        // Nothing stored: the answer shown is saved.
        assert!(saves_usage_intent(None, UsageIntent::PersonalOss));
        assert!(saves_usage_intent(None, UsageIntent::Team));
        // Stored and left, or chosen anew.
        assert!(!saves_usage_intent(Some("workSolo"), UsageIntent::WorkSolo));
        assert!(saves_usage_intent(
            Some("workSolo"),
            UsageIntent::PersonalOss
        ));
        // macOS's `enterprise` shows as a team.
        assert!(!saves_usage_intent(Some("enterprise"), UsageIntent::Team));
        assert!(saves_usage_intent(
            Some("enterprise"),
            UsageIntent::WorkSolo
        ));
        // An answer this version does not know shows as GPLv3 / OSS and
        // stays, unless the user picks another.
        assert!(!saves_usage_intent(
            Some("school"),
            UsageIntent::PersonalOss
        ));
        assert!(saves_usage_intent(Some("school"), UsageIntent::WorkSolo));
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
