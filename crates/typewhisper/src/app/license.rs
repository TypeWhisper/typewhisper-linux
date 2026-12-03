//! License, Premium's access and Home's hint on commercial licenses.
//!
//! The key and its activation live in the keyring, the status in
//! `settings.json`, see `tw_licensing`. The app opens the keyring only when
//! a check is due or the user acts, so a locked keyring never asks at a
//! start without need, and a keyring that cannot be read keeps the status
//! as it was. Requests to Polar run on a worker thread. An activation that a
//! new key replaced, or that a failed activation left, stays in the keyring
//! until Polar has ended it. A pass asks Polar to end up to three of them
//! whenever the user acts, and on its own when a timer finds one due: a day
//! after Polar did not end one, an hour after a pass had no room for all.
//! One flow asks Polar at most once for each.

use std::rc::Rc;
use std::time::{Duration, SystemTime};

use adw::prelude::*;
use gtk::{gio, glib};
use serde_json::Value;
use tw_licensing::polar::Http;
use tw_licensing::{
    Activated, ActivationError, Asked, Checked, Client, CommercialTier, Credential, Device,
    Entitlement, Error, Kind, Left, Licenses, Outcome, Pass, Retirements, Status, SupporterTier,
    Validation, masked_key,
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
/// Passes over the activations to end have a timer of their own.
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
    /// Runs the next pass over the activations to end once it is due.
    retire_timer: Option<glib::SourceId>,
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
    // A pass that is due now is `check_due`'s; a later one gets its timer.
    if !retirements_due(app) {
        arm(app);
    }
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
        retire(&app, Vec::new(), None, &mut Asked::new()).await;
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
        retire(&app, Vec::new(), Some(current.as_str()), &mut Asked::new()).await;
    }
    finish(&app);
    if let Checked::Failed { error, .. } = &checked {
        eprintln!("typewhisper: license: check: {error}");
    }
    // A check of its own says only what changed.
    let quiet = !manual
        && matches!(
            checked,
            Checked::Confirmed | Checked::Failed { lapsed: false, .. }
        );
    if !quiet {
        let (text, failed) = check_notice(&checked);
        notice(&app, &text, failed);
    }
    true
}

/// What a check found, for the notice.
fn check_notice(checked: &Checked) -> (String, bool) {
    match checked {
        Checked::Confirmed => (tr("The license is active."), false),
        Checked::Revoked => (tr(REVOKED), true),
        Checked::Unrecognized => (tr(UNRECOGNIZED), true),
        Checked::Forget => (
            tr(
                "Polar no longer knows this activation, so the license was removed from this device.",
            ),
            true,
        ),
        Checked::Failed { lapsed: true, .. } => (tr(OFFLINE_LAPSED), true),
        Checked::Failed { error, .. } => (polar_error(error), true),
    }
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
            let (text, failed) = enter(&app, key).await;
            finish(&app);
            notice(&app, &text, failed);
        }
    ));
}

