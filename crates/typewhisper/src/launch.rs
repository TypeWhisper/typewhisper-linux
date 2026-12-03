//! The options that open a page, as on Windows: `--page <name>`,
//! `--history`, `--setup` and `--files`. A start while the app runs opens
//! the page in the app that runs. The other arguments, and all after `--`,
//! are files to open on File Transcription. A page or files come before
//! `--background`: such a start opens the window.

use std::ffi::OsString;

use gtk::prelude::*;
use gtk::{gio, glib};
use tw_platform::i18n::{tr, tr_with};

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
/// Starts the name of a plugin's page, in any case, as on Windows.
const PLUGIN_PREFIX: &str = "plugin:";

/// The page names of the Windows app where the pages are named otherwise
/// here.
const ALIASES: [(&str, &str); 4] = [
    ("shortcuts", window::HOTKEYS),
    ("plugins", window::DISCOVER_PLUGINS),
    ("audio", window::DICTATION),
    ("sync-backup", HISTORY),
];

/// Adds the options to `--help`. `--files` comes with File Transcription.
/// The files to open are an option as well, so that a start can see them
/// next to a page.
pub fn add_options(application: &impl IsA<gio::Application>) {
    application.add_main_option(
        glib::OPTION_REMAINING.as_str(),
        glib::Char::from(0),
        glib::OptionFlags::NONE,
        glib::OptionArg::FilenameArray,
        "",
        Some(&tr("[FILE…]")),
    );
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

/// The files given on the command line, as GLib would open them. An error
/// says that they did not come as [`add_options`] asks for them.
pub fn files(options: &glib::VariantDict) -> Result<Vec<OsString>, String> {
    options
        .lookup::<Vec<OsString>>(glib::OPTION_REMAINING.as_str())
        .map(Option::unwrap_or_default)
        .map_err(|error| error.to_string())
}

/// What `options` ask to open, or why they cannot. The messages are for the
/// terminal, translated as GLib's own are. Files open on File
/// Transcription, so they go with `--files` but with no other page.
pub fn destination(
    options: &glib::VariantDict,
    files_option: &str,
    has_files: bool,
) -> Result<Option<Destination>, String> {
    let page = options.lookup::<String>(PAGE_OPTION).ok().flatten();
    let destination = choose(
        page.as_deref(),
        options.contains(HISTORY_OPTION),
        options.contains(files_option),
        options.contains(SETUP_OPTION),
    )?;
    with_files(destination, has_files)
}

fn with_files(
    destination: Option<Destination>,
    has_files: bool,
) -> Result<Option<Destination>, String> {
    match destination {
        Some(Destination::Page(_)) if has_files => Err(tr(
            "Files open on File Transcription and cannot be combined with another page.",
        )),
        None if has_files => Ok(Some(Destination::Files)),
        destination => Ok(destination),
    }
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
        return Err(tr("Choose one page to open."));
    }
    Ok(wanted.pop())
}

