//! Which spoken punctuation an engine, model and language get, as the macOS
//! app's `DictationPunctuationProfileStore` and `PunctuationStrategyResolver`.
//! The profiles are saved under the macOS key, in its format.

use serde_json::{Map, Value};

use crate::postprocessing::language_code;

/// The Parakeet plugin, which the macOS app suggests the default for in German.
const PARAKEET: &str = "com.typewhisper.parakeet";

/// Seconds from 1970 to 2001, the start of the macOS app's dates.
const MAC_EPOCH_OFFSET: f64 = 978_307_200.0;

/// What happens to spoken punctuation commands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Strategy {
    /// The engine's text stays as it is.
    NativeOnly,
    /// Only text with a spoken command changes.
    Automatic,
    /// The rules always apply.
    FallbackOnly,
}

impl Strategy {
    pub const ALL: [Self; 3] = [Self::NativeOnly, Self::Automatic, Self::FallbackOnly];

    fn key(self) -> &'static str {
        match self {
            Self::NativeOnly => "nativeOnly",
            Self::Automatic => "automatic",
            Self::FallbackOnly => "fallbackOnly",
        }
    }

    fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.key() == key)
    }
}

/// What is known about an engine's own punctuation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verification {
    Unknown,
    /// The app suggests the default for this engine.
    VendorHint,
    /// The user found that the engine writes punctuation itself.
    UserVerifiedGood,
    /// The user found that the engine needs the rules.
    UserVerifiedBad,
}

impl Verification {
    const ALL: [Self; 4] = [
        Self::Unknown,
        Self::VendorHint,
        Self::UserVerifiedGood,
        Self::UserVerifiedBad,
    ];

    fn key(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::VendorHint => "vendorHint",
            Self::UserVerifiedGood => "userVerifiedGood",
            Self::UserVerifiedBad => "userVerifiedBad",
        }
    }

    fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|s| s.key() == key)
    }
}

/// The punctuation choice for one engine, model and language.
#[derive(Clone, Debug, PartialEq)]
pub struct Profile {
    pub engine_id: String,
    pub model_id: Option<String>,
    pub language_code: String,
    pub default_strategy: Strategy,
    pub user_override: Option<Strategy>,
    pub verification: Verification,
    /// Seconds since 2001-01-01 UTC, as the macOS app saves dates.
    pub last_verified_at: Option<f64>,
}

impl Profile {
    pub fn strategy(&self) -> Strategy {
        self.user_override.unwrap_or(self.default_strategy)
    }

    fn matches(&self, engine_id: &str, model_id: Option<&str>, language_code: &str) -> bool {
        self.engine_id == engine_id
            && self.model_id.as_deref() == model_id
            && self.language_code == language_code
    }

    fn from_value(value: &Value) -> Option<Self> {
        let optional_string = |key: &str| match value.get(key) {
            None | Some(Value::Null) => Some(None),
            Some(Value::String(text)) => Some(Some(text.clone())),
            Some(_) => None,
        };
        let user_override = match optional_string("userOverride")? {
            Some(key) => Some(Strategy::from_key(&key)?),
            None => None,
        };
        let last_verified_at = match value.get("lastVerifiedAt") {
            None | Some(Value::Null) => None,
            Some(date) => Some(date.as_f64()?),
        };
        Some(Self {
            engine_id: value.get("engineId")?.as_str()?.to_owned(),
            model_id: optional_string("modelId")?,
            language_code: value.get("languageCode")?.as_str()?.to_owned(),
            default_strategy: Strategy::from_key(value.get("defaultStrategy")?.as_str()?)?,
            user_override,
            verification: Verification::from_key(value.get("verificationState")?.as_str()?)?,
            last_verified_at,
        })
    }

    /// The macOS format, which leaves out the values that are not set.
    fn to_value(&self) -> Value {
        let mut map = Map::new();
        map.insert("engineId".into(), self.engine_id.clone().into());
        if let Some(model_id) = &self.model_id {
            map.insert("modelId".into(), model_id.clone().into());
        }
        map.insert("languageCode".into(), self.language_code.clone().into());
        map.insert("defaultStrategy".into(), self.default_strategy.key().into());
        if let Some(user_override) = self.user_override {
            map.insert("userOverride".into(), user_override.key().into());
        }
        map.insert("verificationState".into(), self.verification.key().into());
        if let Some(date) = self.last_verified_at {
            map.insert("lastVerifiedAt".into(), date.into());
        }
        Value::Object(map)
    }
}

/// The strategy a dictation gets, and the profile it comes from.
#[derive(Clone, Debug, PartialEq)]
pub struct Resolved {
    pub language_code: String,
    pub strategy: Strategy,
    pub profile: Profile,
}

