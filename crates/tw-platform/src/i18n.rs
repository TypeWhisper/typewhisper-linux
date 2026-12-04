//! Translations through gettext, in the language of the system.
//!
//! As in the macOS app's string catalog, the English text is the message ID, so
//! a text without a translation shows in English. `tools/i18n/update-translations.py`
//! collects the texts passed to [`tr`], [`tr_with`], [`tr_plural`] and [`n_`] into `po/`, and the
//! build compiles the catalogs to `<prefix>/share/locale/<language>/LC_MESSAGES/typewhisper.mo`.
//! The app sets the C library's locale from the environment itself, as GTK
//! would, so that an app language chosen on General can take the system's
//! place, see [`use_app_language`].

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use gettextrs::LocaleCategory;

/// The gettext domain, also the name of the `.mo` files.
pub const DOMAIN: &str = "typewhisper";

/// A language the app's texts can be shown in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AppLanguage {
    /// The macOS app's code, which the settings keep.
    pub code: &'static str,
    /// The gettext language of its catalog, and of GTK's and libadwaita's.
    pub catalog: &'static str,
    /// Its own name, which reads the same in every language.
    pub name: &'static str,
}

/// The app languages, in the order of the macOS app's picker. English needs
/// no catalog: its texts are the message IDs.
pub const APP_LANGUAGES: &[AppLanguage] = &[
    AppLanguage {
        code: "en",
        catalog: "en",
        name: "English",
    },
    AppLanguage {
        code: "de",
        catalog: "de",
        name: "Deutsch",
    },
    AppLanguage {
        code: "ja",
        catalog: "ja",
        name: "日本語",
    },
    AppLanguage {
        code: "zh-Hans",
        catalog: "zh_CN",
        name: "简体中文",
    },
    AppLanguage {
        code: "es",
        catalog: "es",
        name: "Español",
    },
];

/// The app language with the macOS code `code`.
pub fn app_language(code: &str) -> Option<AppLanguage> {
    APP_LANGUAGES.iter().find(|l| l.code == code).copied()
}

/// What [`use_app_language`] found.
struct Started {
    /// The app language from the settings, if this version knows it.
    chosen: Option<AppLanguage>,
    /// The texts show in the chosen language. False when no installed locale
    /// lets gettext translate.
    shown: bool,
    /// `LANGUAGE` as the system set it.
    system: Option<OsString>,
}

static STARTED: OnceLock<Started> = OnceLock::new();

/// Sets the C library's locale from the environment, as GTK does when the
/// app does not (`gtk::disable_setlocale`), and shows the texts in `code`,
/// the app language from the settings, in place of the system's language.
/// `None` or an unknown code keeps the system's.
///
/// gettext reads `LANGUAGE` before the locale, as GTK and libadwaita do for
/// their own texts, so the whole window follows. glibc ignores it while the
/// locale of messages is `C`, `POSIX` or `C.UTF-8`, which minimal systems and
/// containers use. The locale of messages then becomes an installed one
/// that translates, see [`messages_locale`]; numbers, dates and the encoding
/// keep the user's locale. Without such a locale the texts stay English, and
/// [`app_language_unavailable`] says so.
///
/// # Safety
///
/// It changes the environment and the C library's locale, so no other
/// thread may run yet: call it first thing in `main`.
pub unsafe fn use_app_language(code: Option<&str>) {
    let chosen = code.and_then(app_language);
    let system = std::env::var_os("LANGUAGE");
    // SAFETY: the caller makes sure that no other thread runs.
    if unsafe { gettextrs::setlocale(LocaleCategory::LcAll, "") }.is_none() {
        eprintln!("typewhisper: the C library does not support the locale; using C");
    }
    let shown = chosen.is_some_and(|language| {
        // SAFETY: as above. With an empty name, it sets the locale of
        // messages from the environment again and names it.
        let current = unsafe { gettextrs::setlocale(LocaleCategory::LcMessages, "") }
            .map(|name| String::from_utf8_lossy(&name).into_owned())
            .unwrap_or_else(|| "C".to_owned());
        let decision = messages_locale(
            &language,
            &current,
            // SAFETY: as above.
            |name| unsafe { gettextrs::setlocale(LocaleCategory::LcMessages, name) }.is_some(),
            installed_locales,
        );
        match decision {
            MessagesLocale::Keep => true,
            MessagesLocale::Use(name) => {
                eprintln!("typewhisper: {current} has no translations; messages use {name}");
                true
            }
            MessagesLocale::Missing => {
                eprintln!(
                    "typewhisper: {current} has no translations and no other UTF-8 locale is installed"
                );
                false
            }
        }
    });
    if let Some(language) = chosen.filter(|_| shown) {
        // SAFETY: the caller makes sure that no other thread runs.
        unsafe { std::env::set_var("LANGUAGE", language.catalog) };
    }
    let _ = STARTED.set(Started {
        chosen,
        shown,
        system,
    });
}

