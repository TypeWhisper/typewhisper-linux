//! License, Premium's access and Home's hint on commercial licenses.
//!
//! The key and its activation live in the keyring, the status in
//! `settings.json`, see `tw_licensing`. The app opens the keyring only when
//! a check is due or the user acts, so a locked keyring never asks at a
//! start without need, and a keyring that cannot be read keeps the status
//! as it was. Requests to Polar run on a worker thread. An activation that a
//! new key replaced, or that a failed activation left, stays in the keyring
//! until Polar has ended it. A pass asks Polar to end up to three of them
//! whenever the user acts, and on its own once one is due: a day after Polar
//! did not end one, an hour after a pass had no room for all.

use std::rc::Rc;
use std::time::{Duration, SystemTime};

use adw::prelude::*;
use gtk::{gio, glib};
use serde_json::Value;
use tw_licensing::polar::Http;
use tw_licensing::{
    Activated, ActivationError, Checked, Client, CommercialTier, Credential, Device, Entitlement,
    Error, Kind, Left, Licenses, Pass, Retirements, Status, SupporterTier, masked_key,
};
use tw_platform::i18n::{self, n_, tr, tr_with};

use super::{App, secret_store};
use crate::pages::license::{KeyStatus, Summary};
use crate::pages::premium::Access;
use crate::window;

/// The keyring holds the keys under this owner, next to the plugins' API
/// keys; no plugin has this ID.
const SECRET_OWNER: &str = "com.typewhisper.license";
/// Polar's customer portal: subscriptions, invoices and keys.
const CUSTOMER_PORTAL: &str = "https://polar.sh/typewhisper/portal";
/// The macOS keys of Home's hint: whether it was dismissed, and what the
/// user said they use TypeWhisper for. Linux does not ask yet; a missing
/// answer counts as personal use, as on macOS.
const WORK_USAGE_PROMPT_DISMISSED: &str = "workUsagePromptDismissed";
const USAGE_INTENT: &str = "usageIntent";
const PERSONAL_USE: &str = "personalOSS";
/// The app runs for weeks; this often it looks whether a check is due.
const CHECK_EVERY: Duration = Duration::from_secs(6 * 60 * 60);
/// Points a debug build at a test server instead of Polar, such as
/// `http://127.0.0.1:8765/v1/customer-portal/license-keys`. Release builds
/// always ask Polar.
#[cfg(debug_assertions)]
const API_VARIABLE: &str = "TYPEWHISPER_POLAR_URL";

/// The request that runs. One at a time, as on macOS.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Busy {
    Activating,
    Checking(Kind),
    Deactivating(Kind),
    /// Ends activations that wait in the keyring.
    Retiring,
}

#[derive(Default)]
pub(super) struct License {
    licenses: Licenses,
    busy: Option<Busy>,
    /// The stored keys, masked, once the keyring was read.
    hints: [Option<String>; 2],
    /// Opening License read the keyring for the hints.
    hints_read: bool,
}

impl License {
    pub(super) fn load(settings: &tw_platform::settings::Settings) -> Self {
        Self {
            licenses: Licenses::from_settings(|key| settings.value(key)),
            ..Self::default()
        }
    }

    fn hint(&mut self, kind: Kind) -> &mut Option<String> {
        &mut self.hints[kind as usize]
    }
}

pub(super) fn start(app: &Rc<App>) {
    let page = &app.ui.license;
    page.activate.connect_clicked(glib::clone!(
        #[weak]
        app,
        move |_| activate(&app)
    ));
    page.key.connect_entry_activated(glib::clone!(
        #[weak]
        app,
        move |_| activate(&app)
    ));
    for kind in Kind::ALL {
        let group = key_group(app, kind);
        group.refresh.connect_clicked(glib::clone!(
            #[weak]
            app,
            move |_| {
                glib::spawn_future_local(check(Rc::clone(&app), kind, true));
            }
        ));
        group.deactivate.connect_activated(glib::clone!(
            #[weak]
            app,
            move |_| confirm_deactivation(&app, kind)
        ));
    }
    page.see_plans.connect_activated(glib::clone!(
        #[weak]
        app,
        move |_| open(&app, &pricing_url())
    ));
    page.manage_purchases.connect_activated(glib::clone!(
        #[weak]
        app,
        move |_| open(&app, CUSTOMER_PORTAL)
    ));
    app.ui.premium.manage.connect_clicked(glib::clone!(
        #[weak]
        app,
        move |_| app.ui.window.show(window::LICENSE)
    ));
    app.ui.home.see_licensing.connect_clicked(glib::clone!(
        #[weak]
        app,
        move |_| open(&app, &pricing_url())
    ));
    app.ui
        .home
        .dismiss_license_hint
        .connect_clicked(glib::clone!(
            #[weak]
            app,
            move |_| {
                let saved = app
                    .settings
                    .borrow_mut()
                    .set_bool(WORK_USAGE_PROMPT_DISMISSED, true);
                if let Err(error) = saved {
                    app.toast(&tr_with(
                        "The setting could not be saved: {error}",
                        &[("error", &error.to_string())],
                    ));
                }
                show(&app);
            }
        ));
    show(app);
    glib::spawn_future_local(check_due(Rc::clone(app)));
    glib::timeout_add_local(
        CHECK_EVERY,
        glib::clone!(
            #[weak]
            app,
            #[upgrade_or]
            glib::ControlFlow::Break,
            move || {
                glib::spawn_future_local(check_due(Rc::clone(&app)));
                glib::ControlFlow::Continue
            }
        ),
    );
}

