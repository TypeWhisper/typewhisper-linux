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
//! One flow asks Polar at most once for each. An activation to end that the
//! keyring cannot take waits in memory for the next pass, and the user is
//! told, as it is lost when the app quits.
//!
//! "Delete All Data" ends this device's activations first, as on macOS, see
//! [`release_for_erase`].

use std::collections::HashSet;
use std::rc::Rc;
use std::time::{Duration, SystemTime};

use adw::prelude::*;
use gtk::{gio, glib};
use serde_json::Value;
use tw_licensing::polar::Http;
use tw_licensing::{
    Activated, ActivationError, Asked, Checked, Client, CommercialTier, Credential, Device,
    Entitlement, Error, Kind, Left, Licenses, Outcome, Pass, Retirements, Status, SupporterTier,
    Transport, Validation, masked_key,
};
use tw_platform::i18n::{self, n_, tr, tr_with};
use tw_platform::secrets::LICENSE_OWNER;

use super::{App, secret_store};
use crate::managed;
use crate::pages::license::{KeyStatus, Summary};
use crate::pages::premium::Access;
use crate::setup_wizard::UsageIntent;
use crate::window;

/// Polar's customer portal: subscriptions, invoices and keys.
const CUSTOMER_PORTAL: &str = "https://polar.sh/typewhisper/portal";
/// The macOS keys of Home's hint: whether it was dismissed, and what the
/// user said they use TypeWhisper for, which the setup wizard asks on
/// Welcome; a missing answer counts as personal use, as on macOS. macOS
/// also writes its older `userType` and that it asked, `welcomeSheetShown`.
const WORK_USAGE_PROMPT_DISMISSED: &str = "workUsagePromptDismissed";
const USAGE_INTENT: &str = "usageIntent";
const USER_TYPE: &str = "userType";
const WELCOME_SHEET_SHOWN: &str = "welcomeSheetShown";
const PERSONAL_USE: &str = "personalOSS";
/// The app runs for weeks; this often it looks whether a check is due.
/// Passes over the activations to end have a timer of their own.
const CHECK_EVERY: Duration = Duration::from_secs(6 * 60 * 60);
/// The longest a pass's timer waits before it looks at the clock again.
const RETIRE_TIMER_LONGEST: Duration = Duration::from_secs(30 * 60);
/// When the timer finds another request running, it comes again after this
/// many seconds.
const RETIRE_WHILE_BUSY: u32 = 60;
/// How long "Delete All Data" waits for Polar to end this device's
/// activations, all requests together, so that a slow or unreachable Polar
/// does not hold the user up for long.
const ERASE_TIMEOUT: Duration = Duration::from_secs(10);
/// How often "Delete All Data" looks whether a request of License ended.
const ERASE_WAIT_STEP: Duration = Duration::from_millis(100);
/// When a check of its own could not read the keyring, a pass that is due
/// waits this many seconds, so that a cancelled unlock dialog does not come
/// right back.
const RETIRE_AFTER_KEYRING: u32 = 60 * 60;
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
    /// How often a flow set each hint, so that a read for License that
    /// started before does not put back the hint of a replaced key.
    hint_writes: [u64; 2],
    /// Opening License read the keyring for the hints.
    hints_read: bool,
    /// Runs the next pass over the activations to end once it is due.
    retire_timer: Option<glib::SourceId>,
    /// The user asked to activate a key while a pass of its own ran; the
    /// activation starts once the pass is done.
    activation_waits: bool,
    /// The user confirmed a deactivation while a request of the app's own
    /// ran; it starts once that request is done.
    deactivation_waits: Option<Kind>,
    /// Activations to end that the keyring could not take. The next pass
    /// tries again; they are lost when the app quits.
    held: Retirements,
    /// `held` gained activations since the user was last told.
    held_untold: bool,
    /// The held activations the user was told of, so that one a pass puts
    /// back is not told again.
    held_told: HashSet<String>,
    /// A save failed, so the settings may lack when the next pass is due.
    due_unsaved: bool,
    /// "Delete All Data" runs: no request starts any more, and none that
    /// waited follows, as on macOS.
    erasing: bool,
}

/// What follows a request that ended.
#[derive(Debug, PartialEq, Eq)]
enum Next {
    Nothing,
    Activate,
    Deactivate(Kind),
}

impl License {
    pub(super) fn load(settings: &tw_platform::settings::Settings) -> Self {
        Self {
            licenses: Licenses::from_settings(|key| settings.value(key)),
            ..Self::default()
        }
    }

    /// Sets the hint of a key that a flow read, stored or removed.
    fn set_hint(&mut self, kind: Kind, hint: Option<String>) {
        self.hints[kind as usize] = hint;
        self.hint_writes[kind as usize] += 1;
    }

    /// Marks the start of a read for License's hint.
    fn hint_mark(&self, kind: Kind) -> u64 {
        self.hint_writes[kind as usize]
    }

    /// Shows the hint that a read begun at `mark` found, unless a flow set
    /// one since, which the read may predate. True when it was taken.
    fn read_hint(&mut self, kind: Kind, mark: u64, hint: Option<String>) -> bool {
        if self.hint_mark(kind) != mark {
            return false;
        }
        self.hints[kind as usize] = hint;
        true
    }

    /// Ends the request that ran. What waited for it follows: a confirmed
    /// deactivation first, then an activation.
    fn end_request(&mut self) -> Next {
        self.busy = None;
        if self.erasing {
            return Next::Nothing;
        }
        if let Some(kind) = self.deactivation_waits.take() {
            Next::Deactivate(kind)
        } else if std::mem::take(&mut self.activation_waits) {
            Next::Activate
        } else {
            Next::Nothing
        }
    }

