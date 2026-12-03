//! What a license key is: commercial or supporter, its tier, and what Polar's
//! benefit tells about it.

/// The two kinds of key. Each has its own place in the keyring and its own
/// status, so a supporter can also hold a commercial license, as on macOS
/// and Windows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kind {
    /// Individual, Team or Enterprise: non-GPL terms and Premium.
    Commercial,
    /// Bronze, Silver or Gold: a thank-you that unlocks no feature.
    Supporter,
}

impl Kind {
    pub const ALL: [Kind; 2] = [Kind::Commercial, Kind::Supporter];

    /// The keyring entry of the key and its activation, named like the
    /// macOS app's Keychain accounts.
    pub fn secret_entry(self) -> &'static str {
        match self {
            Kind::Commercial => "polar-license",
            Kind::Supporter => "polar-supporter",
        }
    }
}

/// Where a key stands on this device, with the macOS app's values in
/// `settings.json`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Status {
    /// No key is activated.
    #[default]
    Unlicensed,
    /// Activated, and the last check found it valid in time.
    Active,
    /// Activated, but revoked, or not checked successfully for too long.
    Expired,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Unlicensed => "unlicensed",
            Status::Active => "polar_active",
            Status::Expired => "polar_expired",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        [Status::Unlicensed, Status::Active, Status::Expired]
            .into_iter()
            .find(|status| status.as_str() == text)
    }
}

/// The plans of the commercial license.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommercialTier {
    Individual,
    Team,
    Enterprise,
}

impl CommercialTier {
    pub fn as_str(self) -> &'static str {
        match self {
            CommercialTier::Individual => "individual",
            CommercialTier::Team => "team",
            CommercialTier::Enterprise => "enterprise",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        [
            CommercialTier::Individual,
            CommercialTier::Team,
            CommercialTier::Enterprise,
        ]
        .into_iter()
        .find(|tier| tier.as_str() == text)
    }