/// License opened: the keys' hints are read from the keyring once.
pub(super) fn shown(app: &Rc<App>) {
    let wanted = {
        let license = app.license.borrow();
        !license.hints_read && Kind::ALL.iter().any(|&k| license.licenses.activated(k))
    };
    if !wanted {
        return;
    }
    app.license.borrow_mut().hints_read = true;
    glib::spawn_future_local(glib::clone!(
        #[strong]
        app,
        async move {
            for kind in Kind::ALL {
                if !app.license.borrow().licenses.activated(kind) {
                    continue;
                }
                match read_credential(&app, kind).await {
                    Ok(credential) => {
                        *app.license.borrow_mut().hint(kind) =
                            credential.map(|c| masked_key(&c.key));
                    }
                    // A cancelled unlock dialog: the next visit asks again,
                    // this one not twice.
                    Err(_) => {
                        app.license.borrow_mut().hints_read = false;
                        break;
                    }
                }
            }
            show(&app);
        }
    ));
}

fn key_group(app: &App, kind: Kind) -> &crate::pages::license::KeyGroup {
    match kind {
        Kind::Commercial => &app.ui.license.commercial,
        Kind::Supporter => &app.ui.license.supporter,
    }
}

/// Checks each key whose check is due, one after the other.
async fn check_due(app: Rc<App>) {
    for kind in Kind::ALL {
        let due = app
            .license
            .borrow()
            .licenses
            .check_due(kind, SystemTime::now());
        // A keyring that could not be read is not asked again this round.
        if due && !check(Rc::clone(&app), kind, false).await {
            return;
        }
    }
    // Activations to end keep their own time, also once no key is left.
    if retirements_due(&app) && begin(&app, Busy::Retiring) {
        retire(&app, Vec::new(), None).await;
        finish(&app);
    }
}

/// Validates the stored key of `kind`. `manual` for Refresh Status, which
/// says how it went; a check of its own says only what changed. False when
/// the keyring could not be read.
async fn check(app: Rc<App>, kind: Kind, manual: bool) -> bool {
    if !begin(&app, Busy::Checking(kind)) {
        return true;
    }
    let credential = match read_credential(&app, kind).await {
        Ok(Some(credential)) => credential,
        Ok(None) => {
            // The status says a key was activated, but the keyring has none,
            // as after the keyring was reset: nothing is left to check.
            eprintln!("typewhisper: license: no key in the keyring; status reset");
            app.license.borrow_mut().licenses.forget(kind);
            save(&app);
            finish(&app);
            return true;
        }
        Err(error) => {
            eprintln!("typewhisper: license: keyring: {error}");
            if manual {
                notice(
                    &app,
                    &tr_with(
                        "The keyring could not be read: {error}",
                        &[("error", &error.to_string())],
                    ),
                    true,
                );
            }
            finish(&app);
            return false;
        }
    };
    *app.license.borrow_mut().hint(kind) = Some(masked_key(&credential.key));
    let current = credential.activation_id.clone();
    let result = gio::spawn_blocking(move || client().validate(&credential))
        .await
        .unwrap_or_else(|_| Err(Error::Network("the request stopped".to_owned())));
    let checked = app
        .license
        .borrow_mut()
        .licenses
        .apply_check(kind, result, SystemTime::now());
    if checked == Checked::Forget {
        delete_credential(&app, kind).await;
    }
    save(&app);
    // Refresh Status, with the keyring open, also makes a pass over the
    // activations that wait to be ended; a check of its own only once one
    // is due.
    if manual || retirements_due(&app) {
        retire(&app, Vec::new(), Some(current.as_str())).await;
    }
    finish(&app);
    let message = match &checked {
        Checked::Confirmed if manual => Some((tr("The license is active."), false)),
        Checked::Confirmed => None,
        Checked::Revoked => Some((tr(REVOKED), true)),
        Checked::Unrecognized => Some((tr(UNRECOGNIZED), true)),
        Checked::Forget => Some((
            tr(
                "Polar no longer knows this activation, so the license was removed from this device.",
            ),
            true,
        )),
        Checked::Failed { lapsed: true, .. } => Some((tr(OFFLINE_LAPSED), true)),
        Checked::Failed { error, .. } => {
            eprintln!("typewhisper: license: check: {error}");
            manual.then(|| (polar_error(error), true))
        }
    };
    if let Some((text, failed)) = message {
        notice(&app, &text, failed);
    }
    true
}

