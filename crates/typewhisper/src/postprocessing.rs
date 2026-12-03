//! What happens to a dictation's text between the engine and the paste, in
//! the order of the macOS app's `PostProcessingPipeline`. The app-aware
//! formatting follows when the text is pasted, see `formatting`.

mod normalization;
mod numbers;
pub mod punctuation;
mod short_phrases;

use tw_platform::settings::{self, Settings};

use punctuation::profiles::Profiles;

/// The smallest number that becomes digits when the setting holds none, or
/// one the macOS app does not offer.
pub const DEFAULT_MINIMUM_NUMBER: u64 = 10;
/// The thresholds of "Convert numbers to digits": always, 10 and above, 100
/// and above.
pub const MINIMUM_NUMBERS: [u64; 3] = [0, 10, 100];

/// The language of a code such as `de-DE` or `pt_BR`, in lower case, as the
/// macOS app's `PunctuationLanguageNormalizer`. Whisper's English names,
/// which OpenAI and Groq report as the detected language (`german`,
/// `German`), give their code. Anything else that is no language code gives
/// `None`, so that the dictation's own language counts instead.
pub fn language_code(language: &str) -> Option<String> {
    let language = language.trim();
    if let Some((code, _)) = WHISPER_LANGUAGE_NAMES
        .iter()
        .find(|(_, name)| name.eq_ignore_ascii_case(language))
    {
        return Some((*code).to_owned());
    }
    let primary = language.split(['-', '_']).next()?.to_lowercase();
    ((2..=3).contains(&primary.len()) && primary.bytes().all(|b| b.is_ascii_lowercase()))
        .then_some(primary)
}

/// The language names of Whisper's tokenizer, with the alternative names it
/// accepts.
const WHISPER_LANGUAGE_NAMES: &[(&str, &str)] = &[
    ("en", "english"),
    ("zh", "chinese"),
    ("de", "german"),
    ("es", "spanish"),
    ("ru", "russian"),
    ("ko", "korean"),
    ("fr", "french"),
    ("ja", "japanese"),
    ("pt", "portuguese"),
    ("tr", "turkish"),
    ("pl", "polish"),
    ("ca", "catalan"),
    ("nl", "dutch"),
    ("ar", "arabic"),
    ("sv", "swedish"),
    ("it", "italian"),
    ("id", "indonesian"),
    ("hi", "hindi"),
    ("fi", "finnish"),
    ("vi", "vietnamese"),
    ("he", "hebrew"),
    ("uk", "ukrainian"),
    ("el", "greek"),
    ("ms", "malay"),
    ("cs", "czech"),
    ("ro", "romanian"),
    ("da", "danish"),
    ("hu", "hungarian"),
    ("ta", "tamil"),
    ("no", "norwegian"),
    ("th", "thai"),
    ("ur", "urdu"),
    ("hr", "croatian"),
    ("bg", "bulgarian"),
    ("lt", "lithuanian"),
    ("la", "latin"),
    ("mi", "maori"),
    ("ml", "malayalam"),
    ("cy", "welsh"),
    ("sk", "slovak"),
    ("te", "telugu"),
    ("fa", "persian"),
    ("lv", "latvian"),
    ("bn", "bengali"),
    ("sr", "serbian"),
    ("az", "azerbaijani"),
    ("sl", "slovenian"),
    ("kn", "kannada"),
    ("et", "estonian"),
    ("mk", "macedonian"),
    ("br", "breton"),
    ("eu", "basque"),
    ("is", "icelandic"),
    ("hy", "armenian"),
    ("ne", "nepali"),
    ("mn", "mongolian"),
    ("bs", "bosnian"),
    ("kk", "kazakh"),
    ("sq", "albanian"),
    ("sw", "swahili"),
    ("gl", "galician"),
    ("mr", "marathi"),
    ("pa", "punjabi"),
    ("si", "sinhala"),
    ("km", "khmer"),
    ("sn", "shona"),
    ("yo", "yoruba"),
    ("so", "somali"),
    ("af", "afrikaans"),
    ("oc", "occitan"),
    ("ka", "georgian"),
    ("be", "belarusian"),
    ("tg", "tajik"),
    ("sd", "sindhi"),
    ("gu", "gujarati"),
    ("am", "amharic"),
    ("yi", "yiddish"),
    ("lo", "lao"),
    ("uz", "uzbek"),
    ("fo", "faroese"),
    ("ht", "haitian creole"),
    ("ps", "pashto"),
    ("tk", "turkmen"),
    ("nn", "nynorsk"),
    ("mt", "maltese"),
    ("sa", "sanskrit"),
    ("lb", "luxembourgish"),
    ("my", "myanmar"),
    ("bo", "tibetan"),
    ("tl", "tagalog"),
    ("mg", "malagasy"),
    ("as", "assamese"),
    ("tt", "tatar"),
    ("haw", "hawaiian"),
    ("ln", "lingala"),
    ("ha", "hausa"),
    ("ba", "bashkir"),
    ("jw", "javanese"),
    ("su", "sundanese"),
    ("yue", "cantonese"),
    ("my", "burmese"),
    ("ca", "valencian"),
    ("nl", "flemish"),
    ("ht", "haitian"),
    ("lb", "letzeburgesch"),
    ("ps", "pushto"),
    ("pa", "panjabi"),
    ("ro", "moldavian"),
    ("ro", "moldovan"),
    ("si", "sinhalese"),
    ("es", "castilian"),
    ("zh", "mandarin"),
];

