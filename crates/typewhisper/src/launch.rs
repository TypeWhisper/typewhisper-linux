//! The options that open a page or a window, as on Windows: `--page <name>`,
//! the Windows app's own options such as `--history [<id>]`, `--setup` and
//! `--files`, and files to open on File Transcription. A start while the app
//! runs opens it in the app that runs. The other arguments, and all after
//! `--`, are files to open on File Transcription, except the ID that follows
//! `--history`. A page, a window or files come before `--background`: such a
//! start opens the window.

use std::ffi::OsString;

use gtk::prelude::*;
use gtk::{gio, glib};
use tw_platform::i18n::{n_, tr, tr_with};

use crate::window;

pub const PAGE_OPTION: &str = "page";
/// `--files` opens File Transcription, as on Windows.
const FILES_OPTION: &str = "files";
/// Files to open, as the Windows app takes them: `--transcribe-file a.wav`.
const TRANSCRIBE_FILE_OPTION: &str = "transcribe-file";

/// The app's action that opens a page, by the name [`resolve`] gives.
pub const SHOW_PAGE: &str = "show-page";
/// The app's action that opens the History window, on the entry with the
/// ID it is given, or as it was with an empty one.
pub const SHOW_HISTORY: &str = "show-history";
/// What `--setup` opens: the setup wizard.
pub const SETUP: &str = "setup";
/// What `--account` opens: About, which the Windows app shows on its page
/// Account & About.
pub const ABOUT: &str = "about";
/// Starts the name of a plugin's page, in any case, as on Windows.
const PLUGIN_PREFIX: &str = "plugin:";

/// The page names of the Windows app where the pages are named otherwise
/// here.
const ALIASES: [(&str, &str); 4] = [
    ("shortcuts", window::HOTKEYS),
    ("plugins", window::DISCOVER_PLUGINS),
    ("audio", window::DICTATION),
    // Backup & Restore is on Advanced, as on macOS.
    ("sync-backup", window::ADVANCED),
];

/// What one of [`ROUTES`] opens.
#[derive(Clone, Copy)]
enum Route {
    Settings,
    Page(&'static str),
    History,
    Files,
}

/// The Windows app's options without a value that open something, what
/// each opens here, and its text for `--help`.
const ROUTES: [(&str, Route, &str); 10] = [
    ("settings", Route::Settings, n_("Open the settings window")),
    ("dashboard", Route::Page(window::HOME), n_("Open Home")),
    (
        "statistics",
        Route::Page(window::STATISTICS),
        n_("Open Statistics"),
    ),
    (
        "dictionary",
        Route::Page(window::DICTIONARY),
        n_("Open Dictionary"),
    ),
    (
        "snippets",
        Route::Page(window::SNIPPETS),
        n_("Open Snippets"),
    ),
    (
        "sync-backup",
        Route::Page(window::ADVANCED),
        n_("Open Backup & Restore under Advanced"),
    ),
    (
        "history",
        Route::History,
        n_("Open History, or the entry with the ID that follows"),
    ),
    ("setup", Route::Page(SETUP), n_("Open the setup wizard")),
    ("account", Route::Page(ABOUT), n_("Show About TypeWhisper")),
    (FILES_OPTION, Route::Files, n_("Open File Transcription")),
];

/// Adds the options to `--help`. The files to open are an option as well,
/// so that a start can see them next to a page.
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
    for (name, _, description) in ROUTES {
        application.add_main_option(
            name,
            glib::Char::from(0),
            glib::OptionFlags::NONE,
            glib::OptionArg::None,
            &tr(description),
            None,
        );
    }
    application.add_main_option(
        TRANSCRIBE_FILE_OPTION,
        glib::Char::from(0),
        glib::OptionFlags::NONE,
        glib::OptionArg::FilenameArray,
        &tr("Open File Transcription with this file"),
        Some("FILE"),
    );
}

/// The names of the options [`add_options`] adds, for the tests of `--help`.
#[cfg(test)]
pub fn option_names() -> impl Iterator<Item = &'static str> {
    [PAGE_OPTION, TRANSCRIBE_FILE_OPTION]
        .into_iter()
        .chain(ROUTES.iter().map(|(name, ..)| *name))
}

/// What a start asks to open.
#[derive(Clone, Debug, PartialEq)]
pub enum Destination {
    /// The settings window, as a start without options opens it.
    Settings,
    /// File Transcription, through its own action.
    Files,
    /// A page by the name [`resolve`] gives.
    Page(String),
    /// The History window, on the entry with this ID if one is given.
    History(Option<String>),
}