/// The page that `name` opens: a page of the window, also by its name on
/// Windows, `plugin:<id>` for a plugin's page, or the setup. `None` for
/// any other name.
pub fn resolve(name: &str) -> Option<String> {
    let prefix = name.get(..PLUGIN_PREFIX.len());
    if prefix.is_some_and(|prefix| prefix.eq_ignore_ascii_case(PLUGIN_PREFIX)) {
        let id = &name[PLUGIN_PREFIX.len()..];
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

/// Names every page `resolve` knows: the window's, the setup, the Windows
/// app's names and a plugin's.
fn unknown(name: &str) -> String {
    let pages: Vec<&str> = window::page_names()
        .chain([SETUP])
        .chain(ALIASES.iter().map(|(alias, _)| *alias))
        .chain(["plugin:<id>"])
        .collect();
    tr_with(
        "Unknown page: {name}. Pages: {pages}.",
        &[("name", name), ("pages", &pages.join(", "))],
    )
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::Mutex;

    use super::*;

    fn page(name: &str) -> Option<Destination> {
        Some(Destination::Page(name.to_owned()))
    }

    /// What a start asks for.
    #[derive(Debug)]
    struct Started {
        files: Result<Vec<OsString>, String>,
        destination: Result<Option<Destination>, String>,
        background: bool,
    }

    /// What a start with `args` asks for. The options are those of the app;
    /// GLib reads them as at a start.
    fn started(args: &[&str]) -> Started {
        // A start takes the default main context, which one test at a time
        // can have.
        static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
        let _turn = ONE_AT_A_TIME
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let application = gio::Application::new(None, gio::ApplicationFlags::NON_UNIQUE);
        let background = tw_platform::autostart::BACKGROUND_OPTION.trim_start_matches('-');
        for option in [background, crate::app::FILES_OPTION] {
            application.add_main_option(
                option,
                glib::Char::from(0),
                glib::OptionFlags::NONE,
                glib::OptionArg::None,
                "",
                None,
            );
        }
        add_options(&application);
        let seen = Rc::new(RefCell::new(None));
        application.connect_handle_local_options(glib::clone!(
            #[strong]
            seen,
            move |_, options| {
                let files = files(options);
                let has_files = files.as_ref().is_ok_and(|files| !files.is_empty());
                let destination = destination(options, crate::app::FILES_OPTION, has_files);
                *seen.borrow_mut() = Some(Started {
                    files,
                    destination,
                    background: options.contains(background),
                });
                std::ops::ControlFlow::Break(glib::ExitCode::SUCCESS)
            }
        ));
        assert_eq!(application.run_with_args(args), glib::ExitCode::SUCCESS);
        seen.take().expect("GLib read the options")
    }

    #[test]
    fn reads_the_files_also_after_a_double_dash() {
        let start = started(&["tw", "a.wav", "--", "-b.wav"]);
        assert_eq!(start.files, Ok(vec!["a.wav".into(), "-b.wav".into()]));
        assert_eq!(start.destination, Ok(Some(Destination::Files)));
        let start = started(&["tw", "--history"]);
        assert_eq!(start.files, Ok(Vec::new()));
        assert_eq!(start.destination, Ok(page("history")));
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
        // The prefix in any case, as on Windows; the id stays as it is.
        assert_eq!(
            choose(Some("Plugin:com.typewhisper.Groq"), false, false, false),
            Ok(page("plugin:com.typewhisper.Groq"))
        );
        assert_eq!(
            choose(Some("PLUGIN:groq"), false, false, false),
            Ok(page("plugin:groq"))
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
        // The setup and the Windows names open pages as well.
        assert!(error.ends_with(", setup, shortcuts, plugins, audio, sync-backup, plugin:<id>."));
        assert!(choose(Some("plugins:groq"), false, false, false).is_err());
        assert!(choose(Some(""), false, false, false).is_err());
        assert!(choose(Some("plugin:"), false, false, false).is_err());
        assert!(choose(Some("plugin:../groq"), false, false, false).is_err());
        assert_eq!(
            choose(Some("dictation"), false, true, false),
            Err("Choose one page to open.".to_owned())
        );
        assert!(choose(None, true, false, true).is_err());
    }

    #[test]
    fn files_open_on_file_transcription_and_on_no_other_page() {
        let files = Some(Destination::Files);
        assert_eq!(with_files(None, true), Ok(files.clone()));
        assert_eq!(with_files(files.clone(), true), Ok(files.clone()));
        assert_eq!(with_files(files.clone(), false), Ok(files));
        assert_eq!(with_files(None, false), Ok(None));
        assert_eq!(with_files(page("history"), false), Ok(page("history")));
        let refused = Err(
            "Files open on File Transcription and cannot be combined with another page.".to_owned(),
        );
        assert_eq!(with_files(page("dictation"), true), refused);
        assert_eq!(with_files(page("setup"), true), refused);
        assert_eq!(
            with_files(page("plugin:com.typewhisper.groq"), true),
            refused
        );
        // Files come before a start in the background: the window opens on
        // File Transcription.
        let start = started(&["tw", "--background", "a.wav"]);
        assert!(start.background);
        assert_eq!(start.files, Ok(vec!["a.wav".into()]));
        assert_eq!(start.destination, Ok(Some(Destination::Files)));
    }
}
