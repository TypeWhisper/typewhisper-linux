//! The spoken language of dictations and what they do with the speech, as the
//! macOS app keeps them (`LanguageSelection` and `TranscriptionTask` there),
//! and what each engine gets of them.
//!
//! The selection stays as the user made it when the engine changes. Each
//! dictation passes on what the engine knows of it, so switching back to an
//! engine with more languages finds the whole selection again.

use gtk::glib;
use tw_platform::i18n::{n_, tr, tr_with};
use tw_plugin_protocol::{SpokenLanguages, TranscriptionOptions};

/// The spoken languages the user expects.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LanguageSelection {
    /// The engine detects the spoken language.
    Auto,
    /// One language, such as `de`.
    Exact(String),
    /// Two or more, in the user's order. An engine with language hints detects
    /// which of them is spoken; others take the first.
    Hints(Vec<String>),
}

impl LanguageSelection {
    /// Reads the saved value as the Mac does: `auto` or nothing, a JSON list
    /// of codes, or a single code.
    pub fn from_stored(stored: Option<&str>) -> Self {
        let Some(stored) = stored.map(str::trim).filter(|s| !s.is_empty()) else {
            return Self::Auto;
        };
        if stored.eq_ignore_ascii_case("auto") {
            return Self::Auto;
        }
        match serde_json::from_str::<Vec<String>>(stored) {
            Ok(codes) => Self::with_codes(&codes),
            Err(_) => Self::Exact(stored.to_owned()),
        }
    }

    /// The value to save, as the Mac writes it: a single language as its code,
    /// several as a JSON list.
    pub fn stored(&self) -> String {
        match self {
            Self::Auto => "auto".to_owned(),
            Self::Exact(code) => code.clone(),
            Self::Hints(codes) => match normalized(codes).as_slice() {
                [] => "auto".to_owned(),
                [code] => code.clone(),
                codes => serde_json::to_string(codes).expect("a list of strings"),
            },
        }
    }

    /// The selection of `codes`, trimmed and without repeats: none means auto.
    pub fn with_codes(codes: &[String]) -> Self {
        let mut codes = normalized(codes);
        match codes.len() {
            0 => Self::Auto,
            1 => Self::Exact(codes.remove(0)),
            _ => Self::Hints(codes),
        }
    }

    /// The selected codes in order; none for auto.
    pub fn codes(&self) -> Vec<String> {
        match self {
            Self::Auto => Vec::new(),
            Self::Exact(code) => vec![code.clone()],
            Self::Hints(codes) => normalized(codes),
        }
    }

    pub fn is_restricting(&self) -> bool {
        *self != Self::Auto
    }

    /// The selection with `code` swapped with its neighbour `offset` places on;
    /// unchanged when there is none.
    pub fn moved(&self, code: &str, offset: isize) -> Self {
        let mut codes = self.codes();
        let Some(index) = codes.iter().position(|c| c == code) else {
            return self.clone();
        };
        match index.checked_add_signed(offset) {
            Some(target) if target < codes.len() => {
                codes.swap(index, target);
                Self::with_codes(&codes)
            }
            _ => self.clone(),
        }
    }

    /// The part of the selection an engine with the languages `supported`
    /// knows, as the Mac's `normalizedForSupportedLanguages`. An engine that
    /// lists no languages gets the selection as it is.
    pub fn normalized_for(&self, supported: &[String]) -> Self {
        if supported.is_empty() {
            return Self::with_codes(&self.codes());
        }
        match self {
            Self::Auto => Self::Auto,
            Self::Exact(code) => supported_code(code, supported).map_or(Self::Auto, Self::Exact),
            Self::Hints(codes) => {
                let known: Vec<String> = codes
                    .iter()
                    .filter_map(|code| supported_code(code, supported))
                    .collect();
                Self::with_codes(&known)
            }
        }
    }
}

/// What a dictation does with the speech, under the Mac's names.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Task {
    #[default]
    Transcribe,
    /// Into English.
    Translate,
}

