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
use tw_platform::settings::{self, Settings};

use super::App;
use crate::managed::{self, LaunchPlan, LaunchState};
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
        app.notice(&tr_with(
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
        app.notice(&tr_with(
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

/// Shows `text` about a change of Launch at Login: as a notice when the
/// user made it, and as a toast when the managed settings made it.
fn report(app: &App, change: Change, text: &str) {
    match change {
        Change::User => app.notice(text),
        Change::Policy | Change::Restore => app.toast(text),
    }
}

/// [`report`] for a long `text`.
fn report_long(app: &App, change: Change, text: &str) {
    match change {
        Change::User => app.notice_long(text),
        Change::Policy | Change::Restore => app.toast_long(text),
    }
}

fn show_launch_at_login(app: &App) {
    // The switch keeps the state asked for until the portal answered every
    // request, see `ask_portal`.
    if app.state.borrow().launch_requests.waiting() {
        app.ui.general.launch_at_login.set_sensitive(false);
        return;
    }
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
    // A request to the portal may still change the state; the managed
    // settings apply once it is answered.
    if app.state.borrow_mut().launch_requests.defer_policy() {
        show_launch_at_login(app);
        return;
    }
    let current = starts_at_login(app);
    let plan = {
        let state = launch_state(&app.settings.borrow(), current, autostart::sandboxed());
        managed::launch_plan(&app.managed.borrow().snapshot, state)
    };
    let values = plan_saves(&plan);
    let kept = values.is_empty() || {
        let saved = app.settings.borrow_mut().set_values(values);
        if let Err(error) = &saved {
            app.toast(&tr_with(
                "The setting could not be saved: {error}",
                &[("error", &error.to_string())],
            ));
        }
        saved.is_ok()
    };
    match planned_change(&plan, current, kept) {
        Some((enable, change)) => set_launch_at_login(app, enable, change),
        None => {
            if plan.restores {
                forget_retained(app);
            }
            show_launch_at_login(app);
        }
    }
}

/// What the app knows about Launch at Login from its settings, with the
/// `current` state.
fn launch_state(settings: &Settings, current: bool, sandboxed: bool) -> LaunchState {
    LaunchState {
        current,
        retained: settings
            .value(settings::MANAGED_LAUNCH_AT_LOGIN_RETAINED_STATE)
            .and_then(Value::as_bool),
        // Outside Flatpak, an autostart file is there only when the user
        // switched it on.
        user_chose: settings
            .value(settings::LAUNCH_AT_LOGIN_USER_CHOICE)
            .is_some()
            || (current && !sandboxed),
        setup_completed: settings.bool(settings::SETUP_WIZARD_COMPLETED, false),
        recommendation_applied: settings.bool(
            settings::MANAGED_LAUNCH_AT_LOGIN_RECOMMENDATION_APPLIED,
            false,
        ),
    }
}

/// What a plan saves before it changes anything.
fn plan_saves(plan: &LaunchPlan) -> Vec<(&'static str, Value)> {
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
    values
}

/// The state a plan sets from the `current` one, and who changes it. When
/// the state before enforcement could not be `kept`, nothing changes, as it
/// could not come back.
fn planned_change(plan: &LaunchPlan, current: bool, kept: bool) -> Option<(bool, Change)> {
    if plan.retain.is_some() && !kept {
        return None;
    }
    let enable = plan.set.filter(|&enable| enable != current)?;
    let change = if plan.restores {
        Change::Restore
    } else {
        Change::Policy
    };
    Some((enable, change))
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
    if launch_locked(app) || app.state.borrow().launch_requests.waiting() {
        // The switch is locked or waits; this only guards against a late
        // change.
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
        // The request waits from here on, so a second change or the
        // managed settings wait for it before its future first runs.
        let request = app.state.borrow_mut().launch_requests.begin();
        app.ui.general.launch_at_login.set_sensitive(false);
        glib::timeout_add_local_once(
            PORTAL_TIMEOUT,
            glib::clone!(
                #[weak]
                app,
                move || {
                    let ended = app.state.borrow_mut().launch_requests.time_out(request);
                    if let Some(ended) = ended {
                        let error = tr("the desktop did not answer in time");
                        finish(
                            &app,
                            ended,
                            enable,
                            change,
                            Err(BackgroundError::Failed(error)),
                        );
                    }
                }
            ),
        );
        glib::spawn_future_local(ask_portal(Rc::clone(app), request, enable, change));
        return;
    }
    let changed = AutostartFile::new(APP_ID).and_then(|file| {
        if enable {
            file.enable(&tw_platform::executable()?)
        } else {
            file.disable()
        }
    });
    let answer = match &changed {
        Ok(()) => Answer::Confirmed(enable),
        Err(_) => Answer::Failed,
    };
    save(app, change, saves(change, answer, false));
    if let Err(error) = changed {
        let text = tr_with(
            "Launch at Login could not be changed: {error}",
            &[("error", &error.to_string())],
        );
        report(app, change, &text);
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

/// How long a request to the Background portal may wait for its answer.
/// The desktop may ask the user first; a portal that stopped meanwhile
/// never answers.
const PORTAL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

/// The requests to the Background portal that wait for an answer. Answers
/// may come in another order, so only the latest request's counts, and the
/// switch waits until every one is in or its time ran out.
#[derive(Debug, Default)]
pub(super) struct PortalRequests {
    /// The number of the latest request.
    latest: u64,
    /// The requests that wait for an answer.
    pending: std::collections::BTreeSet<u64>,
    /// The managed settings changed while a request waited, so they apply
    /// once every answer is in.
    policy_waits: bool,
}

/// What the end of a request to the portal means.
#[derive(Debug, PartialEq, Eq)]
struct Answered {
    /// It answers the latest request, so it counts.
    latest: bool,
    /// No other request waits.
    last: bool,
    /// The managed settings apply now, as they changed meanwhile, or the
    /// portal changed the state after the request had ended without an
    /// answer.
    apply_policy: bool,
}

impl PortalRequests {
    /// Numbers a new request, which waits from now on.
    fn begin(&mut self) -> u64 {
        self.latest += 1;
        self.pending.insert(self.latest);
        self.latest
    }

    /// The answer to the request `id` came, maybe after its time ran out.
    /// The portal then still did what it answers, so the answer to the
    /// latest request counts all the same.
    fn end(&mut self, id: u64) -> Answered {
        let late = !self.pending.remove(&id);
        let latest = id == self.latest;
        let last = self.pending.is_empty();
        Answered {
            latest,
            last,
            apply_policy: last && (std::mem::take(&mut self.policy_waits) || (late && latest)),
        }
    }

    /// The time of the request `id` ran out, so it ends without an answer;
    /// nothing when its answer came first.
    fn time_out(&mut self, id: u64) -> Option<Answered> {
        if !self.pending.remove(&id) {
            return None;
        }
        let last = self.pending.is_empty();
        Some(Answered {
            latest: id == self.latest,
            last,
            apply_policy: last && std::mem::take(&mut self.policy_waits),
        })
    }

    fn waiting(&self) -> bool {
        !self.pending.is_empty()
    }

    /// Whether the managed settings wait for a request, which they then
    /// apply after.
    fn defer_policy(&mut self) -> bool {
        self.policy_waits |= self.waiting();
        self.policy_waits
    }
}

/// Asks the Background portal for the Flatpak, and remembers what it
/// confirms. The switch waits for it, see `set_launch_at_login`.
async fn ask_portal(app: Rc<App>, request: u64, enable: bool, change: Change) {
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
    let answered = app.state.borrow_mut().launch_requests.end(request);
    finish(&app, answered, enable, change, answer);
}

/// Ends a request to the portal with its `answer`.
fn finish(
    app: &Rc<App>,
    answered: Answered,
    enable: bool,
    change: Change,
    answer: Result<bool, BackgroundError>,
) {
    // A later request supersedes this one, and its answer counts.
    if answered.latest {
        remember_answer(app, enable, change, answer);
    }
    if answered.apply_policy {
        // The answer is saved first, so the plan starts from the state the
        // portal confirmed: a state kept before enforcement comes back,
        // also after a request that turned Launch at Login on while the
        // managed settings let go of it.
        apply_policy(app);
    } else if answered.last {
        show_launch_at_login(app);
    }
}

/// Tells what the portal answered to the latest request, and saves it.
fn remember_answer(app: &App, enable: bool, change: Change, answer: Result<bool, BackgroundError>) {
    let confirmed = starts_at_login(app);
    let answered = match &answer {
        Ok(enabled) => Answer::Confirmed(*enabled),
        Err(BackgroundError::Declined) => Answer::Declined,
        Err(BackgroundError::Failed(_)) => Answer::Failed,
    };
    let (_, notice) = portal_outcome(confirmed, enable, answer);
    let text = match notice {
        None => None,
        Some(PortalNotice::NotStarted) => Some(tr(
            "The desktop did not allow TypeWhisper to start at login.",
        )),
        Some(PortalNotice::StillStarts) => Some(tr(
            "The desktop did not allow the change, so TypeWhisper still starts at login. Remove it in the desktop's autostart or background app settings.",
        )),
        Some(PortalNotice::Failed(error)) => Some(tr_with(
            "Launch at Login could not be changed: {error}",
            &[("error", &error)],
        )),
    };
    if let Some(text) = text {
        report_long(app, change, &text);
    }
    save(app, change, saves(change, answered, true));
}

/// Saves `values` after a `change`; a failure is reported as the change is.
fn save(app: &App, change: Change, values: Vec<(&'static str, Value)>) {
    if values.is_empty() {
        return;
    }
    let saved = app.settings.borrow_mut().set_values(values);
    if let Err(error) = saved {
        let text = tr_with(
            "The setting could not be saved: {error}",
            &[("error", &error.to_string())],
        );
        report(app, change, &text);
    }
}

/// How a request to change Launch at Login ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Answer {
    /// TypeWhisper starts at login as this says, in Flatpak as the portal
    /// confirmed it.
    Confirmed(bool),
    /// The desktop did not allow the change, so the state stays.
    Declined,
    /// It could not be changed, as without a portal.
    Failed,
}

/// What is saved once a change of Launch at Login ended: in Flatpak
/// (`portal`), the state the portal confirmed; the user's choice only for
/// the user's own change, which also replaces a state kept before
/// enforcement. Restoring that state ends with any answer of the desktop,
/// as asking it again at every start would only ask again; only a failure
/// tries again later.
fn saves(change: Change, answer: Answer, portal: bool) -> Vec<(&'static str, Value)> {
    let mut values = Vec::new();
    if let (Answer::Confirmed(enabled), true) = (answer, portal) {
        values.push((settings::LAUNCH_AT_LOGIN_PORTAL_STATE, Value::Bool(enabled)));
    }
    let forget = (
        settings::MANAGED_LAUNCH_AT_LOGIN_RETAINED_STATE,
        Value::Null,
    );
    match (change, answer) {
        (Change::User, Answer::Confirmed(enabled)) => {
            values.push((settings::LAUNCH_AT_LOGIN_USER_CHOICE, Value::Bool(enabled)));
            values.push(forget);
        }
        (Change::Restore, Answer::Confirmed(_) | Answer::Declined) => values.push(forget),
        _ => {}
    }
    values
}

#[cfg(test)]
mod tests {
    use super::*;
    use tw_platform::policy::{Reading, Snapshot, validate};

    const KEPT: &str = settings::MANAGED_LAUNCH_AT_LOGIN_RETAINED_STATE;

    #[test]
    fn only_the_latest_portal_request_counts() {
        let mut requests = PortalRequests::default();
        assert!(!requests.waiting());
        let first = requests.begin();
        let second = requests.begin();
        // The answer to the second comes first: it counts, and the switch
        // still waits for the first.
        assert_eq!(
            requests.end(second),
            Answered {
                latest: true,
                last: false,
                apply_policy: false
            }
        );
        assert!(requests.waiting());
        assert_eq!(
            requests.end(first),
            Answered {
                latest: false,
                last: true,
                apply_policy: false
            }
        );
        assert!(!requests.waiting());
        let third = requests.begin();
        assert_eq!(
            requests.end(third),
            Answered {
                latest: true,
                last: true,
                apply_policy: false
            }
        );
    }

    #[test]
    fn the_managed_settings_wait_for_a_portal_request() {
        let mut requests = PortalRequests::default();
        assert!(!requests.defer_policy());
        let first = requests.begin();
        // The policy is removed while the request waits.
        assert!(requests.defer_policy());
        let second = requests.begin();
        assert!(!requests.end(first).apply_policy);
        // They apply after the last answer, once.
        assert!(requests.end(second).apply_policy);
        assert!(!requests.defer_policy());
        let third = requests.begin();
        assert!(!requests.end(third).apply_policy);
    }

    #[test]
    fn a_request_without_an_answer_ends_in_time() {
        let mut requests = PortalRequests::default();
        let first = requests.begin();
        // The portal stopped, and the managed settings changed meanwhile.
        assert!(requests.defer_policy());
        assert_eq!(
            requests.time_out(first),
            Some(Answered {
                latest: true,
                last: true,
                apply_policy: true
            })
        );
        assert!(!requests.waiting());
        assert!(!requests.defer_policy());
        // An answered request has no time to run out.
        let second = requests.begin();
        assert!(requests.end(second).last);
        assert_eq!(requests.time_out(second), None);
        assert!(!requests.waiting());
        // Only the request whose time ran out ends.
        let third = requests.begin();
        let fourth = requests.begin();
        assert_eq!(
            requests.time_out(third),
            Some(Answered {
                latest: false,
                last: false,
                apply_policy: false
            })
        );
        assert!(requests.waiting());
        assert!(requests.end(fourth).last);
    }

    #[test]
    fn a_late_answer_counts_only_for_the_latest_request() {
        let mut requests = PortalRequests::default();
        let first = requests.begin();
        requests.time_out(first);
        // The portal did what it answers after all, so the managed settings
        // apply again to the state it confirmed.
        assert_eq!(
            requests.end(first),
            Answered {
                latest: true,
                last: true,
                apply_policy: true
            }
        );
        let second = requests.begin();
        requests.time_out(second);
        let third = requests.begin();
        // A later request supersedes the late one, and still waits.
        assert_eq!(
            requests.end(second),
            Answered {
                latest: false,
                last: false,
                apply_policy: false
            }
        );
        assert!(requests.waiting());
        assert_eq!(
            requests.end(third),
            Answered {
                latest: true,
                last: true,
                apply_policy: false
            }
        );
    }

    #[test]
    fn saves_the_users_choice_only_for_the_user() {
        let state = |on| (settings::LAUNCH_AT_LOGIN_PORTAL_STATE, Value::Bool(on));
        let forget = (KEPT, Value::Null);
        assert_eq!(
            saves(Change::User, Answer::Confirmed(true), true),
            [
                state(true),
                (settings::LAUNCH_AT_LOGIN_USER_CHOICE, Value::Bool(true)),
                forget.clone(),
            ]
        );
        // Outside Flatpak, the autostart file is the state.
        assert_eq!(
            saves(Change::User, Answer::Confirmed(false), false),
            [
                (settings::LAUNCH_AT_LOGIN_USER_CHOICE, Value::Bool(false)),
                forget.clone(),
            ]
        );
        // The managed settings' change is the portal's state, not a choice.
        assert_eq!(
            saves(Change::Policy, Answer::Confirmed(false), true),
            [state(false)]
        );
        assert!(saves(Change::Policy, Answer::Declined, true).is_empty());
        for answer in [Answer::Declined, Answer::Failed] {
            assert!(saves(Change::User, answer, true).is_empty());
        }
    }

    #[test]
    fn a_restore_ends_with_any_answer_of_the_desktop() {
        let forget = (KEPT, Value::Null);
        assert_eq!(
            saves(Change::Restore, Answer::Confirmed(true), false),
            [(KEPT, Value::Null)]
        );
        // The desktop kept the state, or did not allow the change: asking
        // again at the next start would only ask again.
        assert_eq!(
            saves(Change::Restore, Answer::Confirmed(false), true),
            [
                (settings::LAUNCH_AT_LOGIN_PORTAL_STATE, Value::Bool(false)),
                forget.clone(),
            ]
        );
        assert_eq!(saves(Change::Restore, Answer::Declined, true), [forget]);
        // Without an answer, it is tried again later.
        assert!(saves(Change::Restore, Answer::Failed, true).is_empty());
    }

    #[test]
    fn changes_nothing_when_the_state_before_cannot_be_kept() {
        let enforce = LaunchPlan {
            locked: true,
            set: Some(true),
            retain: Some(false),
            ..LaunchPlan::default()
        };
        assert_eq!(planned_change(&enforce, false, false), None);
        assert_eq!(
            planned_change(&enforce, false, true),
            Some((true, Change::Policy))
        );
        assert_eq!(planned_change(&enforce, true, true), None);
        let restore = LaunchPlan {
            set: Some(false),
            restores: true,
            ..LaunchPlan::default()
        };
        // A restore keeps nothing, so a failed save of something else does
        // not hold it up.
        assert_eq!(
            planned_change(&restore, true, false),
            Some((false, Change::Restore))
        );
    }

    /// Settings in a folder of the test's own, and that folder.
    fn stored(name: &str) -> (Settings, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("tw-launch-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        (Settings::load_from(dir.join("settings.json")), dir)
    }

    fn policy(value: serde_json::Value) -> Snapshot {
        let serde_json::Value::Object(object) = value else {
            panic!("not an object");
        };
        validate(Reading::Object(object, Vec::new()))
    }

    /// One start of the Flatpak, as `apply_policy` runs it, with the desktop
    /// giving `answer` to the change it asks for. The change it asked for.
    fn start(settings: &mut Settings, snapshot: &Snapshot, answer: Answer) -> Option<bool> {
        let current = settings.bool(settings::LAUNCH_AT_LOGIN_PORTAL_STATE, false);
        let plan = managed::launch_plan(snapshot, launch_state(settings, current, true));
        let kept = settings.set_values(plan_saves(&plan)).is_ok();
        let change = planned_change(&plan, current, kept);
        match change {
            Some((_, change)) => settings.set_values(saves(change, answer, true)).unwrap(),
            None if plan.restores => settings.set_values(vec![(KEPT, Value::Null)]).unwrap(),
            None => {}
        }
        change.map(|(enable, _)| enable)
    }

    #[test]
    fn a_declined_restore_is_not_asked_for_at_every_start() {
        let (mut settings, dir) = stored("declined");
        let on = policy(serde_json::json!({"LaunchAtLogin": true}));
        assert_eq!(
            start(&mut settings, &on, Answer::Confirmed(true)),
            Some(true)
        );
        assert_eq!(settings.value(KEPT), Some(&Value::Bool(false)));
        // Without the key, the state before comes back, and the desktop
        // does not allow it.
        let none = Snapshot::default();
        assert_eq!(start(&mut settings, &none, Answer::Declined), Some(false));
        assert_eq!(settings.value(KEPT), None);
        assert_eq!(start(&mut settings, &none, Answer::Declined), None);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_users_choice_after_a_failed_restore_stays() {
        let (mut settings, dir) = stored("choice");
        let on = policy(serde_json::json!({"LaunchAtLogin": true}));
        start(&mut settings, &on, Answer::Confirmed(true));
        // The portal does not answer, so the restore is tried again.
        let none = Snapshot::default();
        assert_eq!(start(&mut settings, &none, Answer::Failed), Some(false));
        assert_eq!(start(&mut settings, &none, Answer::Failed), Some(false));
        // Meanwhile the user keeps it on, on General.
        settings
            .set_values(saves(Change::User, Answer::Confirmed(true), true))
            .unwrap();
        assert_eq!(start(&mut settings, &none, Answer::Confirmed(false)), None);
        assert_eq!(
            settings.value(settings::LAUNCH_AT_LOGIN_USER_CHOICE),
            Some(&Value::Bool(true))
        );
        // A recommendation leaves the choice alone too.
        let recommended = policy(serde_json::json!({"Recommended": {"LaunchAtLogin": false}}));
        assert_eq!(
            start(&mut settings, &recommended, Answer::Confirmed(false)),
            None
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_recommendation_applies_before_setup_is_completed_and_not_after() {
        let recommended = policy(serde_json::json!({"Recommended": {"LaunchAtLogin": true}}));
        // The first start applies it before the wizard opens, as on macOS.
        let (mut first, dir) = stored("recommended-first");
        assert_eq!(
            start(&mut first, &recommended, Answer::Confirmed(true)),
            Some(true)
        );
        assert_eq!(
            start(&mut first, &recommended, Answer::Confirmed(true)),
            None
        );
        std::fs::remove_dir_all(dir).unwrap();
        // Finishing the wizard does not apply it: macOS applies Launch at
        // Login at the start and when the managed settings change, and only
        // to a user who has not completed setup.
        let (mut finished, dir) = stored("recommended-finished");
        finished
            .set_values(vec![(settings::SETUP_WIZARD_COMPLETED, Value::Bool(true))])
            .unwrap();
        assert_eq!(
            start(&mut finished, &recommended, Answer::Confirmed(true)),
            None
        );
        std::fs::remove_dir_all(dir).unwrap();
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