/// The saved profiles. Entries the app cannot read are left out.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Profiles(Vec<Profile>);

impl Profiles {
    pub fn from_value(value: Option<&Value>) -> Self {
        let profiles = value
            .and_then(Value::as_array)
            .map(|list| list.iter().filter_map(Profile::from_value).collect())
            .unwrap_or_default();
        Self(profiles)
    }

    pub fn to_value(&self) -> Value {
        Value::Array(self.0.iter().map(Profile::to_value).collect())
    }

    fn find(&self, engine_id: &str, model_id: Option<&str>, language: &str) -> Option<&Profile> {
        let language = language_code(language)?;
        self.0
            .iter()
            .find(|p| p.matches(engine_id, model_id, &language))
    }

    /// The strategy for a dictation with this engine and model. The
    /// configured language counts before the detected one; without either
    /// there is none, as on macOS.
    pub fn resolve(
        &self,
        engine_id: Option<&str>,
        model_id: Option<&str>,
        configured_language: Option<&str>,
        detected_language: Option<&str>,
    ) -> Option<Resolved> {
        let engine_id = engine_id?;
        let language = language_code(configured_language.or(detected_language)?)?;
        let default = default_profile(engine_id, model_id, &language);
        let profile = match self.find(engine_id, model_id, &language) {
            Some(stored) => Profile {
                default_strategy: default.default_strategy,
                ..stored.clone()
            },
            None => default,
        };
        Some(Resolved {
            language_code: language,
            strategy: profile.strategy(),
            profile,
        })
    }

    /// Saves the user's strategy for an engine, model and language; `now` is
    /// the time in seconds since 1970, for a verification date.
    #[allow(clippy::too_many_arguments)]
    pub fn save_user_override(
        &mut self,
        engine_id: &str,
        model_id: Option<&str>,
        language: &str,
        default_strategy: Strategy,
        strategy: Strategy,
        verification: Option<Verification>,
        update_verification_date: bool,
        now: f64,
    ) {
        let Some(language) = language_code(language) else {
            return;
        };
        let mut profile = self
            .find(engine_id, model_id, &language)
            .cloned()
            .unwrap_or_else(|| Profile {
                engine_id: engine_id.to_owned(),
                model_id: model_id.map(str::to_owned),
                language_code: language.clone(),
                default_strategy,
                user_override: None,
                verification: verification.unwrap_or(Verification::Unknown),
                last_verified_at: None,
            });
        profile.default_strategy = default_strategy;
        profile.user_override = Some(strategy);
        if let Some(verification) = verification {
            profile.verification = verification;
        }
        if update_verification_date {
            profile.last_verified_at = Some(now - MAC_EPOCH_OFFSET);
        }
        match self
            .0
            .iter_mut()
            .find(|p| p.matches(engine_id, model_id, &language))
        {
            Some(stored) => *stored = profile,
            None => self.0.push(profile),
        }
    }
}

/// The macOS settings save a choice in the sheet or the picker with: Native
/// counts as verified good, Fallback as verified bad.
pub fn inferred_verification(strategy: Strategy, current: Verification) -> Verification {
    match strategy {
        Strategy::NativeOnly => Verification::UserVerifiedGood,
        Strategy::FallbackOnly => Verification::UserVerifiedBad,
        Strategy::Automatic => current,
    }
}