fn activate(app: &Rc<App>) {
    let key = app.ui.license.entered_key();
    if key.is_empty() || !begin(app, Busy::Activating) {
        return;
    }
    notice_clear(app);
    glib::spawn_future_local(glib::clone!(
        #[strong]
        app,
        async move {
            let (mut result, mut left) = request_activation(key.clone()).await;
            if result
                .as_ref()
                .is_err_and(ActivationError::retry_after_retiring)
            {
                // The key may be full with an activation this device left
                // behind, such as one a failed activation could not give
                // back. Once Polar ended one, the key gets a second try.
                let pass = retire(&app, Vec::new(), None).await;
                if pass.ended > 0 {
                    let (again, more) = request_activation(key).await;
                    result = again;
                    for credential in more.into_credentials() {
                        left.add(credential);
                    }
                }
            }
            let activated = match result {
                Ok(activated) => activated,
                Err(error) => {
                    eprintln!("typewhisper: license: activation: {error}");
                    keep(&app, left).await;
                    finish(&app);
                    notice(&app, &activation_error(&error), true);
                    return;
                }
            };
            let kind = activated.entitlement.kind();
            // The key this one replaces, whose activation is given back. A
            // keyring that could not be read is not asked again to save.
            let stored = match read_credential(&app, kind).await {
                Ok(replaced) => store_credential(&app, kind, &activated.credential)
                    .await
                    .map(|()| replaced),
                Err(error) => Err(error),
            };
            let replaced = match stored {
                Ok(replaced) => replaced,
                Err(error) => {
                    // Without the key in the keyring, the activation could
                    // never be checked or ended here; Polar gets it back,
                    // with any left by a first try.
                    let mut back = left.into_credentials();
                    back.push(activated.credential);
                    give_back(back, None).await;
                    finish(&app);
                    notice(
                        &app,
                        &tr_with(
                            "The license could not be saved in the keyring: {error}",
                            &[("error", &error)],
                        ),
                        true,
                    );
                    return;
                }
            };
            {
                let mut license = app.license.borrow_mut();
                license
                    .licenses
                    .activate(activated.entitlement, SystemTime::now());
                *license.hint(kind) = Some(masked_key(&activated.credential.key));
            }
            save(&app);
            app.ui.license.clear_key();
            let current = &activated.credential.activation_id;
            let replaced: Vec<_> = replaced
                .filter(|r| &r.activation_id != current)
                .into_iter()
                .collect();
            // With the keyring open, the activations that wait go along.
            retire(&app, replaced, Some(current.as_str())).await;
            keep(&app, left).await;
            finish(&app);
            notice(&app, &activated_text(activated.entitlement), false);
        }
    ));
}

/// Activates `key` on a worker thread: the result, and an activation that
/// Polar did not take back after the activation failed.
async fn request_activation(key: String) -> (Result<Activated, ActivationError>, Retirements) {
    let device = device();
    gio::spawn_blocking(move || {
        let mut left = Retirements::default();
        let result = tw_licensing::activate(&client(), &key, &device, &mut left);
        (result, left)
    })
    .await
    .unwrap_or_else(|_| {
        let stopped = Error::Network("the request stopped".to_owned());
        (Err(ActivationError::Polar(stopped)), Retirements::default())
    })
}