    /// How many devices the plan activates at once, as the plans say.
    pub fn device_limit(self) -> u32 {
        match self {
            CommercialTier::Individual => 3,
            CommercialTier::Team => 10,
            CommercialTier::Enterprise => 50,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SupporterTier {
    Bronze,
    Silver,
    Gold,
}

impl SupporterTier {
    pub fn as_str(self) -> &'static str {
        match self {
            SupporterTier::Bronze => "bronze",
            SupporterTier::Silver => "silver",
            SupporterTier::Gold => "gold",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        [
            SupporterTier::Bronze,
            SupporterTier::Silver,
            SupporterTier::Gold,
        ]
        .into_iter()
        .find(|tier| tier.as_str() == text)
    }
}

/// What an activated key gives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Entitlement {
    /// `lifetime` for a license bought once, which has no end date.
    Commercial {
        tier: CommercialTier,
        lifetime: bool,
    },
    Supporter(SupporterTier),
}

impl Entitlement {
    pub fn kind(self) -> Kind {
        match self {
            Entitlement::Commercial { .. } => Kind::Commercial,
            Entitlement::Supporter(_) => Kind::Supporter,
        }
    }

    /// What the key's Polar benefit gives; `None` for a benefit TypeWhisper
    /// does not sell. A key without an end date is a lifetime license.
    pub fn from_benefit(benefit_id: &str, expires: bool) -> Option<Self> {
        let id = benefit_id.trim().to_ascii_lowercase();
        if let Some((_, tier)) = COMMERCIAL_BENEFITS.iter().find(|(known, _)| *known == id) {
            return Some(Entitlement::Commercial {
                tier: *tier,
                lifetime: !expires,
            });
        }
        SUPPORTER_BENEFITS
            .iter()
            .find(|(known, _)| *known == id)
            .map(|(_, tier)| Entitlement::Supporter(*tier))
    }
}

/// The benefits of TypeWhisper's products in Polar. Each plan has one for
/// its subscriptions and one for the lifetime purchase.
const COMMERCIAL_BENEFITS: &[(&str, CommercialTier)] = &[
    (
        "a4c0b152-0b91-4588-b8f8-779870affba9",
        CommercialTier::Individual,
    ),
    (
        "4eb5fa60-ed43-475d-a9b1-c837e67307e5",
        CommercialTier::Individual,
    ),
    ("5138b20a-57ba-48aa-a664-2139cd6df0de", CommercialTier::Team),
    ("afc8fac1-0e8f-4bb7-a1bc-60c8250b9923", CommercialTier::Team),
    (
        "40b82917-f74e-4cc3-8165-937f1f47b294",
        CommercialTier::Enterprise,
    ),
    (
        "1857c2ed-3f80-4a8a-93c7-c1d67e02db2e",
        CommercialTier::Enterprise,
    ),
];

const SUPPORTER_BENEFITS: &[(&str, SupporterTier)] = &[
    (
        "d3eef5ed-bc8c-469d-809b-79fdfe5fc8e8",
        SupporterTier::Bronze,
    ),
    (
        "9ca12e41-b407-4368-9745-76b72ff2c7c2",
        SupporterTier::Silver,
    ),
    ("0c695b7a-2f3a-4797-81c7-1410dbb76cc2", SupporterTier::Gold),
];

/// A key as Settings shows it, without giving it away:
/// `TYPEWHISPER-••••-1A2B`, the part before the first dash and the last four
/// characters, as on macOS. Short keys show only the dots.
pub fn masked_key(key: &str) -> String {
    const DOTS: &str = "••••";
    let key = key.trim();
    let chars: Vec<char> = key.chars().collect();
    if chars.len() <= 8 {
        return DOTS.to_owned();
    }
    let suffix: String = chars[chars.len() - 4..].iter().collect();
    if let Some(dash) = chars.iter().position(|&c| c == '-')
        && (1..=16).contains(&dash)
        && chars.len() - dash > 5
    {
        let prefix: String = chars[..dash].iter().collect();
        return format!("{prefix}-{DOTS}-{suffix}");
    }
    format!("{DOTS}{suffix}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_macos_values() {
        for status in [Status::Unlicensed, Status::Active, Status::Expired] {
            assert_eq!(Status::parse(status.as_str()), Some(status));
        }
        assert_eq!(Status::Active.as_str(), "polar_active");
        assert_eq!(Status::Expired.as_str(), "polar_expired");
        assert_eq!(Status::parse("active"), None);
        assert_eq!(
            CommercialTier::parse("enterprise"),
            Some(CommercialTier::Enterprise)
        );
        assert_eq!(SupporterTier::parse("gold"), Some(SupporterTier::Gold));
        assert_eq!(SupporterTier::parse("Gold"), None);
        assert_eq!(Kind::Commercial.secret_entry(), "polar-license");
        assert_eq!(Kind::Supporter.secret_entry(), "polar-supporter");
    }

    #[test]
    fn tells_the_plan_from_the_benefit() {
        assert_eq!(
            Entitlement::from_benefit("a4c0b152-0b91-4588-b8f8-779870affba9", true),
            Some(Entitlement::Commercial {
                tier: CommercialTier::Individual,
                lifetime: false
            })
        );
        // The lifetime products have their own benefits, without an end date.
        assert_eq!(
            Entitlement::from_benefit("AFC8FAC1-0E8F-4BB7-A1BC-60C8250B9923 ", false),
            Some(Entitlement::Commercial {
                tier: CommercialTier::Team,
                lifetime: true
            })
        );
        assert_eq!(
            Entitlement::from_benefit("0c695b7a-2f3a-4797-81c7-1410dbb76cc2", false),
            Some(Entitlement::Supporter(SupporterTier::Gold))
        );
        assert_eq!(
            Entitlement::from_benefit("00000000-0000-4000-8000-000000000000", false),
            None
        );
        assert_eq!(CommercialTier::Team.device_limit(), 10);
    }

    #[test]
    fn masks_keys_like_the_macos_app() {
        assert_eq!(
            masked_key("TYPEWHISPER-ABCD-EFGH-1A2B"),
            "TYPEWHISPER-••••-1A2B"
        );
        assert_eq!(masked_key(" ABCDEFGH1A2B "), "••••1A2B");
        assert_eq!(masked_key("ABCD-1A2B"), "••••1A2B");
        assert_eq!(masked_key("short"), "••••");
        assert_eq!(masked_key("-ABCDEFGH1A2B"), "••••1A2B");
    }
}
