//! What the app knows about its licenses between checks, and how each check
//! changes it.
//!
//! The status lives in `settings.json` under the macOS app's keys, the key
//! itself in the keyring. So the License page and every gate can tell the
//! status while the keyring is locked, and a keyring that cannot be read is
//! never taken for a missing license.

use std::time::{Duration, SystemTime};

use serde_json::Value;

use crate::clock;
use crate::model::{CommercialTier, Entitlement, Kind, Status, SupporterTier};
use crate::polar::{Error, Validation};
use crate::retirements::Left;

/// The settings keys, the macOS app's.
pub mod keys {
    pub const LICENSE_STATUS: &str = "licenseStatus";
    pub const LICENSE_TIER: &str = "licenseTier";
    pub const LICENSE_IS_LIFETIME: &str = "licenseIsLifetime";
    pub const LAST_LICENSE_VALIDATION: &str = "lastLicenseValidation";
    pub const SUPPORTER_STATUS: &str = "supporterStatus";
    pub const SUPPORTER_TIER: &str = "supporterTier";
    pub const LAST_SUPPORTER_VALIDATION: &str = "lastSupporterValidation";
    /// Linux only: when the activations that new keys replaced, which wait
    /// in the keyring, are tried again.
    pub const RETIREMENTS_DUE: &str = "licenseRetirementsDue";
}

/// How often an active commercial license is checked, as on macOS and
/// Windows.
pub const COMMERCIAL_INTERVAL: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// Supporter keys unlock nothing, so they are checked less often.
pub const SUPPORTER_INTERVAL: Duration = Duration::from_secs(30 * 24 * 60 * 60);
/// How long after its check became due a license stays active while Polar
/// cannot be reached: 37 days without a successful check for a commercial
/// license, 60 for a supporter key.
pub const OFFLINE_ALLOWANCE: Duration = Duration::from_secs(30 * 24 * 60 * 60);
/// A check time further ahead of the clock was not written by a check and
/// counts as none.
pub const CLOCK_SKEW: Duration = Duration::from_secs(5 * 60);
/// How long replaced activations that Polar did not end wait for the next
/// try, the longest wait of the macOS app.
pub const RETIREMENT_RETRY: Duration = Duration::from_secs(24 * 60 * 60);
/// How long activations that a pass had no room for wait for the next one,
/// the shortest wait of the macOS app.
pub const RETIREMENT_NEXT_PASS: Duration = Duration::from_secs(60 * 60);

/// One kind of key on this device.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Record {
    pub status: Status,
    /// What the key gives. An expired license keeps it when it lapsed
    /// offline, so the next successful check restores it as it was.
    pub entitlement: Option<Entitlement>,
    /// The last check that got an answer from Polar.
    pub last_checked: Option<SystemTime>,
}

impl Record {
    /// The last check time, unless it lies ahead of the clock.
    fn trusted_check(&self, now: SystemTime) -> Option<SystemTime> {
        self.last_checked
            .filter(|checked| *checked <= now + CLOCK_SKEW)
    }

    fn checked_within(&self, period: Duration, now: SystemTime) -> bool {
        self.trusted_check(now)
            .is_some_and(|checked| now.duration_since(checked).unwrap_or_default() <= period)
    }
}

/// What a check found, for the page to say.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Checked {
    /// Valid; the status and the tier are up to date.
    Confirmed,
    /// Polar answered, but the license is no longer granted.
    Revoked,
    /// Polar answered with a benefit TypeWhisper does not know, or one of
    /// the other kind of key.
    Unrecognized,
    /// Polar confirmed that the key or its activation is gone; the status is
    /// reset, and the app removes the key from the keyring.
    Forget,
    /// No usable answer. `lapsed` when this ended the offline allowance and
    /// the license is expired now.
    Failed { error: Error, lapsed: bool },
}

/// Both kinds of key.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Licenses {
    pub commercial: Record,
    pub supporter: Record,
    /// Replaced activations wait in the keyring to be ended; the next try
    /// is due then. Independent of the keys, so that it outlasts them.
    pub retirements_due: Option<SystemTime>,
}