impl Task {
    pub fn from_stored(stored: Option<&str>) -> Self {
        match stored {
            Some("translate") => Self::Translate,
            _ => Self::Transcribe,
        }
    }

    pub fn stored(self) -> &'static str {
        match self {
            Self::Transcribe => "transcribe",
            Self::Translate => "translate",
        }
    }
}

/// What a dictation asks of an engine that does `support`: the part of the
/// selection it knows, as the Mac's `runtimeLanguageSelection`, and the
/// translation where it translates. An engine that takes several languages
/// gets them as hints, another one the first. A plugin that does not list its
/// languages, or takes none, gets no language.
pub fn options(
    selection: &LanguageSelection,
    task: Task,
    support: &SpokenLanguages,
) -> TranscriptionOptions {
    let mut options = TranscriptionOptions {
        translate: task == Task::Translate && support.supports_translation,
        ..TranscriptionOptions::default()
    };
    let Some(supported) = support
        .supported_languages
        .as_ref()
        .filter(|_| support.accepts_language)
    else {
        return options;
    };
    match selection.normalized_for(supported) {
        LanguageSelection::Auto => {}
        LanguageSelection::Exact(code) => options.language = Some(code),
        LanguageSelection::Hints(codes) if support.accepts_language_hints => {
            options.language_hints = codes;
        }
        LanguageSelection::Hints(mut codes) => options.language = Some(codes.remove(0)),
    }
    options
}

/// The languages a dictation's text is in, for the steps after the engine.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TextLanguages {
    /// The one language of the text.
    pub language: Option<String>,
    /// The languages it may be in, in the user's order.
    pub candidates: Vec<String>,
}

/// The languages of the text that an engine that does `support` gives with
/// the options it was `sent` for the selection: those it was asked for, or,
/// where it was asked for none, the part of the selection it knows. An
/// engine that detects the language itself, such as Parakeet, still hears
/// one of the selected languages, and the macOS app passes the selection on
/// to the steps after it in any case.
pub fn text_languages(
    selection: &LanguageSelection,
    support: &SpokenLanguages,
    sent: &TranscriptionOptions,
) -> TextLanguages {
    if sent.language.is_some() || !sent.language_hints.is_empty() {
        return TextLanguages {
            language: sent.language.clone(),
            candidates: sent.language_hints.clone(),
        };
    }
    let supported = support.supported_languages.as_deref().unwrap_or_default();
    match selection.normalized_for(supported) {
        LanguageSelection::Auto => TextLanguages::default(),
        LanguageSelection::Exact(code) => TextLanguages {
            language: Some(code),
            candidates: Vec::new(),
        },
        LanguageSelection::Hints(codes) => TextLanguages {
            language: None,
            candidates: codes,
        },
    }
}

/// How the engine uses the selection, for the Dictation page, or `None`
/// when it does what the selection says. `engine` is the engine's name.
pub fn hint(
    selection: &LanguageSelection,
    support: &SpokenLanguages,
    engine: &str,
) -> Option<String> {
    let Some(supported) = support
        .supported_languages
        .as_ref()
        .filter(|_| support.accepts_language)
    else {
        return Some(tr_with(
            "{engine} detects the spoken language itself. Your selection stays saved for other engines.",
            &[("engine", engine)],
        ));
    };
    if let [only] = supported.as_slice() {
        return Some(tr_with(
            "This model transcribes only {language}.",
            &[("language", &name(only))],
        ));
    }
    if !selection.is_restricting() {
        return None;
    }
    match selection.normalized_for(supported) {
        LanguageSelection::Auto => Some(tr(
            "This model knows none of the selected languages, so it detects the spoken language itself.",
        )),
        LanguageSelection::Exact(_) => None,
        LanguageSelection::Hints(_) if support.accepts_language_hints => Some(tr(
            "This engine detects which of the selected languages you speak.",
        )),
        // Named rather than "#1", because the page numbers the saved
        // selection, whose first language the engine may not know.
        LanguageSelection::Hints(codes) => Some(tr_with(
            "This engine does not support multiple language hints. It will use {language} as the spoken language.",
            &[("language", &name(&codes[0]))],
        )),
    }
}