impl Route {
    fn destination(self) -> Destination {
        match self {
            Route::Settings => Destination::Settings,
            Route::Page(page) => Destination::Page(page.to_owned()),
            Route::History => Destination::History(None),
            Route::Files => Destination::Files,
        }
    }
}

/// The files given on the command line, as GLib would open them, those
/// after `--transcribe-file` first. An error says that they did not come as
/// [`add_options`] asks for them.
pub fn files(options: &glib::VariantDict) -> Result<Vec<OsString>, String> {
    let mut files = filenames(options, TRANSCRIBE_FILE_OPTION)?;
    files.extend(filenames(options, glib::OPTION_REMAINING.as_str())?);
    Ok(files)
}

fn filenames(options: &glib::VariantDict, option: &str) -> Result<Vec<OsString>, String> {
    options
        .lookup::<Vec<OsString>>(option)
        .map(Option::unwrap_or_default)
        .map_err(|error| error.to_string())
}

/// What `options` ask to open, or why they cannot. The messages are for the
/// terminal, translated as GLib's own are. `files` are those [`files`]
/// gives: they open on File Transcription, so they go with `--files` but
/// with no other page, and after `--history` the one there is the entry's
/// ID.
pub fn destination(
    options: &glib::VariantDict,
    files: &[OsString],
) -> Result<Option<Destination>, String> {
    let page = options.lookup::<String>(PAGE_OPTION).ok().flatten();
    let mut routes: Vec<Route> = ROUTES
        .iter()
        .filter(|(name, ..)| options.contains(name))
        .map(|(_, route, _)| *route)
        .collect();
    if options.contains(TRANSCRIBE_FILE_OPTION) {
        routes.push(Route::Files);
    }
    let destination = choose(page.as_deref(), &routes)?;
    with_files(destination, files)
}

fn with_files(
    destination: Option<Destination>,
    files: &[OsString],
) -> Result<Option<Destination>, String> {
    match (destination, files) {
        (destination, []) => Ok(destination),
        (Some(Destination::History(None)), [id]) => history_entry(id),
        (None | Some(Destination::Files), _) => Ok(Some(Destination::Files)),
        _ => Err(tr(
            "Files open on File Transcription and cannot be combined with another page.",
        )),
    }
}

/// `--history` with the ID of the entry to open, as on Windows.
fn history_entry(id: &OsString) -> Result<Option<Destination>, String> {
    match id.to_str().filter(|id| is_entry_id(id)) {
        Some(id) => Ok(Some(Destination::History(Some(id.to_owned())))),
        None => Err(tr_with(
            "Not a History entry ID: {id}",
            &[("id", &id.to_string_lossy())],
        )),
    }
}

/// Whether `id` can be the ID of a History entry: up to 128 letters,
/// digits, `-`, `_` and `:`, as the Windows app takes it.
pub fn is_entry_id(id: &str) -> bool {
    (1..=128).contains(&id.len())
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':'))
}

fn choose(page: Option<&str>, routes: &[Route]) -> Result<Option<Destination>, String> {
    let mut wanted = Vec::new();
    if let Some(name) = page {
        let page = resolve(name).ok_or_else(|| unknown(name))?;
        wanted.push(if page == window::FILE_TRANSCRIPTION {
            Destination::Files
        } else {
            Destination::Page(page)
        });
    }
    // A page is in the settings window, so `--settings` next to `--page`
    // adds nothing, as on Windows.
    let routes = routes
        .iter()
        .filter(|route| page.is_none() || !matches!(route, Route::Settings));
    for destination in routes.map(|route| route.destination()) {
        // The same page twice is still one.
        if !wanted.contains(&destination) {
            wanted.push(destination);
        }
    }
    if wanted.len() > 1 {
        return Err(tr("Choose one page to open."));
    }
    Ok(wanted.pop())
}

/// The page that `name` opens: a page of the window, also by its name on
/// Windows, `plugin:<id>` for a plugin's page, the setup or About. `None`
/// for any other name.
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
    let known = [SETUP, ABOUT].contains(&name) || window::page_names().any(|page| page == name);
    known.then(|| name.to_owned())
}