fn confirm_deactivation(app: &Rc<App>, kind: Kind) {
    if app.license.borrow().busy.is_some() {
        return;
    }
    let name = match kind {
        Kind::Commercial => tr("Commercial License"),
        Kind::Supporter => tr("Supporter"),
    };
    let dialog = adw::AlertDialog::builder()
        .heading(tr_with("Deactivate {license}?", &[("license", &name)]))
        .body(tr(
            "This releases this device's activation, so the key can be used on another device. Your subscription or purchase is not cancelled.",
        ))
        .default_response("cancel")
        .close_response("cancel")
        .build();
    dialog.add_responses(&[
        ("cancel", &tr("Keep Active")),
        ("deactivate", &tr("Deactivate")),
    ]);
    dialog.set_response_appearance("deactivate", adw::ResponseAppearance::Destructive);
    dialog.connect_response(
        Some("deactivate"),
        glib::clone!(
            #[weak]
            app,
            move |_, _| {
                glib::spawn_future_local(deactivate(Rc::clone(&app), kind));
            }
        ),
    );
    dialog.present(Some(&app.ui.window.window));
}

async fn deactivate(app: Rc<App>, kind: Kind) {
    if !begin(&app, Busy::Deactivating(kind)) {
        return;
    }
    notice_clear(&app);
    let credential = match read_credential(&app, kind).await {
        Ok(credential) => credential,
        Err(error) => {
            finish(&app);
            notice(
                &app,
                &tr_with(
                    "The keyring could not be read: {error}",
                    &[("error", &error.to_string())],
                ),
                true,
            );
            return;
        }
    };
    // Without a key in the keyring, Polar cannot be told; the status goes.
    if let Some(credential) = credential {
        let result = gio::spawn_blocking(move || client().deactivate(&credential))
            .await
            .unwrap_or_else(|_| Err(Error::Network("the request stopped".to_owned())));
        match result {
            Ok(()) | Err(Error::NotFound) => {}
            Err(error) => {
                eprintln!("typewhisper: license: deactivation: {error}");
                finish(&app);
                notice(&app, &polar_error(&error), true);
                return;
            }
        }
        delete_credential(&app, kind).await;
    }
    // With the keyring open, the activations that wait go along.
    retire(&app, Vec::new(), None).await;
    app.license.borrow_mut().licenses.forget(kind);
    *app.license.borrow_mut().hint(kind) = None;
    save(&app);
    finish(&app);
    notice(
        &app,
        &tr("The license was deactivated on this device."),
        false,
    );
}

/// Marks the start of a request; false while another one runs.
fn begin(app: &App, busy: Busy) -> bool {
    {
        let mut license = app.license.borrow_mut();
        if license.busy.is_some() {
            return false;
        }
        license.busy = Some(busy);
    }
    show(app);
    true
}

fn finish(app: &App) {
    app.license.borrow_mut().busy = None;
    show(app);
}

async fn read_credential(app: &App, kind: Kind) -> Result<Option<Credential>, String> {
    let store = secret_store(app).await.map_err(|e| e.to_string())?;
    let stored = store
        .load(SECRET_OWNER, kind.secret_entry())
        .await
        .map_err(|e| e.to_string())?;
    Ok(stored.as_deref().and_then(Credential::from_json))
}

async fn store_credential(app: &App, kind: Kind, credential: &Credential) -> Result<(), String> {
    let store = secret_store(app).await.map_err(|e| e.to_string())?;
    store
        .store(SECRET_OWNER, kind.secret_entry(), &credential.to_json())
        .await
        .map_err(|e| e.to_string())
}

/// Removes a key Polar no longer has. A failure leaves an entry no status
/// points to, which the next activation of its kind replaces.
async fn delete_credential(app: &App, kind: Kind) {
    let deleted = match secret_store(app).await {
        Ok(store) => store.delete(SECRET_OWNER, kind.secret_entry()).await,
        Err(error) => Err(error),
    };
    if let Err(error) = deleted {
        eprintln!("typewhisper: license: the key stays in the keyring: {error}");
    }
}

/// Whether a pass over the activations that wait in the keyring is due.
fn retirements_due(app: &App) -> bool {
    app.license
        .borrow()
        .licenses
        .retirements_due(SystemTime::now())
}