/// The languages to choose from with an engine that does `support`: its own,
/// or the Mac's list when it does not say.
pub fn choices(support: &SpokenLanguages) -> Vec<String> {
    match &support.supported_languages {
        Some(supported) if !supported.is_empty() => supported.clone(),
        _ => NAMES
            .iter()
            .map(|(code, _, _)| (*code).to_owned())
            .collect(),
    }
}

/// True when an engine with the languages `supported` knows the language of
/// `code`, under this code or its own. An engine that lists none knows all.
pub fn is_supported(code: &str, supported: &[String]) -> bool {
    supported.is_empty() || supported_code(code, supported).is_some()
}

/// The code itself when the engine lists it, otherwise the engine's code for
/// the same spoken language: a regional pick such as zh-TW from another
/// engine becomes zh. zh-HK is Cantonese and becomes yue, never Mandarin.
fn supported_code(code: &str, supported: &[String]) -> Option<String> {
    if supported.iter().any(|s| s == code) {
        return Some(code.to_owned());
    }
    let language = spoken_language(code)?;
    (language != code && supported.contains(&language)).then_some(language)
}

/// The language of a code such as `pt-BR` or `zh_Hant_TW`, in lower case.
fn spoken_language(code: &str) -> Option<String> {
    let mut parts = code.split(['-', '_']);
    let language = parts.next().filter(|l| !l.is_empty())?.to_ascii_lowercase();
    if language == "zh" && parts.any(|part| part.eq_ignore_ascii_case("hk")) {
        return Some("yue".to_owned());
    }
    Some(language)
}

/// Trimmed codes without empty ones and repeats, in their order.
fn normalized(codes: &[String]) -> Vec<String> {
    let mut seen = Vec::new();
    for code in codes.iter().map(|c| c.trim()).filter(|c| !c.is_empty()) {
        if !seen.iter().any(|s| s == code) {
            seen.push(code.to_owned());
        }
    }
    seen
}

