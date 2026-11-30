//! Translations through gettext, in the language of the system.
//!
//! As in the macOS app's string catalog, the English text is the message ID, so
//! a text without a translation shows in English. `tools/i18n/update-translations.py`
//! collects the texts passed to [`tr`], [`tr_with`] and [`n_`] into `po/`, and the
//! build compiles the catalogs to `<prefix>/share/locale/<language>/LC_MESSAGES/typewhisper.mo`.
//! GTK sets the locale from the environment when it starts. An app language
//! chosen on General takes the system's place through `LANGUAGE`, see
//! [`use_app_language`].

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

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

/// What [`use_app_language`] found: the app language in use, if not the
/// system's, and `LANGUAGE` as the system set it.
struct Started {
    language: Option<AppLanguage>,
    system: Option<OsString>,
}

static STARTED: OnceLock<Started> = OnceLock::new();

/// Shows the texts in `code`, the app language from the settings, in place of
/// the system's language; `None` or an unknown code keeps the system's. gettext
/// reads `LANGUAGE` before the locale, as GTK and libadwaita do for their own
/// texts, so the whole window follows. A locale of plain `C` makes gettext
/// ignore it, which no desktop session has.
///
/// # Safety
///
/// It changes the environment, so no other thread may run yet: call it
/// first thing in `main`.
pub unsafe fn use_app_language(code: Option<&str>) {
    let language = code.and_then(app_language);
    let system = std::env::var_os("LANGUAGE");
    if let Some(language) = language {
        // SAFETY: the caller makes sure that no other thread runs.
        unsafe { std::env::set_var("LANGUAGE", language.catalog) };
    }
    let _ = STARTED.set(Started { language, system });
}

/// The app language the texts are shown in since the start, by its macOS
/// code; `None` for the system's language.
pub fn app_language_in_use() -> Option<&'static str> {
    STARTED.get().and_then(|s| s.language).map(|l| l.code)
}

/// `LANGUAGE` as it was before [`use_app_language`], for a restart that picks
/// the language anew.
pub fn system_language_variable() -> Option<OsString> {
    match STARTED.get() {
        Some(started) => started.system.clone(),
        None => std::env::var_os("LANGUAGE"),
    }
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
