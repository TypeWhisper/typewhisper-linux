//! The options that open a page, as on Windows: `--page <name>`,
//! `--history`, `--setup` and `--files`. A start while the app runs opens
//! the page in the app that runs. A word without dashes stays free for
//! commands.

use gtk::glib;
use gtk::prelude::*;
use tw_platform::i18n::tr;

use crate::window;

pub const PAGE_OPTION: &str = "page";
pub const HISTORY_OPTION: &str = "history";
pub const SETUP_OPTION: &str = "setup";

/// The app's action that opens a page, by the name [`resolve`] gives.
pub const SHOW_PAGE: &str = "show-page";
/// What `--setup` opens: the setup wizard once the app has one, and Home
/// with the open setup steps until then.
pub const SETUP: &str = "setup";
/// History & Sync.
const HISTORY: &str = "history";

/// The page names of the Windows app where the pages are named otherwise
/// here.
const ALIASES: [(&str, &str); 4] = [
    ("shortcuts", window::HOTKEYS),
    ("plugins", window::DISCOVER_PLUGINS),
    ("audio", window::DICTATION),
    ("sync-backup", HISTORY),
];

/// Adds the options to `--help`. `--files` comes with File Transcription.
pub fn add_options(application: &adw::Application) {
    application.add_main_option(
        PAGE_OPTION,
        glib::Char::from(0),
        glib::OptionFlags::NONE,
        glib::OptionArg::String,
        &tr("Open the page with this name, such as dictation or hotkeys"),
        Some("NAME"),
    );
    application.add_main_option(
        HISTORY_OPTION,
        glib::Char::from(0),
        glib::OptionFlags::NONE,
        glib::OptionArg::None,
        &tr("Open History & Sync"),
        None,
    );
    application.add_main_option(
        SETUP_OPTION,
        glib::Char::from(0),
        glib::OptionFlags::NONE,
        glib::OptionArg::None,
        &tr("Show the setup steps"),
        None,
    );
}

/// What a start asks to open.
#[derive(Clone, Debug, PartialEq)]
pub enum Destination {
    /// File Transcription, through its own action.
    Files,
    /// A page by the name [`resolve`] gives.
    Page(String),
}

/// What `options` ask to open, or why they cannot. The messages are for the
/// terminal and stay English, as GLib's own.
pub fn destination(
    options: &glib::VariantDict,
    files_option: &str,
) -> Result<Option<Destination>, String> {
    let page = options.lookup::<String>(PAGE_OPTION).ok().flatten();
    choose(
        page.as_deref(),
        options.contains(HISTORY_OPTION),
        options.contains(files_option),
        options.contains(SETUP_OPTION),
    )
}

fn choose(
    page: Option<&str>,
    history: bool,
    files: bool,
    setup: bool,
) -> Result<Option<Destination>, String> {
    let mut wanted = Vec::new();
    if let Some(name) = page {
        let page = resolve(name).ok_or_else(|| unknown(name))?;
        wanted.push(if page == window::FILE_TRANSCRIPTION {
            Destination::Files
        } else {
            Destination::Page(page)
        });
    }
    if history {
        wanted.push(Destination::Page(HISTORY.to_owned()));
    }
    if files {
        wanted.push(Destination::Files);
    }
    if setup {
        wanted.push(Destination::Page(SETUP.to_owned()));
    }
    wanted.dedup();
    if wanted.len() > 1 {
        return Err("Choose one page to open.".to_owned());
    }
    Ok(wanted.pop())
}

/// The page that `name` opens: a page of the window, also by its name on
/// Windows, `plugin:<id>` for a plugin's page, or the setup. `None` for
/// any other name.
pub fn resolve(name: &str) -> Option<String> {
    if let Some(id) = window::plugin_of(name) {
        let valid = (1..=128).contains(&id.len())
            && id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'));
        return valid.then(|| window::plugin_page(id));
    }
    let name = name.to_ascii_lowercase();
    let name = ALIASES
        .iter()
        .find(|(alias, _)| *alias == name)
        .map_or(name.as_str(), |(_, page)| page);
    (name == SETUP || window::page_names().any(|page| page == name)).then(|| name.to_owned())
}

fn unknown(name: &str) -> String {
    let pages: Vec<&str> = window::page_names().collect();
    format!(
        "Unknown page: {name}. Pages: {}, plugin:<id>.",
        pages.join(", ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(name: &str) -> Option<Destination> {
        Some(Destination::Page(name.to_owned()))
    }

    #[test]
    fn opens_the_pages_by_their_names_and_by_the_windows_names() {
        assert_eq!(
            choose(Some("dictation"), false, false, false),
            Ok(page("dictation"))
        );
        assert_eq!(
            choose(Some("Hotkeys"), false, false, false),
            Ok(page("hotkeys"))
        );
        assert_eq!(
            choose(Some("shortcuts"), false, false, false),
            Ok(page("hotkeys"))
        );
        assert_eq!(
            choose(Some("plugins"), false, false, false),
            Ok(page("discover-plugins"))
        );
        // Pages that come in a later version say so.
        assert_eq!(
            choose(Some("snippets"), false, false, false),
            Ok(page("snippets"))
        );
        assert_eq!(
            choose(Some("file-transcription"), false, false, false),
            Ok(Some(Destination::Files))
        );
        assert_eq!(
            choose(Some("plugin:com.typewhisper.groq"), false, false, false),
            Ok(page("plugin:com.typewhisper.groq"))
        );
    }

    #[test]
    fn opens_history_files_and_setup() {
        assert_eq!(choose(None, false, false, false), Ok(None));
        assert_eq!(choose(None, true, false, false), Ok(page("history")));
        assert_eq!(
            choose(None, false, true, false),
            Ok(Some(Destination::Files))
        );
        assert_eq!(choose(None, false, false, true), Ok(page("setup")));
        // The same page twice is still one.
        assert_eq!(
            choose(Some("history"), true, false, false),
            Ok(page("history"))
        );
    }

    #[test]
    fn refuses_unknown_pages_and_two_destinations() {
        let error = choose(Some("settings"), false, false, false).unwrap_err();
        assert!(error.starts_with("Unknown page: settings. Pages: home, general,"));
        assert!(error.ends_with(", plugin:<id>."));
        assert!(choose(Some(""), false, false, false).is_err());
        assert!(choose(Some("plugin:"), false, false, false).is_err());
        assert!(choose(Some("plugin:../groq"), false, false, false).is_err());
        assert_eq!(
            choose(Some("dictation"), false, true, false),
            Err("Choose one page to open.".to_owned())
        );
        assert!(choose(None, true, false, true).is_err());
    }
}