/// A pass over the activations that wait in the keyring and those in `add`,
/// which never ends `current`, the one in use. Those Polar does not end stay
/// in the keyring for the next pass, as the macOS app keeps them.
async fn retire(app: &App, add: Vec<Credential>, current: Option<&str>) -> Pass {
    let current = current.map(str::to_owned);
    let before = match read_retirements(app).await {
        Ok(retirements) => retirements,
        Err(error) => {
            // A list that cannot be read is not overwritten: what was to be
            // added gets one try, and the list waits a day.
            eprintln!("typewhisper: license: activations to end: {error}");
            let pass = give_back(add, current).await;
            if app.license.borrow().licenses.retirements_due.is_some() {
                schedule(app, |licenses, now| {
                    licenses.retirements_left(Left::Failed, now);
                });
            }
            return pass;
        }
    };
    let mut retirements = before.clone();
    for credential in add {
        retirements.add(credential);
    }
    let mut pass = Pass::default();
    if !retirements.is_empty() {
        let pending = retirements.clone();
        let stopped = Pass {
            left: Left::Failed,
            ..Pass::default()
        };
        (retirements, pass) = gio::spawn_blocking(move || {
            let pass = retirements.retire(&client(), current.as_deref());
            (retirements, pass)
        })
        .await
        .unwrap_or((pending, stopped));
        for error in &pass.errors {
            eprintln!("typewhisper: license: an activation was not ended: {error}");
        }
    }
    let left = pass.left;
    settle(app, &before, &retirements, |licenses, now| {
        licenses.retirements_left(left, now);
    })
    .await;
    pass
}

/// Adds activations that Polar just did not end to the list, for a later
/// pass rather than a second request now.
async fn keep(app: &App, left: Retirements) {
    if left.is_empty() {
        return;
    }
    let before = match read_retirements(app).await {
        Ok(retirements) => retirements,
        Err(error) => {
            eprintln!(
                "typewhisper: license: activations to end: {error}; {} stay in Polar",
                left.len()
            );
            return;
        }
    };
    let mut retirements = before.clone();
    for credential in left.into_credentials() {
        retirements.add(credential);
    }
    settle(app, &before, &retirements, Licenses::retirements_added).await;
}

/// Asks Polar once to end `credentials`, without the keyring, which could
/// not be read: those Polar does not end are not kept.
async fn give_back(credentials: Vec<Credential>, current: Option<String>) -> Pass {
    let mut once = Retirements::default();
    for credential in credentials {
        once.add(credential);
    }
    if once.is_empty() {
        return Pass::default();
    }
    let pass = gio::spawn_blocking(move || once.retire(&client(), current.as_deref()))
        .await
        .unwrap_or_default();
    for error in &pass.errors {
        eprintln!("typewhisper: license: an activation stays in Polar: {error}");
    }
    pass
}

/// Stores the list after it changed, and when the next pass is due, which
/// `next` sets.
async fn settle(
    app: &App,
    before: &Retirements,
    after: &Retirements,
    next: impl Fn(&mut Licenses, SystemTime),
) {
    let first = schedule_first(before, after);
    if first {
        schedule(app, &next);
    }
    if after != before
        && let Err(error) = store_retirements(app, after).await
    {
        eprintln!("typewhisper: license: the activations to end could not be saved: {error}");
        // The keyring keeps the list as it was.
        let left = if before.is_empty() {
            Left::Nothing
        } else {
            Left::Failed
        };
        schedule(app, |licenses, now| licenses.retirements_left(left, now));
        return;
    }
    if !first {
        schedule(app, next);
    }
}

/// Whether the time of the next pass is saved before the list: when the
/// list changes and still holds activations, since a list in the keyring
/// that the settings do not know of would wait until the user acts.
fn schedule_first(before: &Retirements, after: &Retirements) -> bool {
    after != before && !after.is_empty()
}

/// Sets when the next pass is due, and saves it if that changed.
fn schedule(app: &App, next: impl FnOnce(&mut Licenses, SystemTime)) {
    let changed = {
        let mut license = app.license.borrow_mut();
        let was = license.licenses.retirements_due;
        next(&mut license.licenses, SystemTime::now());
        was != license.licenses.retirements_due
    };
    if changed {
        save(app);
    }
}

async fn read_retirements(app: &App) -> Result<Retirements, String> {
    let store = secret_store(app).await.map_err(|e| e.to_string())?;
    let stored = store
        .load(SECRET_OWNER, tw_licensing::retirements::ENTRY)
        .await
        .map_err(|e| e.to_string())?;
    match stored {
        None => Ok(Retirements::default()),
        Some(text) => Retirements::from_json(&text).ok_or_else(|| "unreadable entry".to_owned()),
    }
}

/// Saves the list; an empty one removes its entry.
async fn store_retirements(app: &App, retirements: &Retirements) -> Result<(), String> {
    let store = secret_store(app).await.map_err(|e| e.to_string())?;
    let json = if retirements.is_empty() {
        String::new()
    } else {
        retirements.to_json()
    };
    store
        .store(SECRET_OWNER, tw_licensing::retirements::ENTRY, &json)
        .await
        .map_err(|e| e.to_string())
}