/// The settings of the steps, as they are when the dictation ends.
#[derive(Clone, Debug, PartialEq)]
pub struct Options {
    /// The smallest number written as digits, or `None` while spoken numbers
    /// stay words.
    pub numbers: Option<u64>,
    /// Keep the engine's punctuation in one- or two-word dictations, as the
    /// Windows setting.
    pub keep_short_phrase_punctuation: bool,
    pub punctuation: Profiles,
    /// While the punctuation test is open, the engine's punctuation stays as
    /// it is, as with Native only and also in short phrases, so that the
    /// test shows what the engine writes. The macOS app keeps its strategy
    /// then.
    pub native_punctuation: bool,
}

impl Options {
    pub fn load(settings: &Settings) -> Self {
        let numbers = settings
            .bool(settings::NUMBER_NORMALIZATION, true)
            .then(|| minimum_number(settings));
        Self {
            numbers,
            keep_short_phrase_punctuation: settings.bool(settings::SHORT_PHRASE_PUNCTUATION, true),
            punctuation: Profiles::from_value(settings.value(settings::PUNCTUATION_PROFILES)),
            native_punctuation: false,
        }
    }
}

/// The threshold of "Convert numbers to digits", as the macOS app reads it.
pub fn minimum_number(settings: &Settings) -> u64 {
    settings
        .integer(settings::NUMBER_NORMALIZATION_MINIMUM)
        .and_then(|value| u64::try_from(value).ok())
        .filter(|value| MINIMUM_NUMBERS.contains(value))
        .unwrap_or(DEFAULT_MINIMUM_NUMBER)
}

/// Where a dictation's text comes from.
#[derive(Clone, Copy, Debug, Default)]
pub struct Source<'a> {
    /// The plugin ID of the engine, such as `com.typewhisper.parakeet`.
    pub engine_id: Option<&'a str>,
    pub model_id: Option<&'a str>,
    /// The one language of the text: the one the dictation asked for, or the
    /// one selected for an engine that takes none. `None` when the engine
    /// detects it.
    pub language: Option<&'a str>,
    /// The languages the text may be in, in the user's order.
    pub language_hints: &'a [String],
    /// The language the engine reports.
    pub detected_language: Option<&'a str>,
    /// Translated into English.
    pub translate: bool,
}

impl Source<'_> {
    fn languages(&self) -> Vec<String> {
        normalization::languages(
            self.translate,
            self.detected_language,
            self.language,
            self.language_hints,
        )
    }
}

/// Spoken numbers, dates and times in an engine's text, as the macOS app
/// writes them in every transcription, also of recovered recordings.
pub fn normalize_transcription(text: &str, source: &Source, options: &Options) -> String {
    normalization::normalize_text(text, &source.languages(), options.numbers)
}