/// Names every page `resolve` knows: the window's, the setup, About, the
/// Windows app's names and a plugin's.
fn unknown(name: &str) -> String {
    let pages: Vec<&str> = window::page_names()
        .chain([SETUP, ABOUT])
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

    /// An entry's ID as the app writes it.
    const ENTRY: &str = "5F0C1C8E-2B8E-4C5A-9D55-0A1B2C3D4E5F";

    fn page(name: &str) -> Option<Destination> {
        Some(Destination::Page(name.to_owned()))
    }

    fn history(id: Option<&str>) -> Option<Destination> {
        Some(Destination::History(id.map(str::to_owned)))
    }

    fn chosen(page: Option<&str>) -> Result<Option<Destination>, String> {
        choose(page, &[])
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
        application.add_main_option(
            background,
            glib::Char::from(0),
            glib::OptionFlags::NONE,
            glib::OptionArg::None,
            "",
            None,
        );
        add_options(&application);
        let seen = Rc::new(RefCell::new(None));
        application.connect_handle_local_options(glib::clone!(
            #[strong]
            seen,
            move |_, options| {
                let files = files(options);
                let destination = destination(options, files.as_deref().unwrap_or_default());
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

    /// Where a start with `args` goes.
    fn destination_of(args: &[&str]) -> Result<Option<Destination>, String> {
        started(args).destination
    }

    #[test]
    fn reads_the_files_also_after_a_double_dash() {
        let start = started(&["tw", "a.wav", "--", "-b.wav"]);
        assert_eq!(start.files, Ok(vec!["a.wav".into(), "-b.wav".into()]));
        assert_eq!(start.destination, Ok(Some(Destination::Files)));
        let start = started(&["tw", "--history"]);
        assert_eq!(start.files, Ok(Vec::new()));
        assert_eq!(start.destination, Ok(history(None)));
    }

    #[test]
    fn opens_the_pages_by_their_names_and_by_the_windows_names() {
        assert_eq!(chosen(Some("dictation")), Ok(page("dictation")));
        assert_eq!(chosen(Some("Hotkeys")), Ok(page("hotkeys")));
        assert_eq!(chosen(Some("shortcuts")), Ok(page("hotkeys")));
        assert_eq!(chosen(Some("plugins")), Ok(page("discover-plugins")));
        assert_eq!(chosen(Some("history")), Ok(page("history")));
        // Where Backup & Restore is, as on macOS.
        assert_eq!(chosen(Some("sync-backup")), Ok(page("advanced")));
        assert_eq!(chosen(Some("snippets")), Ok(page("snippets")));
        assert_eq!(chosen(Some("setup")), Ok(page("setup")));
        // Windows shows About on the page with the account.
        assert_eq!(chosen(Some("About")), Ok(page("about")));
        assert_eq!(
            chosen(Some("file-transcription")),
            Ok(Some(Destination::Files))
        );
        assert_eq!(
            chosen(Some("plugin:com.typewhisper.groq")),
            Ok(page("plugin:com.typewhisper.groq"))
        );
        // The prefix in any case, as on Windows; the id stays as it is.
        assert_eq!(
            chosen(Some("Plugin:com.typewhisper.Groq")),
            Ok(page("plugin:com.typewhisper.Groq"))
        );
        assert_eq!(chosen(Some("PLUGIN:groq")), Ok(page("plugin:groq")));
    }

    #[test]
    fn opens_what_the_windows_options_open() {
        assert_eq!(destination_of(&["tw"]), Ok(None));
        assert_eq!(
            destination_of(&["tw", "--settings"]),
            Ok(Some(Destination::Settings))
        );
        assert_eq!(destination_of(&["tw", "--dashboard"]), Ok(page("home")));
        assert_eq!(
            destination_of(&["tw", "--statistics"]),
            Ok(page("statistics"))
        );
        assert_eq!(
            destination_of(&["tw", "--dictionary"]),
            Ok(page("dictionary"))
        );
        assert_eq!(destination_of(&["tw", "--snippets"]), Ok(page("snippets")));
        assert_eq!(
            destination_of(&["tw", "--sync-backup"]),
            Ok(page("advanced"))
        );
        assert_eq!(destination_of(&["tw", "--account"]), Ok(page("about")));
        assert_eq!(destination_of(&["tw", "--setup"]), Ok(page("setup")));
        assert_eq!(
            destination_of(&["tw", "--files"]),
            Ok(Some(Destination::Files))
        );
        assert_eq!(
            destination_of(&["tw", "--page", "dictation"]),
            Ok(page("dictation"))
        );
        // A page is in the settings window, as on Windows.
        assert_eq!(
            destination_of(&["tw", "--settings", "--page=dictation"]),
            Ok(page("dictation"))
        );
        // The same page twice is still one.
        assert_eq!(
            destination_of(&["tw", "--sync-backup", "--page", "sync-backup"]),
            Ok(page("advanced"))
        );
        // A page or a window comes before a start in the background.
        let start = started(&["tw", "--background", "--settings"]);
        assert!(start.background);
        assert_eq!(start.destination, Ok(Some(Destination::Settings)));
    }

    #[test]
    fn opens_history_on_the_entry_that_follows() {
        assert_eq!(destination_of(&["tw", "--history"]), Ok(history(None)));
        let start = started(&["tw", "--history", ENTRY]);
        assert_eq!(start.files, Ok(vec![ENTRY.into()]));
        assert_eq!(start.destination, Ok(history(Some(ENTRY))));
        // An entry restored from a backup on Windows.
        assert_eq!(
            destination_of(&["tw", "--history", "backup:3fa9c2"]),
            Ok(history(Some("backup:3fa9c2")))
        );
        assert_eq!(
            destination_of(&["tw", "--history", "a.wav"]),
            Err("Not a History entry ID: a.wav".to_owned())
        );
        assert!(destination_of(&["tw", "--history", "/home/user/a.wav"]).is_err());
        assert_eq!(
            destination_of(&["tw", "--history", ENTRY, "a.wav"]),
            Err(
                "Files open on File Transcription and cannot be combined with another page."
                    .to_owned()
            )
        );
        // History is its own window, History & Sync a page.
        assert_eq!(
            destination_of(&["tw", "--history", "--page", "history"]),
            Err("Choose one page to open.".to_owned())
        );
        assert!(is_entry_id(ENTRY));
        assert!(is_entry_id(&"a".repeat(128)));
        assert!(!is_entry_id(&"a".repeat(129)));
        assert!(!is_entry_id(""));
        assert!(!is_entry_id("a b"));
        assert!(!is_entry_id("../a"));
    }

    #[test]
    fn refuses_unknown_pages_and_two_destinations() {
        let error = chosen(Some("settings")).unwrap_err();
        assert!(error.starts_with("Unknown page: settings. Pages: home, general,"));
        // The setup, About and the Windows names open pages as well.
        assert!(
            error.ends_with(", setup, about, shortcuts, plugins, audio, sync-backup, plugin:<id>.")
        );
        assert!(chosen(Some("plugins:groq")).is_err());
        assert!(chosen(Some("")).is_err());
        assert!(chosen(Some("plugin:")).is_err());
        assert!(chosen(Some("plugin:../groq")).is_err());
        let two = Err("Choose one page to open.".to_owned());
        assert_eq!(
            destination_of(&["tw", "--page", "dictation", "--files"]),
            two
        );
        assert_eq!(destination_of(&["tw", "--history", "--setup"]), two);
        assert_eq!(destination_of(&["tw", "--dashboard", "--statistics"]), two);
        assert_eq!(destination_of(&["tw", "--settings", "--files"]), two);
        assert_eq!(destination_of(&["tw", "--account", "--snippets"]), two);
    }

    #[test]
    fn files_open_on_file_transcription_and_on_no_other_page() {
        let files = Some(Destination::Files);
        let a = [OsString::from("a.wav")];
        assert_eq!(with_files(None, &a), Ok(files.clone()));
        assert_eq!(with_files(files.clone(), &a), Ok(files.clone()));
        assert_eq!(with_files(files.clone(), &[]), Ok(files));
        assert_eq!(with_files(None, &[]), Ok(None));
        assert_eq!(with_files(page("history"), &[]), Ok(page("history")));
        let refused = Err(
            "Files open on File Transcription and cannot be combined with another page.".to_owned(),
        );
        assert_eq!(with_files(page("dictation"), &a), refused);
        assert_eq!(with_files(page("setup"), &a), refused);
        assert_eq!(with_files(page("history"), &a), refused);
        assert_eq!(with_files(Some(Destination::Settings), &a), refused);
        assert_eq!(with_files(page("plugin:com.typewhisper.groq"), &a), refused);
        // Files come before a start in the background: the window opens on
        // File Transcription.
        let start = started(&["tw", "--background", "a.wav"]);
        assert!(start.background);
        assert_eq!(start.files, Ok(vec!["a.wav".into()]));
        assert_eq!(start.destination, Ok(Some(Destination::Files)));
    }

    #[test]
    fn takes_files_after_transcribe_file_as_on_windows() {
        // GLib takes the first file as the option's value and the others as
        // the files after it, which comes to the same.
        let start = started(&["tw", "--transcribe-file", "a.wav", "b.wav"]);
        assert_eq!(start.files, Ok(vec!["a.wav".into(), "b.wav".into()]));
        assert_eq!(start.destination, Ok(Some(Destination::Files)));
        let start = started(&["tw", "c.wav", "--transcribe-file=a.wav", "--files"]);
        assert_eq!(start.files, Ok(vec!["a.wav".into(), "c.wav".into()]));
        assert_eq!(start.destination, Ok(Some(Destination::Files)));
        assert_eq!(
            destination_of(&["tw", "--transcribe-file", "a.wav", "--history"]),
            Err("Choose one page to open.".to_owned())
        );
    }
}