fn save(app: &App) {
    let values = app.license.borrow().licenses.to_settings();
    if let Err(error) = app.settings.borrow_mut().set_values(values) {
        app.toast(&tr_with(
            "The setting could not be saved: {error}",
            &[("error", &error.to_string())],
        ));
    }
}

fn notice(app: &App, text: &str, failed: bool) {
    app.ui.license.show_notice(Some((text, failed)));
    // Shown on another page too, such as after a check of its own.
    if !app.ui.window.showing(window::LICENSE) && failed {
        app.toast(text);
    }
}

fn notice_clear(app: &App) {
    app.ui.license.show_notice(None);
}

fn client() -> Client<Http> {
    #[cfg(debug_assertions)]
    if let Some(base) = std::env::var(API_VARIABLE)
        .ok()
        .filter(|url| !url.is_empty())
    {
        return Client::with_transport(&base, Http::new());
    }
    Client::new()
}

/// This device as Polar lists its activations.
fn device() -> Device {
    let host = glib::host_name();
    let user = glib::user_name();
    Device {
        label: Device::label(&host, &user.to_string_lossy()),
        app_version: env!("CARGO_PKG_VERSION").to_owned(),
        distribution: if crate::sandbox::in_flatpak() {
            "flatpak"
        } else {
            "native"
        }
        .to_owned(),
    }
}

/// The plans on the website, in German for German texts, as on macOS.
fn pricing_url() -> String {
    let german = i18n::message_languages()
        .split(':')
        .next()
        .is_some_and(|language| language.starts_with("de"));
    let language = if german { "de" } else { "en" };
    format!("https://www.typewhisper.com/{language}/pricing/")
}

fn open(app: &App, uri: &str) {
    gtk::UriLauncher::new(uri).launch(
        Some(&app.ui.window.window),
        gio::Cancellable::NONE,
        |result| {
            if let Err(error) = result {
                eprintln!("typewhisper: license: opening a link: {error}");
            }
        },
    );
}

const REVOKED: &str = n_(
    "Polar no longer grants this license. Renew it in Polar's customer portal or enter another key.",
);
const UNRECOGNIZED: &str = n_("This key is valid, but not for a TypeWhisper license.");
const OFFLINE_LAPSED: &str = n_(
    "TypeWhisper could not check this license with the licensing service for too long. Connect to the internet and select Refresh Status to use it again.",
);

fn polar_error(error: &Error) -> String {
    match error {
        Error::NotFound => {
            tr("Polar does not know this key. Check it against your purchase email.")
        }
        Error::NotPermitted => tr(
            "Polar cannot activate this key: it is revoked or expired, or it is active on as many devices as its plan allows. Deactivate it on another device first.",
        ),
        Error::Unsupported => tr(
            "This version of TypeWhisper can no longer reach the licensing service. Update TypeWhisper to activate or check licenses.",
        ),
        Error::Network(_) => tr(
            "The licensing service could not be reached. Check your internet connection and try again.",
        ),
        Error::Rejected | Error::Redirected(_) | Error::Status(_) | Error::BadAnswer(_) => {
            tr("The licensing service answered with an error. Try again later.")
        }
    }
}

fn activation_error(error: &ActivationError) -> String {
    match error {
        ActivationError::Polar(error) => polar_error(error),
        ActivationError::Unrecognized => tr(UNRECOGNIZED),
        ActivationError::NotGranted => tr(REVOKED),
    }
}

fn activated_text(entitlement: Entitlement) -> String {
    match entitlement {
        Entitlement::Commercial { tier, .. } => tr_with(
            "{license} activated on this device.",
            &[("license", &license_title(tier))],
        ),
        Entitlement::Supporter(tier) => tr_with(
            "Supporter {tier} activated. Thank you for supporting TypeWhisper!",
            &[("tier", &tier_name(tier))],
        ),
    }
}

fn tier_title(tier: CommercialTier) -> String {
    tr(match tier {
        CommercialTier::Individual => n_("Individual"),
        CommercialTier::Team => n_("Team"),
        CommercialTier::Enterprise => n_("Enterprise"),
    })
}

fn license_title(tier: CommercialTier) -> String {
    tr(match tier {
        CommercialTier::Individual => n_("Individual License"),
        CommercialTier::Team => n_("Team License"),
        CommercialTier::Enterprise => n_("Enterprise License"),
    })
}

fn tier_name(tier: SupporterTier) -> String {
    tr(match tier {
        SupporterTier::Bronze => n_("Bronze"),
        SupporterTier::Silver => n_("Silver"),
        SupporterTier::Gold => n_("Gold"),
    })
}