/// The languages the macOS app offers, as `defaultSpokenLanguageCodes`, with
/// their English names, which are the message IDs of their translations, and
/// their own names, for the search. The names are those of macOS, which names
/// them in the Mac app.
const NAMES: &[(&str, &str, &str)] = &[
    ("af", n_("Afrikaans"), "Afrikaans"),
    ("am", n_("Amharic"), "አማርኛ"),
    ("ar", n_("Arabic"), "العربية"),
    ("as", n_("Assamese"), "অসমীয়া"),
    ("az", n_("Azerbaijani"), "azərbaycan"),
    ("ba", n_("Bashkir"), "башҡорт"),
    ("be", n_("Belarusian"), "беларуская"),
    ("bg", n_("Bulgarian"), "български"),
    ("bn", n_("Bangla"), "বাংলা"),
    ("bo", n_("Tibetan"), "བོད་སྐད་"),
    ("br", n_("Breton"), "brezhoneg"),
    ("bs", n_("Bosnian"), "bosanski"),
    ("ca", n_("Catalan"), "català"),
    ("cs", n_("Czech"), "čeština"),
    ("cy", n_("Welsh"), "Cymraeg"),
    ("da", n_("Danish"), "dansk"),
    ("de", n_("German"), "Deutsch"),
    ("el", n_("Greek"), "Ελληνικά"),
    ("en", n_("English"), "English"),
    ("es", n_("Spanish"), "español"),
    ("et", n_("Estonian"), "eesti"),
    ("eu", n_("Basque"), "euskara"),
    ("fa", n_("Persian"), "فارسی"),
    ("fi", n_("Finnish"), "suomi"),
    ("fo", n_("Faroese"), "føroyskt"),
    ("fr", n_("French"), "français"),
    ("gl", n_("Galician"), "galego"),
    ("gu", n_("Gujarati"), "ગુજરાતી"),
    ("ha", n_("Hausa"), "Hausa"),
    ("haw", n_("Hawaiian"), "ʻŌlelo Hawaiʻi"),
    ("he", n_("Hebrew"), "עברית"),
    ("hi", n_("Hindi"), "हिन्दी"),
    ("hr", n_("Croatian"), "hrvatski"),
    ("ht", n_("Haitian Creole"), "Kreyòl Ayisyen"),
    ("hu", n_("Hungarian"), "magyar"),
    ("hy", n_("Armenian"), "հայերեն"),
    ("id", n_("Indonesian"), "Indonesia"),
    ("is", n_("Icelandic"), "íslenska"),
    ("it", n_("Italian"), "italiano"),
    ("ja", n_("Japanese"), "日本語"),
    ("jw", n_("Javanese"), "Jawa"),
    ("ka", n_("Georgian"), "ქართული"),
    ("kk", n_("Kazakh"), "қазақ тілі"),
    ("km", n_("Khmer"), "ខ្មែរ"),
    ("kn", n_("Kannada"), "ಕನ್ನಡ"),
    ("ko", n_("Korean"), "한국어"),
    ("la", n_("Latin"), "Latin"),
    ("lb", n_("Luxembourgish"), "Lëtzebuergesch"),
    ("ln", n_("Lingala"), "lingála"),
    ("lo", n_("Lao"), "ລາວ"),
    ("lt", n_("Lithuanian"), "lietuvių"),
    ("lv", n_("Latvian"), "latviešu"),
    ("mg", n_("Malagasy"), "Malagasy"),
    ("mi", n_("Māori"), "Māori"),
    ("mk", n_("Macedonian"), "македонски"),
    ("ml", n_("Malayalam"), "മലയാളം"),
    ("mn", n_("Mongolian"), "монгол"),
    ("mr", n_("Marathi"), "मराठी"),
    ("ms", n_("Malay"), "Bahasa Melayu"),
    ("mt", n_("Maltese"), "Malti"),
    ("my", n_("Burmese"), "မြန်မာ"),
    ("ne", n_("Nepali"), "नेपाली"),
    ("nl", n_("Dutch"), "Nederlands"),
    ("nn", n_("Norwegian Nynorsk"), "norsk nynorsk"),
    ("no", n_("Norwegian"), "norsk"),
    ("oc", n_("Occitan"), "occitan"),
    ("pa", n_("Punjabi"), "ਪੰਜਾਬੀ"),
    ("pl", n_("Polish"), "polski"),
    ("ps", n_("Pashto"), "پښتو"),
    ("pt", n_("Portuguese"), "português"),
    ("ro", n_("Romanian"), "română"),
    ("ru", n_("Russian"), "русский"),
    ("sa", n_("Sanskrit"), "संस्कृत भाषा"),
    ("sd", n_("Sindhi"), "سنڌي"),
    ("si", n_("Sinhala"), "සිංහල"),
    ("sk", n_("Slovak"), "slovenčina"),
    ("sl", n_("Slovenian"), "slovenščina"),
    ("sn", n_("Shona"), "chiShona"),
    ("so", n_("Somali"), "Soomaali"),
    ("sq", n_("Albanian"), "shqip"),
    ("sr", n_("Serbian"), "српски"),
    ("su", n_("Sundanese"), "Basa Sunda"),
    ("sv", n_("Swedish"), "svenska"),
    ("sw", n_("Swahili"), "Kiswahili"),
    ("ta", n_("Tamil"), "தமிழ்"),
    ("te", n_("Telugu"), "తెలుగు"),
    ("tg", n_("Tajik"), "тоҷикӣ"),
    ("th", n_("Thai"), "ไทย"),
    ("tk", n_("Turkmen"), "türkmen dili"),
    ("tl", n_("Tagalog"), "Tagalog"),
    ("tr", n_("Turkish"), "Türkçe"),
    ("tt", n_("Tatar"), "татар"),
    ("uk", n_("Ukrainian"), "українська"),
    ("ur", n_("Urdu"), "اردو"),
    ("uz", n_("Uzbek"), "o‘zbek"),
    ("vi", n_("Vietnamese"), "Tiếng Việt"),
    ("vo", n_("Volapük"), "Volapük"),
    ("yi", n_("Yiddish"), "ייִדיש"),
    ("yo", n_("Yoruba"), "Èdè Yorùbá"),
    ("yue", n_("Cantonese"), "廣東話"),
    ("zh", n_("Chinese"), "中文"),
];