fn default_profile(engine_id: &str, model_id: Option<&str>, language: &str) -> Profile {
    let verification = if engine_id == PARAKEET && language == "de" {
        Verification::VendorHint
    } else {
        Verification::Unknown
    };
    Profile {
        engine_id: engine_id.to_owned(),
        model_id: model_id.map(str::to_owned),
        language_code: language.to_owned(),
        default_strategy: Strategy::Automatic,
        user_override: None,
        verification,
        last_verified_at: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolver_uses_user_override_over_default() {
        let mut profiles = Profiles::default();
        profiles.save_user_override(
            PARAKEET,
            Some("v3"),
            "de-DE",
            Strategy::Automatic,
            Strategy::FallbackOnly,
            Some(Verification::UserVerifiedBad),
            false,
            0.0,
        );

        let resolved = profiles
            .resolve(Some(PARAKEET), Some("v3"), Some("de-DE"), None)
            .unwrap();
        assert_eq!(resolved.language_code, "de");
        assert_eq!(resolved.strategy, Strategy::FallbackOnly);
        assert_eq!(resolved.profile.verification, Verification::UserVerifiedBad);
        assert_eq!(resolved.profile.last_verified_at, None);
    }

    #[test]
    fn resolver_provides_vendor_hint_for_parakeet_german() {
        let resolved = Profiles::default()
            .resolve(Some(PARAKEET), Some("v3"), Some("de"), None)
            .unwrap();
        assert_eq!(resolved.strategy, Strategy::Automatic);
        assert_eq!(resolved.profile.verification, Verification::VendorHint);
    }

    #[test]
    fn resolver_needs_an_engine_and_a_language() {
        let profiles = Profiles::default();
        assert_eq!(profiles.resolve(None, None, Some("de"), None), None);
        assert_eq!(profiles.resolve(Some(PARAKEET), None, None, None), None);
        assert_eq!(
            profiles.resolve(Some(PARAKEET), None, Some(""), Some("de")),
            None
        );
    }

    #[test]
    fn configured_language_counts_before_the_detected_one() {
        let resolved = Profiles::default()
            .resolve(Some(PARAKEET), None, None, Some("de_DE"))
            .unwrap();
        assert_eq!(resolved.language_code, "de");
        let resolved = Profiles::default()
            .resolve(Some(PARAKEET), None, Some("en"), Some("de"))
            .unwrap();
        assert_eq!(resolved.language_code, "en");
        assert_eq!(resolved.profile.verification, Verification::Unknown);
    }

    #[test]
    fn profiles_are_per_engine_model_and_language() {
        let mut profiles = Profiles::default();
        profiles.save_user_override(
            "whisper",
            Some("base"),
            "it",
            Strategy::Automatic,
            Strategy::NativeOnly,
            Some(Verification::UserVerifiedGood),
            true,
            MAC_EPOCH_OFFSET + 5.0,
        );
        let strategy = |model: Option<&str>, language: &str| {
            profiles
                .resolve(Some("whisper"), model, Some(language), None)
                .unwrap()
                .strategy
        };
        assert_eq!(strategy(Some("base"), "it-IT"), Strategy::NativeOnly);
        assert_eq!(strategy(Some("small"), "it"), Strategy::Automatic);
        assert_eq!(strategy(None, "it"), Strategy::Automatic);
        assert_eq!(strategy(Some("base"), "de"), Strategy::Automatic);
        let resolved = profiles
            .resolve(Some("whisper"), Some("base"), Some("it"), None)
            .unwrap();
        assert_eq!(resolved.profile.last_verified_at, Some(5.0));
    }

    #[test]
    fn a_new_choice_replaces_the_saved_one() {
        let mut profiles = Profiles::default();
        for strategy in [Strategy::NativeOnly, Strategy::FallbackOnly] {
            profiles.save_user_override(
                "whisper",
                None,
                "en",
                Strategy::Automatic,
                strategy,
                None,
                false,
                0.0,
            );
        }
        assert_eq!(profiles.0.len(), 1);
        assert_eq!(profiles.0[0].strategy(), Strategy::FallbackOnly);
        assert_eq!(profiles.0[0].verification, Verification::Unknown);
    }

    #[test]
    fn profiles_keep_the_macos_format() {
        let saved = serde_json::json!([
            {
                "engineId": "parakeet",
                "modelId": "v3",
                "languageCode": "de",
                "defaultStrategy": "automatic",
                "userOverride": "fallbackOnly",
                "verificationState": "userVerifiedBad",
                "lastVerifiedAt": 786_000_000.5
            },
            {
                "engineId": "whisper",
                "languageCode": "en",
                "defaultStrategy": "automatic",
                "verificationState": "unknown"
            },
            { "engineId": "broken", "languageCode": "en", "defaultStrategy": "sometimes", "verificationState": "unknown" }
        ]);
        let profiles = Profiles::from_value(Some(&saved));
        assert_eq!(profiles.0.len(), 2);
        assert_eq!(profiles.0[1].model_id, None);
        assert_eq!(profiles.0[1].user_override, None);
        let written = profiles.to_value();
        assert_eq!(written[0], saved[0]);
        assert_eq!(written[1], saved[1]);
        assert_eq!(Profiles::from_value(Some(&written)), profiles);
    }

    #[test]
    fn unreadable_settings_give_no_profiles() {
        assert_eq!(Profiles::from_value(None), Profiles::default());
        assert_eq!(
            Profiles::from_value(Some(&serde_json::json!("x"))),
            Profiles::default()
        );
    }

    #[test]
    fn native_and_fallback_count_as_verified() {
        assert_eq!(
            inferred_verification(Strategy::NativeOnly, Verification::Unknown),
            Verification::UserVerifiedGood
        );
        assert_eq!(
            inferred_verification(Strategy::FallbackOnly, Verification::VendorHint),
            Verification::UserVerifiedBad
        );
        assert_eq!(
            inferred_verification(Strategy::Automatic, Verification::VendorHint),
            Verification::VendorHint
        );
    }
}