fn devices(count: u32) -> String {
    tr_with("Up to {count} devices", &[("count", &count.to_string())])
}

/// The day of a check, in the user's format.
fn checked_on(time: Option<SystemTime>) -> Option<String> {
    let seconds = time?.duration_since(SystemTime::UNIX_EPOCH).ok()?.as_secs();
    let day = glib::DateTime::from_unix_local(i64::try_from(seconds).ok()?)
        .ok()?
        .format("%x")
        .ok()?;
    Some(tr_with("Checked {date}", &[("date", &day)]))
}

fn summary(licenses: &Licenses) -> Summary {
    let record = licenses.commercial;
    match (record.status, record.entitlement) {
        (Status::Active, entitlement) => {
            let tier = licenses.commercial_tier();
            let mut text = match tier {
                Some(tier) => tr_with(
                    "Licensed for work on up to {count} devices, with non-GPL terms, invoices and support.",
                    &[("count", &tier.device_limit().to_string())],
                ),
                None => tr("Licensed for work, with non-GPL terms, invoices and support."),
            };
            if let Some(Entitlement::Commercial { lifetime: true, .. }) = entitlement {
                text.push('\n');
                text.push_str(&tr("A lifetime license: it does not expire."));
            }
            Summary {
                icon: "security-high-symbolic",
                tone: "success",
                title: tier.map_or_else(|| tr("Commercial License"), license_title),
                text,
            }
        }
        (Status::Expired, entitlement) => Summary {
            icon: "dialog-warning-symbolic",
            tone: "warning",
            title: tr("License Expired"),
            // A license that lapsed offline keeps its tier.
            text: tr(if entitlement.is_some() {
                OFFLINE_LAPSED
            } else {
                REVOKED
            }),
        },
        (Status::Unlicensed, _) => Summary {
            icon: "application-certificate-symbolic",
            tone: "dim-label",
            title: tr("Open source under GPLv3"),
            text: tr(
                "Dictation stays free and open source. Using TypeWhisper for work with non-GPL terms, invoices and support takes a commercial license, which also unlocks Premium.",
            ),
        },
    }
}

fn key_status(licenses: &Licenses, kind: Kind, device: &str) -> Option<KeyStatus> {
    let record = licenses.record(kind);
    if record.status == Status::Unlicensed {
        return None;
    }
    let active = record.status == Status::Active;
    let mut parts = vec![if active { tr("Active") } else { tr("Expired") }];
    let title = match (kind, record.entitlement) {
        (_, Some(Entitlement::Commercial { tier, lifetime })) => {
            parts.push(if lifetime {
                tr("Lifetime")
            } else {
                tr("Subscription")
            });
            parts.push(devices(tier.device_limit()));
            tier_title(tier)
        }
        (_, Some(Entitlement::Supporter(tier))) => {
            tr_with("Supporter {tier}", &[("tier", &tier_name(tier))])
        }
        (Kind::Commercial, None) => tr("Commercial License"),
        (Kind::Supporter, None) => tr("Supporter"),
    };
    parts.extend(checked_on(record.last_checked));
    let mut subtitle = parts.join(" · ");
    if kind == Kind::Supporter && active {
        subtitle.push('\n');
        subtitle.push_str(&tr(
            "Supporter status alone does not unlock Premium features.",
        ));
    }
    let (icon, tone) = if active {
        ("object-select-symbolic", "success")
    } else {
        ("dialog-warning-symbolic", "warning")
    };
    Some(KeyStatus {
        title,
        subtitle,
        icon,
        tone,
        device: tr_with(
            "Activated on this device as “{device}”.",
            &[("device", device)],
        ),
    })
}

/// Shows the licenses on License, Premium and Home.
pub(super) fn show(app: &App) {
    let license = app.license.borrow();
    let licenses = &license.licenses;
    let page = &app.ui.license;
    page.show_summary(&summary(licenses));
    let label = device().label;
    let busy = license.busy;
    for kind in Kind::ALL {
        let group = key_group(app, kind);
        group.show(key_status(licenses, kind, &label).as_ref());
        group.show_hint(license.hints[kind as usize].as_deref());
        group.set_busy(busy.is_some(), busy == Some(Busy::Checking(kind)));
    }
    page.set_activating(busy == Some(Busy::Activating), busy.is_some());

    app.ui.premium.show_access(if licenses.has_commercial() {
        Access::Commercial
    } else if licenses.supporter_tier().is_some() {
        Access::Supporter
    } else {
        Access::None
    });

    let settings = app.settings.borrow();
    app.ui.home.license_hint.set_visible(shows_license_hint(
        settings.value(USAGE_INTENT),
        settings.bool(WORK_USAGE_PROMPT_DISMISSED, false),
        licenses.has_commercial(),
    ));
}