/// Languages the Mac's menu and language list show first, in this order.
const FEATURED: &[&str] = &["de", "en", "fr", "es", "zh", "hi", "ar", "pt", "ja"];

fn names(code: &str) -> Option<(&'static str, &'static str)> {
    NAMES
        .iter()
        .find(|(known, _, _)| *known == code)
        .map(|(_, english, own)| (*english, *own))
}

/// The language's name in the app's language. A code the list does not know,
/// such as `pt-BR` from another engine, shows its language with the code.
pub fn name(code: &str) -> String {
    if let Some((english, _)) = names(code) {
        return tr(english);
    }
    match spoken_language(code).and_then(|language| names(&language)) {
        Some((english, _)) => format!("{} ({code})", tr(english)),
        None => code.to_owned(),
    }
}

/// The language's name in its own language, such as "Deutsch".
pub fn own_name(code: &str) -> Option<&'static str> {
    names(code).map(|(_, own)| own)
}

/// The names of `codes`, separated by commas.
pub fn list(codes: &[String]) -> String {
    let names: Vec<String> = codes.iter().map(|code| name(code)).collect();
    names.join(", ")
}

/// The place of a language among those shown first.
pub fn featured_rank(code: &str) -> Option<usize> {
    let language = spoken_language(code)?;
    FEATURED.iter().position(|f| *f == language)
}

/// `codes` by their names, as the app's language sorts them.
pub fn sorted_by_name(codes: &[String]) -> Vec<String> {
    let mut sorted: Vec<(glib::CollationKey, String)> = codes
        .iter()
        .map(|code| (glib::CollationKey::from(name(code)), code.clone()))
        .collect();
    sorted.sort();
    sorted.into_iter().map(|(_, code)| code).collect()
}

/// True when `query` is part of the language's code, of its name in the app's
/// language or in English, or of its own name, ignoring case and accents.
pub fn matches(code: &str, query: &str) -> bool {
    let query = folded(query.trim());
    if query.is_empty() {
        return true;
    }
    let (english, own) = names(code).unwrap_or_default();
    let shown = name(code);
    [code, shown.as_str(), english, own]
        .iter()
        .any(|term| folded(term).contains(&query))
}