/// Enters `key`: reads what the keyring holds, lets
/// `tw_licensing::enter_key` ask Polar on a worker thread, and saves what
/// came of it. The notice to show.
async fn enter(app: &Rc<App>, key: String) -> (String, bool) {
    // The keys this device holds, so that one entered again does not take
    // another device, as on macOS. A keyring that cannot be read stops here,
    // before Polar is asked, so it asks to unlock only once.
    let mut stored = Vec::new();
    for kind in Kind::ALL {
        match read_credential(app, kind).await {
            Ok(credential) => stored.extend(credential.map(|c| (kind, c))),
            Err(error) => {
                eprintln!("typewhisper: license: keyring: {error}");
                return (
                    tr_with(
                        "The keyring could not be read: {error}",
                        &[("error", &error)],
                    ),
                    true,
                );
            }
        }
    }
    // The activations that wait to be ended, as one of them may hold the
    // key's last device. One that cannot be read is left as it is.
    let before = read_retirements(app)
        .await
        .inspect_err(|error| eprintln!("typewhisper: license: activations to end: {error}"))
        .ok();
    let device = device();
    let holds = stored.clone();
    let waiting = before.clone();
    let worked = gio::spawn_blocking(move || {
        let mut waiting = waiting;
        let entered = tw_licensing::enter_key(&client(), &key, &device, &holds, waiting.as_mut());
        (entered, waiting)
    })
    .await;
    let Ok((mut entered, waiting)) = worked else {
        return (
            polar_error(&Error::Network("the request stopped".to_owned())),
            true,
        );
    };
    if let (Some(pass), Some(before), Some(after)) = (&entered.pass, &before, &waiting) {
        for error in &pass.errors {
            eprintln!("typewhisper: license: an activation was not ended: {error}");
        }
        let left = pass.left;
        settle(app, before, after, |licenses, now| {
            licenses.retirements_left(left, now);
        })
        .await;
    }
    if let Some(kind) = entered.gone {
        // Polar no longer knows the activation of the key entered again.
        stored.retain(|(stored, _)| *stored != kind);
        {
            let mut license = app.license.borrow_mut();
            license.licenses.forget(kind);
            *license.hint(kind) = None;
        }
        save(app);
    }
    match entered.outcome {
        Outcome::Checked {
            kind,
            credential,
            result,
        } => recheck(app, kind, credential, result, &mut entered.asked).await,
        Outcome::Activated(Err(error)) => {
            eprintln!("typewhisper: license: activation: {error}");
            if let Some(kind) = entered.gone {
                delete_credential(app, kind).await;
            }
            keep(app, entered.left.into_credentials()).await;
            (activation_error(&error), true)
        }
        Outcome::Activated(Ok(activated)) => {
            // Only a failed try leaves an activation behind.
            debug_assert!(entered.left.is_empty());
            // A stale key of the other kind; one of the same kind is
            // overwritten.
            let stale = entered
                .gone
                .filter(|&gone| gone != activated.entitlement.kind());
            if let Some(kind) = stale {
                delete_credential(app, kind).await;
            }
            save_activation(app, activated, stored, &mut entered.asked).await
        }
    }
}

/// Applies the check of a key this device holds, entered again.
async fn recheck(
    app: &Rc<App>,
    kind: Kind,
    credential: Credential,
    result: Result<Validation, Error>,
    asked: &mut Asked,
) -> (String, bool) {
    let checked = app
        .license
        .borrow_mut()
        .licenses
        .apply_check(kind, result, SystemTime::now());
    if checked == Checked::Forget {
        delete_credential(app, kind).await;
    }
    *app.license.borrow_mut().hint(kind) =
        (checked != Checked::Forget).then(|| masked_key(&credential.key));
    save(app);
    if let Checked::Failed { error, .. } = &checked {
        eprintln!("typewhisper: license: check: {error}");
    }
    let entitlement = app.license.borrow().licenses.record(kind).entitlement;
    match (checked, entitlement) {
        (Checked::Confirmed, Some(entitlement)) => {
            app.ui.license.clear_key();
            // With the keyring open, the activations that wait go along.
            retire(app, Vec::new(), Some(&credential.activation_id), asked).await;
            (activated_text(entitlement), false)
        }
        (checked, _) => check_notice(&checked),
    }
}