/// The user's snippets and dictionary corrections, which the app keeps.
pub trait Vocabulary {
    /// Expands the snippets. Reading the clipboard for one can take a while.
    async fn snippets(&mut self, text: &str) -> String;
    /// Applies the dictionary corrections.
    fn corrections(&mut self, text: &str) -> String;
}

/// The steps of a dictation's text before the snippets, in the order of
/// the macOS pipeline. They need no main thread, so they run where the
/// engine answers: a panic there loses the text, but the recording stays
/// in the recovery. `apply_vocabulary` follows.
pub fn apply_rules(text: &str, source: &Source, options: &Options) -> String {
    // 50: Windows only.
    let keep = options.keep_short_phrase_punctuation || options.native_punctuation;
    let text = short_phrases::normalize(text, keep);
    // 100: numbers, English dates and German times.
    let text = normalization::normalize_text(&text, &source.languages(), options.numbers);
    // 200
    spoken_punctuation(&text, source, options)
}

/// The snippets (500), the dictionary corrections (600) and then the times
/// that they wrote (700), after `apply_rules` for a dictation and after
/// `normalize_transcription` for a recovered recording. Between
/// `apply_rules` and these, a dictation's workflow corrects the text with
/// the dictionary (250) and runs its language model (300), see
/// `app::workflows`. Plugins come there too once the app has them.
pub async fn apply_vocabulary(
    text: &str,
    source: &Source<'_>,
    vocabulary: &mut impl Vocabulary,
) -> String {
    let text = vocabulary.snippets(text).await;
    let text = vocabulary.corrections(&text);
    normalization::normalize_time_notation(&text, &source.languages())
}