impl Licenses {
    /// Reads the status from the settings, `get` giving a key's value.
    /// Values that do not fit count as missing.
    pub fn from_settings<'a>(get: impl Fn(&str) -> Option<&'a Value>) -> Self {
        let text = |key: &str| get(key).and_then(Value::as_str);
        let status = |key: &str| text(key).and_then(Status::parse).unwrap_or_default();
        let checked = |key: &str| text(key).and_then(clock::parse);
        let lifetime = get(keys::LICENSE_IS_LIFETIME)
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let commercial = Record {
            status: status(keys::LICENSE_STATUS),
            entitlement: text(keys::LICENSE_TIER)
                .and_then(CommercialTier::parse)
                .map(|tier| Entitlement::Commercial { tier, lifetime }),
            last_checked: checked(keys::LAST_LICENSE_VALIDATION),
        };
        let supporter = Record {
            status: status(keys::SUPPORTER_STATUS),
            entitlement: text(keys::SUPPORTER_TIER)
                .and_then(SupporterTier::parse)
                .map(Entitlement::Supporter),
            last_checked: checked(keys::LAST_SUPPORTER_VALIDATION),
        };
        Self {
            commercial,
            supporter,
            retirements_due: checked(keys::RETIREMENTS_DUE),
        }
    }

    /// The settings that hold the status, to write all at once. `Null`
    /// removes a key, as the macOS app removes a missing tier.
    pub fn to_settings(&self) -> Vec<(&'static str, Value)> {
        let checked = |record: &Record| {
            record
                .last_checked
                .map_or(Value::Null, |time| Value::String(clock::format(time)))
        };
        let (tier, lifetime) = match self.commercial.entitlement {
            Some(Entitlement::Commercial { tier, lifetime }) => {
                (Value::String(tier.as_str().to_owned()), lifetime)
            }
            _ => (Value::Null, false),
        };
        let supporter_tier = match self.supporter.entitlement {
            Some(Entitlement::Supporter(tier)) => Value::String(tier.as_str().to_owned()),
            _ => Value::Null,
        };
        vec![
            (keys::LICENSE_STATUS, self.commercial.status.as_str().into()),
            (keys::LICENSE_TIER, tier),
            (keys::LICENSE_IS_LIFETIME, Value::Bool(lifetime)),
            (keys::LAST_LICENSE_VALIDATION, checked(&self.commercial)),
            (
                keys::SUPPORTER_STATUS,
                self.supporter.status.as_str().into(),
            ),
            (keys::SUPPORTER_TIER, supporter_tier),
            (keys::LAST_SUPPORTER_VALIDATION, checked(&self.supporter)),
            (
                keys::RETIREMENTS_DUE,
                self.retirements_due
                    .map_or(Value::Null, |time| Value::String(clock::format(time))),
            ),
        ]
    }

    pub fn record(&self, kind: Kind) -> &Record {
        match kind {
            Kind::Commercial => &self.commercial,
            Kind::Supporter => &self.supporter,
        }
    }

    fn record_mut(&mut self, kind: Kind) -> &mut Record {
        match kind {
            Kind::Commercial => &mut self.commercial,
            Kind::Supporter => &mut self.supporter,
        }
    }

    /// Whether this device holds an active commercial license: Premium and
    /// the license terms.
    pub fn has_commercial(&self) -> bool {
        self.commercial.status == Status::Active
    }

    pub fn commercial_tier(&self) -> Option<CommercialTier> {
        match self.commercial.entitlement {
            Some(Entitlement::Commercial { tier, .. }) => Some(tier),
            _ => None,
        }
    }

    /// The supporter tier of an active supporter key.
    pub fn supporter_tier(&self) -> Option<SupporterTier> {
        match self.supporter.entitlement {
            Some(Entitlement::Supporter(tier)) if self.supporter.status == Status::Active => {
                Some(tier)
            }
            _ => None,
        }
    }

    /// Whether a key of this kind was activated here, valid or not, so that
    /// the keyring holds it.
    pub fn activated(&self, kind: Kind) -> bool {
        self.record(kind).status != Status::Unlicensed
    }

    /// Whether the key of this kind should be checked now: one that is not
    /// active at every chance, an active one once its interval passed.
    pub fn check_due(&self, kind: Kind, now: SystemTime) -> bool {
        let record = self.record(kind);
        match record.status {
            Status::Unlicensed => false,
            Status::Expired => true,
            Status::Active => !record.checked_within(interval(kind), now),
        }
    }

    /// Whether replaced activations wait to be ended and their next try is
    /// due. A time further ahead than a retry waits was not set by one.
    pub fn retirements_due(&self, now: SystemTime) -> bool {
        self.retirements_due
            .is_some_and(|due| due <= now || due > now + RETIREMENT_RETRY + CLOCK_SKEW)
    }

    /// How long until the next pass over replaced activations is due, for
    /// a timer: `None` while none waits, zero once it is due.
    pub fn retirements_wait(&self, now: SystemTime) -> Option<Duration> {
        let due = self.retirements_due?;
        if self.retirements_due(now) {
            return Some(Duration::ZERO);
        }
        Some(due.duration_since(now).unwrap_or_default())
    }

    /// Notes after a pass what it left to end: those Polar did not end wait
    /// a day, those the pass had no room for an hour.
    pub fn retirements_left(&mut self, left: Left, now: SystemTime) {
        self.retirements_due = match left {
            Left::Nothing => None,
            Left::Failed => Some(now + RETIREMENT_RETRY),
            Left::Untried => Some(now + RETIREMENT_NEXT_PASS),
        };
    }

    /// Notes activations added to end later, without a pass now: the next
    /// pass stays when it was, but comes a day later at the latest.
    pub fn retirements_added(&mut self, now: SystemTime) {
        let latest = now + RETIREMENT_RETRY;
        self.retirements_due = Some(self.retirements_due.map_or(latest, |due| due.min(latest)));
    }

    /// Records a key that was just activated and validated.
    pub fn activate(&mut self, entitlement: Entitlement, now: SystemTime) {
        *self.record_mut(entitlement.kind()) = Record {
            status: Status::Active,
            entitlement: Some(entitlement),
            last_checked: Some(now),
        };
    }

    /// Forgets the key of this kind, after it was deactivated or Polar
    /// confirmed that it is gone.
    pub fn forget(&mut self, kind: Kind) {
        *self.record_mut(kind) = Record::default();
    }

    /// Expires the active key of `kind` once its offline allowance ran out,
    /// as after a check without a usable answer, also one that could not read
    /// the key from the keyring. The key and its tier stay, so it can still be
    /// deactivated and the next answer makes it active again. True when it
    /// lapsed now.
    pub fn lapse(&mut self, kind: Kind, now: SystemTime) -> bool {
        let record = self.record_mut(kind);
        // Failed checks never move the check time, so the allowance counts
        // from the last answer.
        let lapsed = record.status == Status::Active
            && !record.checked_within(interval(kind) + OFFLINE_ALLOWANCE, now);
        if lapsed {
            record.status = Status::Expired;
        }
        lapsed
    }

    /// Applies the answer to a check of the stored key of `kind`.
    pub fn apply_check(
        &mut self,
        kind: Kind,
        result: Result<Validation, Error>,
        now: SystemTime,
    ) -> Checked {
        let validation = match result {
            Ok(validation) => validation,
            Err(Error::NotFound) => {
                self.forget(kind);
                return Checked::Forget;
            }
            Err(error) => {
                let lapsed = self.lapse(kind, now);
                return Checked::Failed { error, lapsed };
            }
        };
        let record = self.record_mut(kind);
        record.last_checked = Some(now);
        if !validation.granted() {
            record.status = Status::Expired;
            record.entitlement = None;
            return Checked::Revoked;
        }
        match validation.entitlement() {
            Some(entitlement) if entitlement.kind() == kind => {
                record.status = Status::Active;
                record.entitlement = Some(entitlement);
                Checked::Confirmed
            }
            // A benefit's kind does not change; such an answer is kept from
            // unlocking anything, but the key stays to be deactivated.
            _ => {
                record.status = Status::Expired;
                record.entitlement = None;
                Checked::Unrecognized
            }
        }
    }
}