/// What the locale of messages needs for gettext to translate.
#[derive(Debug, PartialEq, Eq)]
enum MessagesLocale {
    /// It translates already, or the language is English, which needs none.
    Keep,
    /// It did not translate and is now this installed locale.
    Use(String),
    /// It does not translate, and no installed locale would.
    Missing,
}

/// Makes the locale of messages one that translates into `language`, if
/// `current` does not. `try_use` switches to a locale and says whether it
/// is installed; `installed` lists the installed locales, as `locale -a`
/// does, and is only asked when the usual ones are missing. Locales of the
/// language itself come first, then English ones: the locale of messages
/// only decides the words for yes and no, and that gettext translates.
fn messages_locale(
    language: &AppLanguage,
    current: &str,
    mut try_use: impl FnMut(&str) -> bool,
    installed: impl FnOnce() -> Vec<String>,
) -> MessagesLocale {
    if language.catalog == "en" || translates(current) {
        return MessagesLocale::Keep;
    }
    let prefix = format!(
        "{}_",
        language.catalog.split('_').next().unwrap_or_default()
    );
    let usual = usual_locales(language.catalog);
    if let Some(name) = usual.into_iter().find(|name| try_use(name)) {
        return MessagesLocale::Use(name);
    }
    let mut others: Vec<String> = installed()
        .into_iter()
        .filter(|name| translates(name) && is_utf8(name))
        .collect();
    others.sort_by_key(|name| (!name.starts_with(&prefix), !name.starts_with("en_")));
    others
        .into_iter()
        .find(|name| try_use(name))
        .map_or(MessagesLocale::Missing, MessagesLocale::Use)
}

/// glibc's gettext ignores `LANGUAGE` in these locales.
fn translates(locale: &str) -> bool {
    let base = locale.split(['.', '@']).next().unwrap_or_default();
    !matches!(base, "" | "C" | "POSIX")
}

fn is_utf8(locale: &str) -> bool {
    locale
        .split_once('.')
        .is_some_and(|(_, codeset)| matches!(codeset.split('@').next(), Some(c) if c.eq_ignore_ascii_case("utf8") || c.eq_ignore_ascii_case("utf-8")))
}

/// The locales most systems have for a catalog's language, then English ones.
fn usual_locales(catalog: &str) -> Vec<String> {
    let regions: &[&str] = match catalog {
        "de" => &["de_DE", "de_AT", "de_CH"],
        "ja" => &["ja_JP"],
        "zh_CN" => &["zh_CN", "zh_SG"],
        "es" => &["es_ES", "es_MX", "es_US"],
        _ => &[],
    };
    regions
        .iter()
        .chain(&["en_US", "en_GB"])
        .map(|region| format!("{region}.UTF-8"))
        .collect()
}