fn spoken_punctuation(text: &str, source: &Source, options: &Options) -> String {
    let text = punctuation::remove_spaces_before_full_width_punctuation(text);
    if options.native_punctuation {
        return text;
    }
    // A translation is in English, whatever was spoken. The macOS app picks
    // the rules of the spoken language.
    let (language, detected_language) = if source.translate {
        (Some("en"), None)
    } else {
        (source.language, source.detected_language)
    };
    let Some(resolved) = options.punctuation.resolve(
        source.engine_id,
        source.model_id,
        language,
        detected_language,
    ) else {
        return text;
    };
    let mode = match resolved.strategy {
        punctuation::profiles::Strategy::NativeOnly => return text,
        punctuation::profiles::Strategy::Automatic => punctuation::Mode::Selective,
        punctuation::profiles::Strategy::FallbackOnly => punctuation::Mode::Full,
    };
    punctuation::normalize(&text, &resolved.language_code, mode)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use gtk::glib;

    use super::punctuation::profiles::{Strategy, Verification};
    use super::*;
    use crate::dictionary::{self, Dictionary, Kind};
    use crate::snippets::{self, Snippets};

    /// No snippets and no corrections.
    struct NoVocabulary;

    impl Vocabulary for NoVocabulary {
        async fn snippets(&mut self, text: &str) -> String {
            text.to_owned()
        }

        fn corrections(&mut self, text: &str) -> String {
            text.to_owned()
        }
    }

    /// A dictation's text after all steps, as the app runs them.
    async fn process(
        text: &str,
        source: &Source<'_>,
        options: &Options,
        vocabulary: &mut impl Vocabulary,
    ) -> String {
        let text = apply_rules(text, source, options);
        apply_vocabulary(&text, source, vocabulary).await
    }

    fn processed(text: &str, source: &Source, options: &Options) -> String {
        glib::MainContext::new().block_on(process(text, source, options, &mut NoVocabulary))
    }

    fn options() -> Options {
        Options {
            numbers: Some(DEFAULT_MINIMUM_NUMBER),
            keep_short_phrase_punctuation: true,
            punctuation: Profiles::default(),
            native_punctuation: false,
        }
    }

    fn source(language: Option<&str>) -> Source<'_> {
        Source {
            engine_id: Some("com.typewhisper.whisper-cpp"),
            model_id: Some("base"),
            language,
            ..Source::default()
        }
    }

    fn settings_with(values: serde_json::Value) -> Settings {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "tw-postprocessing-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        std::fs::write(&path, values.to_string()).unwrap();
        let settings = Settings::load_from(path);
        let _ = std::fs::remove_dir_all(&dir);
        settings
    }

    #[test]
    fn numbers_become_digits_before_later_steps() {
        assert_eq!(
            processed("twenty three", &source(Some("en")), &options()),
            "23"
        );
    }

    #[test]
    fn numbers_stay_words_with_the_setting_off() {
        let options = Options {
            numbers: None,
            ..options()
        };
        assert_eq!(
            processed("twenty three", &source(Some("en")), &options),
            "twenty three"
        );
        // The time rewrite does not depend on the setting.
        assert_eq!(
            processed("um 20.45 Uhr", &source(Some("de")), &options),
            "um 20:45 Uhr"
        );
    }

    #[test]
    fn spoken_punctuation_follows_the_strategy() {
        let mut options = options();
        let text = "hallo komma welt";
        assert_eq!(
            processed(text, &source(Some("de")), &options),
            "hallo, welt"
        );
        for (strategy, expected) in [
            (Strategy::NativeOnly, "hallo komma welt"),
            (Strategy::FallbackOnly, "hallo, welt"),
        ] {
            options.punctuation.save_user_override(
                "com.typewhisper.whisper-cpp",
                Some("base"),
                "de",
                Strategy::Automatic,
                strategy,
                Some(Verification::Unknown),
                false,
                0.0,
            );
            assert_eq!(processed(text, &source(Some("de")), &options), expected);
        }
    }

    #[test]
    fn the_punctuation_test_keeps_the_engines_punctuation() {
        let mut options = Options {
            native_punctuation: true,
            ..options()
        };
        let text = "hello comma world";
        assert_eq!(processed(text, &source(Some("en")), &options), text);
        options.punctuation.save_user_override(
            "com.typewhisper.whisper-cpp",
            Some("base"),
            "en",
            Strategy::Automatic,
            Strategy::FallbackOnly,
            None,
            false,
            0.0,
        );
        assert_eq!(processed(text, &source(Some("en")), &options), text);
        // As with Native only, the spaces before full-width punctuation go.
        assert_eq!(
            processed("明日は晴れますか ？", &source(Some("ja")), &options),
            "明日は晴れますか？"
        );
        // Short phrases keep it too, whatever their setting says.
        options.keep_short_phrase_punctuation = false;
        for text in ["warning!", "Hello, world"] {
            assert_eq!(processed(text, &source(Some("en")), &options), text);
        }
    }

    #[test]
    fn automatic_punctuation_leaves_text_without_commands_alone() {
        assert_eq!(
            processed("Hallo ,  Welt", &source(Some("de")), &options()),
            "Hallo ,  Welt"
        );
    }

    #[test]
    fn detected_language_picks_the_rules_without_a_configured_one() {
        let source = Source {
            detected_language: Some("it"),
            ..source(None)
        };
        assert_eq!(
            processed("come stai punto interrogativo", &source, &options()),
            "come stai?"
        );
    }

    #[test]
    fn spaces_before_full_width_punctuation_go_for_every_strategy() {
        let mut options = options();
        let text = "明日は晴れますか ？";
        assert_eq!(
            processed(text, &source(Some("ja")), &options),
            "明日は晴れますか？"
        );
        // Automatic detection can leave no language to pick a strategy for.
        assert_eq!(
            processed(text, &source(None), &options),
            "明日は晴れますか？"
        );
        options.punctuation.save_user_override(
            "com.typewhisper.whisper-cpp",
            Some("base"),
            "ja",
            Strategy::Automatic,
            Strategy::NativeOnly,
            None,
            false,
            0.0,
        );
        assert_eq!(
            processed(text, &source(Some("ja")), &options),
            "明日は晴れますか？"
        );
    }

    #[test]
    fn without_an_engine_no_punctuation_rules_apply() {
        let source = Source {
            engine_id: None,
            ..source(Some("en"))
        };
        assert_eq!(
            processed("hello comma world", &source, &options()),
            "hello comma world"
        );
    }

    #[test]
    fn short_phrases_lose_their_punctuation_with_the_setting_off() {
        let options = Options {
            keep_short_phrase_punctuation: false,
            ..options()
        };
        assert_eq!(
            processed("Hallo, Marco.", &source(Some("de")), &options),
            "Hallo Marco"
        );
        assert_eq!(
            processed("Hallo, Marco.", &source(Some("de")), &self::options()),
            "Hallo, Marco."
        );
        // Before the rules, so a spoken period stays.
        assert_eq!(
            processed("fertig punkt", &source(Some("de")), &options),
            "fertig."
        );
    }

    #[test]
    fn numbers_come_before_spoken_punctuation() {
        // "komma" is the German decimal separator and a spoken comma; the
        // macOS order reads it as part of the number first.
        assert_eq!(
            processed(
                "drei komma fünf Liter komma bitte",
                &source(Some("de")),
                &options()
            ),
            "3,5 Liter, bitte"
        );
    }

    /// The app's snippets and dictionary, and the steps as they ran.
    struct Kept {
        snippets: Snippets,
        dictionary: Dictionary,
        ran: Vec<&'static str>,
    }

    impl Kept {
        /// Snippets and corrections, each as an original and what it becomes.
        fn new(snippets: &[(&str, &str)], corrections: &[(&str, &str)]) -> Self {
            let mut kept = Self {
                snippets: Snippets::default(),
                dictionary: Dictionary::default(),
                ran: Vec::new(),
            };
            for (trigger, replacement) in snippets {
                kept.snippets
                    .add(&snippets::Draft {
                        trigger: (*trigger).into(),
                        replacement: (*replacement).into(),
                        case_sensitive: false,
                    })
                    .unwrap();
            }
            for (original, replacement) in corrections {
                kept.dictionary
                    .add(
                        Kind::Correction,
                        &dictionary::Draft {
                            original: (*original).into(),
                            replacement: (*replacement).into(),
                            ..dictionary::Draft::default()
                        },
                    )
                    .unwrap();
            }
            kept
        }

        /// A German dictation's text after all steps.
        fn process(&mut self, text: &str) -> String {
            glib::MainContext::new().block_on(process(text, &source(Some("de")), &options(), self))
        }
    }

    impl Vocabulary for Kept {
        async fn snippets(&mut self, text: &str) -> String {
            self.ran.push("snippets");
            let now = glib::DateTime::now_local().unwrap();
            self.snippets.apply(text, &now, "").0
        }

        fn corrections(&mut self, text: &str) -> String {
            self.ran.push("corrections");
            self.dictionary.apply_corrections(text, &[]).0
        }
    }

    #[test]
    fn snippets_and_corrections_run_once_between_the_rules_and_the_times() {
        let mut kept = Kept::new(
            &[("Feierabend", "20.45 Uhr, Gruß Marko")],
            &[("23", "23 Euro"), ("Marko", "Marco")],
        );
        let text = kept.process("das kostet dreiundzwanzig komma bis feierabend");
        // The correction finds the digits of the number step (100) and the
        // name the snippet (500) put in; the time the snippet wrote gets its
        // colon at the end (700). Each step ran once, as the list of steps
        // and the counts show.
        assert_eq!(text, "das kostet 23 Euro, bis 20:45 Uhr, Gruß Marco");
        assert_eq!(kept.ran, ["snippets", "corrections"]);
        assert_eq!(kept.snippets.all()[0].usage_count, 1);
        assert!(kept.dictionary.entries().iter().all(|e| e.usage_count == 1));
    }

    #[test]
    fn snippets_and_corrections_see_the_spoken_punctuation() {
        // The comma is there only once the rules (200) have run.
        let mut kept = Kept::new(
            &[("Gruß, Marco", "Viele Grüße")],
            &[("Hallo, Welt", "Hallo Welt")],
        );
        assert_eq!(kept.process("hallo komma welt"), "Hallo Welt");
        assert_eq!(kept.process("gruß komma marco"), "Viele Grüße");
    }

    #[test]
    fn times_that_a_correction_writes_get_their_colon() {
        // The time pass (700) follows the corrections (600).
        let mut kept = Kept::new(&[], &[("Standup", "9.30 Uhr")]);
        assert_eq!(kept.process("Treffen um Standup"), "Treffen um 9:30 Uhr");
    }

    #[test]
    fn recovered_text_gets_the_times_that_snippets_write() {
        // As for a recovered recording: the steps of every transcription,
        // then the snippets, the corrections and the times.
        let source = source(Some("de"));
        let mut kept = Kept::new(&[("Feierabend", "20.45 Uhr")], &[]);
        let text = normalize_transcription("bis feierabend", &source, &options());
        let text = glib::MainContext::new().block_on(apply_vocabulary(&text, &source, &mut kept));
        assert_eq!(text, "bis 20:45 Uhr");
    }

    #[test]
    fn translation_normalizes_english_numbers() {
        let source = Source {
            translate: true,
            ..source(Some("de"))
        };
        assert_eq!(
            normalize_transcription("twenty three", &source, &options()),
            "23"
        );
    }

    #[test]
    fn translation_takes_the_english_punctuation_rules() {
        for language in ["de", "fr"] {
            let source = Source {
                translate: true,
                detected_language: Some(language),
                ..source(Some(language))
            };
            assert_eq!(
                processed("hello comma world", &source, &options()),
                "hello, world",
                "{language}"
            );
            // The German word stays, as it is no English command.
            assert_eq!(
                processed("hallo komma welt", &source, &options()),
                "hallo komma welt",
                "{language}"
            );
        }
    }

    #[test]
    fn options_read_the_macos_and_windows_keys() {
        let defaults = Options::load(&settings_with(json!({})));
        assert_eq!(defaults.numbers, Some(10));
        assert!(defaults.keep_short_phrase_punctuation);
        assert_eq!(defaults.punctuation, Profiles::default());

        let changed = Options::load(&settings_with(json!({
            "transcriptionNumberNormalizationEnabled": true,
            "transcriptionNumberNormalizationMinimumValue": 100,
            "shortUtterancePunctuationEnabled": false,
            "dictationPunctuationProfiles": [{
                "engineId": "e",
                "languageCode": "de",
                "defaultStrategy": "automatic",
                "userOverride": "nativeOnly",
                "verificationState": "userVerifiedGood"
            }]
        })));
        assert_eq!(changed.numbers, Some(100));
        assert!(!changed.keep_short_phrase_punctuation);
        assert_eq!(
            changed
                .punctuation
                .resolve(Some("e"), None, Some("de"), None)
                .map(|r| r.strategy),
            Some(Strategy::NativeOnly)
        );

        let off = Options::load(&settings_with(json!({
            "transcriptionNumberNormalizationEnabled": false,
            "transcriptionNumberNormalizationMinimumValue": 0
        })));
        assert_eq!(off.numbers, None);
    }

    #[test]
    fn unknown_thresholds_fall_back_to_ten() {
        for value in [json!(0), json!(10), json!(100)] {
            let settings =
                settings_with(json!({ "transcriptionNumberNormalizationMinimumValue": value }));
            assert_eq!(Some(minimum_number(&settings)), value.as_u64());
        }
        for value in [json!(5), json!(-10), json!(1000), json!("10"), json!(10.5)] {
            let settings =
                settings_with(json!({ "transcriptionNumberNormalizationMinimumValue": value }));
            assert_eq!(minimum_number(&settings), 10, "{value}");
        }
    }

    #[test]
    fn language_codes_keep_only_the_language() {
        assert_eq!(language_code("de-DE").as_deref(), Some("de"));
        assert_eq!(language_code(" PT_br ").as_deref(), Some("pt"));
        assert_eq!(language_code(""), None);
        assert_eq!(language_code("-DE"), None);
    }

    #[test]
    fn language_names_of_cloud_engines_give_their_codes() {
        // OpenAI reports "german", Groq "German".
        assert_eq!(language_code("german").as_deref(), Some("de"));
        assert_eq!(language_code(" German ").as_deref(), Some("de"));
        assert_eq!(language_code("Haitian Creole").as_deref(), Some("ht"));
        assert_eq!(language_code("cantonese").as_deref(), Some("yue"));
        assert_eq!(language_code("yue").as_deref(), Some("yue"));
        // No language code and no name: the dictation's language counts.
        assert_eq!(language_code("Klingon"), None);
        assert_eq!(language_code("unknown"), None);
        assert_eq!(language_code("d3"), None);
    }
}