/// How often an active key of this kind is checked.
pub fn interval(kind: Kind) -> Duration {
    match kind {
        Kind::Commercial => COMMERCIAL_INTERVAL,
        Kind::Supporter => SUPPORTER_INTERVAL,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::time::UNIX_EPOCH;

    use super::*;

    const DAY: Duration = Duration::from_secs(24 * 60 * 60);
    const TEAM: &str = "5138b20a-57ba-48aa-a664-2139cd6df0de";
    const GOLD: &str = "0c695b7a-2f3a-4797-81c7-1410dbb76cc2";

    fn now() -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(1_764_754_867)
    }

    fn granted(benefit: &str, expires: bool) -> Validation {
        Validation {
            status: "granted".to_owned(),
            benefit_id: Some(benefit.to_owned()),
            expires_at: expires.then(|| "2027-01-03T00:00:00Z".to_owned()),
            ..Validation::default()
        }
    }

    fn team(lifetime: bool) -> Entitlement {
        Entitlement::Commercial {
            tier: CommercialTier::Team,
            lifetime,
        }
    }

    fn active(checked: SystemTime) -> Licenses {
        let mut licenses = Licenses::default();
        licenses.activate(team(false), checked);
        licenses
    }

    fn round_trip(licenses: &Licenses) -> Licenses {
        let stored: HashMap<&str, Value> = licenses
            .to_settings()
            .into_iter()
            .filter(|(_, value)| !value.is_null())
            .collect();
        Licenses::from_settings(|key| stored.get(key))
    }

    #[test]
    fn keeps_the_status_in_the_macos_settings() {
        let mut licenses = Licenses::default();
        licenses.activate(team(true), now());
        licenses.activate(Entitlement::Supporter(SupporterTier::Gold), now());
        let settings: HashMap<&str, Value> = licenses.to_settings().into_iter().collect();
        assert_eq!(settings[keys::LICENSE_STATUS], "polar_active");
        assert_eq!(settings[keys::LICENSE_TIER], "team");
        assert_eq!(settings[keys::LICENSE_IS_LIFETIME], true);
        assert_eq!(
            settings[keys::LAST_LICENSE_VALIDATION],
            "2025-12-03T09:41:07Z"
        );
        assert_eq!(settings[keys::SUPPORTER_STATUS], "polar_active");
        assert_eq!(settings[keys::SUPPORTER_TIER], "gold");
        assert_eq!(round_trip(&licenses), licenses);

        // Forgetting removes the tier and the check time.
        licenses.forget(Kind::Commercial);
        let settings: HashMap<&str, Value> = licenses.to_settings().into_iter().collect();
        assert_eq!(settings[keys::LICENSE_STATUS], "unlicensed");
        assert!(settings[keys::LICENSE_TIER].is_null());
        assert!(settings[keys::LAST_LICENSE_VALIDATION].is_null());
        assert_eq!(round_trip(&licenses), licenses);
    }

    #[test]
    fn tries_replaced_activations_again_a_day_later() {
        let mut licenses = Licenses::default();
        assert!(!licenses.retirements_due(now()));
        licenses.retirements_left(Left::Failed, now());
        assert_eq!(round_trip(&licenses), licenses);
        assert!(!licenses.retirements_due(now() + DAY / 2));
        assert!(licenses.retirements_due(now() + DAY));
        // A clock set back does not hold the next try off for long.
        assert!(licenses.retirements_due(now() - 2 * DAY));
        // It outlasts the key it came with.
        licenses.forget(Kind::Commercial);
        assert!(licenses.retirements_due(now() + DAY));
        licenses.retirements_left(Left::Nothing, now());
        assert!(!licenses.retirements_due(now() + DAY));
        let settings: HashMap<&str, Value> = licenses.to_settings().into_iter().collect();
        assert!(settings[keys::RETIREMENTS_DUE].is_null());
    }

    #[test]
    fn tries_activations_a_pass_had_no_room_for_an_hour_later() {
        let hour = Duration::from_secs(60 * 60);
        let mut licenses = Licenses::default();
        licenses.retirements_left(Left::Untried, now());
        assert!(!licenses.retirements_due(now() + hour / 2));
        assert!(licenses.retirements_due(now() + hour));
    }

    #[test]
    fn tells_a_timer_how_long_until_the_next_pass() {
        let hour = Duration::from_secs(60 * 60);
        let mut licenses = Licenses::default();
        assert_eq!(licenses.retirements_wait(now()), None);
        licenses.retirements_left(Left::Untried, now());
        assert_eq!(licenses.retirements_wait(now()), Some(hour));
        assert_eq!(
            licenses.retirements_wait(now() + hour / 4),
            Some(hour * 3 / 4)
        );
        assert_eq!(
            licenses.retirements_wait(now() + 2 * hour),
            Some(Duration::ZERO)
        );
        licenses.retirements_left(Left::Failed, now());
        assert_eq!(licenses.retirements_wait(now()), Some(DAY));
        // A time from a clock that ran ahead is due now.
        licenses.retirements_due = Some(now() + 10 * DAY);
        assert_eq!(licenses.retirements_wait(now()), Some(Duration::ZERO));
        licenses.retirements_left(Left::Nothing, now());
        assert_eq!(licenses.retirements_wait(now()), None);
    }

    #[test]
    fn keeps_the_next_pass_when_activations_are_added() {
        let hour = Duration::from_secs(60 * 60);
        let mut licenses = Licenses::default();
        // Added to an empty list: a day later.
        licenses.retirements_added(now());
        assert_eq!(licenses.retirements_due, Some(now() + DAY));
        // An earlier pass stays, also one that is due already.
        licenses.retirements_left(Left::Untried, now());
        licenses.retirements_added(now());
        assert_eq!(licenses.retirements_due, Some(now() + hour));
        licenses.retirements_added(now() + 2 * hour);
        assert_eq!(licenses.retirements_due, Some(now() + hour));
        // A time set by a clock that ran ahead does not hold it off.
        licenses.retirements_due = Some(now() + 10 * DAY);
        licenses.retirements_added(now());
        assert_eq!(licenses.retirements_due, Some(now() + DAY));
    }

    #[test]
    fn reads_missing_or_odd_settings_as_unlicensed() {
        let odd: HashMap<&str, Value> = [
            (keys::LICENSE_STATUS, Value::from("active")),
            (keys::LICENSE_TIER, Value::from(3)),
            (keys::LAST_LICENSE_VALIDATION, Value::from("yesterday")),
        ]
        .into_iter()
        .collect();
        let licenses = Licenses::from_settings(|key| odd.get(key));
        assert_eq!(licenses, Licenses::default());
        assert!(!licenses.activated(Kind::Commercial));
        assert!(!licenses.check_due(Kind::Commercial, now()));
    }

    #[test]
    fn checks_active_keys_after_their_interval() {
        let licenses = active(now() - 7 * DAY + Duration::from_secs(60));
        assert!(!licenses.check_due(Kind::Commercial, now()));
        assert!(licenses.check_due(Kind::Commercial, now() + Duration::from_secs(120)));
        // A check time from the future is no check.
        assert!(!active(now() + Duration::from_secs(60)).check_due(Kind::Commercial, now()));
        assert!(active(now() + DAY).check_due(Kind::Commercial, now()));

        let mut supporter = Licenses::default();
        supporter.activate(
            Entitlement::Supporter(SupporterTier::Bronze),
            now() - 20 * DAY,
        );
        assert!(!supporter.check_due(Kind::Supporter, now()));
        assert!(supporter.check_due(Kind::Supporter, now() + 11 * DAY));
    }

    #[test]
    fn checks_an_expired_key_at_every_chance() {
        let mut licenses = active(now());
        licenses.commercial.status = Status::Expired;
        assert!(licenses.check_due(Kind::Commercial, now()));
    }

    #[test]
    fn confirms_a_valid_key_and_updates_its_tier() {
        let mut licenses = active(now() - 8 * DAY);
        let checked = licenses.apply_check(Kind::Commercial, Ok(granted(TEAM, false)), now());
        assert_eq!(checked, Checked::Confirmed);
        assert_eq!(licenses.commercial.status, Status::Active);
        assert_eq!(licenses.commercial.entitlement, Some(team(true)));
        assert_eq!(licenses.commercial.last_checked, Some(now()));
    }

    #[test]
    fn stays_active_offline_for_thirty_days_after_the_check_was_due() {
        let mut licenses = active(now() - 36 * DAY);
        let checked = licenses.apply_check(
            Kind::Commercial,
            Err(Error::Network("offline".into())),
            now(),
        );
        assert_eq!(
            checked,
            Checked::Failed {
                error: Error::Network("offline".into()),
                lapsed: false
            }
        );
        assert_eq!(licenses.commercial.status, Status::Active);
        // The check time stays, so the allowance counts from the last answer.
        assert_eq!(licenses.commercial.last_checked, Some(now() - 36 * DAY));

        let later = now() + 2 * DAY;
        let checked = licenses.apply_check(Kind::Commercial, Err(Error::Status(503)), later);
        assert!(matches!(checked, Checked::Failed { lapsed: true, .. }));
        assert_eq!(licenses.commercial.status, Status::Expired);
        // The key and its tier stay; the next answer makes it active again.
        assert_eq!(licenses.commercial.entitlement, Some(team(false)));
        let checked = licenses.apply_check(Kind::Commercial, Ok(granted(TEAM, true)), later);
        assert_eq!(checked, Checked::Confirmed);
        assert_eq!(licenses.commercial.status, Status::Active);
    }

    #[test]
    fn lapses_without_a_check_once_the_allowance_ran_out() {
        // As when the keyring cannot be read, so that no check is made.
        let mut licenses = active(now() - 36 * DAY);
        assert!(!licenses.lapse(Kind::Commercial, now()));
        assert_eq!(licenses.commercial.status, Status::Active);
        assert!(licenses.lapse(Kind::Commercial, now() + 2 * DAY));
        assert_eq!(licenses.commercial.status, Status::Expired);
        assert_eq!(licenses.commercial.entitlement, Some(team(false)));
        assert_eq!(licenses.commercial.last_checked, Some(now() - 36 * DAY));
        assert!(licenses.activated(Kind::Commercial));
        // Once expired, nothing lapses again; a key that is not there neither.
        assert!(!licenses.lapse(Kind::Commercial, now() + 3 * DAY));
        assert!(!licenses.lapse(Kind::Supporter, now() + 400 * DAY));
        assert_eq!(licenses.supporter, Record::default());
    }

    #[test]
    fn gives_supporter_keys_sixty_days_offline() {
        let mut licenses = Licenses::default();
        licenses.activate(
            Entitlement::Supporter(SupporterTier::Gold),
            now() - 59 * DAY,
        );
        let checked = licenses.apply_check(Kind::Supporter, Err(Error::Network("x".into())), now());
        assert!(matches!(checked, Checked::Failed { lapsed: false, .. }));
        let checked = licenses.apply_check(
            Kind::Supporter,
            Err(Error::Network("x".into())),
            now() + 2 * DAY,
        );
        assert!(matches!(checked, Checked::Failed { lapsed: true, .. }));
        assert_eq!(licenses.supporter_tier(), None);
    }

    #[test]
    fn treats_a_check_time_from_the_future_as_none_offline() {
        let mut licenses = active(now() + 400 * DAY);
        let checked = licenses.apply_check(Kind::Commercial, Err(Error::Unsupported), now());
        assert!(matches!(checked, Checked::Failed { lapsed: true, .. }));
    }

    #[test]
    fn keeps_everything_when_polar_no_longer_takes_the_api_version() {
        let mut licenses = active(now() - 8 * DAY);
        let before = licenses;
        let checked = licenses.apply_check(Kind::Commercial, Err(Error::Unsupported), now());
        assert_eq!(
            checked,
            Checked::Failed {
                error: Error::Unsupported,
                lapsed: false
            }
        );
        assert_eq!(licenses, before);
    }

    #[test]
    fn forgets_a_key_polar_confirmed_gone() {
        let mut licenses = active(now() - 8 * DAY);
        licenses.activate(Entitlement::Supporter(SupporterTier::Silver), now());
        let checked = licenses.apply_check(Kind::Commercial, Err(Error::NotFound), now());
        assert_eq!(checked, Checked::Forget);
        assert_eq!(licenses.commercial, Record::default());
        // The other kind is not touched.
        assert_eq!(licenses.supporter_tier(), Some(SupporterTier::Silver));
    }

    #[test]
    fn expires_a_revoked_or_unknown_key_but_keeps_it_for_deactivation() {
        let mut licenses = active(now() - 8 * DAY);
        let revoked = Validation {
            status: "revoked".to_owned(),
            ..granted(TEAM, false)
        };
        assert_eq!(
            licenses.apply_check(Kind::Commercial, Ok(revoked), now()),
            Checked::Revoked
        );
        assert_eq!(licenses.commercial.status, Status::Expired);
        assert_eq!(licenses.commercial.entitlement, None);
        assert!(licenses.activated(Kind::Commercial));

        let mut licenses = active(now() - 8 * DAY);
        assert_eq!(
            licenses.apply_check(Kind::Commercial, Ok(granted(GOLD, false)), now()),
            Checked::Unrecognized
        );
        assert!(!licenses.has_commercial());
        assert_eq!(licenses.supporter, Record::default());
    }
}