    /// Whether a notice should tell of activations held in memory, once.
    /// A request that followed the one that ended clears the notice, so they
    /// wait for the notice of that one.
    fn take_untold(&mut self) -> bool {
        self.busy.is_none() && std::mem::take(&mut self.held_untold)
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
                let mark = app.license.borrow().hint_mark(kind);
                match read_credential(&app, kind).await {
                    Ok(credential) => {
                        // A key that a flow stored meanwhile keeps its hint.
                        app.license.borrow_mut().read_hint(
                            kind,
                            mark,
                            credential.map(|c| masked_key(&c.key)),
                        );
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

/// Checks each key whose check is due, one after the other, and then makes
/// a pass over the activations to end if one is due.
async fn check_due(app: Rc<App>) {
    for kind in Kind::ALL {
        let due = app
            .license
            .borrow()
            .licenses
            .check_due(kind, SystemTime::now());
        // A keyring that could not be read is not asked again this round; a
        // pass that is due gets its timer, which waits a while.
        if due && !check(Rc::clone(&app), kind, false).await {
            if retirements_due(&app) {
                set_retire_timer(&app, RETIRE_AFTER_KEYRING);
            }
            return;
        }
    }
    // Activations to end keep their own time, also once no key is left.
    if retirements_due(&app) {
        if begin(&app, Busy::Retiring) {
            retire(&app, None, &mut Asked::new()).await;
            finish(&app);
            tell_held(&app);
        } else {
            set_retire_timer(&app, RETIRE_WHILE_BUSY);
        }
    }
}

/// Validates the stored key of `kind`. `manual` for Refresh Status, which
/// says how it went; a check of its own says only what changed. False when
/// the keyring could not be read; then every key whose offline allowance
/// ran out expires, as the round stops.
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
            {
                let mut license = app.license.borrow_mut();
                license.licenses.forget(kind);
                license.set_hint(kind, None);
            }
            save(&app);
            finish(&app);
            return true;
        }
        Err(error) => {
            eprintln!("typewhisper: license: keyring: {error}");
            // Without the keyring no key is checked this round, but the
            // offline allowance of each runs out all the same; the keys stay.
            let lapsed = lapse_all(&mut app.license.borrow_mut().licenses, SystemTime::now());
            if lapsed {
                save(&app);
            }
            finish(&app);
            if manual {
                notice(
                    &app,
                    &tr_with(
                        "The keyring could not be read: {error}",
                        &[("error", &error.to_string())],
                    ),
                    true,
                );
            } else if lapsed {
                notice(&app, &tr(OFFLINE_LAPSED), true);
            }
            return false;
        }
    };
    app.license
        .borrow_mut()
        .set_hint(kind, Some(masked_key(&credential.key)));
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
        app.license.borrow_mut().set_hint(kind, None);
    }
    save(&app);
    // Refresh Status, with the keyring open, also makes a pass over the
    // activations that wait to be ended; a check of its own only once one
    // is due.
    if manual || retirements_due(&app) {
        retire(&app, Some(current.as_str()), &mut Asked::new()).await;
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
    if quiet {
        tell_held(&app);
    } else {
        let (text, failed) = check_notice(&checked);
        notice(&app, &text, failed);
    }
    true
}

/// Expires every key whose offline allowance ran out, as when the keyring
/// could not be read. True when one lapsed now.
fn lapse_all(licenses: &mut Licenses, now: SystemTime) -> bool {
    Kind::ALL
        .map(|kind| licenses.lapse(kind, now))
        .contains(&true)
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
    if key.is_empty() {
        return;
    }
    if app.license.borrow().busy == Some(Busy::Retiring) {
        // A pass the user did not start: the activation follows it.
        app.license.borrow_mut().activation_waits = true;
        show(app);
        return;
    }
    if !begin(app, Busy::Activating) {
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
    // key's last device, with those held in memory. A list that cannot be
    // read is left as it is.
    let before = read_retirements(app)
        .await
        .inspect_err(|error| eprintln!("typewhisper: license: activations to end: {error}"))
        .ok();
    let held = app.take_held();
    let waiting = before.clone().map(|mut waiting| {
        waiting.merge(held.clone());
        waiting
    });
    let device = device();
    let holds = stored.clone();
    let worked = gio::spawn_blocking(move || {
        let mut waiting = waiting;
        let entered = tw_licensing::enter_key(&client(), &key, &device, &holds, waiting.as_mut());
        (entered, waiting)
    })
    .await;
    let Ok((mut entered, waiting)) = worked else {
        app.hold(held);
        return (
            polar_error(&Error::Network("the request stopped".to_owned())),
            true,
        );
    };
    match (&entered.pass, &before, &waiting) {
        (Some(pass), Some(before), Some(after)) => {
            for error in &pass.errors {
                eprintln!("typewhisper: license: an activation was not ended: {error}");
            }
            let left = pass.left;
            let settled = settle(app, before, after, |licenses, now| {
                licenses.retirements_left(left, now);
            })
            .await;
            // Should the list not be saved, the keyring keeps it as it was,
            // and those Polar ended leave it next time; those from memory
            // that Polar did not end go back there.
            if settled.is_err() {
                let mut unsaved = after.clone();
                unsaved.retain(|c| !before.contains(&c.activation_id));
                app.hold(unsaved);
            }
        }
        _ => app.hold(held),
    }
    if let Some(kind) = entered.gone {
        // Polar no longer knows the activation of the key entered again.
        stored.retain(|(stored, _)| *stored != kind);
        {
            let mut license = app.license.borrow_mut();
            license.licenses.forget(kind);
            license.set_hint(kind, None);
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
            keep_or_hold(app, entered.left).await;
            (activation_error(&error), true)
        }
        Outcome::Activated(Ok(activated)) => {
            // A first try that failed may have left one behind before the
            // second worked. Held in memory, it goes along with the pass
            // after the activation, which does not ask Polar again.
            keep_or_hold(app, entered.left).await;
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
    app.license.borrow_mut().set_hint(
        kind,
        (checked != Checked::Forget).then(|| masked_key(&credential.key)),
    );
    save(app);
    if let Checked::Failed { error, .. } = &checked {
        eprintln!("typewhisper: license: check: {error}");
    }
    let entitlement = app.license.borrow().licenses.record(kind).entitlement;
    match (checked, entitlement) {
        (Checked::Confirmed, Some(entitlement)) => {
            app.ui.license.clear_key();
            // With the keyring open, the activations that wait go along.
            retire(app, Some(&credential.activation_id), asked).await;
            (activated_text(entitlement), false)
        }
        (checked, _) => check_notice(&checked),
    }
}

/// Stores a new activation in the keyring, see [`store_activation`], and
/// what it gives in the settings. With the keyring open, a pass over the
/// activations that wait to be ended follows.
async fn save_activation(
    app: &Rc<App>,
    activated: Activated,
    stored: Vec<(Kind, Credential)>,
    asked: &mut Asked,
) -> (String, bool) {
    let kind = activated.entitlement.kind();
    let current = activated.credential.activation_id.clone();
    let mut replaced = Retirements::default();
    for (stored, credential) in stored {
        if stored == kind && credential.activation_id != current {
            replaced.add(credential);
        }
    }
    if let Err(error) = store_activation(app, kind, &activated.credential, replaced, asked).await {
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
        license.set_hint(kind, Some(masked_key(&activated.credential.key)));
    }
    save(app);
    app.ui.license.clear_key();
    retire(app, Some(current.as_str()), asked).await;
    (activated_text(activated.entitlement), false)
}

/// Stores the new activation of `kind` in place of the key it replaces. The
/// replaced activations go into the list first, so that one Polar did not
/// end is never stored nowhere. When the list cannot take them, they wait in
/// memory once the new key is stored, where macOS keeps the old key, so that
/// a list that cannot be read or saved does not stop every new key of the
/// kind. A new activation that is not stored goes back to Polar, see
/// [`release`]. The keyring's error, if it was not stored.
async fn store_activation(
    ledger: &impl Ledger,
    kind: Kind,
    new: &Credential,
    replaced: Retirements,
    asked: &mut Asked,
) -> Result<(), String> {
    let kept = keep(ledger, replaced.clone()).await;
    if let Err(error) = ledger.store_credential(kind, new).await {
        // The replaced activation stays in use. Without the key in the
        // keyring, the new one could never be checked or ended here.
        if let Ok(added) = &kept {
            withdraw(ledger, added).await;
        }
        release(ledger, new.clone(), asked).await;
        return Err(error);
    }
    if kept.is_err() {
        ledger.hold(replaced);
    }
    Ok(())
}

fn confirm_deactivation(app: &Rc<App>, kind: Kind) {
    {
        let license = app.license.borrow();
        if license.busy.is_some() || license.erasing {
            return;
        }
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
            move |_, _| deactivate(&app, kind)
        ),
    );
    dialog.present(Some(&app.ui.window.window));
}

/// Starts a deactivation the user confirmed. A request of the app's own that
/// began while the dialog was open runs to its end first.
fn deactivate(app: &Rc<App>, kind: Kind) {
    if !begin(app, Busy::Deactivating(kind)) {
        app.license.borrow_mut().deactivation_waits = Some(kind);
        show(app);
        return;
    }
    notice_clear(app);
    glib::spawn_future_local(release_device(Rc::clone(app), kind));
}

/// Ends this device's activation of the key of `kind` in Polar and forgets
/// the key.
async fn release_device(app: Rc<App>, kind: Kind) {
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
    retire(&app, None, &mut Asked::new()).await;
    {
        let mut license = app.license.borrow_mut();
        license.licenses.forget(kind);
        license.set_hint(kind, None);
    }
    save(&app);
    finish(&app);
    notice(
        &app,
        &tr("The license was deactivated on this device."),
        false,
    );
}

/// Marks the start of a request; false while another one runs, or once
/// "Delete All Data" began.
fn begin(app: &App, busy: Busy) -> bool {
    {
        let mut license = app.license.borrow_mut();
        if license.busy.is_some() || license.erasing {
            return false;
        }
        license.busy = Some(busy);
    }
    show(app);
    true
}

/// Marks the end of a request and starts what waited for it.
fn finish(app: &Rc<App>) {
    let next = app.license.borrow_mut().end_request();
    show(app);
    match next {
        Next::Nothing => {}
        Next::Activate => activate(app),
        Next::Deactivate(kind) => deactivate(app, kind),
    }
}

async fn read_credential(app: &App, kind: Kind) -> Result<Option<Credential>, String> {
    let store = secret_store(app).await.map_err(|e| e.to_string())?;
    let stored = store
        .load(LICENSE_OWNER, kind.secret_entry())
        .await
        .map_err(|e| e.to_string())?;
    Ok(stored.as_deref().and_then(Credential::from_json))
}

async fn store_credential(app: &App, kind: Kind, credential: &Credential) -> Result<(), String> {
    let store = secret_store(app).await.map_err(|e| e.to_string())?;
    store
        .store(LICENSE_OWNER, kind.secret_entry(), &credential.to_json())
        .await
        .map_err(|e| e.to_string())
}

/// Removes a key Polar no longer has. A failure leaves an entry no status
/// points to, which the next activation of its kind replaces.
async fn delete_credential(app: &App, kind: Kind) {
    if let Err(error) = remove_credential(app, kind).await {
        eprintln!("typewhisper: license: the key stays in the keyring: {error}");
    }
}

async fn remove_credential(app: &App, kind: Kind) -> Result<(), String> {
    let store = secret_store(app).await.map_err(|e| e.to_string())?;
    store
        .delete(LICENSE_OWNER, kind.secret_entry())
        .await
        .map_err(|e| e.to_string())
}

/// What "Delete All Data" left of this device's activations, see
/// [`release_for_erase`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Released {
    /// The keyring holds none: Polar ended them, or there were none.
    All,
    /// Polar did not end one, or did not answer in time. Their entries stay
    /// in the keyring, as on macOS, so that this device can still end them:
    /// the key entered again under License takes its old activation.
    NotAll,
    /// The keyring could not be read, so Polar was not asked, and the
    /// license entries stay.
    Unknown,
}

/// Whether this device holds an activated key, for "Delete All Data"'s
/// question. The keyring is read only once the user confirmed.
pub(super) fn holds_activation(app: &App) -> bool {
    let license = app.license.borrow();
    Kind::ALL
        .iter()
        .any(|&kind| license.licenses.activated(kind))
}

/// "Delete All Data" ends this device's activations in Polar before the
/// keyring goes, as on macOS. From here on no request of License starts,
/// and a request that runs ends first: each of its requests has a time
/// limit, and one cut short could leave an activation without its key.
pub(super) async fn release_for_erase(app: &Rc<App>) -> Released {
    app.license.borrow_mut().erasing = true;
    while app.license.borrow().busy.is_some() {
        glib::timeout_future(ERASE_WAIT_STEP).await;
    }
    release_all(app, ERASE_TIMEOUT).await
}

/// Ends the activation of each key this device holds, as Deactivate on
/// License does, then makes a pass over the activations that wait to be
/// ended, with those held in memory. Polar gets `timeout` for all of it;
/// what it did not end, or not in time, stays in the keyring.
async fn release_all(ledger: &impl Ledger, timeout: Duration) -> Released {
    let mut stored = Vec::new();
    for kind in Kind::ALL {
        match ledger.credential(kind).await {
            Ok(credential) => stored.extend(credential.map(|c| (kind, c))),
            Err(error) => {
                eprintln!("typewhisper: license: keyring: {error}; no activation ended");
                return Released::Unknown;
            }
        }
    }
    let before = match ledger.list().await {
        Ok(list) => list,
        Err(error) => {
            eprintln!("typewhisper: license: activations to end: {error}; none ended");
            return Released::Unknown;
        }
    };
    let mut list = before.clone();
    list.merge(ledger.take_held());
    if stored.is_empty() && list.is_empty() {
        return Released::All;
    }
    let keys = stored.clone();
    let pending = list.clone();
    let request = ledger.polar(move |client| end_all(client, keys, pending));
    let Ok(Some((released, after))) = glib::future_with_timeout(timeout, request).await else {
        eprintln!("typewhisper: license: no answer from Polar in time; the activations stay");
        // Those held in memory go into the keyring with the rest.
        if list != before
            && let Err(error) = ledger.store(&list).await
        {
            eprintln!("typewhisper: license: the activations to end could not be saved: {error}");
        }
        return Released::NotAll;
    };
    for kind in &released {
        if let Err(error) = ledger.delete_credential(*kind).await {
            eprintln!("typewhisper: license: the key stays in the keyring: {error}");
        }
    }
    if after != before
        && let Err(error) = ledger.store(&after).await
    {
        eprintln!("typewhisper: license: the activations to end could not be saved: {error}");
    }
    if released.len() < stored.len() || !after.is_empty() {
        Released::NotAll
    } else {
        Released::All
    }
}

/// Asks Polar to end the activation of each key in `stored`, then makes a
/// pass over `list`, which only drops the keys' own activations, as they
/// were asked already. The kinds whose activation Polar ended or no longer
/// knows, and what the list holds then. Blocks until Polar answered.
fn end_all<T: Transport>(
    client: &Client<T>,
    stored: Vec<(Kind, Credential)>,
    mut list: Retirements,
) -> (Vec<Kind>, Retirements) {
    let mut released = Vec::new();
    for (kind, credential) in &stored {
        match client.deactivate(credential) {
            Ok(()) | Err(Error::NotFound) => released.push(*kind),
            Err(error) => eprintln!("typewhisper: license: deactivation: {error}"),
        }
    }
    if !list.is_empty() {
        let in_use: Vec<&str> = stored
            .iter()
            .map(|(_, c)| c.activation_id.as_str())
            .collect();
        let pass = list.retire(client, &in_use, &mut Asked::new());
        for error in &pass.errors {
            eprintln!("typewhisper: license: an activation was not ended: {error}");
        }
    }
    (released, list)
}

/// Whether a pass over the activations that wait in the keyring is due.
fn retirements_due(app: &App) -> bool {
    app.license
        .borrow()
        .licenses
        .retirements_due(SystemTime::now())
}

/// A pass over the activations that wait in the keyring and those held in
/// memory. It never ends `current` or a key this device holds, which only
/// leave the list, and does not ask again for those in `asked`, which the
/// flow asked already. Those Polar does not end stay in the keyring for the
/// next pass, as the macOS app keeps them, or in memory when the keyring
/// does not take them.
async fn retire(ledger: &impl Ledger, current: Option<&str>, asked: &mut Asked) -> Pass {
    let held = ledger.take_held();
    let before = match ledger.list().await {
        Ok(retirements) => retirements,
        Err(error) => {
            // A list that cannot be read is not overwritten, and the keyring
            // is not asked again: those held in memory get one try, and the
            // list waits a day.
            eprintln!("typewhisper: license: activations to end: {error}");
            let mut held = held;
            let mut pass = Pass::default();
            if !held.is_empty() {
                let in_use = current.map(str::to_owned).into_iter().collect();
                (held, pass) = ask_polar(ledger, held, in_use, asked).await;
            }
            log_unsaved(ledger.schedule(|licenses, now| {
                if licenses.retirements_due.is_some() {
                    licenses.retirements_left(Left::Failed, now);
                }
            }));
            ledger.hold(held);
            return pass;
        }
    };
    let mut retirements = before.clone();
    retirements.merge(held);
    let mut pass = Pass::default();
    if !retirements.is_empty() {
        match in_use(ledger, current).await {
            Ok(in_use) => {
                (retirements, pass) = ask_polar(ledger, retirements, in_use, asked).await;
            }
            // A key that cannot be read could be ended: the pass stops
            // before it asks Polar, the list keeps what it holds and takes
            // those held in memory, and the next pass waits a day.
            Err(error) => {
                eprintln!("typewhisper: license: keyring: {error}; no activation ended");
                pass.left = Left::Failed;
            }
        }
    }
    let left = pass.left;
    let settled = settle(ledger, &before, &retirements, |licenses, now| {
        licenses.retirements_left(left, now);
    })
    .await;
    if settled.is_err() {
        // What the keyring did not take waits in memory.
        retirements.retain(|c| !before.contains(&c.activation_id));
        ledger.hold(retirements);
    }
    pass
}

/// The activations a pass must not end: `current` and the keys this device
/// holds, also one that a failed save left in the list, as on macOS.
async fn in_use(ledger: &impl Ledger, current: Option<&str>) -> Result<Vec<String>, String> {
    let mut in_use: Vec<String> = current.map(str::to_owned).into_iter().collect();
    for kind in Kind::ALL {
        in_use.extend(ledger.credential(kind).await?.map(|c| c.activation_id));
    }
    Ok(in_use)
}

/// Asks Polar on a worker thread to end the activations of `list`, as
/// [`Retirements::retire`] does, and returns what it left.
async fn ask_polar(
    ledger: &impl Ledger,
    list: Retirements,
    in_use: Vec<String>,
    asked: &mut Asked,
) -> (Retirements, Pass) {
    let pending = list.clone();
    let flow = asked.clone();
    let worked = ledger
        .polar(move |client| {
            let mut list = list;
            let mut flow = flow;
            let in_use: Vec<&str> = in_use.iter().map(String::as_str).collect();
            let pass = list.retire(client, &in_use, &mut flow);
            (list, pass, flow)
        })
        .await;
    let Some((list, pass, flow)) = worked else {
        let pass = Pass {
            left: Left::Failed,
            ..Pass::default()
        };
        return (pending, pass);
    };
    for error in &pass.errors {
        eprintln!("typewhisper: license: an activation was not ended: {error}");
    }
    *asked = flow;
    (list, pass)
}

/// Adds activations to the list for a later pass rather than a request now:
/// those a failed try did not give back, or those a new key replaces. The
/// IDs it added, or why the list could not be read or saved.
async fn keep(ledger: &impl Ledger, credentials: Retirements) -> Result<Vec<String>, String> {
    if credentials.is_empty() {
        return Ok(Vec::new());
    }
    let before = ledger.list().await.inspect_err(|error| {
        eprintln!(
            "typewhisper: license: activations to end: {error}; {} not kept",
            credentials.len()
        );
    })?;
    let added = credentials
        .activation_ids()
        .filter(|id| !before.contains(id))
        .map(str::to_owned)
        .collect();
    let mut retirements = before.clone();
    retirements.merge(credentials);
    settle(ledger, &before, &retirements, Licenses::retirements_added).await?;
    Ok(added)
}

/// Keeps activations in the list, see [`keep`], or in memory for the next
/// pass when the list cannot take them.
async fn keep_or_hold(ledger: &impl Ledger, credentials: Retirements) {
    if keep(ledger, credentials.clone()).await.is_err() {
        ledger.hold(credentials);
    }
}

/// Asks Polar once to end a new activation that this device does not store.
/// One that Polar did not end waits in the list for a later pass, or in
/// memory when the list cannot take it.
async fn release(ledger: &impl Ledger, credential: Credential, asked: &mut Asked) {
    let mut once = Retirements::default();
    once.add(credential);
    let (left, _) = ask_polar(ledger, once, Vec::new(), asked).await;
    keep_or_hold(ledger, left).await;
}

/// Takes activations that [`keep`] added out of the list again, as their key
/// stays in use. Should that fail, the next pass drops them, since this
/// device still holds them.
async fn withdraw(ledger: &impl Ledger, activation_ids: &[String]) {
    if activation_ids.is_empty() {
        return;
    }
    let before = match ledger.list().await {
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
    // A failure is logged; the list stays as it was.
    let _ = settle(ledger, &before, &retirements, |licenses, now| {
        if emptied {
            licenses.retirements_left(Left::Nothing, now);
        }
    })
    .await;
}

/// What the passes and the flows that store keys work with: the keyring, the
/// settings that say when the next pass is due, the activations held in
/// memory, and Polar. Tests replace them.
trait Ledger {
    type Transport: Transport + 'static;

    /// Sets when the next pass is due, and saves it. An error when the
    /// settings could not be saved; the time stays set for this session.
    fn schedule(&self, next: impl FnOnce(&mut Licenses, SystemTime)) -> Result<(), String>;
    /// Reads the list of activations to end.
    async fn list(&self) -> Result<Retirements, String>;
    /// Saves the list.
    async fn store(&self, retirements: &Retirements) -> Result<(), String>;
    /// Reads the key of `kind` this device holds.
    async fn credential(&self, kind: Kind) -> Result<Option<Credential>, String>;
    /// Stores the key of `kind` in place of the one before.
    async fn store_credential(&self, kind: Kind, credential: &Credential) -> Result<(), String>;
    /// Removes the key of `kind`.
    async fn delete_credential(&self, kind: Kind) -> Result<(), String>;
    /// Keeps activations to end that the keyring could not take for the
    /// next pass of this session, and sees that one comes.
    fn hold(&self, held: Retirements);
    /// Takes the activations that `hold` kept.
    fn take_held(&self) -> Retirements;
    /// Sends requests to Polar on a worker thread; `None` when it stopped.
    async fn polar<R: Send + 'static>(
        &self,
        request: impl FnOnce(&Client<Self::Transport>) -> R + Send + 'static,
    ) -> Option<R>;
}

impl Ledger for Rc<App> {
    type Transport = Http;

    fn schedule(&self, next: impl FnOnce(&mut Licenses, SystemTime)) -> Result<(), String> {
        schedule(self, next)
    }

    async fn list(&self) -> Result<Retirements, String> {
        read_retirements(self).await
    }

    async fn store(&self, retirements: &Retirements) -> Result<(), String> {
        store_retirements(self, retirements).await
    }

    async fn credential(&self, kind: Kind) -> Result<Option<Credential>, String> {
        read_credential(self, kind).await
    }

    async fn store_credential(&self, kind: Kind, credential: &Credential) -> Result<(), String> {
        store_credential(self, kind, credential).await
    }

    async fn delete_credential(&self, kind: Kind) -> Result<(), String> {
        remove_credential(self, kind).await
    }

    fn hold(&self, held: Retirements) {
        if held.is_empty() {
            return;
        }
        {
            let mut license = self.license.borrow_mut();
            let new: Vec<String> = held
                .activation_ids()
                .filter(|id| !license.held_told.contains(*id))
                .map(str::to_owned)
                .collect();
            if !new.is_empty() {
                license.held_untold = true;
                license.held_told.extend(new);
            }
            license.held.merge(held);
            eprintln!(
                "typewhisper: license: {} activations to end wait in memory",
                license.held.len()
            );
        }
        log_unsaved(schedule(self, Licenses::retirements_added));
    }

    fn take_held(&self) -> Retirements {
        std::mem::take(&mut self.license.borrow_mut().held)
    }

    async fn polar<R: Send + 'static>(
        &self,
        request: impl FnOnce(&Client<Http>) -> R + Send + 'static,
    ) -> Option<R> {
        gio::spawn_blocking(move || request(&client())).await.ok()
    }
}

/// Stores the list after it changed, and when the next pass is due, which
/// `next` sets. An error when the keyring does not hold `after`.
///
/// A list in the keyring that the settings do not know of would wait until
/// the user acts, so when the list gains activations, the time goes first.
/// If the time could not be saved, the new ones stay out of the keyring, but
/// those that left the list leave it all the same, so that the next pass
/// goes on with the rest. A list that only loses activations goes first:
/// the time saved for it before covers what is left, and an emptied list
/// does not drop its time too early.
async fn settle(
    ledger: &impl Ledger,
    before: &Retirements,
    after: &Retirements,
    next: impl Fn(&mut Licenses, SystemTime),
) -> Result<(), String> {
    let changed = after != before;
    let first = after.activation_ids().any(|id| !before.contains(id));
    if first && let Err(error) = ledger.schedule(&next) {
        eprintln!("typewhisper: license: the activations to end were not saved: {error}");
        let mut kept = after.clone();
        kept.retain(|c| before.contains(&c.activation_id));
        if kept != *before
            && let Err(error) = ledger.store(&kept).await
        {
            eprintln!("typewhisper: license: the activations to end could not be saved: {error}");
        }
        return Err(error);
    }
    if changed && let Err(error) = ledger.store(after).await {
        eprintln!("typewhisper: license: the activations to end could not be saved: {error}");
        // The keyring keeps the list as it was.
        let left = if before.is_empty() {
            Left::Nothing
        } else {
            Left::Failed
        };
        log_unsaved(ledger.schedule(|licenses, now| licenses.retirements_left(left, now)));
        return Err(error);
    }
    if !first {
        log_unsaved(ledger.schedule(next));
    }
    Ok(())
}

/// Notes when the next pass is due could not be saved; it stays set for this
/// session, and the next change saves it again.
fn log_unsaved(saved: Result<(), String>) {
    if let Err(error) = saved {
        eprintln!("typewhisper: license: when the next pass is due could not be saved: {error}");
    }
}

/// Sets when the next pass is due and its timer, and saves it if it changed
/// or a save before failed. An error when the settings could not be saved;
/// the time stays set for this session.
fn schedule(app: &Rc<App>, next: impl FnOnce(&mut Licenses, SystemTime)) -> Result<(), String> {
    let (changed, unsaved) = {
        let mut license = app.license.borrow_mut();
        let license = &mut *license;
        let was = license.licenses.retirements_due;
        plan(
            &mut license.licenses,
            &license.held,
            next,
            SystemTime::now(),
        );
        (was != license.licenses.retirements_due, license.due_unsaved)
    };
    if changed {
        arm(app);
    }
    if changed || unsaved {
        try_save(app)?;
    }
    Ok(())
}

/// Sets when the next pass is due with `next`. While activations wait in
/// memory, a pass stays due, a day ahead at the latest, as when they were
/// held.
fn plan(
    licenses: &mut Licenses,
    held: &Retirements,
    next: impl FnOnce(&mut Licenses, SystemTime),
    now: SystemTime,
) {
    next(licenses, now);
    if !held.is_empty() && licenses.retirements_due.is_none() {
        licenses.retirements_added(now);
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
    match wait {
        Some(wait) => set_retire_timer(app, timer_seconds(wait)),
        None => {
            if let Some(timer) = app.license.borrow_mut().retire_timer.take() {
                timer.remove();
            }
        }
    }
}

/// The timer's seconds for a pass due after `wait`: whole seconds, rounded
/// up, so that it never comes early. GLib's timers stand still while the
/// computer sleeps, so a long wait is cut into parts, and the timer looks at
/// the clock again after each.
fn timer_seconds(wait: Duration) -> u32 {
    let seconds = wait.min(RETIRE_TIMER_LONGEST).as_secs();
    u32::try_from(seconds).unwrap_or(u32::MAX).saturating_add(1)
}

/// Runs [`retire_due`] in `seconds`, in place of the timer set before.
fn set_retire_timer(app: &Rc<App>, seconds: u32) {
    if let Some(timer) = app.license.borrow_mut().retire_timer.take() {
        timer.remove();
    }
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

/// The timer's pass. While another request runs, the timer comes again a
/// little later, unless that request makes the pass.
async fn retire_due(app: Rc<App>) {
    if !retirements_due(&app) {
        // A part of a long wait, or the clock changed: the timer waits for
        // the time again.
        arm(&app);
        return;
    }
    if begin(&app, Busy::Retiring) {
        retire(&app, None, &mut Asked::new()).await;
        finish(&app);
        tell_held(&app);
    } else {
        set_retire_timer(&app, RETIRE_WHILE_BUSY);
    }
}

async fn read_retirements(app: &App) -> Result<Retirements, String> {
    let store = secret_store(app).await.map_err(|e| e.to_string())?;
    let stored = store
        .load(LICENSE_OWNER, tw_licensing::retirements::ENTRY)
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
        .store(LICENSE_OWNER, tw_licensing::retirements::ENTRY, &json)
        .await
        .map_err(|e| e.to_string())
}

/// Saves the status and when the next pass is due.
fn try_save(app: &App) -> Result<(), String> {
    let values = app.license.borrow().licenses.to_settings();
    let saved = app
        .settings
        .borrow_mut()
        .set_values(values)
        .map_err(|error| error.to_string());
    app.license.borrow_mut().due_unsaved = saved.is_err();
    saved
}

fn save(app: &App) {
    if let Err(error) = try_save(app) {
        app.toast(&tr_with(
            "The setting could not be saved: {error}",
            &[("error", &error)],
        ));
    }
}

/// Says how a request went, and once of activations held in memory.
fn notice(app: &App, text: &str, failed: bool) {
    if app.license.borrow_mut().take_untold() {
        show_notice(app, &format!("{text}\n{}", tr(HELD)), true);
    } else {
        show_notice(app, text, failed);
    }
}

/// Tells of activations held in memory after a request of the app's own
/// that says nothing else.
fn tell_held(app: &App) {
    if app.license.borrow_mut().take_untold() {
        show_notice(app, &tr(HELD), true);
    }
}

fn show_notice(app: &App, text: &str, failed: bool) {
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
/// Activations to end are held in memory, see [`Ledger::hold`].
const HELD: &str = n_(
    "An activation that TypeWhisper still has to end could not be saved in the keyring. TypeWhisper tries again while it is running. Until then, the activation may take up one of the key's devices; you can also release it in Polar's customer portal.",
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
    // A pass of its own leaves the key free to enter; an activation then
    // waits for it.
    let waits = license.activation_waits;
    page.set_activating(
        busy == Some(Busy::Activating) || waits,
        busy.is_some_and(|busy| busy != Busy::Retiring) || waits,
    );

    app.ui.premium.show_access(if licenses.has_commercial() {
        Access::Commercial
    } else if licenses.supporter_tier().is_some() {
        Access::Supporter
    } else {
        Access::None
    });

    let settings = app.settings.borrow();
    let suppressed = managed::suppresses_optional_prompts(&app.managed.borrow().snapshot);
    app.ui.home.license_hint.set_visible(
        !suppressed
            && shows_license_hint(
                settings.value(USAGE_INTENT),
                settings.bool(WORK_USAGE_PROMPT_DISMISSED, false),
                licenses.has_commercial(),
            ),
    );
}

/// What the user said they use TypeWhisper for, if they said it.
pub(super) fn usage_intent(app: &App) -> Option<UsageIntent> {
    stored_usage_intent(app)
        .as_deref()
        .and_then(UsageIntent::parse)
}

/// The stored answer as it is, also one this version does not know.
pub(super) fn stored_usage_intent(app: &App) -> Option<String> {
    app.settings
        .borrow()
        .value(USAGE_INTENT)
        .and_then(Value::as_str)
        .map(str::to_owned)
}

/// Saves what the user uses TypeWhisper for with the keys macOS writes, and
/// shows Home's hint for it.
pub(super) fn set_usage_intent(app: &App, intent: UsageIntent) {
    let saved = app.settings.borrow_mut().set_values(vec![
        (USAGE_INTENT, Value::from(intent.raw())),
        (USER_TYPE, Value::from(intent.user_type())),
        (WELCOME_SHEET_SHOWN, Value::Bool(true)),
    ]);
    if let Err(error) = saved {
        app.toast(&tr_with(
            "The setting could not be saved: {error}",
            &[("error", &error.to_string())],
        ));
    }
    show(app);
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
    use std::cell::{Cell, RefCell};
    use std::sync::{Arc, Mutex};
    use std::task::{Context, Poll, Waker};

    use super::*;
    use serde_json::json;
    use tw_licensing::licenses::RETIREMENT_RETRY;
    use tw_licensing::polar::{API_VERSION, Answer};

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

    /// Polar for the tests: an activation gets the ID `new` and its
    /// validation fails; a deactivation ends the activation unless
    /// `answers` names it. Records the activations it was asked to end.
    struct Polar {
        answers: Vec<(&'static str, Result<Answer, Error>)>,
        sent: Arc<Mutex<Vec<String>>>,
    }

    impl Transport for Polar {
        fn post(&self, url: &str, body: &str) -> Result<Answer, Error> {
            let answer = |status: u16, body: &str| Answer {
                status,
                version: Some(API_VERSION.to_owned()),
                body: body.to_owned(),
            };
            if url.ends_with("/activate") {
                return Ok(answer(200, r#"{"id":"new"}"#));
            }
            if url.ends_with("/validate") {
                return Ok(answer(500, ""));
            }
            assert!(url.ends_with("/deactivate"), "{url}");
            let body: Value = serde_json::from_str(body).unwrap();
            let id = body["activation_id"].as_str().unwrap().to_owned();
            self.sent.lock().unwrap().push(id.clone());
            self.answers
                .iter()
                .find(|(answered, _)| *answered == id)
                .map_or_else(|| Ok(answer(204, "")), |(_, answer)| answer.clone())
        }
    }

    fn offline() -> Result<Answer, Error> {
        Err(Error::Network("offline".to_owned()))
    }

    /// The keyring, the settings and Polar; records in order what is saved.
    #[derive(Default)]
    struct Saved {
        licenses: RefCell<Licenses>,
        steps: RefCell<Vec<String>>,
        /// The list in the keyring.
        list: RefCell<Retirements>,
        /// The keyring cannot read the list.
        unreadable: bool,
        /// The keyring does not save the list.
        fails: Cell<bool>,
        /// The settings do not save when the next pass is due.
        deadline_fails: bool,
        /// The keys of this device.
        keys: RefCell<Vec<(Kind, Credential)>>,
        /// The keyring cannot read the keys.
        locked: bool,
        /// The keyring does not save a key.
        key_fails: bool,
        /// Activations held in memory.
        held: RefCell<Retirements>,
        /// Polar's answers to deactivations, by activation ID.
        answers: Vec<(&'static str, Result<Answer, Error>)>,
        /// The activations Polar was asked to end.
        sent: Arc<Mutex<Vec<String>>>,
        /// Polar never answers.
        hangs: bool,
    }

    impl Saved {
        fn client(&self) -> Client<Polar> {
            Client::with_transport(
                "http://polar.test/v1/customer-portal/license-keys",
                Polar {
                    answers: self.answers.clone(),
                    sent: Arc::clone(&self.sent),
                },
            )
        }

        fn sent(&self) -> Vec<String> {
            self.sent.lock().unwrap().clone()
        }

        fn listed(&self) -> Vec<String> {
            ids(&self.list.borrow())
        }

        fn held(&self) -> Vec<String> {
            ids(&self.held.borrow())
        }

        fn keys(&self) -> Vec<(Kind, String)> {
            self.keys
                .borrow()
                .iter()
                .map(|(kind, c)| (*kind, c.activation_id.clone()))
                .collect()
        }
    }

    impl Ledger for Saved {
        type Transport = Polar;

        fn schedule(&self, next: impl FnOnce(&mut Licenses, SystemTime)) -> Result<(), String> {
            let mut licenses = self.licenses.borrow_mut();
            plan(
                &mut licenses,
                &self.held.borrow(),
                next,
                SystemTime::UNIX_EPOCH,
            );
            let due = if licenses.retirements_due.is_some() {
                "due"
            } else {
                "none"
            };
            self.steps.borrow_mut().push(format!("schedule {due}"));
            if self.deadline_fails {
                Err("read-only".to_owned())
            } else {
                Ok(())
            }
        }

        async fn list(&self) -> Result<Retirements, String> {
            if self.unreadable {
                return Err("locked".to_owned());
            }
            Ok(self.list.borrow().clone())
        }

        async fn store(&self, retirements: &Retirements) -> Result<(), String> {
            self.steps
                .borrow_mut()
                .push(format!("store {}", retirements.len()));
            if self.fails.get() {
                return Err("locked".to_owned());
            }
            *self.list.borrow_mut() = retirements.clone();
            Ok(())
        }

        async fn credential(&self, kind: Kind) -> Result<Option<Credential>, String> {
            if self.locked {
                return Err("locked".to_owned());
            }
            Ok(self
                .keys
                .borrow()
                .iter()
                .find(|(held, _)| *held == kind)
                .map(|(_, c)| c.clone()))
        }

        async fn store_credential(
            &self,
            kind: Kind,
            credential: &Credential,
        ) -> Result<(), String> {
            self.steps
                .borrow_mut()
                .push(format!("store key {}", credential.activation_id));
            if self.key_fails {
                return Err("locked".to_owned());
            }
            let mut keys = self.keys.borrow_mut();
            keys.retain(|(held, _)| *held != kind);
            keys.push((kind, credential.clone()));
            Ok(())
        }

        async fn delete_credential(&self, kind: Kind) -> Result<(), String> {
            let mut keys = self.keys.borrow_mut();
            for (_, credential) in keys.iter().filter(|(held, _)| *held == kind) {
                self.steps
                    .borrow_mut()
                    .push(format!("delete key {}", credential.activation_id));
            }
            keys.retain(|(held, _)| *held != kind);
            Ok(())
        }

        fn hold(&self, held: Retirements) {
            if held.is_empty() {
                return;
            }
            self.steps.borrow_mut().push(format!("hold {}", held.len()));
            self.held.borrow_mut().merge(held);
            let _ = self.schedule(Licenses::retirements_added);
        }

        fn take_held(&self) -> Retirements {
            std::mem::take(&mut self.held.borrow_mut())
        }

        async fn polar<R: Send + 'static>(
            &self,
            request: impl FnOnce(&Client<Polar>) -> R + Send + 'static,
        ) -> Option<R> {
            if self.hangs {
                std::future::pending::<()>().await;
            }
            Some(request(&self.client()))
        }
    }

    /// The output of a future that never waits, as `Saved`'s do.
    fn ready<T>(future: impl Future<Output = T>) -> T {
        match std::pin::pin!(future)
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
        {
            Poll::Ready(output) => output,
            Poll::Pending => panic!("the future waited"),
        }
    }

    fn credential(id: &str) -> Credential {
        Credential {
            key: "TYPEWHISPER-A".to_owned(),
            activation_id: id.to_owned(),
        }
    }

    fn list(ids: &[&str]) -> Retirements {
        let mut list = Retirements::default();
        for id in ids {
            list.add(credential(id));
        }
        list
    }

    fn ids(list: &Retirements) -> Vec<String> {
        list.activation_ids().map(str::to_owned).collect()
    }

    /// Runs `settle` after a pass that left `left`; `Saved` never waits.
    fn settled(saved: &Saved, before: &Retirements, after: &Retirements, left: Left) -> bool {
        ready(settle(saved, before, after, |licenses, now| {
            licenses.retirements_left(left, now);
        }))
        .is_ok()
    }

    fn steps(saved: &Saved) -> Vec<String> {
        saved.steps.borrow().clone()
    }

    fn a_day_later() -> Option<SystemTime> {
        Some(SystemTime::UNIX_EPOCH + RETIREMENT_RETRY)
    }

    #[test]
    fn saves_the_next_pass_before_a_list_that_holds_activations() {
        // A list that grows: the time goes first.
        let saved = Saved::default();
        assert!(settled(&saved, &list(&[]), &list(&["a1"]), Left::Untried));
        assert_eq!(steps(&saved), ["schedule due", "store 1"]);
        // Also one that loses others at the same time.
        let saved = Saved::default();
        assert!(settled(
            &saved,
            &list(&["a1", "a2"]),
            &list(&["a2", "a3"]),
            Left::Failed
        ));
        assert_eq!(steps(&saved), ["schedule due", "store 2"]);
    }

    #[test]
    fn saves_a_list_that_only_shrinks_before_its_time() {
        // The time saved for the list before covers what is left.
        let saved = Saved::default();
        assert!(settled(
            &saved,
            &list(&["a1", "a2"]),
            &list(&["a2"]),
            Left::Failed
        ));
        assert_eq!(steps(&saved), ["store 1", "schedule due"]);
    }

    #[test]
    fn goes_on_with_the_rest_of_the_list_when_the_settings_cannot_be_saved() {
        // A pass ends three of five; the list keeps the two it had no room
        // for, and the next pass ends those.
        let saved = Saved {
            deadline_fails: true,
            list: RefCell::new(list(&["a", "b", "c", "d", "e"])),
            ..Saved::default()
        };
        let pass = ready(retire(&saved, None, &mut Asked::new()));
        assert_eq!(pass.left, Left::Untried);
        assert_eq!(saved.listed(), ["d", "e"]);
        ready(retire(&saved, None, &mut Asked::new()));
        assert_eq!(saved.sent(), ["a", "b", "c", "d", "e"]);
        assert!(saved.listed().is_empty());

        // One held in memory does not go into the keyring without its time,
        // but those Polar ended leave the list all the same.
        let saved = Saved {
            deadline_fails: true,
            list: RefCell::new(list(&["a", "b", "c", "d", "e"])),
            held: RefCell::new(list(&["f"])),
            ..Saved::default()
        };
        ready(retire(&saved, None, &mut Asked::new()));
        assert_eq!(saved.listed(), ["d", "e"]);
        assert_eq!(saved.held(), ["f"]);
        ready(retire(&saved, None, &mut Asked::new()));
        assert_eq!(saved.sent(), ["a", "b", "c", "d", "e", "f"]);
        assert!(saved.listed().is_empty());
        assert!(saved.held().is_empty());
    }

    #[test]
    fn saves_an_emptied_list_before_its_time_goes() {
        let saved = Saved::default();
        assert!(settled(&saved, &list(&["a1"]), &list(&[]), Left::Nothing));
        assert_eq!(steps(&saved), ["store 0", "schedule none"]);
        // Also when the time cannot be saved: the time left behind finds
        // nothing to do.
        let saved = Saved {
            deadline_fails: true,
            ..Saved::default()
        };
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
            fails: Cell::new(true),
            ..Saved::default()
        };
        assert!(!settled(&saved, &list(&[]), &list(&["a1"]), Left::Untried));
        assert_eq!(steps(&saved), ["schedule due", "store 1", "schedule none"]);
        // The list in the keyring waits a day.
        let saved = Saved {
            fails: Cell::new(true),
            ..Saved::default()
        };
        assert!(!settled(&saved, &list(&["a1"]), &list(&[]), Left::Nothing));
        assert_eq!(steps(&saved), ["store 0", "schedule due"]);
        assert_eq!(saved.licenses.borrow().retirements_due, a_day_later());
    }

    #[test]
    fn leaves_the_list_alone_when_its_time_cannot_be_saved() {
        // A list in the keyring without its time in the settings would wait
        // until the user acts.
        let saved = Saved {
            deadline_fails: true,
            ..Saved::default()
        };
        assert!(!settled(&saved, &list(&[]), &list(&["a1"]), Left::Untried));
        assert_eq!(steps(&saved), ["schedule due"]);
        // What was to be kept waits in memory for a pass of this session.
        ready(keep_or_hold(&saved, list(&["a1"])));
        assert!(saved.listed().is_empty());
        assert_eq!(saved.held(), ["a1"]);
    }

    #[test]
    fn keeps_a_pass_due_while_activations_wait_in_memory() {
        // The list is emptied, but one waits in memory.
        let saved = Saved {
            list: RefCell::new(list(&["a1"])),
            held: RefCell::new(list(&["h1"])),
            ..Saved::default()
        };
        ready(withdraw(&saved, &["a1".to_owned()]));
        assert!(saved.listed().is_empty());
        assert_eq!(saved.licenses.borrow().retirements_due, a_day_later());

        // The keyring keeps an empty list, and what it did not take waits
        // in memory.
        let saved = Saved {
            fails: Cell::new(true),
            ..Saved::default()
        };
        ready(keep_or_hold(&saved, list(&["a1"])));
        assert_eq!(
            steps(&saved),
            [
                "schedule due",
                "store 1",
                "schedule none",
                "hold 1",
                "schedule due"
            ]
        );
        assert_eq!(saved.held(), ["a1"]);
        assert_eq!(saved.licenses.borrow().retirements_due, a_day_later());
    }

    #[test]
    fn spares_the_current_activation_and_the_keys_this_device_holds() {
        let saved = Saved {
            keys: RefCell::new(vec![(Kind::Supporter, credential("s1"))]),
            list: RefCell::new(list(&["new", "s1", "old"])),
            ..Saved::default()
        };
        assert_eq!(
            ready(in_use(&saved, Some("new"))),
            Ok(vec!["new".to_owned(), "s1".to_owned()])
        );
        let pass = ready(retire(&saved, Some("new"), &mut Asked::new()));
        assert_eq!(saved.sent(), ["old"]);
        assert_eq!(pass.left, Left::Nothing);
        assert!(saved.listed().is_empty());
    }

    #[test]
    fn stops_a_pass_when_a_key_of_this_device_cannot_be_read() {
        // The list keeps its activation, takes the one held in memory and
        // waits a day; Polar is not asked.
        let saved = Saved {
            list: RefCell::new(list(&["a1"])),
            held: RefCell::new(list(&["a2"])),
            locked: true,
            ..Saved::default()
        };
        let pass = ready(retire(&saved, None, &mut Asked::new()));
        assert_eq!(pass.left, Left::Failed);
        assert!(saved.sent().is_empty());
        assert_eq!(steps(&saved), ["schedule due", "store 2"]);
        assert_eq!(saved.listed(), ["a1", "a2"]);
        assert!(saved.held().is_empty());
        assert_eq!(saved.licenses.borrow().retirements_due, a_day_later());
    }

    #[test]
    fn gives_held_activations_one_try_when_the_list_cannot_be_read() {
        let saved = Saved {
            unreadable: true,
            held: RefCell::new(list(&["a1", "a2", "current"])),
            answers: vec![("a2", offline())],
            ..Saved::default()
        };
        let pass = ready(retire(&saved, Some("current"), &mut Asked::new()));
        assert_eq!(saved.sent(), ["a1", "a2"]);
        assert_eq!(pass.ended, 1);
        // The one Polar did not end goes back into memory.
        assert_eq!(saved.held(), ["a2"]);
        assert!(saved.listed().is_empty());
    }

    fn device() -> Device {
        Device {
            label: Device::label("fedora", "ada"),
            app_version: "0.1.0".to_owned(),
            distribution: "native".to_owned(),
        }
    }

    #[test]
    fn holds_what_a_failed_try_left_when_the_list_cannot_take_it() {
        // Polar activates the key, its validation fails, and so does the
        // request that gives the activation back.
        let saved = Saved {
            fails: Cell::new(true),
            answers: vec![("new", offline())],
            ..Saved::default()
        };
        let mut entered =
            tw_licensing::enter_key(&saved.client(), "TYPEWHISPER-A", &device(), &[], None);
        assert!(matches!(entered.outcome, Outcome::Activated(Err(_))));
        assert_eq!(saved.sent(), ["new"]);
        ready(keep_or_hold(&saved, entered.left));
        assert!(saved.listed().is_empty());
        assert_eq!(saved.held(), ["new"]);

        // The same flow's pass does not ask Polar for it again; the keyring
        // still does not take it, so it stays in memory.
        let pass = ready(retire(&saved, None, &mut entered.asked));
        assert_eq!(saved.sent(), ["new"]);
        assert_eq!(pass.left, Left::Failed);
        assert_eq!(saved.held(), ["new"]);

        // Once the keyring takes it, it waits in the list.
        saved.fails.set(false);
        ready(retire(&saved, None, &mut entered.asked));
        assert_eq!(saved.sent(), ["new"]);
        assert_eq!(saved.listed(), ["new"]);
        assert!(saved.held().is_empty());
    }

    #[test]
    fn stores_the_new_key_and_holds_the_old_one_when_the_list_cannot_take_it() {
        // The keyring does not save the list, cannot read it, or the
        // settings do not save its time.
        let failures = [
            Saved {
                fails: Cell::new(true),
                ..Saved::default()
            },
            Saved {
                unreadable: true,
                ..Saved::default()
            },
            Saved {
                deadline_fails: true,
                ..Saved::default()
            },
        ];
        for saved in failures {
            saved
                .keys
                .replace(vec![(Kind::Commercial, credential("old"))]);
            let stored = ready(store_activation(
                &saved,
                Kind::Commercial,
                &credential("new"),
                list(&["old"]),
                &mut Asked::new(),
            ));
            assert_eq!(stored, Ok(()));
            assert_eq!(saved.keys(), [(Kind::Commercial, "new".to_owned())]);
            // The old activation waits in memory for the next pass, and
            // Polar is not asked to end the new one.
            assert_eq!(saved.held(), ["old"]);
            assert!(saved.listed().is_empty());
            assert!(saved.sent().is_empty());
        }
    }

    #[test]
    fn keeps_a_new_activation_it_could_neither_store_nor_give_back() {
        let saved = Saved {
            key_fails: true,
            answers: vec![("new", offline())],
            ..Saved::default()
        };
        let stored = ready(store_activation(
            &saved,
            Kind::Commercial,
            &credential("new"),
            Retirements::default(),
            &mut Asked::new(),
        ));
        assert_eq!(stored, Err("locked".to_owned()));
        assert_eq!(saved.sent(), ["new"]);
        // It waits in the list for a later pass.
        assert_eq!(saved.listed(), ["new"]);
        assert!(saved.held().is_empty());

        // When the list cannot take it either, it waits in memory. The old
        // key, which stays in use, does not.
        let saved = Saved {
            key_fails: true,
            fails: Cell::new(true),
            keys: RefCell::new(vec![(Kind::Commercial, credential("old"))]),
            answers: vec![("new", offline())],
            ..Saved::default()
        };
        let stored = ready(store_activation(
            &saved,
            Kind::Commercial,
            &credential("new"),
            list(&["old"]),
            &mut Asked::new(),
        ));
        assert_eq!(stored, Err("locked".to_owned()));
        assert_eq!(saved.keys(), [(Kind::Commercial, "old".to_owned())]);
        assert_eq!(saved.held(), ["new"]);
    }

    #[test]
    fn replaces_a_key_once_the_list_holds_the_old_one() {
        let saved = Saved {
            keys: RefCell::new(vec![(Kind::Commercial, credential("old"))]),
            ..Saved::default()
        };
        let stored = ready(store_activation(
            &saved,
            Kind::Commercial,
            &credential("new"),
            list(&["old"]),
            &mut Asked::new(),
        ));
        assert_eq!(stored, Ok(()));
        assert_eq!(saved.keys(), [(Kind::Commercial, "new".to_owned())]);
        assert_eq!(saved.listed(), ["old"]);
        assert_eq!(steps(&saved), ["schedule due", "store 1", "store key new"]);
        assert!(saved.sent().is_empty());
    }

    #[test]
    fn keeps_the_hint_of_a_key_stored_while_license_read_the_keyring() {
        let mut license = License::default();
        let mark = license.hint_mark(Kind::Commercial);
        // A new key is stored while the read for License runs.
        license.set_hint(Kind::Commercial, Some("NEW".to_owned()));
        assert!(!license.read_hint(Kind::Commercial, mark, Some("OLD".to_owned())));
        assert_eq!(
            license.hints[Kind::Commercial as usize].as_deref(),
            Some("NEW")
        );
        // A read begun afterwards is taken, and the other kind is its own.
        let mark = license.hint_mark(Kind::Commercial);
        assert!(license.read_hint(Kind::Commercial, mark, None));
        assert_eq!(license.hints[Kind::Commercial as usize], None);
        let mark = license.hint_mark(Kind::Supporter);
        license.set_hint(Kind::Commercial, Some("NEW".to_owned()));
        assert!(license.read_hint(Kind::Supporter, mark, Some("GOLD".to_owned())));
    }

    #[test]
    fn runs_a_confirmed_deactivation_after_the_request_that_ran() {
        let mut license = License {
            busy: Some(Busy::Retiring),
            deactivation_waits: Some(Kind::Supporter),
            activation_waits: true,
            ..License::default()
        };
        assert_eq!(license.end_request(), Next::Deactivate(Kind::Supporter));
        assert_eq!(license.busy, None);
        // The activation the user asked for follows the deactivation.
        license.busy = Some(Busy::Deactivating(Kind::Supporter));
        assert_eq!(license.end_request(), Next::Activate);
        assert_eq!(license.end_request(), Next::Nothing);
    }

    #[test]
    fn starts_nothing_that_waited_once_the_data_is_deleted() {
        let mut license = License {
            busy: Some(Busy::Retiring),
            deactivation_waits: Some(Kind::Supporter),
            activation_waits: true,
            erasing: true,
            ..License::default()
        };
        assert_eq!(license.end_request(), Next::Nothing);
        assert_eq!(license.busy, None);
    }

    /// Runs `release_all` on a main context, which its time limit needs.
    fn released(saved: &Saved, timeout: Duration) -> Released {
        glib::MainContext::new().block_on(release_all(saved, timeout))
    }

    fn keys_of_both_kinds() -> RefCell<Vec<(Kind, Credential)>> {
        RefCell::new(vec![
            (Kind::Commercial, credential("c1")),
            (Kind::Supporter, credential("s1")),
        ])
    }

    #[test]
    fn deleting_all_data_ends_every_activation_of_this_device() {
        let saved = Saved {
            keys: keys_of_both_kinds(),
            list: RefCell::new(list(&["a1", "a2"])),
            held: RefCell::new(list(&["h1"])),
            ..Saved::default()
        };
        assert_eq!(released(&saved, ERASE_TIMEOUT), Released::All);
        assert_eq!(saved.sent(), ["c1", "s1", "a1", "a2", "h1"]);
        assert!(saved.keys().is_empty());
        assert!(saved.listed().is_empty());
        assert_eq!(steps(&saved), ["delete key c1", "delete key s1", "store 0"]);
    }

    #[test]
    fn deleting_all_data_keeps_what_polar_did_not_end() {
        let saved = Saved {
            keys: keys_of_both_kinds(),
            list: RefCell::new(list(&["a1", "a2"])),
            answers: vec![("c1", offline()), ("a2", offline())],
            ..Saved::default()
        };
        assert_eq!(released(&saved, ERASE_TIMEOUT), Released::NotAll);
        assert_eq!(saved.sent(), ["c1", "s1", "a1", "a2"]);
        // The key Polar did not release stays, so that entering it again
        // takes its activation rather than another device.
        assert_eq!(saved.keys(), [(Kind::Commercial, "c1".to_owned())]);
        assert_eq!(saved.listed(), ["a2"]);
        // A key Polar no longer knows counts as released.
        let saved = Saved {
            keys: keys_of_both_kinds(),
            answers: vec![(
                "c1",
                Ok(Answer {
                    status: 404,
                    version: Some(API_VERSION.to_owned()),
                    body: r#"{"error":"ResourceNotFound"}"#.to_owned(),
                }),
            )],
            ..Saved::default()
        };
        assert_eq!(released(&saved, ERASE_TIMEOUT), Released::All);
        assert!(saved.keys().is_empty());
    }

    #[test]
    fn deleting_all_data_asks_nothing_without_an_activation() {
        let saved = Saved::default();
        assert_eq!(released(&saved, ERASE_TIMEOUT), Released::All);
        assert!(saved.sent().is_empty());
        assert!(steps(&saved).is_empty());
    }

    #[test]
    fn deleting_all_data_asks_nothing_when_the_keyring_cannot_be_read() {
        let saved = Saved {
            keys: keys_of_both_kinds(),
            locked: true,
            ..Saved::default()
        };
        assert_eq!(released(&saved, ERASE_TIMEOUT), Released::Unknown);
        let saved = Saved {
            keys: keys_of_both_kinds(),
            unreadable: true,
            ..Saved::default()
        };
        assert_eq!(released(&saved, ERASE_TIMEOUT), Released::Unknown);
        assert!(saved.sent().is_empty());
        assert_eq!(saved.keys().len(), 2);
    }

    #[test]
    fn deleting_all_data_keeps_every_activation_when_polar_does_not_answer_in_time() {
        let saved = Saved {
            keys: keys_of_both_kinds(),
            list: RefCell::new(list(&["a1"])),
            held: RefCell::new(list(&["h1"])),
            hangs: true,
            ..Saved::default()
        };
        assert_eq!(
            released(&saved, Duration::from_millis(20)),
            Released::NotAll
        );
        assert_eq!(saved.keys().len(), 2);
        // Those held in memory join the list in the keyring.
        assert_eq!(saved.listed(), ["a1", "h1"]);
        assert!(saved.held().is_empty());
    }

    #[test]
    fn leaves_held_activations_to_the_notice_of_the_request_that_follows() {
        let mut license = License {
            busy: Some(Busy::Retiring),
            deactivation_waits: Some(Kind::Commercial),
            held_untold: true,
            ..License::default()
        };
        // A deactivation follows the pass and clears its notice.
        assert_eq!(license.end_request(), Next::Deactivate(Kind::Commercial));
        license.busy = Some(Busy::Deactivating(Kind::Commercial));
        assert!(!license.take_untold());
        assert!(license.held_untold);
        // Its own notice tells of them, once.
        assert_eq!(license.end_request(), Next::Nothing);
        assert!(license.take_untold());
        assert!(!license.take_untold());
    }

    #[test]
    fn looks_at_the_clock_again_at_least_every_half_hour() {
        assert_eq!(timer_seconds(Duration::ZERO), 1);
        assert_eq!(timer_seconds(Duration::from_millis(59_500)), 60);
        assert_eq!(timer_seconds(Duration::from_secs(60 * 60)), 30 * 60 + 1);
        assert_eq!(timer_seconds(Duration::MAX), 30 * 60 + 1);
    }

    #[test]
    fn the_wizard_keeps_the_answer_in_the_macos_values() {
        for intent in UsageIntent::ALL {
            assert_eq!(UsageIntent::parse(intent.raw()), Some(intent));
        }
        assert_eq!(UsageIntent::PersonalOss.raw(), PERSONAL_USE);
        assert_eq!(UsageIntent::PersonalOss.user_type(), "private");
        assert_eq!(UsageIntent::WorkSolo.user_type(), "business");
        assert_eq!(UsageIntent::Team.user_type(), "business");
        assert_eq!(UsageIntent::parse("enterprise"), Some(UsageIntent::Team));
        assert_eq!(UsageIntent::parse("someday"), None);
        // Home's hint follows the answer.
        assert!(!shows_license_hint(
            Some(&json!(UsageIntent::Team.raw())),
            false,
            false
        ));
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

    #[test]
    fn expires_every_key_whose_allowance_ran_out_when_the_keyring_fails() {
        let long_ago = Some(SystemTime::UNIX_EPOCH);
        let mut licenses = Licenses {
            commercial: tw_licensing::Record {
                status: Status::Active,
                entitlement: Some(Entitlement::Commercial {
                    tier: CommercialTier::Individual,
                    lifetime: false,
                }),
                last_checked: long_ago,
            },
            supporter: tw_licensing::Record {
                status: Status::Active,
                entitlement: Some(Entitlement::Supporter(SupporterTier::Gold)),
                last_checked: long_ago,
            },
            ..Licenses::default()
        };
        assert!(lapse_all(&mut licenses, SystemTime::now()));
        assert_eq!(licenses.commercial.status, Status::Expired);
        assert_eq!(licenses.supporter.status, Status::Expired);
        assert!(!lapse_all(&mut licenses, SystemTime::now()));
    }
}