/// Stores a new activation in the keyring. The one of the same kind that it
/// replaces goes into the list first, so that it is never stored nowhere,
/// as on macOS, and leaves it again if the new one could not be stored.
async fn save_activation(
    app: &Rc<App>,
    activated: Activated,
    stored: Vec<(Kind, Credential)>,
    asked: &mut Asked,
) -> (String, bool) {
    let kind = activated.entitlement.kind();
    let current = activated.credential.activation_id.clone();
    let replaced: Vec<Credential> = stored
        .into_iter()
        .filter(|(stored, c)| *stored == kind && c.activation_id != current)
        .map(|(_, c)| c)
        .collect();
    let kept = keep(app, replaced.clone()).await;
    if let Err(error) = store_credential(app, kind, &activated.credential).await {
        // The replaced activation stays in use. Without the key in the
        // keyring, the new one could never be checked or ended here; Polar
        // gets it back.
        if let Some(added) = &kept {
            withdraw(app, added).await;
        }
        give_back(vec![activated.credential], Vec::new()).await;
        return (
            tr_with(
                "The license could not be saved in the keyring: {error}",
                &[("error", &error)],
            ),
            true,
        );
    }
    {
        let mut license = app.license.borrow_mut();
        license
            .licenses
            .activate(activated.entitlement, SystemTime::now());
        *license.hint(kind) = Some(masked_key(&activated.credential.key));
    }
    save(app);
    app.ui.license.clear_key();
    // With the keyring open, the activations that wait go along, and the
    // replaced one with them if the list could not take it.
    let add = if kept.is_some() { Vec::new() } else { replaced };
    retire(app, add, Some(current.as_str()), asked).await;
    (activated_text(activated.entitlement), false)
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
    retire(&app, Vec::new(), None, &mut Asked::new()).await;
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

/// A pass over the activations that wait in the keyring and those in `add`.
/// It never ends `current` or a key this device holds, which only leave the
/// list, and does not ask again for those in `asked`, which the flow asked
/// already. Those Polar does not end stay in the keyring for the next pass,
/// as the macOS app keeps them.
async fn retire(
    app: &Rc<App>,
    add: Vec<Credential>,
    current: Option<&str>,
    asked: &mut Asked,
) -> Pass {
    let mut in_use: Vec<String> = current.map(str::to_owned).into_iter().collect();
    let before = match read_retirements(app).await {
        Ok(retirements) => retirements,
        Err(error) => {
            // A list that cannot be read is not overwritten: what was to be
            // added gets one try, and the list waits a day.
            eprintln!("typewhisper: license: activations to end: {error}");
            let pass = give_back(add, in_use).await;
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
        // The keys this device holds, also one that a failed save left in
        // the list, as on macOS.
        for kind in Kind::ALL {
            if let Ok(Some(credential)) = read_credential(app, kind).await {
                in_use.push(credential.activation_id);
            }
        }
        let pending = retirements.clone();
        let flow = std::mem::take(asked);
        let flow_before = flow.clone();
        let worked = gio::spawn_blocking(move || {
            let mut flow = flow;
            let in_use: Vec<&str> = in_use.iter().map(String::as_str).collect();
            let pass = retirements.retire(&client(), &in_use, &mut flow);
            (retirements, pass, flow)
        })
        .await;
        match worked {
            Ok((after, done, flow)) => {
                retirements = after;
                pass = done;
                *asked = flow;
            }
            Err(_) => {
                retirements = pending;
                pass.left = Left::Failed;
                *asked = flow_before;
            }
        }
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

/// Adds activations to the list for a later pass rather than a request now:
/// those a failed try did not give back, or the one a new key replaces. The
/// IDs it added, or `None` when the list could not be read or saved.
async fn keep(app: &Rc<App>, credentials: Vec<Credential>) -> Option<Vec<String>> {
    if credentials.is_empty() {
        return Some(Vec::new());
    }
    let before = match read_retirements(app).await {
        Ok(retirements) => retirements,
        Err(error) => {
            eprintln!(
                "typewhisper: license: activations to end: {error}; {} not kept",
                credentials.len()
            );
            return None;
        }
    };
    let mut retirements = before.clone();
    let mut added = Vec::new();
    for credential in credentials {
        if !retirements.contains(&credential.activation_id) {
            added.push(credential.activation_id.clone());
        }
        retirements.add(credential);
    }
    settle(app, &before, &retirements, Licenses::retirements_added)
        .await
        .then_some(added)
}

/// Takes activations that [`keep`] added out of the list again, as their key
/// stays in use. Should that fail, the next pass drops them, since this
/// device still holds them.
async fn withdraw(app: &Rc<App>, activation_ids: &[String]) {
    if activation_ids.is_empty() {
        return;
    }
    let before = match read_retirements(app).await {
        Ok(retirements) => retirements,
        Err(error) => {
            eprintln!("typewhisper: license: activations to end: {error}");
            return;
        }
    };
    let mut retirements = before.clone();
    for id in activation_ids {
        retirements.remove(id);
    }
    let emptied = retirements.is_empty();
    settle(app, &before, &retirements, |licenses, now| {
        if emptied {
            licenses.retirements_left(Left::Nothing, now);
        }
    })
    .await;
}

/// Asks Polar once to end `credentials`, except those `in_use`, without the
/// keyring: those Polar does not end are not kept.
async fn give_back(credentials: Vec<Credential>, in_use: Vec<String>) -> Pass {
    let mut once = Retirements::default();
    for credential in credentials {
        once.add(credential);
    }
    if once.is_empty() {
        return Pass::default();
    }
    let pass = gio::spawn_blocking(move || {
        let in_use: Vec<&str> = in_use.iter().map(String::as_str).collect();
        once.retire(&client(), &in_use, &mut Asked::new())
    })
    .await
    .unwrap_or_default();
    for error in &pass.errors {
        eprintln!("typewhisper: license: an activation stays in Polar: {error}");
    }
    pass
}

/// Where a pass's outcome is saved: when the next pass is due in the
/// settings, the list in the keyring. Tests replace both.
trait Ledger {
    /// Sets when the next pass is due.
    fn schedule(&self, next: impl FnOnce(&mut Licenses, SystemTime));
    /// Saves the list.
    async fn store(&self, retirements: &Retirements) -> Result<(), String>;
}

impl Ledger for Rc<App> {
    fn schedule(&self, next: impl FnOnce(&mut Licenses, SystemTime)) {
        schedule(self, next);
    }

    async fn store(&self, retirements: &Retirements) -> Result<(), String> {
        store_retirements(self, retirements).await
    }
}

/// Stores the list after it changed, and when the next pass is due, which
/// `next` sets. True when the keyring holds `after`.
///
/// A list in the keyring that the settings do not know of would wait until
/// the user acts, so the time goes first while the list still holds
/// activations. An emptied list goes first, so that its time is not dropped
/// too early.
async fn settle(
    ledger: &impl Ledger,
    before: &Retirements,
    after: &Retirements,
    next: impl Fn(&mut Licenses, SystemTime),
) -> bool {
    let changed = after != before;
    let first = changed && !after.is_empty();
    if first {
        ledger.schedule(&next);
    }
    if changed && let Err(error) = ledger.store(after).await {
        eprintln!("typewhisper: license: the activations to end could not be saved: {error}");
        // The keyring keeps the list as it was.
        let left = if before.is_empty() {
            Left::Nothing
        } else {
            Left::Failed
        };
        ledger.schedule(|licenses, now| licenses.retirements_left(left, now));
        return false;
    }
    if !first {
        ledger.schedule(next);
    }
    true
}

/// Sets when the next pass is due, and saves it and sets its timer if that
/// changed.
fn schedule(app: &Rc<App>, next: impl FnOnce(&mut Licenses, SystemTime)) {
    let changed = {
        let mut license = app.license.borrow_mut();
        let was = license.licenses.retirements_due;
        next(&mut license.licenses, SystemTime::now());
        was != license.licenses.retirements_due
    };
    if changed {
        save(app);
        arm(app);
    }
}

/// Sets the timer for the next pass over the activations to end, so that it
/// comes when it is due rather than at the next look every few hours.
fn arm(app: &Rc<App>) {
    let wait = app
        .license
        .borrow()
        .licenses
        .retirements_wait(SystemTime::now());
    if let Some(timer) = app.license.borrow_mut().retire_timer.take() {
        timer.remove();
    }
    let Some(wait) = wait else {
        return;
    };
    // Whole seconds, rounded up, so that it never comes early.
    let seconds = u32::try_from(wait.as_secs())
        .unwrap_or(u32::MAX)
        .saturating_add(1);
    let timer = glib::timeout_add_seconds_local_once(
        seconds,
        glib::clone!(
            #[weak]
            app,
            move || {
                app.license.borrow_mut().retire_timer = None;
                glib::spawn_future_local(retire_due(app));
            }
        ),
    );
    app.license.borrow_mut().retire_timer = Some(timer);
}

/// The timer's pass. While another request runs, that one makes it, or the
/// next look.
async fn retire_due(app: Rc<App>) {
    if !retirements_due(&app) {
        // The clock changed: the timer waits for the time again.
        arm(&app);
        return;
    }
    if begin(&app, Busy::Retiring) {
        retire(&app, Vec::new(), None, &mut Asked::new()).await;
        finish(&app);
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
    use std::cell::RefCell;
    use std::task::{Context, Poll, Waker};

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

    /// Records in order what `settle` saves.
    #[derive(Default)]
    struct Saved {
        licenses: RefCell<Licenses>,
        steps: RefCell<Vec<String>>,
        fails: bool,
    }

    impl Ledger for Saved {
        fn schedule(&self, next: impl FnOnce(&mut Licenses, SystemTime)) {
            let mut licenses = self.licenses.borrow_mut();
            next(&mut licenses, SystemTime::UNIX_EPOCH);
            let due = if licenses.retirements_due.is_some() {
                "due"
            } else {
                "none"
            };
            self.steps.borrow_mut().push(format!("schedule {due}"));
        }

        async fn store(&self, retirements: &Retirements) -> Result<(), String> {
            self.steps
                .borrow_mut()
                .push(format!("store {}", retirements.len()));
            if self.fails {
                Err("locked".to_owned())
            } else {
                Ok(())
            }
        }
    }

    fn list(ids: &[&str]) -> Retirements {
        let mut list = Retirements::default();
        for id in ids {
            list.add(Credential {
                key: "TYPEWHISPER-A".to_owned(),
                activation_id: (*id).to_owned(),
            });
        }
        list
    }

    /// Runs `settle` after a pass that left `left`; `Saved` never waits.
    fn settled(saved: &Saved, before: &Retirements, after: &Retirements, left: Left) -> bool {
        let mut settling = std::pin::pin!(settle(saved, before, after, |licenses, now| {
            licenses.retirements_left(left, now);
        }));
        match settling
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
        {
            Poll::Ready(stored) => stored,
            Poll::Pending => panic!("settle waited"),
        }
    }

    fn steps(saved: &Saved) -> Vec<String> {
        saved.steps.borrow().clone()
    }

    #[test]
    fn saves_the_next_pass_before_a_list_that_holds_activations() {
        // A list that grows: the time goes first.
        let saved = Saved::default();
        assert!(settled(&saved, &list(&[]), &list(&["a1"]), Left::Untried));
        assert_eq!(steps(&saved), ["schedule due", "store 1"]);
        // A list that keeps activations too.
        let saved = Saved::default();
        assert!(settled(
            &saved,
            &list(&["a1", "a2"]),
            &list(&["a2"]),
            Left::Failed
        ));
        assert_eq!(steps(&saved), ["schedule due", "store 1"]);
    }

    #[test]
    fn saves_an_emptied_list_before_its_time_goes() {
        let saved = Saved::default();
        assert!(settled(&saved, &list(&["a1"]), &list(&[]), Left::Nothing));
        assert_eq!(steps(&saved), ["store 0", "schedule none"]);
    }

    #[test]
    fn saves_only_the_time_when_the_list_did_not_change() {
        let saved = Saved::default();
        assert!(settled(
            &saved,
            &list(&["a1"]),
            &list(&["a1"]),
            Left::Failed
        ));
        assert_eq!(steps(&saved), ["schedule due"]);
    }

    #[test]
    fn times_the_list_the_keyring_kept_when_saving_failed() {
        // Nothing was in the keyring: no pass is due.
        let saved = Saved {
            fails: true,
            ..Saved::default()
        };
        assert!(!settled(&saved, &list(&[]), &list(&["a1"]), Left::Untried));
        assert_eq!(steps(&saved), ["schedule due", "store 1", "schedule none"]);
        // The list in the keyring waits a day.
        let saved = Saved {
            fails: true,
            ..Saved::default()
        };
        assert!(!settled(&saved, &list(&["a1"]), &list(&[]), Left::Nothing));
        assert_eq!(steps(&saved), ["store 0", "schedule due"]);
        assert_eq!(
            saved.licenses.borrow().retirements_due,
            Some(SystemTime::UNIX_EPOCH + tw_licensing::licenses::RETIREMENT_RETRY)
        );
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