/// Lower case without accents, so that "francais" finds "français".
fn folded(text: &str) -> String {
    let decomposed = glib::normalize(text, glib::NormalizeMode::All);
    let bare: String = decomposed
        .chars()
        .filter(|c| !('\u{300}'..='\u{36f}').contains(c))
        .collect();
    glib::casefold(bare).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn codes(codes: &[&str]) -> Vec<String> {
        codes.iter().map(|c| (*c).to_owned()).collect()
    }

    fn hints(list: &[&str]) -> LanguageSelection {
        LanguageSelection::Hints(codes(list))
    }

    fn exact(code: &str) -> LanguageSelection {
        LanguageSelection::Exact(code.to_owned())
    }

    #[test]
    fn reads_the_saved_selection_as_the_mac_does() {
        use LanguageSelection::Auto;
        for stored in [
            None,
            Some(""),
            Some("  "),
            Some("auto"),
            Some("AUTO"),
            Some("[]"),
        ] {
            assert_eq!(LanguageSelection::from_stored(stored), Auto, "{stored:?}");
        }
        assert_eq!(LanguageSelection::from_stored(Some(" de ")), exact("de"));
        assert_eq!(
            LanguageSelection::from_stored(Some(r#"["de","en"]"#)),
            hints(&["de", "en"])
        );
        // A list of one is a single language; blanks and repeats go.
        assert_eq!(
            LanguageSelection::from_stored(Some(r#"[" de ", "de", ""]"#)),
            exact("de")
        );
        assert_eq!(
            LanguageSelection::from_stored(Some(r#"["en", "", "de", "en"]"#)),
            hints(&["en", "de"])
        );
        // Anything that is not a list of strings counts as a code, as on the Mac.
        assert_eq!(LanguageSelection::from_stored(Some("[1]")), exact("[1]"));
    }

    #[test]
    fn saves_the_selection_as_the_mac_does() {
        assert_eq!(LanguageSelection::Auto.stored(), "auto");
        assert_eq!(exact("de").stored(), "de");
        assert_eq!(hints(&["de", "en"]).stored(), r#"["de","en"]"#);
        assert_eq!(hints(&["de", " de "]).stored(), "de");
        assert_eq!(hints(&[]).stored(), "auto");
        for selection in [
            LanguageSelection::Auto,
            exact("zh-TW"),
            hints(&["de", "en", "yue"]),
        ] {
            let stored = selection.stored();
            assert_eq!(
                LanguageSelection::from_stored(Some(&stored)),
                selection,
                "{stored}"
            );
        }
    }

    #[test]
    fn changes_the_list_like_the_mac_editor() {
        assert_eq!(LanguageSelection::with_codes(&codes(&["de"])), exact("de"));
        assert_eq!(LanguageSelection::with_codes(&[]), LanguageSelection::Auto);
        let selection = hints(&["de", "en", "fr"]);
        assert_eq!(selection.codes(), codes(&["de", "en", "fr"]));
        assert_eq!(selection.moved("en", -1), hints(&["en", "de", "fr"]));
        assert_eq!(selection.moved("en", 1), hints(&["de", "fr", "en"]));
        assert_eq!(selection.moved("de", -1), selection);
        assert_eq!(selection.moved("fr", 1), selection);
        assert_eq!(selection.moved("ja", 1), selection);
        assert!(!LanguageSelection::Auto.is_restricting());
        assert!(exact("de").is_restricting());
    }

    #[test]
    fn keeps_what_the_engine_knows() {
        let whisper = codes(&["de", "en", "zh", "yue"]);
        assert_eq!(exact("zh-TW").normalized_for(&whisper), exact("zh"));
        assert_eq!(exact("zh-Hant-HK").normalized_for(&whisper), exact("yue"));
        assert_eq!(exact("zh_HK").normalized_for(&whisper), exact("yue"));
        assert_eq!(exact("DE").normalized_for(&whisper), exact("de"));
        assert_eq!(
            exact("ja").normalized_for(&whisper),
            LanguageSelection::Auto
        );
        assert_eq!(
            hints(&["de", "ja", "en"]).normalized_for(&whisper),
            hints(&["de", "en"])
        );
        // Two codes for one language become one.
        assert_eq!(
            hints(&["zh-TW", "zh", "ja"]).normalized_for(&whisper),
            exact("zh")
        );
        assert_eq!(
            hints(&["fr", "ja"]).normalized_for(&whisper),
            LanguageSelection::Auto
        );
        // An engine that lists no languages gets the selection as it is.
        assert_eq!(exact("ja").normalized_for(&[]), exact("ja"));
        assert_eq!(hints(&["de", "de"]).normalized_for(&[]), exact("de"));
        assert_eq!(
            LanguageSelection::Auto.normalized_for(&whisper),
            LanguageSelection::Auto
        );
    }

    #[test]
    fn reads_and_saves_the_task() {
        assert_eq!(Task::from_stored(None), Task::Transcribe);
        assert_eq!(Task::from_stored(Some("translate")), Task::Translate);
        assert_eq!(Task::from_stored(Some("Translate")), Task::Transcribe);
        assert_eq!(Task::Translate.stored(), "translate");
        assert_eq!(Task::Transcribe.stored(), "transcribe");
    }

    fn engine(languages: Option<&[&str]>, hints: bool, translates: bool) -> SpokenLanguages {
        SpokenLanguages {
            supported_languages: languages.map(codes),
            accepts_language: true,
            accepts_language_hints: hints,
            supports_translation: translates,
        }
    }

    fn sent(options: &TranscriptionOptions) -> (Option<&str>, Vec<&str>, bool) {
        (
            options.language.as_deref(),
            options.language_hints.iter().map(String::as_str).collect(),
            options.translate,
        )
    }

    #[test]
    fn gives_each_engine_what_it_takes() {
        use Task::{Transcribe, Translate};
        let all = ["de", "en", "fr"];
        let whisper = engine(Some(&all), true, true);
        let english_only = engine(Some(&["en"]), true, false);
        let groq = engine(Some(&all), false, true);
        let turbo = engine(Some(&all), false, false);
        let parakeet = SpokenLanguages {
            accepts_language: false,
            ..engine(Some(&all), false, false)
        };
        let older = SpokenLanguages::default();
        let both = hints(&["de", "en"]);

        let cases = [
            (&whisper, &both, Transcribe, (None, vec!["de", "en"], false)),
            (
                &whisper,
                &exact("de"),
                Translate,
                (Some("de"), vec![], true),
            ),
            (
                &whisper,
                &LanguageSelection::Auto,
                Transcribe,
                (None, vec![], false),
            ),
            (
                &whisper,
                &hints(&["de", "ja"]),
                Transcribe,
                (Some("de"), vec![], false),
            ),
            (&english_only, &both, Translate, (Some("en"), vec![], false)),
            (
                &english_only,
                &exact("de"),
                Transcribe,
                (None, vec![], false),
            ),
            (&groq, &both, Translate, (Some("de"), vec![], true)),
            (
                &groq,
                &hints(&["ja", "en"]),
                Transcribe,
                (Some("en"), vec![], false),
            ),
            (&turbo, &exact("fr"), Translate, (Some("fr"), vec![], false)),
            (&parakeet, &both, Translate, (None, vec![], false)),
            (&parakeet, &exact("de"), Transcribe, (None, vec![], false)),
            (&older, &exact("de"), Translate, (None, vec![], false)),
        ];
        for (support, selection, task, expected) in cases {
            let options = options(selection, task, support);
            assert_eq!(
                sent(&options),
                expected,
                "{selection:?} {task:?} {support:?}"
            );
            assert_eq!(options.prompt, None);
        }
    }

    #[test]
    fn the_text_keeps_the_selected_languages_where_the_engine_takes_none() {
        let all = ["de", "en", "fr"];
        let whisper = engine(Some(&all), true, true);
        let english_only = engine(Some(&["en"]), true, false);
        let groq = engine(Some(&all), false, true);
        let parakeet = SpokenLanguages {
            accepts_language: false,
            ..engine(Some(&all), false, false)
        };
        let older = SpokenLanguages::default();
        let text = |language: Option<&str>, candidates: &[&str]| TextLanguages {
            language: language.map(str::to_owned),
            candidates: codes(candidates),
        };

        let cases = [
            (&parakeet, exact("de"), text(Some("de"), &[])),
            (&parakeet, hints(&["de", "en"]), text(None, &["de", "en"])),
            (&parakeet, hints(&["ja", "fr"]), text(Some("fr"), &[])),
            (&parakeet, exact("ja"), text(None, &[])),
            (&parakeet, LanguageSelection::Auto, text(None, &[])),
            (&older, exact("de"), text(Some("de"), &[])),
            // What the engine was asked for, as before.
            (&whisper, hints(&["de", "en"]), text(None, &["de", "en"])),
            (&groq, hints(&["de", "en"]), text(Some("de"), &[])),
            // An English model's text is no German one.
            (&english_only, exact("de"), text(None, &[])),
        ];
        for (support, selection, expected) in cases {
            let sent = options(&selection, Task::Transcribe, support);
            assert_eq!(
                text_languages(&selection, support, &sent),
                expected,
                "{selection:?} {support:?}"
            );
        }
    }

    #[test]
    fn explains_how_the_engine_uses_the_selection() {
        let all = ["de", "en", "fr"];
        let whisper = engine(Some(&all), true, true);
        let groq = engine(Some(&all), false, true);
        let parakeet = SpokenLanguages {
            accepts_language: false,
            ..engine(Some(&all), false, false)
        };
        let both = hints(&["de", "en"]);
        assert_eq!(hint(&LanguageSelection::Auto, &whisper, "Whisper"), None);
        assert_eq!(hint(&exact("de"), &groq, "Groq"), None);
        assert_eq!(
            hint(&both, &whisper, "Whisper").as_deref(),
            Some("This engine detects which of the selected languages you speak.")
        );
        assert_eq!(
            hint(&both, &groq, "Groq").as_deref(),
            Some(
                "This engine does not support multiple language hints. It will use German as the spoken language."
            )
        );
        // A first language the engine does not know is skipped.
        assert_eq!(
            hint(&hints(&["vo", "en", "de"]), &groq, "Groq").as_deref(),
            Some(
                "This engine does not support multiple language hints. It will use English as the spoken language."
            )
        );
        // Only the languages the engine knows count.
        assert_eq!(hint(&hints(&["de", "ja"]), &groq, "Groq"), None);
        assert_eq!(
            hint(&hints(&["ja", "ko"]), &groq, "Groq").as_deref(),
            Some(
                "This model knows none of the selected languages, so it detects the spoken language itself."
            )
        );
        let detects = Some(
            "NVIDIA Parakeet detects the spoken language itself. Your selection stays saved for other engines.",
        );
        assert_eq!(
            hint(&both, &parakeet, "NVIDIA Parakeet").as_deref(),
            detects
        );
        assert_eq!(
            hint(&both, &SpokenLanguages::default(), "NVIDIA Parakeet").as_deref(),
            detects
        );
        let english = engine(Some(&["en"]), true, false);
        assert_eq!(
            hint(&LanguageSelection::Auto, &english, "Whisper").as_deref(),
            Some("This model transcribes only English.")
        );
    }

    #[test]
    fn offers_the_engines_languages_or_the_macs() {
        assert_eq!(
            choices(&engine(Some(&["de", "en"]), false, false)),
            codes(&["de", "en"])
        );
        let mac = choices(&SpokenLanguages::default());
        assert_eq!(mac.len(), 101);
        assert!(mac.iter().any(|c| c == "yue") && mac.iter().any(|c| c == "haw"));
    }

    #[test]
    fn names_and_finds_languages() {
        assert_eq!(name("de"), "German");
        assert_eq!(name("yue"), "Cantonese");
        assert_eq!(name("pt-BR"), "Portuguese (pt-BR)");
        assert_eq!(name("zh-HK"), "Cantonese (zh-HK)");
        assert_eq!(name("xx"), "xx");
        assert_eq!(own_name("de"), Some("Deutsch"));
        assert_eq!(own_name("pt-BR"), None);
        let whisper = codes(&["de", "zh"]);
        assert!(is_supported("zh-TW", &whisper));
        assert!(!is_supported("ja", &whisper));
        assert!(is_supported("ja", &[]));
        assert_eq!(list(&codes(&["de", "en"])), "German, English");
        assert!(matches("de", "germ"));
        assert!(matches("de", "Deutsch"));
        assert!(matches("de", "DE"));
        assert!(matches("fr", "francais"));
        assert!(matches("ja", "日本"));
        assert!(matches("de", " "));
        assert!(!matches("de", "english"));
        assert_eq!(featured_rank("de"), Some(0));
        assert_eq!(featured_rank("pt-BR"), Some(7));
        assert_eq!(featured_rank("ko"), None);
        assert_eq!(
            sorted_by_name(&codes(&["en", "de", "fr"])),
            codes(&["en", "fr", "de"])
        );
    }

    #[test]
    fn lists_each_language_once_with_its_names() {
        for (index, (code, english, own)) in NAMES.iter().enumerate() {
            assert!(!english.is_empty() && !own.is_empty(), "{code}");
            assert!(
                NAMES[index + 1..].iter().all(|(other, _, _)| other != code),
                "{code} twice"
            );
        }
        assert!(FEATURED.iter().all(|code| names(code).is_some()));
    }
}