/// Home's hint on commercial terms, as on macOS: for personal use without
/// an active commercial license, until it is dismissed.
fn shows_license_hint(usage_intent: Option<&Value>, dismissed: bool, licensed: bool) -> bool {
    let personal = usage_intent
        .and_then(Value::as_str)
        .is_none_or(|intent| intent == PERSONAL_USE);
    personal && !licensed && !dismissed
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn licenses(kind: Kind, status: Status, entitlement: Option<Entitlement>) -> Licenses {
        let mut licenses = Licenses::default();
        let record = match kind {
            Kind::Commercial => &mut licenses.commercial,
            Kind::Supporter => &mut licenses.supporter,
        };
        record.status = status;
        record.entitlement = entitlement;
        licenses
    }

    #[test]
    fn saves_the_next_pass_before_a_list_that_holds_activations() {
        let empty = Retirements::default();
        let mut one = Retirements::default();
        one.add(Credential {
            key: "TYPEWHISPER-A".to_owned(),
            activation_id: "a1".to_owned(),
        });
        // A list that grows or keeps activations: the time goes first.
        assert!(schedule_first(&empty, &one));
        // An emptied list goes first, so its time is not dropped too early.
        assert!(!schedule_first(&one, &empty));
        // Nothing to store.
        assert!(!schedule_first(&one, &one));
    }

    #[test]
    fn home_hints_at_commercial_terms_only_for_personal_use() {
        assert!(shows_license_hint(None, false, false));
        assert!(shows_license_hint(
            Some(&json!("personalOSS")),
            false,
            false
        ));
        assert!(!shows_license_hint(Some(&json!("workSolo")), false, false));
        assert!(!shows_license_hint(None, true, false));
        assert!(!shows_license_hint(None, false, true));
    }

    #[test]
    fn hides_a_kind_of_key_that_is_not_activated() {
        let licenses = Licenses::default();
        assert!(key_status(&licenses, Kind::Commercial, "fedora (ada)").is_none());
        assert!(key_status(&licenses, Kind::Supporter, "fedora (ada)").is_none());
    }

    #[test]
    fn describes_a_commercial_license_with_its_terms() {
        let lifetime = Entitlement::Commercial {
            tier: CommercialTier::Team,
            lifetime: true,
        };
        let licenses = licenses(Kind::Commercial, Status::Active, Some(lifetime));
        let status = key_status(&licenses, Kind::Commercial, "fedora (ada)").unwrap();
        assert_eq!(status.title, "Team");
        assert_eq!(status.subtitle, "Active · Lifetime · Up to 10 devices");
        assert_eq!(status.tone, "success");
        assert_eq!(status.device, "Activated on this device as “fedora (ada)”.");
        let summary = summary(&licenses);
        assert_eq!(summary.title, "Team License");
        assert!(
            summary
                .text
                .ends_with("A lifetime license: it does not expire.")
        );
    }

    #[test]
    fn says_that_a_supporter_key_unlocks_nothing() {
        let gold = Some(Entitlement::Supporter(SupporterTier::Gold));
        let licenses = licenses(Kind::Supporter, Status::Active, gold);
        let status = key_status(&licenses, Kind::Supporter, "fedora (ada)").unwrap();
        assert_eq!(status.title, "Supporter Gold");
        assert!(
            status
                .subtitle
                .ends_with("does not unlock Premium features.")
        );
        assert_eq!(summary(&licenses).title, "Open source under GPLv3");
    }

    #[test]
    fn tells_a_lapsed_license_from_a_revoked_one() {
        let individual = Some(Entitlement::Commercial {
            tier: CommercialTier::Individual,
            lifetime: false,
        });
        let lapsed = licenses(Kind::Commercial, Status::Expired, individual);
        assert_eq!(summary(&lapsed).text, OFFLINE_LAPSED);
        let status = key_status(&lapsed, Kind::Commercial, "fedora (ada)").unwrap();
        assert_eq!(status.subtitle, "Expired · Subscription · Up to 3 devices");
        assert_eq!(status.tone, "warning");
        let revoked = licenses(Kind::Commercial, Status::Expired, None);
        assert_eq!(summary(&revoked).text, REVOKED);
    }
}