/// The installed locales, from `locale -a`, which knows the C library's
/// archive, its folders and `LOCPATH`.
fn installed_locales() -> Vec<String> {
    std::process::Command::new("locale")
        .arg("-a")
        .stderr(std::process::Stdio::null())
        .output()
        .map(|output| {
            String::from_utf8_lossy(&output.stdout)
                .lines()
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// The app language that was chosen when the app started, by its macOS code;
/// `None` for the system's language.
pub fn app_language_at_start() -> Option<&'static str> {
    STARTED.get().and_then(|s| s.chosen).map(|l| l.code)
}

/// An app language was chosen, but no installed locale lets gettext
/// translate, so the texts are English.
pub fn app_language_unavailable() -> bool {
    STARTED
        .get()
        .is_some_and(|s| s.chosen.is_some() && !s.shown)
}

/// `LANGUAGE` as it was before [`use_app_language`], for a restart that picks
/// the language anew.
pub fn system_language_variable() -> Option<OsString> {
    match STARTED.get() {
        Some(started) => started.system.clone(),
        None => std::env::var_os("LANGUAGE"),
    }
}

/// The languages the app's texts show in, as gettext reads them, for texts
/// that come with their own translations, such as the descriptions in the
/// plugin catalog: `LANGUAGE`, which holds the app language when one shows,
/// else the locale of messages. `C` while gettext translates nothing.
pub fn message_languages() -> String {
    let shown = STARTED.get().is_some_and(|s| s.chosen.is_some() && s.shown);
    languages_for(shown, app_language_unavailable(), |name| {
        std::env::var(name).ok()
    })
}

fn languages_for(
    app_language_shown: bool,
    app_language_unavailable: bool,
    variable: impl Fn(&str) -> Option<String>,
) -> String {
    if app_language_unavailable {
        return "C".to_owned();
    }
    let set = |name: &str| variable(name).filter(|value| !value.is_empty());
    let locale = set("LC_ALL")
        .or_else(|| set("LC_MESSAGES"))
        .or_else(|| set("LANG"))
        .unwrap_or_else(|| "C".to_owned());
    // glibc ignores `LANGUAGE` in these locales. An app language that shows
    // has moved the locale of messages to one that translates.
    if !app_language_shown && !translates(&locale) {
        return "C".to_owned();
    }
    set("LANGUAGE").unwrap_or(locale)
}

/// Binds the domain to the installed catalogs. Call it before any text is
/// translated; without catalogs, every text stays English.
pub fn init() {
    let directory = locale_dir();
    let _ = gettextrs::bindtextdomain(DOMAIN, directory);
    let _ = gettextrs::bind_textdomain_codeset(DOMAIN, "UTF-8");
    let _ = gettextrs::textdomain(DOMAIN);
}

/// `text` in the language of the system.
pub fn tr(text: &str) -> String {
    gettextrs::gettext(text)
}

/// Translates `text` and fills its placeholders, each a name in braces such as
/// `{error}`. Named placeholders let a translation put them in any order.
pub fn tr_with(text: &str, values: &[(&str, &str)]) -> String {
    fill(tr(text), values)
}

/// Translates the text for `count`, in English `singular` for 1 and `plural`
/// otherwise, and fills its placeholders as [`tr_with`] does. A language picks
/// its own plural form for `count`, so both texts keep the number as a
/// placeholder: in some languages, 21 takes the form of 1.
pub fn tr_plural(singular: &str, plural: &str, count: usize, values: &[(&str, &str)]) -> String {
    let count = u32::try_from(count).unwrap_or(u32::MAX);
    fill(gettextrs::ngettext(singular, plural, count), values)
}

/// Marks `text` for translation without translating it, for constants that are
/// translated with [`tr`] where they are shown.
pub const fn n_(text: &'static str) -> &'static str {
    text
}

/// Reads the template once, so that a value that itself contains a
/// placeholder, such as an error message, stays as it is.
fn fill(template: String, values: &[(&str, &str)]) -> String {
    let mut filled = String::with_capacity(template.len());
    let mut rest = template.as_str();
    while let Some(open) = rest.find('{') {
        filled.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let value = after.find('}').and_then(|close| {
            let name = &after[..close];
            values
                .iter()
                .find(|(known, _)| *known == name)
                .map(|(_, value)| (*value, close))
        });
        match value {
            Some((value, close)) => {
                filled.push_str(value);
                rest = &after[close + 1..];
            }
            None => {
                filled.push('{');
                rest = after;
            }
        }
    }
    filled.push_str(rest);
    filled
}

/// `share/locale` next to the executable's `bin` directory, which covers
/// `/usr`, `/app` in Flatpak and the development build. Otherwise the first
/// locale directory in the XDG data directories that has catalogs.
fn locale_dir() -> PathBuf {
    let beside = std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.parent()?.join("share/locale")));
    let data_dirs = std::env::var("XDG_DATA_DIRS")
        .ok()
        .filter(|dirs| !dirs.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".to_owned());
    let candidates: Vec<PathBuf> = beside
        .iter()
        .cloned()
        .chain(
            std::env::split_paths(&data_dirs)
                .filter(|dir| dir.is_absolute())
                .map(|dir| dir.join("locale")),
        )
        .collect();
    candidates
        .iter()
        .find(|dir| has_catalogs(dir))
        .or(beside.as_ref())
        .cloned()
        .unwrap_or_else(|| PathBuf::from("/usr/share/locale"))
}

fn has_catalogs(directory: &Path) -> bool {
    std::fs::read_dir(directory).is_ok_and(|languages| {
        languages.flatten().any(|language| {
            language
                .path()
                .join("LC_MESSAGES")
                .join(format!("{DOMAIN}.mo"))
                .is_file()
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_the_languages_gettext_shows() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                pairs
                    .iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| (*value).to_owned())
            }
        };
        let de = env(&[("LANG", "de_DE.UTF-8"), ("LANGUAGE", "de_AT:de")]);
        assert_eq!(languages_for(false, false, de), "de_AT:de");
        // LC_ALL wins over LC_MESSAGES and LANG, and an empty LANGUAGE counts as unset.
        let all = env(&[
            ("LANG", "en_US.UTF-8"),
            ("LC_MESSAGES", "ja_JP.UTF-8"),
            ("LC_ALL", "pt_BR.UTF-8"),
            ("LANGUAGE", ""),
        ]);
        assert_eq!(languages_for(false, false, all), "pt_BR.UTF-8");
        assert_eq!(languages_for(false, false, env(&[])), "C");
        // glibc ignores LANGUAGE in the C locale, unless the app moved the
        // locale of messages for its own language.
        let c = env(&[("LC_ALL", "C.UTF-8"), ("LANGUAGE", "de")]);
        assert_eq!(languages_for(false, false, c), "C");
        assert_eq!(languages_for(true, false, c), "de");
        // An app language without a locale that translates leaves English.
        assert_eq!(languages_for(false, true, de), "C");
    }

    #[test]
    fn picks_the_english_plural_without_a_catalog() {
        let words = |count: usize| {
            tr_plural(
                "{count} word",
                "{count} words",
                count,
                &[("count", &count.to_string())],
            )
        };
        assert_eq!(words(1), "1 word");
        assert_eq!(words(0), "0 words");
        assert_eq!(words(21), "21 words");
    }

    #[test]
    fn fills_named_placeholders_in_any_order() {
        let text = "{b} vor {a}".to_owned();
        assert_eq!(fill(text, &[("a", "eins"), ("b", "zwei")]), "zwei vor eins");
    }

    #[test]
    fn leaves_placeholders_inside_values_alone() {
        let values = [("a", "{b}"), ("b", "done")];
        assert_eq!(fill("{a} / {b}".to_owned(), &values), "{b} / done");
        assert_eq!(fill("{unknown} {a}".to_owned(), &values), "{unknown} {b}");
    }

    #[test]
    fn knows_the_macos_codes() {
        assert_eq!(app_language("zh-Hans").map(|l| l.catalog), Some("zh_CN"));
        assert_eq!(app_language("de").map(|l| l.name), Some("Deutsch"));
        assert_eq!(app_language("fr"), None);
        let codes: Vec<&str> = APP_LANGUAGES.iter().map(|l| l.code).collect();
        assert_eq!(codes, ["en", "de", "ja", "zh-Hans", "es"]);
    }

    #[test]
    fn knows_the_locales_that_do_not_translate() {
        for locale in ["C", "POSIX", "C.UTF-8", "C.utf8", "C.UTF-8@euro", ""] {
            assert!(!translates(locale), "{locale}");
        }
        for locale in ["en_US.UTF-8", "de_DE.utf8", "ca_ES.UTF-8", "Cherokee"] {
            assert!(translates(locale), "{locale}");
        }
        assert!(is_utf8("fr_FR.utf8"));
        assert!(is_utf8("sr_RS.UTF-8@latin"));
        assert!(!is_utf8("ja_JP.eucJP"));
        assert!(!is_utf8("de_DE"));
    }

    #[test]
    fn keeps_a_locale_that_translates_and_english() {
        let german = app_language("de").unwrap();
        let english = app_language("en").unwrap();
        let never = |_: &str| -> bool { panic!("no change needed") };
        let none = || -> Vec<String> { panic!("no list needed") };
        assert_eq!(
            messages_locale(&german, "en_US.UTF-8", never, none),
            MessagesLocale::Keep
        );
        assert_eq!(
            messages_locale(&english, "C.UTF-8", never, none),
            MessagesLocale::Keep
        );
    }

    #[test]
    fn picks_the_languages_own_locale_then_english() {
        let japanese = app_language("ja").unwrap();
        let mut tried = Vec::new();
        let decision = messages_locale(
            &japanese,
            "C.UTF-8",
            |name| {
                tried.push(name.to_owned());
                name == "en_US.UTF-8"
            },
            || panic!("the usual locales are enough"),
        );
        assert_eq!(decision, MessagesLocale::Use("en_US.UTF-8".to_owned()));
        assert_eq!(tried, ["ja_JP.UTF-8", "en_US.UTF-8"]);

        let german = app_language("de").unwrap();
        let decision = messages_locale(&german, "C", |name| name == "de_AT.UTF-8", Vec::new);
        assert_eq!(decision, MessagesLocale::Use("de_AT.UTF-8".to_owned()));
    }

    #[test]
    fn falls_back_to_any_installed_utf8_locale() {
        let spanish = app_language("es").unwrap();
        let installed = || {
            [
                "C",
                "C.utf8",
                "POSIX",
                "fr_FR",
                "fr_FR.utf8",
                "en_IE.utf8",
                "es_CL.utf8",
            ]
            .map(str::to_owned)
            .to_vec()
        };
        let mut tried = Vec::new();
        let decision = messages_locale(
            &spanish,
            "POSIX",
            |name| {
                tried.push(name.to_owned());
                name.ends_with(".utf8")
            },
            installed,
        );
        // The language's own first, then English, then the rest.
        assert_eq!(decision, MessagesLocale::Use("es_CL.utf8".to_owned()));
        assert_eq!(tried.last().map(String::as_str), Some("es_CL.utf8"));
        let decision = messages_locale(&spanish, "C.UTF-8", |name| name == "fr_FR.utf8", installed);
        assert_eq!(decision, MessagesLocale::Use("fr_FR.utf8".to_owned()));
        assert!(!tried.iter().any(|name| name == "fr_FR" || name == "C.utf8"));
    }

    #[test]
    fn says_when_no_locale_translates() {
        let chinese = app_language("zh-Hans").unwrap();
        let only_c = || ["C", "C.utf8", "POSIX"].map(str::to_owned).to_vec();
        assert_eq!(
            messages_locale(&chinese, "C.UTF-8", |_| false, only_c),
            MessagesLocale::Missing
        );
    }

    #[test]
    fn finds_catalogs_by_their_domain() {
        let dir = std::env::temp_dir().join(format!("tw-locale-{}", std::process::id()));
        let messages = dir.join("de").join("LC_MESSAGES");
        std::fs::create_dir_all(&messages).unwrap();
        assert!(!has_catalogs(&dir));
        std::fs::write(messages.join("typewhisper.mo"), b"").unwrap();
        assert!(has_catalogs(&dir));
        let _ = std::fs::remove_dir_all(dir);
    }
}
