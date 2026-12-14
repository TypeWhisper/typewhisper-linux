//! The app: the settings window, the hotkeys, and the flow from recording to
//! transcription to insertion.

mod appearance;
mod backup;
mod discover;
mod feedback;
mod files;
mod general;
mod http_api;
mod installer;
mod language_model;
mod license;
mod live;
mod managed;
mod microphone;
mod packages;
mod palette;
mod preroll;
mod recorder;
mod setup;
mod submit_key;
mod support;
mod text_processing;
mod usage;
mod vocabulary;
mod workflow_editor;
mod workflow_hotkeys;
mod workflows;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::{Rc, Weak};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use adw::prelude::*;
use futures_util::StreamExt;
use gtk::{gio, glib};
use serde_json::{Value, json};
use tw_platform::accessibility::{Focus, FocusedField};
use tw_platform::audio::{LevelMeter, Recorder, SAMPLE_RATE};
use tw_platform::i18n::{n_, tr, tr_with};
use tw_platform::insert::{KeyInput, Paste, PasteKeys, TextInserter};
use tw_platform::secrets::{SecretError, SecretStore};
use tw_platform::settings::{self, Settings};
use tw_platform::shortcuts::{
    BindError, Command, PressInterpreter, ShortcutEvent, ShortcutSession, Signal,
};
use tw_platform::sound::{self, Clip};
use tw_platform::zbus;
use tw_plugin_host::{Host, InstalledPlugin, PluginError, PluginProcess, discover, plugin_dirs};
use tw_plugin_protocol::{PluginSettings, SpokenLanguages, TranscriptionOptions, error_kind};

use crate::APP_ID;
use crate::announce::{self, Urgency};
use crate::cloud::{self, ApiKeyGroup};
use crate::diagnostics::error_log::Category;
use crate::engine_setup::{
    AutoUnload, CallError, Configured, Effect, Ending, EngineSetup, ForDictation, Found, Idle,
    Input, ModelAction, ModelInfo, ModelState, Outcome, Request, Started, Step,
};
use crate::engine_threads;
use crate::error_log_window::ErrorLogWindow;
use crate::formatting;
use crate::hotkeys::{
    self, Action as Hotkey, CancelTarget, CancellationBehavior, EscapeConfirmation, EscapeGrab,
    EscapeMeans, EscapeOutcome, EscapeRoute, GrabStep, Hotkeys, Notice, PasteOnRelease, Runs,
    Stored,
};
use crate::key_guard;
use crate::kglobalaccel::KGlobalAccel;
use crate::kwin_script;
use crate::languages::{self, LanguageSelection, Task, TextLanguages};
use crate::launch::{self, Destination};
use crate::output::{self, Delivery, Preferences, ReviewReason, Target};
use crate::overlay::Overlay;
use crate::pages::advanced::{AdvancedPage, EscapeNote};
use crate::pages::appearance::AppearancePage;
use crate::pages::dictation::DictationPage;
use crate::pages::dictionary::DictionaryPage;
use crate::pages::discover::DiscoverPage;
use crate::pages::engine::EngineGroup;
use crate::pages::file_transcription::FileTranscriptionPage;
use crate::pages::general::GeneralPage;
use crate::pages::history::HistoryPage;
use crate::pages::home::{Hero, HomePage};
use crate::pages::hotkeys::HotkeysPage;
use crate::pages::license::LicensePage;
use crate::pages::plugin::{self, PluginPage};
use crate::pages::premium::PremiumPage;
use crate::pages::recovery::{self as recovery_page, RecoveryPage};
use crate::pages::snippets::SnippetsPage;
use crate::pages::statistics::StatisticsPage;
use crate::pages::workflows::WorkflowsPage;
use crate::pages::{AccessRow, ShortcutRow};
use crate::paste_key;
use crate::plugin_settings;
use crate::postprocessing;
use crate::recovery::{self, End, Kind, Recording as Kept, Retention, Store};
use crate::review;
use crate::server_profiles::{self, ServerProfiles};
use crate::setup_wizard::SetupWizard;
use crate::shell_bridge::{FocusedApp, ShellBridge};
use crate::silence::{self, Detector};
use crate::sounds::Event as SoundEvent;
use crate::status_menu::{Action, Activity, Choice, LanguageChoice, Menu, MenuState, Status};
use crate::terminals::{self, TerminalApps};
use crate::tray::{self, Tray};
use crate::window::{self, SettingsWindow};

/// The default engine, and its name while no engine is found.
const PARAKEET: &str = "com.typewhisper.parakeet";
const PARAKEET_NAME: &str = "NVIDIA Parakeet";
/// Shorter recordings are treated as accidental presses.
const MIN_SAMPLES: usize = SAMPLE_RATE as usize / 4;
/// The same quarter of a second, for the time between start and stop.
const MIN_RECORDING: Duration = Duration::from_millis(250);

const MODEL_SUMMARY: &str = n_("Runs offline with no API key.");
const CLOUD_MODEL_SUMMARY: &str = n_("Runs in the cloud with your API key.");
const SERVER_SUMMARY: &str = n_("Runs on a server of your choice.");
/// The macOS plugins' setting for the model a cloud engine uses.
const SELECTED_PLUGIN_MODEL: &str = "selectedModel";
/// Long enough to read "Copied to clipboard".
const COPIED_FEEDBACK: Duration = Duration::from_secs(2);
/// How long the indicator says that a workflow's language model failed, as
/// on macOS.
const WORKFLOW_FAILED_FEEDBACK: Duration = Duration::from_secs(4);
const ERROR_FEEDBACK: Duration = Duration::from_secs(3);
/// How long a failure shows that its recording was saved, as on macOS.
const RECOVERY_FEEDBACK: Duration = Duration::from_secs(12);
/// How often the indicator gets the input level while recording, as on macOS.
const LEVEL_INTERVAL: Duration = Duration::from_millis(33);
/// GNOME opens a second settings window for a second click while the first
/// is still on its way, which takes seconds.
const CONFIGURE_PAUSE: Duration = Duration::from_secs(3);
/// How long "No recent transcriptions" shows, as on macOS.
const NOTHING_TO_PASTE_FEEDBACK: Duration = Duration::from_millis(2500);
/// How often recovery recordings past their time are removed while the app
/// runs; it also does so at the start, at each recording and on Recovery.
const RECOVERY_CLEANUP: Duration = Duration::from_secs(60 * 60);
/// How long quitting waits for a recording to stop; its tail takes a second
/// at most.
const QUIT_RECORDER_WAIT: Duration = Duration::from_secs(2);
/// How long a model that loads again for a dictation may take before the
/// indicator says so, as on macOS: a warm model loads in well under a second.
const MODEL_LOADING_REVEAL: Duration = Duration::from_millis(750);
/// How long the desktop may take to bind hotkeys it knows before Home says
/// that its dialog waits for the user; such a bind takes a fraction of it.
const HOTKEY_DIALOG_REVEAL: Duration = Duration::from_secs(1);

/// How long an app started without its window waits for the status menu to
/// show, before it opens the window after all.
const STATUS_MENU_WAIT: Duration = Duration::from_secs(5);
const STATUS_MENU_CHECK: Duration = Duration::from_millis(500);

thread_local! {
    /// Set by `--background` until the first activation, which then opens
    /// no window.
    static IN_BACKGROUND: Cell<bool> = const { Cell::new(false) };
    /// Set at a first start until the first activation, which then opens
    /// the setup wizard instead of the settings, and while that start waits
    /// for the app to be ready, see `setup::activated`.
    static SETUP_DUE: RefCell<Option<Weak<App>>> = const { RefCell::new(None) };
    /// Set when a start opened a window of its own, History or the setup
    /// wizard, until the first activation, which then leaves the settings
    /// closed.
    static OWN_WINDOW: Cell<bool> = const { Cell::new(false) };
}

/// The window and the pages whose content the app keeps up to date.
struct Ui {
    window: Rc<SettingsWindow>,
    home: HomePage,
    general: GeneralPage,
    appearance: AppearancePage,
    dictation: DictationPage,
    recovery: RecoveryPage,
    hotkeys: HotkeysPage,
    files: FileTranscriptionPage,
    recorder: crate::pages::recorder::RecorderPage,
    history: HistoryPage,
    statistics: Rc<StatisticsPage>,
    advanced: AdvancedPage,
    discover: Rc<DiscoverPage>,
    premium: PremiumPage,
    license: LicensePage,
    dictionary: Rc<DictionaryPage>,
    snippets: Rc<SnippetsPage>,
    workflows: WorkflowsPage,
    setup: SetupWizard,
    error_log: ErrorLogWindow,
}

/// Transcription plugins that can run here, NVIDIA Parakeet first as the
/// default, then by name.
fn engines(mut plugins: Vec<InstalledPlugin>) -> Vec<InstalledPlugin> {
    plugins.retain(|p| is_transcription(p) && p.is_compatible());
    plugins.sort_by_cached_key(|p| (p.manifest.id != PARAKEET, p.manifest.name.to_lowercase()));
    plugins
}

fn is_transcription(plugin: &InstalledPlugin) -> bool {
    plugin
        .manifest
        .categories
        .iter()
        .any(|c| c == "transcription")
}

#[derive(Clone, Copy, Default, PartialEq)]
enum Phase {
    #[default]
    Idle,
    Recording,
    Transcribing,
}

#[derive(Default)]
struct State {
    connection: Option<zbus::Connection>,
    inserter: Option<Rc<TextInserter>>,
    /// Finds the focused field or terminal and reads the text around the
    /// cursor for app-aware formatting.
    focused_field: Option<Rc<FocusedField>>,
    /// The portal session with every hotkey, and the task that hears its
    /// signals.
    session: Option<Rc<ShortcutSession>>,
    listener: Option<glib::JoinHandle<()>>,
    /// The session that binds only Esc while a dictation runs, on desktops
    /// other than GNOME and KDE Plasma, and the task that hears it.
    escape_session: Option<(Rc<ShortcutSession>, glib::JoinHandle<()>)>,
    escape_opening: bool,
    /// Binding Esc failed or the user declined it; it is not asked for again
    /// until the dictation ends, so a dismissed dialog does not come back.
    escape_failed: bool,
    /// The desktop bound Esc without a key, so it cannot cancel; Advanced
    /// says so. Checked again at each dictation.
    escape_unassigned: bool,
    /// Without a key because another app holds Esc, in an X11 session.
    escape_taken: bool,
    /// kglobalacceld on KDE Plasma, which takes Esc while a dictation runs,
    /// and what the app asked it for.
    kglobalaccel: Option<Rc<KGlobalAccel>>,
    escape_grab: EscapeGrab,
    /// Counts what the app learned of the hotkeys' keys, so that a list
    /// that was asked for earlier does not undo a newer change.
    keys_generation: u64,
    interpreter: PressInterpreter,
    paste: PasteOnRelease,
    escape: EscapeConfirmation,
    /// Counts warnings in the indicator, so that a timer only removes its own.
    warning_generation: u64,
    /// The dictation that runs, by number, until its text is back.
    runs: Runs,
    recorder: Option<Recording>,
    /// The stream of the dictation that runs, while it may still send audio
    /// or wait for its text, also once the recording has stopped.
    live: Option<live::Control>,
    /// The desktop's keyring, opened when an engine first needs it.
    secrets: Option<Rc<SecretStore>>,
    /// Every installed plugin, by name, as the sidebar lists them.
    plugins: Vec<InstalledPlugin>,
    phase: Phase,
    busy: bool,
    /// True until the portals have answered at startup and the hotkeys
    /// bound. A dialog of the desktop for the hotkeys is a setup step, which
    /// Home shows meanwhile.
    starting: bool,
    /// Why the desktop portals cannot be reached.
    portal_error: Option<String>,
    /// Counts indicator updates, so that a feedback timer only hides its own state.
    indicator_generation: u64,
    bridge: Option<ShellBridge>,
    /// The indicator on desktops with a layer shell; GNOME has the extension.
    overlay: Option<Overlay>,
    /// The last announcement for screen readers, which is not said twice.
    announcements: announce::Recent,
    /// What the closed settings window is about to say, see
    /// [`announce::BURST`].
    announcement_burst: announce::Burst,
    terminal_apps: Option<Rc<TerminalApps>>,
    /// The profiles of the OpenAI-compatible engine, when its plugin is installed.
    server_profiles: Option<Rc<ServerProfiles>>,
    /// True while KWin runs the script that reports the active window.
    kwin_script: bool,
    /// The text of the last dictation, for "Copy Last Transcription".
    last_transcription: Option<String>,
    /// The status menu's tray icon, while the GNOME Shell extension does not
    /// show the menu.
    tray: Option<Tray>,
    /// The whole seconds the silence countdown shows, while it runs.
    countdown: Option<u32>,
    /// The dictation whose silence is watched. Turning the silence stop off
    /// ends the watch; turning it on applies from the next recording, as on
    /// macOS.
    silence_watch: Option<u64>,
    /// The recovery recordings as Recovery lists them.
    recordings: Vec<Kept>,
    /// The recovery recording that is being transcribed. No dictation
    /// starts meanwhile.
    recovering: Option<PathBuf>,
    /// Why the last try of a recovery recording failed, by recording.
    recovery_errors: HashMap<PathBuf, String>,
    /// The Flatpak's requests to turn Launch at Login on or off.
    launch_requests: general::PortalRequests,
    /// Where the last dictation went, which chooses its workflow. While a
    /// dictation runs, it is that one's, which `/v1/dictation/status` names.
    destination: workflows::Destination,
}

struct App {
    ui: Ui,
    /// The plugins' pages, added once the plugins are found.
    plugin_pages: RefCell<Vec<PluginPage>>,
    /// The API keys of the cloud engines, each on its engine's page.
    api_keys: RefCell<Vec<ApiKeyGroup>>,
    state: RefCell<State>,
    settings: RefCell<Settings>,
    /// Set while the app itself fills the pickers, so that only the user's
    /// choices count.
    filling_pickers: Cell<bool>,
    /// The engine, its plugin and its model. Only `drive_setup` changes it,
    /// apart from counting the dictations that begin.
    setup: RefCell<EngineSetup<Plugin>>,
    /// Requests and step outcomes for `drive_setup`, in the order they come.
    setup_inputs: async_channel::Sender<Input<Plugin>>,
    /// The status menu as the extension and the tray icon show it.
    status_menu: RefCell<Menu>,
    hotkeys: RefCell<Hotkeys>,
    /// "Change…" waits for the desktop's settings to open.
    configuring: Cell<bool>,
    /// The punctuation test on Advanced is open.
    testing_punctuation: Cell<bool>,
    /// What the user does with the tray icon, for `handle_tray`.
    tray_events: async_channel::Sender<tray::Event>,
    /// The recovery recordings, and the file of the recording that runs.
    recovery: RefCell<Store>,
    microphone: RefCell<microphone::Microphone>,
    /// The timer that unloads the idle local model, and the model it is for.
    unload_timer: RefCell<Option<(Idle, glib::SourceId)>>,
    /// Waits for the next change of the setup, see `App::setup_changed`.
    setup_waiters: RefCell<Vec<async_channel::Sender<()>>>,
    /// The microphone kept open between dictations.
    preroll: RefCell<preroll::Preroll>,
    /// The sounds, audio ducking and media pause.
    feedback: RefCell<feedback::Feedback>,
    /// The plugin catalog on Discover Plugins.
    discover: RefCell<discover::Discover>,
    /// Downloads, updates and removals of the plugins from the catalog.
    installer: RefCell<installer::Installer>,
    /// The local HTTP API for the command line tool and other local tools.
    http_api: RefCell<http_api::HttpApi>,
    /// The commercial and supporter licenses.
    license: RefCell<license::License>,
    /// The dictionary and the snippets.
    vocabulary: vocabulary::Vocabulary,
    /// The indicator as the user set it on Appearance.
    appearance: RefCell<appearance::Appearance>,
    /// The files on File Transcription and the batch that transcribes them.
    files: RefCell<files::Files>,
    /// The recording on Recorder, its folder and its player.
    recorder: RefCell<recorder::Recorder>,
    /// The settings an administrator manages, and what they allow.
    managed: RefCell<managed::Managed>,
    /// History and the usage statistics.
    usage: usage::Usage,
    /// The workflows in the user's order, and their file.
    workflows: RefCell<tw_workflows::Workflows>,
    workflows_file: RefCell<crate::dictionary::Storage>,
    /// The plugins' language models, for workflows.
    language_models: RefCell<language_model::LanguageModels>,
    /// The open workflow editor.
    workflow_editor: RefCell<Option<Rc<workflow_editor::Editor>>>,
    /// The setup wizard's state.
    wizard: RefCell<setup::Wizard>,
    /// The Error Log and the diagnostic log.
    support: RefCell<support::Support>,
}

/// A running plugin, shared with the worker threads that call it.
type Plugin = Arc<Mutex<PluginProcess>>;

/// The recording that runs.
struct Recording {
    recorder: Recorder,
    /// Who transcribes it, for the texts that explain a failure.
    source: Source,
    /// The language and task as they were when it began.
    asked: Asked,
    /// Its dictation's number.
    run: u64,
    /// The output settings as they were when it began.
    output: Preferences,
    /// For a paste locked to the field the recording began in, that field
    /// and its window, while AT-SPI is asked for them.
    target: Option<glib::JoinHandle<Target>>,
    /// The microphone it records from, the default input's too; `None`
    /// when the server names no default it lists.
    microphone: Option<String>,
    /// When it began, which is when an unloaded model began to load again.
    began: Instant,
    /// The app it is for and who transcribes it, for History.
    origin: usage::Origin,
    /// The app it began in, which chooses the workflow.
    destination: workflows::Destination,
    /// Its stream, for a model that takes the audio while the user speaks.
    live: Option<live::Live>,
    /// The microphone gain it applies, which follows the settings.
    gain: microphone::DictationGain,
}

/// What a dictation asks of the engine, and the languages of the text it
/// gives, for the steps after the engine.
struct Asked {
    options: TranscriptionOptions,
    text_languages: TextLanguages,
}

/// What a dictation's recording gave.
enum Heard {
    /// Too short to be a dictation.
    TooShort,
    /// No speech in it, so it did not go to the engine, as on macOS.
    Silent,
    /// The text, and the language the engine found, if it says.
    Text(String, Option<String>),
}

/// How a dictation's text left the app.
enum Delivered {
    Inserted,
    Copied,
    Review(ReviewReason),
}

/// With `--background`, as the autostart file starts it, the app starts
/// without opening its window. When it runs already, that start leaves it as
/// it is; any other start opens its window, on the page that `--page` or an
/// option of the Windows app such as `--dashboard` asks for, or on File
/// Transcription with the files given. `--history` and `--setup` open the
/// History window and the setup wizard instead. A page, a window or files
/// come first, so that a start with `--background` and files opens the
/// window as well.
pub fn handle_local_options(
    application: &adw::Application,
    options: &glib::VariantDict,
) -> std::ops::ControlFlow<glib::ExitCode> {
    let paths = match launch::files(options) {
        Ok(paths) => paths,
        Err(error) => {
            eprintln!("typewhisper: the files given could not be read: {error}");
            return std::ops::ControlFlow::Break(glib::ExitCode::FAILURE);
        }
    };
    match launch::destination(options, &paths) {
        Err(message) => {
            eprintln!("typewhisper: {message}");
            return std::ops::ControlFlow::Break(glib::ExitCode::FAILURE);
        }
        Ok(Some(Destination::Files)) if !paths.is_empty() => {
            let paths: Vec<gio::File> = paths.iter().map(gio::File::for_commandline_arg).collect();
            return in_app(application, false, |application| {
                application.open(&paths, "")
            });
        }
        Ok(Some(Destination::Files)) => {
            return in_app(application, false, |application| {
                application.activate_action(files::OPEN_PAGE, None)
            });
        }
        Ok(Some(Destination::Page(page))) => {
            // The setup wizard is a window of its own.
            let own_window = page == launch::SETUP;
            return in_app(application, own_window, |application| {
                application.activate_action(launch::SHOW_PAGE, Some(&page.to_variant()))
            });
        }
        Ok(Some(Destination::History(id))) => {
            let id = id.unwrap_or_default();
            return in_app(application, true, |application| {
                application.activate_action(launch::SHOW_HISTORY, Some(&id.to_variant()))
            });
        }
        // The window opens as at a start without options, also with
        // `--background`.
        Ok(Some(Destination::Settings)) => return std::ops::ControlFlow::Continue(()),
        Ok(None) => {}
    }
    let option = tw_platform::autostart::BACKGROUND_OPTION.trim_start_matches('-');
    if !options.contains(option) {
        return std::ops::ControlFlow::Continue(());
    }
    // Registering starts the app here, unless it runs already.
    IN_BACKGROUND.set(true);
    if let Err(error) = application.register(gio::Cancellable::NONE) {
        eprintln!("typewhisper: {error}");
        return std::ops::ControlFlow::Break(glib::ExitCode::FAILURE);
    }
    if application.is_remote() {
        return std::ops::ControlFlow::Break(glib::ExitCode::SUCCESS);
    }
    std::ops::ControlFlow::Continue(())
}

/// Does `request` in the app that runs, or in this one, which then goes on.
/// Files given are among the options, so GLib leaves opening them to the
/// app. When `request` opens a window of its own, the activation that
/// follows in this one leaves the settings closed.
fn in_app(
    application: &adw::Application,
    own_window: bool,
    request: impl FnOnce(&adw::Application),
) -> std::ops::ControlFlow<glib::ExitCode> {
    if let Err(error) = application.register(gio::Cancellable::NONE) {
        eprintln!("typewhisper: {error}");
        return std::ops::ControlFlow::Break(glib::ExitCode::FAILURE);
    }
    request(application);
    if application.is_remote() {
        return std::ops::ControlFlow::Break(glib::ExitCode::SUCCESS);
    }
    OWN_WINDOW.set(own_window);
    std::ops::ControlFlow::Continue(())
}

/// Files given to the app, from the command line or the file manager, go
/// to File Transcription, which opens. The app that runs gets them.
pub fn open(application: &adw::Application, files: &[gio::File], _hint: &str) {
    let paths: Vec<String> = files
        .iter()
        .filter_map(|file| file.path())
        .map(|path| path.to_string_lossy().into_owned())
        .collect();
    application.activate_action(files::ADD_FILES, Some(&paths.to_variant()));
}

/// Builds the app. After a restart it opens `restart_page`.
pub fn startup(application: &adw::Application, restart_page: Option<&str>) {
    // The shortcut keeps working after the window is closed.
    std::mem::forget(application.hold());
    let quit = gio::SimpleAction::new("quit", None);
    quit.connect_activate(glib::clone!(
        #[weak]
        application,
        move |_, _| application.quit()
    ));
    application.add_action(&quit);
    application.set_accels_for_action("app.quit", &["<Control>q"]);
    // The window's own close button is no Tab stop, so the keyboard closes
    // it as in other GNOME and KDE apps; the app keeps running.
    application.set_accels_for_action("window.close", &["<Control>w"]);
    crate::signals::quit_on_signals(application);

    // libadwaita has no style for a key that is named in running text, nor
    // for a row's subtitle that warns.
    let css = gtk::CssProvider::new();
    css.load_from_string(
        ".tw-key { padding: 2px 8px; border-radius: 6px; font-weight: 500; \
         background-color: color-mix(in srgb, var(--accent-bg-color) 18%, transparent); } \
         row.tw-disconnected .subtitle { color: var(--warning-color); opacity: 1; } \
         row.tw-failed .subtitle { color: var(--error-color); opacity: 1; } \
         row.tw-command .subtitle { font-family: monospace; } \
         .tw-badge { padding: 1px 7px; border-radius: 999px; \
         background-color: color-mix(in srgb, currentColor 10%, transparent); } \
         .tw-badge-accent { color: var(--accent-color); \
         background-color: color-mix(in srgb, var(--accent-bg-color) 22%, transparent); } \
         .tw-badge-warning { color: var(--warning-color); \
         background-color: color-mix(in srgb, var(--warning-bg-color) 22%, transparent); } \
         .tw-count { font-size: smaller; font-weight: bold; min-width: 12px; padding: 1px 5px; \
         border-radius: 999px; background-color: var(--accent-bg-color); \
         color: var(--accent-fg-color); } \
         .tw-step { min-width: 28px; min-height: 28px; border-radius: 999px; font-weight: bold; \
         background-color: color-mix(in srgb, currentColor 10%, transparent); } \
         .tw-step-active { background-color: var(--accent-bg-color); \
         color: var(--accent-fg-color); } \
         .tw-stat { padding: 12px; } \
         .tw-heat { background-color: var(--accent-bg-color); border-radius: 3px; }",
    );
    if let Some(display) = gtk::gdk::Display::default() {
        gtk::style_context_add_provider_for_display(
            &display,
            &css,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    }

    // Before anything is read or written there.
    tw_platform::make_app_files_private();
    let vocabulary = vocabulary::Vocabulary::load();
    let ui = build_ui(application, &vocabulary);
    let bridge = application
        .dbus_connection()
        .and_then(|c| ShellBridge::register(c).ok());
    let (setup_inputs, inputs) = async_channel::unbounded();
    let (tray_events, tray_inputs) = async_channel::unbounded();
    // Before any setting is used, as the managed settings take precedence.
    let managed = managed::Managed::load();
    let settings = Settings::load();
    let wizard = setup::Wizard::new(&settings, restart_page, IN_BACKGROUND.get());
    let support = support::Support::new(&settings);
    let hotkeys = Hotkeys::new(
        load_hotkeys(),
        settings.bool(settings::DICTATION_HOTKEYS_PAUSED, false),
    );
    let license = license::License::load(&settings);
    let data_dir = tw_platform::data_dir().unwrap_or_else(|_| PathBuf::from("."));
    let recovery = data_dir.join(recovery::DIRECTORY);
    let app = Rc::new(App {
        ui,
        plugin_pages: RefCell::default(),
        api_keys: RefCell::default(),
        state: RefCell::new(State {
            bridge,
            overlay: Overlay::new(),
            starting: true,
            ..Default::default()
        }),
        settings: RefCell::new(settings),
        filling_pickers: Cell::new(false),
        setup: RefCell::default(),
        setup_inputs,
        status_menu: RefCell::default(),
        hotkeys: RefCell::new(hotkeys),
        configuring: Cell::new(false),
        testing_punctuation: Cell::new(false),
        tray_events,
        recovery: RefCell::new(Store::new(recovery)),
        microphone: RefCell::default(),
        unload_timer: RefCell::default(),
        setup_waiters: RefCell::default(),
        preroll: RefCell::default(),
        feedback: RefCell::new(feedback::Feedback::new()),
        discover: RefCell::new(discover::Discover::new()),
        installer: RefCell::new(installer::Installer::new()),
        http_api: RefCell::default(),
        license: RefCell::new(license),
        vocabulary,
        appearance: RefCell::new(appearance::Appearance::new()),
        files: RefCell::default(),
        recorder: RefCell::default(),
        managed: RefCell::new(managed),
        usage: usage::Usage::new(&data_dir),
        workflows: RefCell::default(),
        workflows_file: RefCell::default(),
        language_models: RefCell::default(),
        workflow_editor: RefCell::default(),
        wizard: RefCell::new(wizard),
        support: RefCell::new(support),
    });
    support::start(&app, application);
    setup::start(&app, application);
    vocabulary::start(&app);
    installer::start(&app);
    start_recovery(&app);
    usage::start(&app);
    app.refresh_model();
    app.refresh_typing_row();
    app.refresh_hotkeys();

    for shortcut in app.shortcut_rows() {
        shortcut.button.connect_clicked(glib::clone!(
            #[strong]
            app,
            move |_| set_up_hotkeys(&app)
        ));
    }
    app.ui.hotkeys.change.connect_clicked(glib::clone!(
        #[weak]
        app,
        move |_| configure_hotkeys(&app)
    ));
    let advanced = &app.ui.advanced;
    advanced.show_auto_unload(app.auto_unload());
    advanced.auto_unload.connect_selected_notify(glib::clone!(
        #[weak]
        app,
        move |_| {
            let choice = app.ui.advanced.auto_unload_choice();
            let saved = app
                .settings
                .borrow_mut()
                .set_integer(settings::MODEL_AUTO_UNLOAD_SECONDS, choice.value());
            if let Err(error) = saved {
                app.notice(&tr_with(
                    "The setting could not be saved: {error}",
                    &[("error", &error.to_string())],
                ));
            }
            // As on macOS, the wait starts again with the new time. A model
            // that is unloaded stays so until it is needed.
            app.refresh_unload(true);
        }
    ));
    bind_setting(
        &app,
        &advanced.quiet_clips,
        settings::TRANSCRIBE_SHORT_QUIET_CLIPS_AGGRESSIVELY,
        true,
    );
    advanced.show_behavior(app.cancellation_behavior());
    advanced.cancellation.connect_selected_notify(glib::clone!(
        #[weak]
        app,
        move |_| {
            let behavior = app.ui.advanced.behavior();
            save_choice(&app, settings::CANCELLATION_BEHAVIOR, behavior.value());
            // A warning from the first of two presses no longer holds.
            app.clear_escape_warning();
            app.refresh_cancel_key();
        }
    ));
    app.refresh_escape_note();
    text_processing::start(&app);
    workflows::start(&app);
    for access in app.access_rows() {
        access.button.connect_clicked(glib::clone!(
            #[strong]
            app,
            move |_| {
                glib::spawn_future_local(approve_typing(Rc::clone(&app)));
            }
        ));
    }
    for engine in app.engine_groups() {
        engine.model_button.connect_clicked(glib::clone!(
            #[weak]
            app,
            move |_| {
                let request = app.setup.borrow().press_button();
                if let Some(request) = request {
                    app.request(request);
                }
            }
        ));
        engine.engine_picker.connect_selected_notify(glib::clone!(
            #[weak]
            app,
            move |picker| choose_engine(&app, picker.selected())
        ));
        engine.model_picker.connect_selected_notify(glib::clone!(
            #[weak]
            app,
            move |picker| choose_model(&app, picker.selected())
        ));
    }
    // Dictation's "Set Up" opens the engine's page; the wizard's brings the
    // window to the front too, see `setup::start`.
    app.ui
        .dictation
        .engine
        .set_up_button
        .connect_clicked(glib::clone!(
            #[weak]
            app,
            move |_| app.open_engine_page()
        ));
    let dictation = &app.ui.dictation;
    app.ui.window.connect_shown(glib::clone!(
        #[weak]
        app,
        move |page| {
            if let Some(engine) = window::plugin_of(page) {
                read_api_key(&app, engine);
            }
            if page == window::HOTKEYS {
                glib::spawn_future_local(list_hotkeys(Rc::clone(&app)));
            }
            if page == window::RECOVERY {
                app.clean_up_recovery();
            }
            if page == window::GENERAL {
                general::refresh(&app);
            }
            if page == window::DISCOVER_PLUGINS {
                discover::shown(&app);
            }
            if page == window::DICTIONARY {
                vocabulary::shown(&app);
            }
            if page == window::WORKFLOWS {
                workflows::shown(&app);
            }
            if page == window::ADVANCED {
                managed::shown(&app);
            }
            if page == window::LICENSE {
                license::shown(&app);
            }
        }
    ));
    for (row, key, default) in [
        (
            &dictation.preserve_clipboard,
            settings::PRESERVE_CLIPBOARD,
            false,
        ),
        (&dictation.app_formatting, settings::APP_FORMATTING, true),
        (
            &dictation.standalone_value_period,
            settings::STRIP_STANDALONE_VALUE_PERIOD,
            true,
        ),
        (
            &dictation.lock_paste,
            settings::LOCK_PASTE_TO_FOCUSED_FIELD,
            Preferences::default().lock_paste_to_focused_field,
        ),
    ] {
        bind_setting(&app, row, key, default);
    }
    bind_silence_stop(&app);
    dictation.show_output_mode(Preferences::load(&app.settings.borrow()).mode());
    dictation.output_mode.connect_selected_notify(glib::clone!(
        #[weak]
        app,
        move |_| {
            let mode = app.ui.dictation.output_mode();
            let saved = Preferences::save_mode(&mut app.settings.borrow_mut(), mode);
            if let Err(error) = saved {
                app.notice(&tr_with(
                    "The setting could not be saved: {error}",
                    &[("error", &error.to_string())],
                ));
            }
            app.ui.dictation.show_output_mode(mode);
        }
    ));
    let spoken_language = &dictation.spoken_language;
    spoken_language.show(&app.language_selection(), app.task());
    spoken_language.connect_selection(glib::clone!(
        #[weak]
        app,
        move |selection| {
            save_choice(&app, settings::SELECTED_LANGUAGE, &selection.stored());
            // The wizard shows the language too.
            app.refresh_hero();
            text_processing::refresh(&app);
            workflow_editor::language_changed(&app);
        }
    ));
    spoken_language.connect_task(glib::clone!(
        #[weak]
        app,
        move |task| {
            save_choice(&app, settings::SELECTED_TASK, task.stored());
            // A translation takes the English punctuation rules.
            text_processing::refresh(&app);
            // A workflow's test names English for a translation.
            workflow_editor::language_changed(&app);
        }
    ));
    let saved = app.settings.borrow().strings(settings::TERMINAL_APPS);
    let terminal_apps = TerminalApps::new(
        &dictation.terminal_apps,
        saved,
        glib::clone!(
            #[weak]
            app,
            move |app_ids| {
                let saved = app
                    .settings
                    .borrow_mut()
                    .set_strings(settings::TERMINAL_APPS, app_ids);
                if let Err(error) = saved {
                    app.notice(&tr_with(
                        "The setting could not be saved: {error}",
                        &[("error", &error.to_string())],
                    ));
                }
            }
        ),
    );
    app.state.borrow_mut().terminal_apps = Some(terminal_apps);
    microphone::start(&app);
    preroll::start(&app);
    feedback::start(&app);
    application.connect_shutdown(glib::clone!(
        #[weak]
        app,
        move |application| {
            // A recording that runs stops, so that its recovery file gets
            // what the recorder still holds and is closed. The next start
            // keeps it as after a crash. A recording thread that hangs gets
            // only so long.
            let recording = app.state.borrow_mut().recorder.take();
            if let Some(Recording { recorder, .. }) = recording
                && recorder.stop_within(QUIT_RECORDER_WAIT).is_none()
            {
                eprintln!("typewhisper: the recording did not stop in time; quitting anyway");
            }
            recorder::quit(&app);
            feedback::quit(&app);
            http_api::quit(&app);
            if app.state.borrow().kwin_script
                && let Some(connection) = application.dbus_connection()
            {
                kwin_script::unload(&connection);
            }
            if let Some(kglobalaccel) = app.state.borrow().kglobalaccel.as_ref() {
                kglobalaccel.release_now();
            }
            submit_key::quit();
        }
    ));
    if let Some(connection) = application.dbus_connection() {
        glib::spawn_future_local(start_kwin_script(Rc::clone(&app), connection));
    }
    glib::spawn_future_local(drive_setup(Rc::clone(&app), inputs));
    glib::spawn_future_local(handle_tray(Rc::clone(&app), tray_inputs));
    show_status_menu(&app);
    // The engine needs none of the desktop portals, so it starts while they
    // answer and while the desktop may wait for the user to add the hotkeys.
    // As on macOS, a model that unloads on its own loads with the first
    // dictation, not at the start.
    app.request(Request::FindEngines);
    let defer_load = app.auto_unload() != AutoUnload::Never;
    app.request(Request::Start { defer_load });
    general::start(&app);
    appearance::start(&app);
    files::start(&app);
    recorder::start(&app);
    discover::start(&app, restart_page);
    license::start(&app);
    managed::start(&app);
    http_api::start(&app);
    backup::start(&app);
    add_show_page(&app);
    // A plugin's page opens once the plugins are found.
    if let Some(page) = restart_page.filter(|page| window::plugin_of(page).is_none()) {
        app.ui.window.show(page);
    }
    if IN_BACKGROUND.get() {
        glib::spawn_future_local(reveal_without_status_menu(
            Rc::clone(&app),
            application.dbus_connection(),
        ));
    }
    if app.wizard.borrow().due {
        SETUP_DUE.set(Some(Rc::downgrade(&app)));
    }
    let bus = application.dbus_connection();
    glib::spawn_future_local(initialize(app, bus));
}

/// The actions that open the page or the History entry a start asked for,
/// see `launch`.
fn add_show_page(app: &Rc<App>) {
    let Some(application) = app.ui.window.window.application() else {
        return;
    };
    let show = gio::SimpleAction::new(launch::SHOW_PAGE, Some(glib::VariantTy::STRING));
    show.connect_activate(glib::clone!(
        #[weak]
        app,
        move |_, name| {
            let name: String = name.and_then(|n| n.get()).unwrap_or_default();
            show_page(&app, &name);
        }
    ));
    application.add_action(&show);
    let history = gio::SimpleAction::new(launch::SHOW_HISTORY, Some(glib::VariantTy::STRING));
    history.connect_activate(glib::clone!(
        #[weak]
        app,
        move |_, id| {
            let id: String = id.and_then(|id| id.get()).unwrap_or_default();
            show_history(&app, &id);
        }
    ));
    application.add_action(&history);
}

/// Opens the window on the page `name`. Other programs can ask for it over
/// the bus as well, so the name is checked again.
fn show_page(app: &Rc<App>, name: &str) {
    let Some(page) = launch::resolve(name) else {
        eprintln!("typewhisper: there is no page {name:?}");
        return;
    };
    if page == launch::SETUP {
        discover::forget_pending_page(app);
        setup::open(app, crate::setup_wizard::Step::Welcome);
    } else if page == launch::ABOUT {
        show_about(app, None);
    } else if window::plugin_of(&page).is_some() {
        app.present(None, None);
        discover::show_plugin_page(app, &page);
    } else {
        app.present(Some(&page), None);
    }
}

/// Opens the History window, on the entry `id` unless it is empty. Other
/// programs can ask for it over the bus as well, so the ID is checked again.
fn show_history(app: &Rc<App>, id: &str) {
    if id.is_empty() {
        usage::open_window(app, None, None);
    } else if launch::is_entry_id(id) {
        usage::open_window(app, Some(id), None);
    } else {
        eprintln!("typewhisper: {id:?} is no History entry ID");
    }
}

/// Opens the settings window with About over it.
fn show_about(app: &Rc<App>, token: Option<String>) {
    app.present(None, token);
    if let Some(application) = app.ui.window.window.application() {
        application.activate_action("about", None);
    }
}

/// Started without the window, the app shows only in the status menu, as on
/// macOS: in the extension's panel button on GNOME, or as a tray icon. On a
/// desktop that shows neither, the window opens after all, or the app would
/// run out of sight.
async fn reveal_without_status_menu(app: Rc<App>, bus: Option<gio::DBusConnection>) {
    let deadline = Instant::now() + STATUS_MENU_WAIT;
    loop {
        let (extension, item) = {
            let state = app.state.borrow();
            let extension = state
                .bridge
                .as_ref()
                .is_some_and(|bridge| bridge.extension_shows_menu());
            let item = state.tray.as_ref().is_some_and(|tray| tray.registered());
            (extension, item)
        };
        // The watcher took the item, and a host shows the items it has.
        let tray = match bus.as_ref() {
            Some(bus) if !extension && item => tray::host_shows_items(bus).await,
            _ => false,
        };
        if extension || tray {
            return;
        }
        if Instant::now() >= deadline {
            break;
        }
        glib::timeout_future(STATUS_MENU_CHECK).await;
    }
    app.present(None, None);
}

/// On KDE Plasma, has KWin report the active window, so that terminals without
/// AT-SPI objects, such as Konsole, are recognized.
async fn start_kwin_script(app: Rc<App>, connection: gio::DBusConnection) {
    let Some(kwin) = kwin_script::kwin_name(&connection).await else {
        return;
    };
    // Accepted before the script starts, so its first report counts.
    match app.state.borrow().bridge.as_ref() {
        Some(bridge) => bridge.accept_kwin_reports(kwin),
        None => return,
    }
    // Set first, so that quitting while the script starts still unloads it.
    app.state.borrow_mut().kwin_script = true;
    if let Err(error) = kwin_script::load(&connection).await {
        app.state.borrow_mut().kwin_script = false;
        eprintln!("typewhisper: KWin does not report the active window: {error}");
    }
}

/// Shows a setting in a switch row and saves every change right away.
fn bind_setting(app: &Rc<App>, row: &adw::SwitchRow, key: &'static str, default: bool) {
    row.set_active(app.settings.borrow().bool(key, default));
    row.connect_active_notify(glib::clone!(
        #[weak]
        app,
        move |row| {
            let saved = app.settings.borrow_mut().set_bool(key, row.is_active());
            if let Err(error) = saved {
                app.notice(&tr_with(
                    "The setting could not be saved: {error}",
                    &[("error", &error.to_string())],
                ));
            }
        }
    ));
}

pub fn activate(application: &adw::Application) {
    let own_window = OWN_WINDOW.replace(false);
    if IN_BACKGROUND.replace(false) {
        return;
    }
    // At the first start the wizard opens first, as on macOS.
    if let Some(app) = SETUP_DUE.take().and_then(|app| app.upgrade()) {
        setup::activated(&app);
        return;
    }
    // The start opened History or the setup wizard, which the settings
    // would cover.
    if own_window {
        return;
    }
    // Review windows belong to the app as well; activating it opens the settings.
    let settings = application
        .windows()
        .into_iter()
        .find(|window| window.is::<adw::ApplicationWindow>());
    if let Some(window) = settings {
        window.present();
    }
}

/// Builds the pages with content and the window around them; the plugins'
/// pages follow once the plugins are found.
fn build_ui(application: &adw::Application, vocabulary: &vocabulary::Vocabulary) -> Ui {
    let home = HomePage::new();
    let general = GeneralPage::new();
    let appearance = AppearancePage::new();
    let dictation = DictationPage::new();
    let recovery = RecoveryPage::new();
    let hotkeys = HotkeysPage::new();
    let files = FileTranscriptionPage::new();
    let recorder = crate::pages::recorder::RecorderPage::new();
    let history = HistoryPage::new();
    let statistics = StatisticsPage::new();
    let advanced = AdvancedPage::new();
    let discover = DiscoverPage::new();
    let premium = PremiumPage::new();
    let license = LicensePage::new();
    let dictionary = DictionaryPage::new(Rc::clone(&vocabulary.dictionary));
    let snippets = SnippetsPage::new(Rc::clone(&vocabulary.snippets));
    let workflows = WorkflowsPage::new();
    let window = SettingsWindow::new(
        application,
        &[
            (window::HOME, home.page.clone().upcast()),
            (window::GENERAL, general.page.clone().upcast()),
            (window::APPEARANCE, appearance.page.clone().upcast()),
            (window::DICTATION, dictation.page.clone().upcast()),
            (window::RECOVERY, recovery.page.clone().upcast()),
            (window::HOTKEYS, hotkeys.page.clone().upcast()),
            (window::FILE_TRANSCRIPTION, files.page.clone().upcast()),
            (window::RECORDER, recorder.page.clone().upcast()),
            (window::HISTORY, history.page.clone().upcast()),
            (window::STATISTICS, statistics.page.clone().upcast()),
            (window::ADVANCED, advanced.page.clone().upcast()),
            (window::DISCOVER_PLUGINS, discover.page.clone().upcast()),
            (window::PREMIUM, premium.page.clone().upcast()),
            (window::LICENSE, license.page.clone().upcast()),
            (window::DICTIONARY, dictionary.page.clone().upcast()),
            (window::SNIPPETS, snippets.page.clone().upcast()),
            (window::WORKFLOWS, workflows.page.clone().upcast()),
        ],
    );
    Ui {
        window,
        home,
        general,
        appearance,
        dictation,
        recovery,
        hotkeys,
        files,
        recorder,
        history,
        statistics,
        advanced,
        discover,
        premium,
        license,
        dictionary,
        snippets,
        workflows,
        setup: SetupWizard::new(application),
        error_log: ErrorLogWindow::new(application),
    }
}

impl App {
    /// Hands the engine setup a request; `drive_setup` carries it out.
    fn request(&self, request: Request) {
        self.send(Input::Request(request));
    }

    fn send(&self, input: Input<Plugin>) {
        // The channel is unbounded, and its receiver lives as long as the app.
        let _ = self.setup_inputs.try_send(input);
    }

    /// Hears the next change of the engine setup, once.
    fn setup_changed(&self) -> async_channel::Receiver<()> {
        let (sender, receiver) = async_channel::bounded(1);
        self.setup_waiters.borrow_mut().push(sender);
        receiver
    }

    /// When the user wants an idle local model unloaded.
    fn auto_unload(&self) -> AutoUnload {
        AutoUnload::from_value(
            self.settings
                .borrow()
                .integer(settings::MODEL_AUTO_UNLOAD_SECONDS),
        )
    }

    /// Arms the timer that unloads the idle local model once the chosen time
    /// has passed, or stops it while the model is in use. A use or another
    /// plugin restarts the wait, and so does `restart`, for a new time.
    fn refresh_unload(self: &Rc<Self>, restart: bool) {
        let idle = self.setup.borrow().idle();
        let mut timer = self.unload_timer.borrow_mut();
        if !restart && timer.as_ref().map(|(armed, _)| *armed) == idle {
            return;
        }
        if let Some((_, source)) = timer.take() {
            source.remove();
        }
        let (Some(idle), Some(delay)) = (idle, self.auto_unload().delay()) else {
            return;
        };
        let app = Rc::downgrade(self);
        let source = glib::timeout_add_local_once(delay, move || {
            let Some(app) = app.upgrade() else {
                return;
            };
            // The timer has run out, so its source is gone.
            app.unload_timer.borrow_mut().take();
            app.request(Request::Unload(idle));
        });
        *timer = Some((idle, source));
    }

    /// Shows a step of a dictation's processing in the indicator. A warning
    /// after the first of two Esc presses stays.
    fn show_step(&self, text: &str) {
        self.indicator("processing", text);
        let target = self.cancel_target();
        let warned = self.state.borrow().escape.warning(target, Instant::now());
        if let Some(target) = warned {
            self.warning(&target.warning());
        }
    }

    /// A toast in the window, for news of work the app does on its own, such
    /// as a search for plugins or a microphone that comes or goes. It waits
    /// in the window until the user looks.
    fn toast(&self, text: &str) {
        self.ui.window.toast(text);
    }

    fn toast_long(&self, text: &str) {
        self.ui.window.toast_long(text);
    }

    /// A toast in the window, and the notice card while the window is not
    /// in front: for what the user did, such as a dictation, a copy, a file
    /// transcription or the installation of a plugin, and for what failed of
    /// it. The user may be elsewhere then, as with a hotkey or the status
    /// menu, or while a download runs.
    fn notice(&self, text: &str) {
        self.ui.window.toast(text);
        appearance::notice(self, text, false);
    }

    fn notice_long(&self, text: &str) {
        self.ui.window.toast_long(text);
        appearance::notice(self, text, true);
    }

    /// A notice whose toast has a button that runs `pressed`. The card has
    /// no buttons, as it takes no clicks; it stays as long as the toast.
    fn notice_with_button(&self, text: &str, button: &str, pressed: impl Fn() + 'static) {
        self.ui.window.toast_with_button(text, button, pressed);
        appearance::notice(self, text, true);
    }

    /// Dictation always shows the access row, Home while access is missing,
    /// and the wizard on its permissions step.
    fn access_rows(&self) -> [&AccessRow; 3] {
        [
            &self.ui.dictation.access,
            &self.ui.home.access,
            &self.ui.setup.access,
        ]
    }

    /// The hotkeys' notice, on Hotkeys, on Home and in the wizard.
    fn shortcut_rows(&self) -> [&ShortcutRow; 3] {
        [
            &self.ui.hotkeys.notice,
            &self.ui.home.shortcut,
            &self.ui.setup.shortcut,
        ]
    }

    /// The engine and its model, on Dictation and in the wizard.
    fn engine_groups(&self) -> [&EngineGroup; 2] {
        [&self.ui.dictation.engine, &self.ui.setup.engine]
    }

    /// Sends a state to the indicator; `idle` hides it, unless it always
    /// shows. The GNOME Shell extension draws it from the bus signal, the
    /// overlay on other desktops, as Appearance sets it.
    fn indicator(&self, state: &str, text: &str) {
        self.state.borrow_mut().indicator_generation += 1;
        appearance::show_state(self, state, text);
    }

    /// Shows the text of the dictation so far beside the indicator, see
    /// [`live`]; empty text hides it.
    fn live_text(&self, text: &str) {
        appearance::live_text(self, text);
    }

    /// Sends the input level, from 0 to 1, to the indicator's waveform.
    fn level(&self, level: f32) {
        let state = self.state.borrow();
        if let Some(bridge) = state.bridge.as_ref() {
            bridge.set_level(level);
        }
        if let Some(overlay) = state.overlay.as_ref() {
            overlay.set_level(level);
        }
    }

    /// Shows a result in the indicator and hides it after `duration`, unless
    /// another state has replaced it by then; with no `duration`, the
    /// indicator hides at once. Screen readers hear it either way.
    fn indicator_feedback(self: &Rc<Self>, state: &str, text: &str, duration: Duration) {
        self.result_feedback(state, text, None, duration);
    }

    /// Shows a dictation's result, as [`Self::indicator_feedback`], and
    /// says how many words of the `transcript` went out.
    fn dictation_feedback(
        self: &Rc<Self>,
        state: &str,
        text: &str,
        transcript: &str,
        duration: Duration,
    ) {
        self.result_feedback(state, text, Some(transcript), duration);
    }

    fn result_feedback(
        self: &Rc<Self>,
        state: &str,
        text: &str,
        transcript: Option<&str>,
        duration: Duration,
    ) {
        let (message, urgency) = announce::feedback(state, text, transcript);
        if duration.is_zero() {
            self.indicator("idle", "");
            self.announce(&message, urgency);
            return;
        }
        self.indicator(state, text);
        self.announce(&message, urgency);
        let generation = self.state.borrow().indicator_generation;
        let app = Rc::clone(self);
        glib::timeout_add_local_once(duration, move || {
            if app.state.borrow().indicator_generation == generation {
                app.indicator("idle", "");
            }
        });
    }

    /// Reports a failed dictation where the user is looking: in the indicator
    /// and to screen readers, and as a toast while the window shows. As on
    /// macOS, the Error Log keeps it.
    fn dictation_failed(self: &Rc<Self>, text: &str, category: Category) {
        self.failure_feedback(text, None, category);
    }

    /// Reports a failure as [`Self::dictation_failed`] does. `transcript` is
    /// the text of a dictation that went to the review window instead;
    /// screen readers hear its word count first, as on macOS.
    fn failure_feedback(self: &Rc<Self>, text: &str, transcript: Option<&str>, category: Category) {
        support::record_error(self, text, category);
        support::event(self, "dictation.failed", &[("category", category.value())]);
        self.show_failure(text, transcript);
    }

    /// Shows a failure as [`Self::failure_feedback`] does, without keeping
    /// it in the Error Log: for a dictation that gave nothing.
    fn show_failure(self: &Rc<Self>, text: &str, transcript: Option<&str>) {
        self.result_feedback("error", text, transcript, ERROR_FEEDBACK);
        // After the announcement, as libadwaita says the toast too. The
        // indicator shows it, so the notice card does not.
        if self.window_shows() {
            self.ui.window.toast(text);
        }
        feedback::play(self, SoundEvent::Error);
    }

    /// Whether the settings window shows, so that an error can show there as
    /// a toast too. Screen readers hear the error without it, see
    /// [`Self::announce`]; libadwaita would say a toast in the closed window
    /// a second time.
    fn window_shows(&self) -> bool {
        self.ui.window.window.is_visible()
    }

    /// Says `message` to a screen reader, through the indicator while it
    /// shows, else through a window of the app on screen, such as the
    /// settings window or a review window, else through the closed settings
    /// window; see `crate::announce`.
    fn announce(&self, message: &str, urgency: Urgency) {
        let indicator = self
            .state
            .borrow()
            .overlay
            .as_ref()
            .and_then(Overlay::speaker);
        let speaker = indicator
            .or_else(|| {
                let application = self.ui.window.window.application()?;
                let shown = application.windows().into_iter().find(|w| w.is_visible());
                shown.map(Cast::upcast)
            })
            .unwrap_or_else(|| self.ui.window.speaker());
        self.announce_in(&speaker, message, urgency);
    }

    /// Says `message` through `speaker`, a window that stays on screen or a
    /// widget in one. Orca drops what a window said once that window hides,
    /// as the indicator may right after. What a widget says goes out a
    /// moment later, together with what follows it, see
    /// [`announce::BURST`].
    fn announce_in(&self, speaker: &impl IsA<gtk::Widget>, message: &str, urgency: Urgency) {
        let admitted = self
            .state
            .borrow_mut()
            .announcements
            .admit(message, Instant::now());
        let Some(message) = admitted else {
            return;
        };
        if speaker.is::<gtk::Window>() {
            announce::say(speaker, &message, urgency.priority());
            return;
        }
        let burst = self.state.borrow().announcement_burst.clone();
        if burst.add(message, urgency) {
            let speaker = speaker.clone().upcast::<gtk::Widget>();
            glib::timeout_add_local_once(announce::BURST, move || {
                if let Some((message, urgency)) = burst.take() {
                    announce::say(&speaker, &message, urgency.priority());
                }
            });
        }
    }

    /// The window the desktop reports as focused, if it reports one.
    fn focused_window(&self) -> FocusedApp {
        let state = self.state.borrow();
        state
            .bridge
            .as_ref()
            .map(|b| b.focused_app())
            .unwrap_or_default()
    }

    /// True when the app the desktop reports as focused is a terminal.
    fn focused_app_is_terminal(&self) -> bool {
        let Some(focused) = self.state.borrow().bridge.as_ref().map(|b| b.focused_app()) else {
            return false;
        };
        let added = self.settings.borrow().strings(settings::TERMINAL_APPS);
        terminals::is_terminal(&focused.app_id, &added)
    }

    fn typing_approved(&self) -> bool {
        self.state
            .borrow()
            .inserter
            .as_ref()
            .is_some_and(|i| i.is_approved())
    }

    fn refresh_typing_row(&self) {
        let approved = self.typing_approved();
        for access in self.access_rows() {
            access.show(approved);
        }
        self.refresh_hero();
    }

    /// Shows each hotkey's keys, and what still needs doing.
    fn refresh_hotkeys(&self) {
        let connected = self.state.borrow().connection.is_some();
        let hotkeys = self.hotkeys.borrow();
        let notice = hotkeys.notice();
        let (title, text, button) = notice.texts();
        // Setting up binds again and closes the session that runs, which
        // would lose the release of a held key; resuming has no session.
        let can_bind = !self.rebind_would_cut_recording() || hotkeys.is_paused();
        for shortcut in self.shortcut_rows() {
            shortcut.show(&title, &text, button.as_deref());
            shortcut
                .button
                .set_sensitive(connected && !hotkeys.is_binding() && can_bind);
        }
        let page = &self.ui.hotkeys;
        page.show_notice(notice != Notice::None);
        page.show_rows(|action| hotkeys.row(action));
        page.show_change(
            hotkeys.configurable(),
            hotkeys.can_configure() && !self.configuring.get(),
        );
        drop(hotkeys);
        workflow_hotkeys::refresh(self);
        self.refresh_hero();
    }

    /// A recording runs on the hotkeys' open session, whose listener must
    /// hear the release of a held key.
    fn rebind_would_cut_recording(&self) -> bool {
        let state = self.state.borrow();
        state.phase == Phase::Recording && state.session.is_some()
    }

    /// Saves what the app remembers of the hotkeys, and whether they are
    /// paused.
    fn save_hotkeys(&self) {
        let (stored, paused) = {
            let hotkeys = self.hotkeys.borrow();
            (hotkeys.stored().to_json(), hotkeys.is_paused())
        };
        let written = hotkeys_path()
            .and_then(|path| tw_platform::files::write_private(&path, stored.as_bytes()));
        if let Err(error) = written {
            eprintln!("typewhisper: the hotkeys could not be saved: {error}");
        }
        let saved = self
            .settings
            .borrow()
            .bool(settings::DICTATION_HOTKEYS_PAUSED, false);
        if saved != paused {
            let result = self
                .settings
                .borrow_mut()
                .set_bool(settings::DICTATION_HOTKEYS_PAUSED, paused);
            if let Err(error) = result {
                self.notice(&tr_with(
                    "The setting could not be saved: {error}",
                    &[("error", &error.to_string())],
                ));
            }
        }
    }

    fn cancellation_behavior(&self) -> CancellationBehavior {
        let saved = self
            .settings
            .borrow()
            .string(settings::CANCELLATION_BEHAVIOR);
        CancellationBehavior::from_value(saved.as_deref())
    }

    /// How Esc reaches the app while a dictation runs.
    fn escape_route(&self) -> EscapeRoute {
        let state = self.state.borrow();
        EscapeRoute::new(EscapeMeans {
            gnome: is_gnome(),
            extension: state.bridge.as_ref().is_some_and(|b| b.takes_cancel_key()),
            kglobalaccel: state.kglobalaccel.is_some(),
            portal: state.connection.is_some(),
        })
    }

    /// Advanced says when the desktop gives the app no Esc.
    fn refresh_escape_note(&self) {
        let route = self.escape_route();
        let state = self.state.borrow();
        let note = match route {
            EscapeRoute::None => EscapeNote::NeedsExtension,
            EscapeRoute::Portal if state.escape_unassigned && state.escape_taken => {
                EscapeNote::Taken
            }
            EscapeRoute::Portal if state.escape_unassigned => EscapeNote::NoKey,
            EscapeRoute::KGlobalAccel if state.escape_grab.refused() => EscapeNote::Taken,
            _ => EscapeNote::None,
        };
        drop(state);
        self.ui.advanced.show_escape(note);
    }

    /// Removes the warning after the first of two Esc presses, and forgets
    /// that press.
    fn clear_escape_warning(&self) {
        {
            let mut state = self.state.borrow_mut();
            state.escape.clear();
            state.warning_generation += 1;
        }
        self.warning(&self.countdown_text());
    }

    /// What Esc and the Cancel hotkey would cancel now, if anything.
    fn cancel_target(&self) -> Option<CancelTarget> {
        let state = self.state.borrow();
        if !state.runs.is_running() {
            return None;
        }
        match state.phase {
            Phase::Recording => Some(CancelTarget::Recording),
            Phase::Transcribing => Some(CancelTarget::Transcription),
            Phase::Idle => None,
        }
    }

    /// Takes Esc from the other apps while a dictation can be cancelled, and
    /// gives it back afterwards: through the GNOME Shell extension, KDE
    /// Plasma's KGlobalAccel, or a second portal session elsewhere.
    fn refresh_cancel_key(self: &Rc<Self>) {
        let wanted = self.cancel_target().is_some() && self.cancellation_behavior().takes_escape();
        let route = self.escape_route();
        if let Some(bridge) = self.state.borrow().bridge.as_ref() {
            bridge.set_cancel_key(wanted && route == EscapeRoute::Extension);
        }
        grab_escape(self, wanted && route == EscapeRoute::KGlobalAccel);
        if route == EscapeRoute::Portal && wanted {
            open_escape_session(self);
        } else {
            self.state.borrow_mut().escape_failed = false;
            close_escape_session(self);
        }
    }

    /// Shows `text` in the indicator in place of the waveform or the step;
    /// empty text removes it.
    fn warning(&self, text: &str) {
        let state = self.state.borrow();
        if let Some(bridge) = state.bridge.as_ref() {
            bridge.set_warning(text);
        }
        if let Some(overlay) = state.overlay.as_ref() {
            overlay.set_warning(text);
        }
    }

    /// Shows the warning after the first of two Esc presses until the
    /// confirmation window ends.
    fn show_escape_warning(self: &Rc<Self>, target: CancelTarget) {
        let generation = {
            let mut state = self.state.borrow_mut();
            state.warning_generation += 1;
            state.warning_generation
        };
        self.warning(&target.warning());
        self.announce(&target.warning(), Urgency::Normal);
        let app = Rc::clone(self);
        glib::timeout_add_local_once(hotkeys::CONFIRMATION_WINDOW, move || {
            if app.state.borrow().warning_generation == generation {
                app.warning(&app.countdown_text());
            }
        });
    }

    /// The silence countdown's text, or none while it does not run.
    fn countdown_text(&self) -> String {
        self.state
            .borrow()
            .countdown
            .map(silence::countdown_text)
            .unwrap_or_default()
    }

    /// Shows the silence countdown in the indicator, or removes it. The
    /// warning after a first Esc press comes first, as on macOS; the
    /// countdown shows again once it ends.
    fn show_countdown(&self, countdown: Option<u32>) {
        let changed = {
            let mut state = self.state.borrow_mut();
            let changed = state.countdown != countdown;
            state.countdown = countdown;
            changed
        };
        let target = self.cancel_target();
        let warned = self
            .state
            .borrow()
            .escape
            .warning(target, Instant::now())
            .is_some();
        if changed && !warned {
            self.warning(&self.countdown_text());
        }
    }

    /// How long recovery recordings stay, as saved.
    fn retention(&self) -> Retention {
        Retention::from_value(
            self.settings
                .borrow()
                .integer(settings::DICTATION_RECOVERY_RETENTION_DAYS),
        )
    }

    /// Removes the recovery recordings past their time, and lists the rest.
    fn clean_up_recovery(&self) {
        let retention = self.retention();
        self.recovery
            .borrow()
            .apply_retention(retention, SystemTime::now());
        self.refresh_recovery();
    }

    /// Reads the recovery recordings again and shows them.
    fn refresh_recovery(&self) {
        let recordings = self.recovery.borrow().recordings();
        {
            let mut state = self.state.borrow_mut();
            // The errors of recordings that are gone go with them.
            state
                .recovery_errors
                .retain(|path, _| recordings.iter().any(|r| &r.path == path));
            state.recordings = recordings;
        }
        self.show_recovery();
    }

    /// A recovery recording can be transcribed now: no dictation and no
    /// other recording is being transcribed, and the engine is ready.
    fn can_transcribe_recovery(&self) -> bool {
        let state = self.state.borrow();
        state.phase == Phase::Idle
            && !state.busy
            && state.recovering.is_none()
            && !discover::restarting(self)
            && !http_api::holds_engine(self)
            && self.setup.borrow().can_dictate()
    }

    fn show_recovery(&self) {
        let can_transcribe = self.can_transcribe_recovery();
        let retention = self.retention();
        let state = self.state.borrow();
        self.ui.recovery.show(
            &state.recordings,
            &recovery_page::View {
                retention,
                transcribing: state.recovering.as_deref(),
                can_transcribe,
                errors: &state.recovery_errors,
            },
        );
    }

    /// Keeps or removes the file of the dictation that just ended. Returns
    /// the recording kept for a failed dictation.
    fn finish_recovery(&self, end: End<'_>) -> Option<PathBuf> {
        let retention = self.retention();
        let kept = self.recovery.borrow_mut().finish_active(
            recovery::keep_as(end),
            retention,
            SystemTime::now(),
        );
        self.refresh_recovery();
        kept.filter(|_| matches!(end, End::Empty(_) | End::Failed(_)))
    }

    /// The engine in use.
    fn engine(&self) -> Option<InstalledPlugin> {
        self.setup.borrow().engine().cloned()
    }

    /// Who failures of the running engine are about.
    fn source(&self) -> Source {
        Source::new(self.engine().as_ref(), self.current_model().as_ref())
    }

    /// The server the running OpenAI-compatible engine sends recordings to.
    fn server_url(&self) -> Option<String> {
        let model = self.current_model()?;
        let profiles = self.state.borrow().server_profiles.clone()?;
        profiles.base_url(&model.id).filter(|url| !url.is_empty())
    }

    /// The model in use.
    fn current_model(&self) -> Option<ModelInfo> {
        self.setup.borrow().current_model().cloned()
    }

    /// The spoken language as saved. It stays when the engine changes.
    fn language_selection(&self) -> LanguageSelection {
        let stored = self.settings.borrow().string(settings::SELECTED_LANGUAGE);
        LanguageSelection::from_stored(stored.as_deref())
    }

    fn task(&self) -> Task {
        Task::from_stored(
            self.settings
                .borrow()
                .string(settings::SELECTED_TASK)
                .as_deref(),
        )
    }

    /// What the model in use does with spoken languages, once it is known.
    fn spoken_languages(&self) -> Option<SpokenLanguages> {
        self.current_model().map(|model| model.languages)
    }

    /// Whether the next dictation is translated into English: the task asks
    /// for it and the model in use can, as `languages::options` decides.
    fn translates(&self) -> bool {
        self.task() == Task::Translate
            && self
                .spoken_languages()
                .is_some_and(|support| support.supports_translation)
    }

    /// What the next dictation asks of the engine: the spoken language and the
    /// task, as far as the model in use takes them, and the dictionary terms,
    /// which [`dictation_options`] may leave out where the audio goes.
    /// The text keeps the selected languages also where the engine takes
    /// none.
    fn transcription_options(&self) -> Asked {
        let support = self.spoken_languages().unwrap_or_default();
        let selection = self.language_selection();
        let mut options = languages::options(&selection, self.task(), &support);
        options.prompt = vocabulary::terms_prompt(self);
        Asked {
            text_languages: languages::text_languages(&selection, &support, &options),
            options,
        }
    }

    /// Opens the page of the engine in use, where its API key or its server
    /// is set up.
    fn open_engine_page(&self) {
        if let Some(engine) = self.engine() {
            self.ui
                .window
                .show(&window::plugin_page(&engine.manifest.id));
        }
    }

    /// A cloud engine that starts reads its key from the keyring and shows
    /// it on its page; opening the page does not read it a second time.
    fn expect_api_key(&self, engine: &InstalledPlugin) {
        for group in self.api_keys.borrow().iter() {
            if group.engine() == engine.manifest.id {
                group.expect_key();
            }
        }
    }

    /// Shows the API key of the engine with the ID `engine` on its page.
    fn show_api_key(&self, engine: &str, key: Option<&str>) {
        for group in self.api_keys.borrow().iter() {
            if group.engine() == engine {
                group.show_key(key);
            }
        }
    }

    /// Shows the engines and the running engine's models in the pickers.
    fn refresh_pickers(&self) {
        let setup = self.setup.borrow();
        let engines: Vec<&str> = setup.offered().map(|e| e.manifest.name.as_str()).collect();
        let models: Vec<String> = setup.models().iter().map(ModelInfo::label).collect();
        let models: Vec<&str> = models.iter().map(String::as_str).collect();
        self.filling_pickers.set(true);
        for group in self.engine_groups() {
            group.show_pickers(
                &engines,
                setup.offered_index(),
                &models,
                setup.model_index(),
            );
        }
        self.filling_pickers.set(false);
    }

    /// The pickers, "Use as Engine" and the API keys work while nothing runs:
    /// no dictation, download, start or keyring access. The setup does not
    /// depend on it, but a choice that cannot take effect at once would only
    /// confuse.
    fn refresh_picker_sensitivity(&self) {
        let state = self.state.borrow();
        let sensitive = self.setup.borrow().settled() && state.phase == Phase::Idle && !state.busy;
        drop(state);
        // The engine and model the managed settings enforce stay.
        let locked = self.restrictions().locks_engine();
        for group in self.engine_groups() {
            group.set_pickers_sensitive(sensitive, locked);
        }
        for page in self.plugin_pages.borrow().iter() {
            page.set_use_sensitive(sensitive);
        }
        for group in self.api_keys.borrow().iter() {
            group.set_sensitive(sensitive);
        }
        // Transcribe on Recovery waits for the same.
        self.show_recovery();
    }

    fn refresh_model(&self) {
        let (model, several, button) = {
            let setup = self.setup.borrow();
            (
                setup.state().clone(),
                setup.models().len() > 1,
                setup.button(),
            )
        };
        let current = self.current_model();
        let engine = self.engine();
        let server = engine.as_ref().is_some_and(is_server_engine);
        let title = match (&current, &engine) {
            // The picker lists the models by their own names, such as "Base";
            // the row names the engine too.
            (Some(current), Some(engine)) if several => {
                format!("{} {}", engine.manifest.name, current.label())
            }
            (Some(current), _) => current.label(),
            (None, Some(engine)) => engine.manifest.name.clone(),
            // The search found no engine; the subtitle says what to install.
            (None, None) if matches!(model, ModelState::Unavailable(_)) => tr("No Engine"),
            (None, None) => PARAKEET_NAME.to_owned(),
        };
        // A model the managed settings do not let download has no button, and
        // the row says why.
        let refused = self.restrictions().model_downloads().filter(|_| {
            matches!(model, ModelState::NotDownloaded) || button == Some(ModelAction::Download)
        });
        let subtitle = match &model {
            ModelState::Searching => tr("Starting…"),
            ModelState::Unavailable(error) | ModelState::Failed(error) => error.clone(),
            ModelState::Lost => tr("The speech model stopped unexpectedly."),
            ModelState::NotDownloaded if refused.is_some() => format!(
                "{} {}",
                tr(MODEL_SUMMARY),
                refused
                    .map(crate::managed::Refusal::text)
                    .unwrap_or_default()
            ),
            ModelState::NotDownloaded => format!(
                "{} {}",
                tr(MODEL_SUMMARY),
                tr_with(
                    "Connect to the internet to download it ({size}).",
                    &[(
                        "size",
                        &glib::format_size(current.as_ref().map_or(0, |m| m.size_bytes)),
                    )],
                )
            ),
            ModelState::Downloading(Some(_)) => tr("Downloading…"),
            ModelState::Downloading(None) => tr("Unpacking…"),
            ModelState::Loading => tr("Loading model…"),
            // "Set Up" next to it opens the engine's page.
            ModelState::NeedsKey if server => {
                tr("This server profile still needs a server URL and a transcription model.")
            }
            ModelState::NeedsKey => tr("An API key is required for transcription."),
            ModelState::Ready if server => {
                // Says where the audio goes, as the profile editor does.
                tr_with(
                    "Sends recordings to {server}.",
                    &[("server", &self.server_url().unwrap_or_default())],
                )
            }
            ModelState::Ready if engine.as_ref().is_some_and(is_cloud) => tr(CLOUD_MODEL_SUMMARY),
            ModelState::Ready => tr(MODEL_SUMMARY),
            ModelState::Unloaded => format!(
                "{} {}",
                tr(MODEL_SUMMARY),
                tr("Unloaded to free memory. It loads again with the next dictation.")
            ),
        };
        let set_up =
            model == ModelState::NeedsKey && engine.as_ref().is_some_and(|e| server || is_cloud(e));
        let (subtitle, button) = match refused {
            Some(refusal) if model != ModelState::NotDownloaded => {
                (format!("{subtitle} {}", refusal.text()), None)
            }
            Some(_) => (subtitle, None),
            None => (subtitle, button),
        };
        for group in self.engine_groups() {
            group.show_model(&title, &subtitle, &model, button, set_up);
        }
        support::model_changed(self, &model);
        self.ui.dictation.spoken_language.show_engine(
            self.spoken_languages().as_ref(),
            &engine_name(engine.as_ref()),
        );
        self.refresh_plugin_pages();
        self.refresh_picker_sensitivity();
        self.refresh_hero();
        text_processing::refresh(self);
        // The model in use decides which languages the text may be in.
        workflow_editor::language_changed(self);
    }

    /// Shows on a plugin's page and in the sidebar whether it is on.
    fn show_plugin_enabled(&self, id: &str, enabled: bool) {
        for page in self.plugin_pages.borrow().iter() {
            if page.id == id {
                page.show_enabled(enabled);
                self.ui
                    .window
                    .dim_plugin(id, page.sidebar_note().as_deref());
            }
        }
    }

    /// What the managed settings allow now.
    fn restrictions(&self) -> crate::managed::Restrictions {
        self.managed.borrow().restrictions.clone()
    }

    /// Why the managed settings do not let the plugin with the ID `id` run.
    fn plugin_refusal(&self, id: &str) -> Option<crate::managed::Refusal> {
        let plugins = &self.state.borrow().plugins;
        let manifest = &plugins.iter().find(|p| p.manifest.id == id)?.manifest;
        self.restrictions()
            .plugin(id, &manifest.locality, &manifest.categories)
    }

    /// Why the managed settings do not offer the engine with the ID `id`.
    fn engine_refusal(&self, id: &str) -> Option<crate::managed::Refusal> {
        let plugins = &self.state.borrow().plugins;
        let manifest = &plugins.iter().find(|p| p.manifest.id == id)?.manifest;
        let restrictions = self.restrictions();
        restrictions
            .plugin(id, &manifest.locality, &manifest.categories)
            .or_else(|| restrictions.engine(id, &manifest.locality))
    }

    /// Why the managed settings do not let audio go to this engine and its
    /// `model` now. Checked right before audio is sent, so a dictation or a
    /// batch that runs follows a change.
    fn audio_refusal(
        &self,
        engine: &InstalledPlugin,
        model: Option<&str>,
    ) -> Option<crate::managed::Refusal> {
        let manifest = &engine.manifest;
        self.restrictions().audio(
            &manifest.id,
            &manifest.locality,
            &manifest.categories,
            model,
        )
    }

    /// `options` as they may go with audio to `engine` now, see
    /// [`crate::managed::Restrictions::sendable_options`]: the dictionary
    /// terms stay on the computer where the managed settings keep text
    /// there. File Transcription calls this right before a file's audio goes
    /// out, as macOS checks in its `transcribe`; dictations, recovered
    /// recordings and the API's transcriptions go through
    /// [`dictation_options`].
    fn sendable_options(
        &self,
        engine: &InstalledPlugin,
        options: TranscriptionOptions,
    ) -> TranscriptionOptions {
        self.restrictions()
            .sendable_options(&engine.manifest.locality, options)
    }

    /// Why the managed settings do not let text go to this plugin now, such
    /// as a dictation to a workflow's language model. Checked right before
    /// the text is sent, as for audio.
    fn text_refusal(&self, plugin: &InstalledPlugin) -> Option<crate::managed::Refusal> {
        let manifest = &plugin.manifest;
        self.restrictions()
            .text(&manifest.id, &manifest.locality, &manifest.categories)
    }

    /// Shows on each plugin's page, and in the sidebar, what the managed
    /// settings refuse.
    fn refresh_managed_pages(&self) {
        let restrictions = self.restrictions();
        for page in self.plugin_pages.borrow().iter() {
            let manifest = &page.plugin.manifest;
            let plugin = restrictions
                .plugin(&page.id, &manifest.locality, &manifest.categories)
                .map(|refusal| refusal.text());
            let engine = restrictions
                .engine(&page.id, &manifest.locality)
                .filter(|_| is_transcription(&page.plugin))
                .map(|refusal| refusal.text());
            let language_models = restrictions
                .llm_plugin(&page.id, &manifest.locality, &manifest.categories)
                .filter(|_| plugin.is_none() && language_model::offers_models(&page.plugin))
                .map(|refusal| refusal.text());
            page.show_managed(plugin, engine, language_models);
            self.ui
                .window
                .dim_plugin(&page.id, page.sidebar_note().as_deref());
        }
    }

    /// Marks the engine's page as the one in use, with the model it runs.
    fn refresh_plugin_pages(&self) {
        let engine = self.engine().map(|e| e.manifest.id);
        let model = self.current_model().map(|m| m.label());
        for page in self.plugin_pages.borrow().iter() {
            page.show_engine(engine.as_deref() == Some(&page.id), model.as_deref());
        }
    }

    /// The model a cloud engine saved, under its macOS key.
    fn plugin_model(&self, engine: &InstalledPlugin) -> Option<String> {
        let values = self.settings.borrow().plugin_values(&engine.manifest.id);
        values
            .get(model_setting(engine))?
            .as_str()
            .map(str::to_owned)
    }

    /// Saves the model in a cloud engine's settings, or says why it could
    /// not be saved.
    fn save_plugin_model(&self, engine: &InstalledPlugin, model: &str) -> Result<(), String> {
        let saved = self.settings.borrow_mut().set_plugin_value(
            &engine.manifest.id,
            model_setting(engine),
            json!(model),
        );
        saved.map_err(|error| {
            tr_with(
                "The setting could not be saved: {error}",
                &[("error", &error.to_string())],
            )
        })
    }

    fn set_phase(self: &Rc<Self>, phase: Phase) {
        self.state.borrow_mut().phase = phase;
        // A warning for a recording does not hold for its transcription, as
        // on macOS; the indicator's new state has already removed it.
        let target = self.cancel_target();
        {
            let mut state = self.state.borrow_mut();
            if state.escape.warning(target, Instant::now()).is_none() {
                state.escape.clear();
                state.warning_generation += 1;
            }
        }
        self.refresh_picker_sensitivity();
        self.refresh_hotkeys();
        self.refresh_cancel_key();
        submit_key::refresh(self);
        palette::refresh(self);
        microphone::refresh_test(self);
        preroll::refresh(self);
        // A change of the workflows' shortcuts waits for the recording.
        workflow_hotkeys::sync(self);
    }

    /// Picks the one thing the status card says: an activity first, then the
    /// first setup step that is still open, then the invitation to dictate.
    /// Below it, Home lists the setup steps that are still open.
    fn refresh_hero(&self) {
        let approved = self.typing_approved();
        let state = self.state.borrow();
        let setup = self.setup.borrow();
        let hotkeys = self.hotkeys.borrow();
        let key = hotkeys.dictation_key();
        let notice = hotkeys.notice();
        let no_hotkey = hotkeys.blocks_dictation();
        // The model and the status menu work while the desktop's dialog waits.
        let starting = state.starting && notice != Notice::Waiting;
        let hero = if let Some(error) = state.portal_error.as_deref() {
            Hero::new(
                Some("dialog-error-symbolic"),
                "error",
                tr("No connection to the desktop"),
                error.to_owned(),
            )
        } else if state.phase == Phase::Recording {
            Hero::new(
                Some("media-record-symbolic"),
                "error",
                tr("Recording"),
                String::new(),
            )
        } else if state.phase == Phase::Transcribing {
            Hero::new(None, "", tr("Transcribing…"), String::new())
        } else if starting {
            Hero::new(None, "", tr("Starting…"), String::new())
        } else if hotkeys.is_paused() {
            Hero::new(
                Some("media-playback-pause-symbolic"),
                "dim-label",
                tr("Dictation hotkeys paused"),
                tr("Resume them in the status menu or on the Hotkeys page."),
            )
        } else if !approved {
            Hero::new(
                Some("edit-paste-symbolic"),
                "dim-label",
                tr("Needs Access"),
                tr("Access is still needed before text can be pasted into other apps."),
            )
        } else if notice == Notice::Waiting {
            let (title, text, _) = notice.texts();
            Hero::new(Some("input-keyboard-symbolic"), "dim-label", title, text)
        } else if no_hotkey {
            Hero::new(
                Some("input-keyboard-symbolic"),
                "dim-label",
                tr("No hotkey"),
                tr("A hotkey still needs to be set before dictation can start."),
            )
        } else {
            match setup.state() {
                ModelState::Searching | ModelState::Loading => {
                    Hero::new(None, "", tr("Loading model…"), String::new())
                }
                ModelState::Downloading(_) => {
                    Hero::new(None, "", tr("Downloading model…"), String::new())
                }
                ModelState::NotDownloaded => Hero::new(
                    Some("folder-download-symbolic"),
                    "dim-label",
                    tr("No model loaded"),
                    tr("A speech model still needs to be downloaded before dictation can run."),
                ),
                ModelState::Unavailable(error) | ModelState::Failed(error) => Hero::new(
                    Some("dialog-warning-symbolic"),
                    "warning",
                    tr("No model loaded"),
                    error.clone(),
                ),
                ModelState::Lost => Hero::new(
                    Some("dialog-warning-symbolic"),
                    "warning",
                    tr("No model loaded"),
                    tr("The speech model stopped unexpectedly. Restart it on the Dictation page."),
                ),
                ModelState::NeedsKey if setup.engine().is_some_and(is_server_engine) => Hero::new(
                    Some("network-server-symbolic"),
                    "dim-label",
                    tr("No server set up"),
                    tr_with(
                        "A server profile still needs to be set up on the {engine} page before dictation can run.",
                        &[("engine", &engine_name(setup.engine()))],
                    ),
                ),
                ModelState::NeedsKey => Hero::new(
                    Some("dialog-password-symbolic"),
                    "dim-label",
                    tr("API key required"),
                    tr_with(
                        "An API key still needs to be entered on the {engine} page before dictation can run.",
                        &[("engine", &engine_name(setup.engine()))],
                    ),
                ),
                // An unloaded model loads again with the dictation.
                ModelState::Ready | ModelState::Unloaded => {
                    // One text, so that a translation can put the key anywhere.
                    let invitation = tr("Press {key} in any app to begin.");
                    let (before, after) = invitation
                        .split_once("{key}")
                        .unwrap_or((invitation.as_str(), ""));
                    Hero {
                        key: key.clone(),
                        text_after: after.trim().to_owned(),
                        ..Hero::new(
                            Some("audio-input-microphone-symbolic"),
                            "accent",
                            tr("Ready to start dictating?"),
                            before.trim().to_owned(),
                        )
                    }
                }
            }
        };
        self.ui.home.show_hero(&hero);
        // Once the portals have answered, so that the steps do not flash up
        // at every start.
        let open = !starting;
        self.ui
            .home
            .show_steps(open && !approved, open && notice.is_step());
        drop((state, setup, hotkeys));
        setup::refresh(self, &hero);
        self.refresh_status_menu();
    }

    /// The app's state as the status menu shows it. The status line follows
    /// the Home card, the engine and model the pickers on Dictation.
    fn menu_state(&self) -> MenuState {
        let state = self.state.borrow();
        let setup = self.setup.borrow();
        let activity = match state.phase {
            Phase::Idle => Activity::Idle,
            Phase::Recording => Activity::Recording,
            Phase::Transcribing => Activity::Transcribing,
        };
        let hotkeys = self.hotkeys.borrow();
        let engines = setup
            .offered()
            .enumerate()
            .map(|(index, engine)| Choice {
                id: engine.manifest.id.clone(),
                label: engine.manifest.name.clone(),
                selected: setup.offered_index() == Some(index),
            })
            .collect();
        let models = setup
            .models()
            .iter()
            .enumerate()
            .map(|(index, model)| Choice {
                id: model.id.clone(),
                label: model.label(),
                selected: setup.model_index() == Some(index),
            })
            .collect();
        let idle = state.phase == Phase::Idle && !state.busy;
        let (default_microphone, microphones) = microphone::menu(self);
        MenuState {
            status: Status::new(
                state.portal_error.is_some(),
                activity,
                hotkeys.is_paused(),
                setup.state(),
            ),
            hotkey: hotkeys.dictation_key(),
            activity,
            // The text goes out through the portals, whose connection may
            // still be opening while the engine is ready.
            can_start: idle && state.connection.is_some() && setup.can_dictate(),
            default_microphone,
            microphones,
            microphone_enabled: idle,
            engines,
            models,
            choices_enabled: idle && setup.settled(),
            language: self.language_selection(),
            languages: languages::choices(&self.spoken_languages().unwrap_or_default()),
            has_last_transcription: state.last_transcription.is_some(),
            hotkeys_paused: hotkeys.is_paused(),
            can_pause: state.connection.is_some()
                && hotkeys.can_pause(state.phase == Phase::Recording)
                && !workflow_hotkeys::bind_waits(),
        }
    }

    /// Hands the extension and the tray icon the menu, when it changed.
    fn refresh_status_menu(&self) {
        let menu = Menu::new(&self.menu_state());
        if *self.status_menu.borrow() == menu {
            return;
        }
        let state = self.state.borrow();
        if let Some(bridge) = state.bridge.as_ref() {
            bridge.set_menu(menu.to_json());
        }
        if let Some(tray) = state.tray.as_ref() {
            tray.update(menu.clone());
        }
        drop(state);
        *self.status_menu.borrow_mut() = menu;
    }

    /// Shows the tray icon, or removes it while the extension shows the menu.
    fn show_tray(&self, shown: bool) {
        let mut state = self.state.borrow_mut();
        if !shown {
            state.tray = None;
        } else if state.tray.is_none() {
            let menu = self.status_menu.borrow().clone();
            state.tray = Some(Tray::start(menu, self.tray_events.clone()));
        }
    }

    /// Opens the window, on `page` if given, which takes the place of a
    /// plugin's page that waits for the plugins. `token` comes with the
    /// click in a menu or on the tray icon and lets the window take the
    /// focus, which Wayland refuses an app in the background otherwise.
    fn present(&self, page: Option<&str>, token: Option<String>) {
        setup::window_opened(self);
        if let Some(page) = page {
            discover::forget_pending_page(self);
            self.ui.window.show(page);
        }
        let window = &self.ui.window.window;
        if let Some(token) = token {
            window.set_startup_id(&token);
        }
        window.present();
    }
}

/// On GNOME, the extension shows the status menu from its panel button. On
/// other desktops, and while the extension is off, the tray icon shows it.
/// The extension tells the app that it is there by owning a bus name, so the
/// tray icon comes and goes with it.
fn show_status_menu(app: &Rc<App>) {
    let state = app.state.borrow();
    let Some(bridge) = state.bridge.as_ref() else {
        drop(state);
        app.show_tray(true);
        return;
    };
    bridge.connect_menu_item(glib::clone!(
        #[weak]
        app,
        move |id, token| choose_from_menu(&app, id, token)
    ));
    bridge.connect_cancel_key(glib::clone!(
        #[weak]
        app,
        move || escape_pressed(&app)
    ));
    // The extension also takes Esc and Enter, once it says that it can.
    bridge.watch_extension(glib::clone!(
        #[weak]
        app,
        move || {
            let shown = app
                .state
                .borrow()
                .bridge
                .as_ref()
                .is_some_and(|b| b.extension_shown());
            app.show_tray(!shown);
            app.refresh_escape_note();
            app.refresh_cancel_key();
            // A recording that began without the extension takes Enter
            // through it as soon as it comes.
            submit_key::refresh(&app);
            setup::refresh_extension(&app);
            appearance::extension_changed(&app);
        }
    ));
}

/// Carries out what the user does with the tray icon.
async fn handle_tray(app: Rc<App>, events: async_channel::Receiver<tray::Event>) {
    while let Ok(event) = events.recv().await {
        match event {
            // A click on the icon opens the window, as on Windows.
            tray::Event::Activate { token } => app.present(None, token),
            tray::Event::Chosen { id, token } => choose_from_menu(&app, &id, token),
        }
    }
}

/// Carries out an entry of the status menu, if it can be chosen now. The
/// engine and model go the way of the pickers on Dictation, a dictation the
/// way of the hotkey.
fn choose_from_menu(app: &Rc<App>, id: &str, token: Option<String>) {
    let action = app.status_menu.borrow().action(id);
    let Some(action) = action else {
        return;
    };
    match action {
        Action::ToggleDictation => toggle_dictation(app),
        Action::ChooseMicrophone(id) => microphone::choose(app, id),
        Action::ChooseEngine(engine) => app.request(Request::ChooseEngine(engine)),
        Action::ChooseModel(model) => {
            let request = {
                let setup = app.setup.borrow();
                let index = setup.models().iter().position(|m| m.id == model);
                index.and_then(|index| setup.choose_model(index))
            };
            if let Some(request) = request {
                app.request(request);
            }
        }
        Action::ChooseLanguage(choice) => choose_language(app, choice),
        Action::MoreLanguages | Action::DictationSettings => {
            app.present(Some(window::DICTATION), token);
        }
        Action::TogglePause => toggle_pause(app),
        Action::CopyLastTranscription => copy_last_transcription(app),
        Action::TranscribeFile => {
            app.present(Some(window::FILE_TRANSCRIPTION), token);
            files::choose_files(app);
        }
        Action::History => usage::open_window(app, None, token),
        Action::Settings => app.present(Some(window::HOME), token),
        Action::ErrorLog => support::show_error_log(app, token),
        Action::About => show_about(app, token),
        Action::Quit => {
            if let Some(application) = app.ui.window.window.application() {
                application.quit();
            }
        }
    }
}

/// Uses the language chosen in the status menu, as Dictation would.
fn choose_language(app: &Rc<App>, choice: LanguageChoice) {
    let selection = match choice {
        LanguageChoice::Auto => LanguageSelection::Auto,
        LanguageChoice::Language(code) => LanguageSelection::Exact(code),
        // The list is in use already.
        LanguageChoice::Selection => return,
    };
    save_choice(app, settings::SELECTED_LANGUAGE, &selection.stored());
    app.ui
        .dictation
        .spoken_language
        .show(&selection, app.task());
    // The wizard shows the language too.
    app.refresh_hero();
    text_processing::refresh(app);
    workflow_editor::language_changed(app);
}

/// Starts a dictation from the menu, or stops the one that records. A
/// hotkey's next press ends a recording that the menu started.
fn toggle_dictation(app: &Rc<App>) {
    let phase = app.state.borrow().phase;
    // A hotkey still held from an earlier recording must not end this one.
    app.state.borrow_mut().interpreter.reset();
    match phase {
        Phase::Idle => {
            let _ = start_recording(app, None);
        }
        Phase::Recording => stop_recording(Rc::clone(app), false),
        Phase::Transcribing => {}
    }
}

/// "Set Up" or "Resume": binds every hotkey, which shows the desktop's
/// dialog, or resumes the paused ones, as the notice says.
fn set_up_hotkeys(app: &Rc<App>) {
    let list = {
        let hotkeys = app.hotkeys.borrow();
        if hotkeys.is_paused() {
            hotkeys.resume_list()
        } else {
            hotkeys.setup_list()
        }
    };
    glib::spawn_future_local(bind_hotkeys(Rc::clone(app), list));
}

/// Pauses the dictation hotkeys, or resumes them: pausing closes the portal
/// session, so every TypeWhisper key reaches the other apps again; resuming
/// binds the same list, which needs no dialog.
fn toggle_pause(app: &Rc<App>) {
    let recording = app.state.borrow().phase == Phase::Recording;
    let (paused, list) = {
        let hotkeys = app.hotkeys.borrow();
        // A bind that waits would end the pause.
        if !hotkeys.can_pause(recording) || workflow_hotkeys::bind_waits() {
            return;
        }
        (hotkeys.is_paused(), hotkeys.resume_list())
    };
    if paused {
        glib::spawn_future_local(bind_hotkeys(Rc::clone(app), list));
    } else {
        glib::spawn_future_local(pause_hotkeys(Rc::clone(app)));
    }
}

async fn pause_hotkeys(app: Rc<App>) {
    let session = close_session(&app);
    if let Some(session) = session
        && let Err(error) = session.close().await
    {
        eprintln!("typewhisper: closing the hotkeys' session: {error}");
    }
    app.hotkeys.borrow_mut().pause();
    app.save_hotkeys();
    app.refresh_hotkeys();
}

/// Stops hearing the hotkeys' session and hands it over for closing.
fn close_session(app: &App) -> Option<Rc<ShortcutSession>> {
    let mut state = app.state.borrow_mut();
    if let Some(listener) = state.listener.take() {
        listener.abort();
    }
    state.session.take()
}

/// What a hotkey does when the desktop reports it.
fn hotkey_event(app: &Rc<App>, action: Hotkey, event: ShortcutEvent) {
    if let Some(trigger) = action.trigger() {
        let command = {
            let mut state = app.state.borrow_mut();
            let recording = state.phase == Phase::Recording;
            state
                .interpreter
                .on_event(trigger, event, recording, Instant::now())
        };
        match command {
            Some(Command::Start) => {
                let _ = start_recording(app, None);
            }
            Some(Command::Stop) => stop_recording(Rc::clone(app), false),
            None => {}
        }
        return;
    }
    if action == Hotkey::PasteLast {
        let paste = app.state.borrow_mut().paste.on_event(event);
        if paste {
            let app = Rc::clone(app);
            glib::timeout_add_local_once(hotkeys::PASTE_AFTER_RELEASE, move || {
                paste_last_transcription(&app);
            });
        }
        return;
    }
    if event != ShortcutEvent::Pressed {
        return;
    }
    match action {
        Hotkey::Cancel => cancel_dictation(app),
        Hotkey::CopyLast => copy_last_transcription(app),
        Hotkey::WorkflowPalette => palette::toggle(app),
        Hotkey::Hybrid | Hotkey::PushToTalk | Hotkey::Toggle | Hotkey::PasteLast => {}
    }
}

/// Esc while a dictation runs, as the cancellation behavior on Advanced
/// says.
fn escape_pressed(app: &Rc<App>) {
    let behavior = app.cancellation_behavior();
    let target = app.cancel_target();
    let outcome = app
        .state
        .borrow_mut()
        .escape
        .on_escape(behavior, target, Instant::now());
    match outcome {
        EscapeOutcome::Cancel => cancel_dictation(app),
        EscapeOutcome::Warn(target) => app.show_escape_warning(target),
        EscapeOutcome::Ignore => {}
    }
}

/// Cancels the recording or the transcription that runs. The recording is
/// dropped, and a transcription's text when it comes back; the setup hears
/// at once that the dictation is over. Once the text is back, inserting it
/// can no longer be cancelled.
fn cancel_dictation(app: &Rc<App>) {
    if !discard_dictation(app) {
        return;
    }
    if app.cancellation_behavior().shows_banner() {
        app.indicator_feedback("cancelled", &tr("Cancelled"), hotkeys::CANCELLED_FEEDBACK);
    } else {
        app.indicator("idle", "");
    }
}

/// Ends the dictation that runs without its text, for a cancel or a
/// microphone that went away. False when none runs.
fn discard_dictation(app: &Rc<App>) -> bool {
    let recorder = {
        let mut state = app.state.borrow_mut();
        let run = state.runs.current();
        if !state.runs.cancel() {
            return false;
        }
        if let Some(run) = run {
            http_api::dictation_finished(app, run, Err(tr("Cancelled")));
        }
        state.escape.clear();
        state.warning_generation += 1;
        state.busy = false;
        state.countdown = None;
        state.silence_watch = None;
        // A hotkey still held from this recording must not end the next one.
        state.interpreter.reset();
        // Its stream, also after the recording, sends and finishes nothing.
        live::cancelled(state.live.take());
        state.recorder.take()
    };
    // A workflow's request that waits for its plugin sends no text.
    language_model::cancelled(app);
    // As on macOS, a cancelled dictation leaves no recovery recording. The
    // recorder may still finish into the removed file.
    app.finish_recovery(End::Cancelled);
    if let Some(Recording { recorder, run, .. }) = recorder {
        // Stopping waits for the recording thread, so it happens off the
        // main thread.
        drop(gio::spawn_blocking(move || drop(recorder)));
        feedback::recording_ended(app, run);
    }
    app.set_phase(Phase::Idle);
    app.request(Request::DictationEnded(Ending::Done));
    true
}

/// Puts the last dictation on the clipboard. The menu leaves the app without
/// a focused window, so the clipboard goes the way of the insertion.
fn copy_last_transcription(app: &Rc<App>) {
    let (text, inserter) = {
        let state = app.state.borrow();
        (state.last_transcription.clone(), state.inserter.clone())
    };
    let Some(text) = text else {
        return;
    };
    let Some(inserter) = inserter else {
        copy_failed(app, &tr("No connection to the desktop portals."));
        return;
    };
    glib::spawn_future_local(glib::clone!(
        #[strong]
        app,
        async move {
            let copied = inserter.copy(&text).await;
            // The portal may have asked for access.
            app.refresh_typing_row();
            if let Err(error) = copied {
                copy_failed(&app, &error.to_string());
            }
        }
    ));
}

/// Reports that the last dictation could not be copied.
fn copy_failed(app: &Rc<App>, text: &str) {
    let under_way = {
        let state = app.state.borrow();
        dictation_under_way(state.phase, state.busy)
    };
    if under_way {
        // The indicator already shows the running dictation. Error feedback
        // would replace it and hide it while the dictation goes on.
        support::record_error(app, text, Category::Insertion);
        app.notice(text);
    } else {
        app.dictation_failed(text, Category::Insertion);
    }
}

/// A dictation records or is transcribed, or a text is being delivered.
fn dictation_under_way(phase: Phase, busy: bool) -> bool {
    phase != Phase::Idle || busy
}

/// Pastes the last dictation into the focused app, the way a dictation's
/// text goes in, while no dictation runs, as on macOS.
fn paste_last_transcription(app: &Rc<App>) {
    // The app quits as soon as the new one has started, which would cut the
    // paste off.
    if discover::restarting(app) {
        return;
    }
    let (text, inserter) = {
        let state = app.state.borrow();
        if state.phase != Phase::Idle || state.busy {
            return;
        }
        (state.last_transcription.clone(), state.inserter.clone())
    };
    let Some(text) = text else {
        app.indicator_feedback(
            "error",
            &tr("No recent transcriptions"),
            NOTHING_TO_PASTE_FEEDBACK,
        );
        return;
    };
    // No dictation starts while the text goes in.
    app.state.borrow_mut().busy = true;
    app.refresh_picker_sensitivity();
    app.refresh_status_menu();
    glib::spawn_future_local(glib::clone!(
        #[strong]
        app,
        async move {
            let inserted = insert_text(&app, &text, inserter).await;
            app.state.borrow_mut().busy = false;
            app.refresh_picker_sensitivity();
            app.refresh_status_menu();
            match inserted {
                Ok(()) => app.indicator_feedback(
                    "inserting",
                    &tr("Inserted"),
                    appearance::result_duration(&app),
                ),
                Err(error) => app.dictation_failed(&error, Category::Insertion),
            }
        }
    ));
}

/// What has the focus right before a paste.
struct PasteTarget {
    /// While TypeWhisper's own window is active, the paste goes there.
    own_window: bool,
    /// The field or terminal as AT-SPI shows it, with the text around the
    /// cursor for app-aware formatting.
    focus: Focus,
}

/// GTK knows about all our windows, including the review window. In
/// Flatpak the accessibility bus can report the proxy's PID for them.
fn own_window_active(app: &App) -> bool {
    let window = &app.ui.window.window;
    window.application().map_or_else(
        || window.is_active(),
        |application| application.windows().iter().any(|w| w.is_active()),
    )
}

async fn paste_target(app: &App) -> PasteTarget {
    let app_formatting = app.settings.borrow().bool(settings::APP_FORMATTING, true);
    let own_window = own_window_active(app);
    let field = app.state.borrow().focused_field.clone();
    let focus = match field {
        Some(field) if !own_window => field.focus(app_formatting).await,
        _ => Focus::Unknown,
    };
    PasteTarget { own_window, focus }
}

/// The field and the window with the focus, for a paste locked to them.
async fn current_target(app: &App) -> Target {
    let window = app.focused_window();
    let field = app.state.borrow().focused_field.clone();
    let field = match field {
        Some(field) if !own_window_active(app) => field.focus(false).await.id().cloned(),
        _ => None,
    };
    Target::observed(field, window, &app.focused_window())
}

/// Pastes `text` into the focused field, as a dictation's text goes in.
/// Returns the reason when it fails.
async fn insert_text(
    app: &Rc<App>,
    text: &str,
    inserter: Option<Rc<TextInserter>>,
) -> Result<(), String> {
    let Some(inserter) = inserter else {
        return Err(tr("No connection to the desktop portals."));
    };
    let target = paste_target(app).await;
    paste(app, text, false, false, &inserter, target, async || true)
        .await
        .map(drop)
}

/// Pastes, copies or shows a dictation's text, as the output settings from
/// the start of its recording and since say. `original` is where a locked
/// paste must still have the focus, while it is looked up. Text
/// `as_written` is pasted without app-aware formatting, and with
/// `then_enter` Return follows a paste, as the workflow asks.
async fn deliver(
    app: &Rc<App>,
    text: &str,
    as_written: bool,
    then_enter: bool,
    inserter: Option<Rc<TextInserter>>,
    at_start: Preferences,
    original: Option<glib::JoinHandle<Target>>,
) -> Result<Delivered, String> {
    // The wizard's test field takes the text, without the desktop's paste.
    if app.ui.setup.takes_trial() {
        setup::trial(app, text);
        return Ok(Delivered::Inserted);
    }
    let current = Preferences::load(&app.settings.borrow());
    match at_start.restricted_by(current).delivery() {
        Delivery::Insert { locked } => {
            let Some(inserter) = inserter else {
                return Err(tr("No connection to the desktop portals."));
            };
            let window = app.focused_window();
            let target = paste_target(app).await;
            let original = if locked {
                // Without a lock when the recording began, nothing was looked up.
                let original = match original {
                    Some(original) => original.await.unwrap_or_default(),
                    None => Target::default(),
                };
                // Checked here too, so that no portal session opens for nothing.
                let now =
                    Target::observed(target.focus.id().cloned(), window, &app.focused_window());
                if !output::may_paste(&original, &now) {
                    return Ok(Delivered::Review(ReviewReason::PasteBlocked));
                }
                Some(original)
            } else {
                None
            };
            let still_there = async || match &original {
                Some(original) => output::may_paste(original, &current_target(app).await),
                None => true,
            };
            Ok(
                match paste(
                    app,
                    text,
                    as_written,
                    then_enter,
                    &inserter,
                    target,
                    still_there,
                )
                .await?
                {
                    Paste::Sent => Delivered::Inserted,
                    Paste::Withheld => Delivered::Review(ReviewReason::PasteBlocked),
                },
            )
        }
        Delivery::Copy => {
            let copied = match inserter {
                Some(inserter) => inserter.copy(text).await.map_err(|e| e.to_string()),
                None => Err(tr("No connection to the desktop portals.")),
            };
            // The portal may have asked for access.
            app.refresh_typing_row();
            match copied {
                Ok(()) => Ok(Delivered::Copied),
                // The text must not be lost, so it opens for review, as on Windows.
                Err(error) => {
                    eprintln!("typewhisper: the dictation could not be copied: {error}");
                    Ok(Delivered::Review(ReviewReason::AutomaticPasteOff))
                }
            }
        }
        Delivery::Review => Ok(Delivered::Review(ReviewReason::AutomaticPasteOff)),
    }
}

/// Pastes `text` where `target` says: fitted to the text around the cursor,
/// unless `as_written`, with the paste keys of a terminal where one has the
/// focus, and with `then_enter` Return after it. `still_there` is asked
/// right before the paste keys go down, after the desktop's approval, which
/// may have waited for the user; when it answers false, nothing is pasted.
async fn paste(
    app: &Rc<App>,
    text: &str,
    as_written: bool,
    then_enter: bool,
    inserter: &TextInserter,
    target: PasteTarget,
    still_there: impl AsyncFnOnce() -> bool,
) -> Result<Paste, String> {
    let (preserve, app_formatting, standalone_value_period) = {
        let stored = app.settings.borrow();
        (
            stored.bool(settings::PRESERVE_CLIPBOARD, false),
            stored.bool(settings::APP_FORMATTING, true) && !as_written,
            stored.bool(settings::STRIP_STANDALONE_VALUE_PERIOD, true),
        )
    };
    let PasteTarget { own_window, focus } = target;
    let terminal = match &focus {
        Focus::Terminal(_) => true,
        Focus::Field(..) => false,
        // The app shows nothing over AT-SPI: ask the desktop.
        Focus::Unknown => !own_window && app.focused_app_is_terminal(),
    };
    let context = match focus {
        Focus::Field(_, context) => context,
        Focus::Terminal(_) | Focus::Unknown => None,
    };
    let formatted = formatting::text_for_insertion(
        text,
        context.as_ref(),
        app_formatting,
        standalone_value_period,
    );
    let keys = if terminal {
        PasteKeys::ControlShiftV
    } else {
        PasteKeys::ControlV
    };
    // Plasma 6.6 loses Ctrl and Shift with keysyms, see `paste_key`.
    let kde = app.state.borrow().kglobalaccel.is_some();
    let input = if kde {
        paste_key::keycodes().await
    } else {
        KeyInput::Keysyms
    };
    let inserted = inserter
        .insert_checked(&formatted, preserve, keys, input, then_enter, still_there)
        .await;
    app.refresh_typing_row();
    match inserted {
        Ok(Paste::Sent) => Ok(Paste::Sent),
        Ok(Paste::Withheld) => Ok(Paste::Withheld),
        Err(error) => Err(error.to_string()),
    }
}

/// Saves the server profiles in the settings and hands a running
/// OpenAI-compatible engine the change.
struct ServerHost(std::rc::Weak<App>);

impl server_profiles::Host for ServerHost {
    fn save(&self, profiles: &Value) -> std::io::Result<()> {
        let Some(app) = self.0.upgrade() else {
            return Ok(());
        };
        let mut stored = app.settings.borrow_mut();
        stored.set_plugin_value(
            tw_openai_compatible::PLUGIN_ID,
            server_profiles::PROFILES,
            profiles.clone(),
        )
    }

    fn changed(&self, _settings: &PluginSettings) {
        if let Some(app) = self.0.upgrade() {
            app.request(Request::SettingsChanged(
                tw_openai_compatible::PLUGIN_ID.to_owned(),
            ));
            language_model::settings_changed(&app, tw_openai_compatible::PLUGIN_ID);
            files::settings_changed(&app, tw_openai_compatible::PLUGIN_ID);
        }
    }
}

/// The plugins are found, at the start or after a plugin was installed,
/// updated or removed: each gets its page, and the catalog leaves them out
/// and counts their updates. A page of a plugin that went is removed, and
/// one whose plugin changed is made anew; if it was open, the new page or
/// Discover Plugins opens.
fn show_plugin_pages(app: &Rc<App>) {
    let plugins = app.state.borrow().plugins.clone();
    let stale: Vec<String> = app
        .plugin_pages
        .borrow()
        .iter()
        .filter(|page| {
            !plugins
                .iter()
                .any(|plugin| same_plugin(plugin, &page.plugin))
        })
        .map(|page| page.id.clone())
        .collect();
    let mut reopen = None;
    for id in &stale {
        if app.ui.window.remove_plugin_page(id) {
            reopen = Some(window::plugin_page(id));
        }
        app.plugin_pages.borrow_mut().retain(|page| &page.id != id);
        app.api_keys
            .borrow_mut()
            .retain(|group| group.engine() != id);
        if id == tw_openai_compatible::PLUGIN_ID {
            app.state.borrow_mut().server_profiles = None;
        }
    }
    add_plugin_pages(app);
    app.refresh_managed_pages();
    managed::engines_changed(app);
    if let Some(page) = reopen {
        if app.ui.window.has_page(&page) {
            app.ui.window.show(&page);
        } else {
            app.ui.window.show(window::DISCOVER_PLUGINS);
        }
    }
    app.refresh_plugin_pages();
    discover::plugins_found(app);
    installer::after_search(app);
}

/// The same plugin, as its page shows it.
fn same_plugin(a: &InstalledPlugin, b: &InstalledPlugin) -> bool {
    a.manifest == b.manifest
        && a.dir == b.dir
        && a.origin == b.origin
        && a.incompatible == b.incompatible
}

/// Adds a page for each installed plugin that has none. A cloud engine's
/// page holds its API key, the OpenAI-compatible engine's page its server
/// profiles.
fn add_plugin_pages(app: &Rc<App>) {
    let plugins: Vec<InstalledPlugin> = {
        let pages = app.plugin_pages.borrow();
        app.state
            .borrow()
            .plugins
            .iter()
            .filter(|plugin| !pages.iter().any(|page| page.id == plugin.manifest.id))
            .cloned()
            .collect()
    };
    let engines: Vec<String> = app
        .setup
        .borrow()
        .engines()
        .iter()
        .map(|e| e.manifest.id.clone())
        .collect();
    for plugin in plugins {
        let id = plugin.manifest.id.clone();
        // A plugin that cannot run here has no settings to show, and its
        // key is not read.
        let mut settings = Vec::new();
        if plugin.is_compatible() {
            if is_server_engine(&plugin) {
                settings.push(show_server_profiles(app, &plugin));
            } else if is_cloud(&plugin) {
                settings.push(show_api_key_group(app, &plugin));
            }
            settings.extend(show_plugin_settings(app, &plugin));
        }
        let page = PluginPage::new(
            &plugin,
            engines.contains(&id),
            &tr(plugin_summary(&plugin)),
            &settings,
        );
        // The same request as the engine picker's.
        page.connect_use(glib::clone!(
            #[weak]
            app,
            #[strong]
            id,
            move || app.request(Request::ChooseEngine(id.clone()))
        ));
        page.connect_enabled(glib::clone!(
            #[weak]
            app,
            #[strong]
            id,
            move |enabled| switch_plugin(&app, &id, enabled)
        ));
        page.connect_update(
            glib::clone!(
                #[weak]
                app,
                #[strong]
                id,
                move || discover::update(&app, &id)
            ),
            glib::clone!(
                #[weak]
                app,
                #[strong]
                id,
                move || installer::cancel(&app, &id)
            ),
        );
        page.connect_update_command(glib::clone!(
            #[weak]
            app,
            #[strong]
            plugin,
            move || discover::show_update_command(&app, &plugin)
        ));
        page.connect_open_software(glib::clone!(
            #[weak]
            app,
            #[strong]
            plugin,
            move |remove| {
                let purpose = if remove {
                    discover::Purpose::Remove
                } else {
                    discover::Purpose::Update
                };
                discover::open_software(&app, &plugin, purpose);
            }
        ));
        page.connect_uninstall(glib::clone!(
            #[weak]
            app,
            #[strong]
            plugin,
            move || match plugin.origin {
                tw_plugin_host::Origin::Catalog => confirm_uninstall(&app, &plugin),
                tw_plugin_host::Origin::Package if discover::removes_packages(&app) => {
                    confirm_uninstall(&app, &plugin)
                }
                _ => discover::show_remove_command(&app, &plugin),
            }
        ));
        app.ui.window.add_plugin_page(
            &id,
            &plugin.manifest.name,
            plugin::icon(&plugin),
            page.page.upcast_ref(),
        );
        app.plugin_pages.borrow_mut().push(page);
        let enabled = app.settings.borrow().plugin_enabled(&id);
        app.show_plugin_enabled(&id, enabled);
    }
}

/// The user switched a plugin on or off on its page. Switching off the
/// engine in use asks first, as dictation changes to another engine.
fn switch_plugin(app: &Rc<App>, id: &str, enabled: bool) {
    if let Some(refusal) = app.plugin_refusal(id) {
        // The switch is locked; this only guards against a late change.
        app.refresh_managed_pages();
        app.notice(&refusal.text());
        return;
    }
    let in_use = app.engine().is_some_and(|e| e.manifest.id == id);
    if !enabled && in_use {
        // The switch stays on until the user confirms.
        app.show_plugin_enabled(id, true);
        confirm_disable(app, id);
        return;
    }
    set_plugin_enabled(app, id, enabled);
}

/// Asks before switching off the engine in use. As on macOS, dictation goes
/// on with another engine, here the first that is on, and without one if
/// none is.
fn confirm_disable(app: &Rc<App>, id: &str) {
    let (name, replacement) = {
        let setup = app.setup.borrow();
        let name = setup
            .engines()
            .iter()
            .find(|e| e.manifest.id == id)
            .map(|e| e.manifest.name.clone())
            .unwrap_or_default();
        (name, setup.replacement(id).map(|e| e.manifest.name.clone()))
    };
    let body = match replacement {
        Some(engine) => tr_with(
            "{plugin} is your dictation engine. Dictation switches to {engine}.",
            &[("plugin", &name), ("engine", &engine)],
        ),
        None => tr_with(
            "{plugin} is your dictation engine, and no other engine is enabled. You cannot dictate until you enable one.",
            &[("plugin", &name)],
        ),
    };
    let dialog = adw::AlertDialog::builder()
        .heading(tr_with("Disable {plugin}?", &[("plugin", &name)]))
        .body(body)
        .default_response("cancel")
        .close_response("cancel")
        .build();
    dialog.add_responses(&[("cancel", &tr("Cancel")), ("disable", &tr("Disable"))]);
    dialog.set_response_appearance("disable", adw::ResponseAppearance::Destructive);
    let id = id.to_owned();
    dialog.connect_response(
        None,
        glib::clone!(
            #[weak]
            app,
            move |_, response| {
                if response == "disable" {
                    set_plugin_enabled(&app, &id, false);
                }
            }
        ),
    );
    dialog.present(Some(&app.ui.window.window));
}

/// Asks before uninstalling a plugin from the catalog or its package, as on
/// macOS, and whether its data goes too; by default it stays. Uninstalling
/// the engine in use goes on with another engine, as switching it off does.
fn confirm_uninstall(app: &Rc<App>, plugin: &InstalledPlugin) {
    let name = plugin.manifest.name.clone();
    let mut body = tr("Removes the plugin from this computer.");
    if app
        .engine()
        .is_some_and(|e| e.manifest.id == plugin.manifest.id)
    {
        let replacement = app
            .setup
            .borrow()
            .replacement(&plugin.manifest.id)
            .map(|e| e.manifest.name.clone());
        let engine = match replacement {
            Some(engine) => tr_with(
                "{plugin} is your dictation engine. Dictation switches to {engine}.",
                &[("plugin", &name), ("engine", &engine)],
            ),
            None => tr_with(
                "{plugin} is your dictation engine, and no other engine is enabled. You cannot dictate until you enable one.",
                &[("plugin", &name)],
            ),
        };
        body = format!("{body} {engine}");
    }
    let data = adw::SwitchRow::builder()
        .title(tr("Also remove downloaded models, settings and API key"))
        .title_lines(0)
        .active(false)
        .build();
    let list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .css_classes(["boxed-list"])
        .build();
    list.append(&data);
    let dialog = adw::AlertDialog::builder()
        .heading(tr_with("Uninstall {plugin}?", &[("plugin", &name)]))
        .body(body)
        .extra_child(&list)
        .default_response("cancel")
        .close_response("cancel")
        .build();
    dialog.add_responses(&[("cancel", &tr("Cancel")), ("uninstall", &tr("Uninstall"))]);
    dialog.set_response_appearance("uninstall", adw::ResponseAppearance::Destructive);
    let plugin = plugin.clone();
    dialog.connect_response(
        Some("uninstall"),
        glib::clone!(
            #[weak]
            app,
            #[weak]
            data,
            move |_, _| match plugin.origin {
                tw_plugin_host::Origin::Package => {
                    discover::uninstall_package(&app, &plugin, data.is_active())
                }
                _ => installer::uninstall(&app, &plugin.manifest.id, data.is_active()),
            }
        ),
    );
    dialog.present(Some(&app.ui.window.window));
}

/// Saves whether a plugin is on, as `plugin.<id>.enabled` like macOS, and
/// tells the engine setup. A plugin that is off does not start.
fn set_plugin_enabled(app: &Rc<App>, id: &str, enabled: bool) {
    let saved = app.settings.borrow_mut().set_plugin_value(
        id,
        settings::PLUGIN_ENABLED,
        Value::Bool(enabled),
    );
    if let Err(error) = saved {
        app.notice(&tr_with(
            "The setting could not be saved: {error}",
            &[("error", &error.to_string())],
        ));
        app.show_plugin_enabled(id, !enabled);
        return;
    }
    app.show_plugin_enabled(id, enabled);
    app.refresh_managed_pages();
    // Advanced says when the enforced engine's plugin is off.
    managed::engines_changed(app);
    // An engine the managed settings refuse stays off for the setup.
    let allowed = app.engine_refusal(id).is_none();
    app.request(Request::SetEngineEnabled {
        engine: id.to_owned(),
        enabled: enabled && allowed,
    });
    language_model::changed(app);
    // Its page is open and shows the key field again.
    if enabled {
        read_api_key(app, id);
    }
}

/// What using a plugin means, for its page.
fn plugin_summary(plugin: &InstalledPlugin) -> &'static str {
    match plugin.manifest.locality.as_str() {
        "cloud" => CLOUD_MODEL_SUMMARY,
        "configurable" => SERVER_SUMMARY,
        _ => MODEL_SUMMARY,
    }
}

/// The API key group of a cloud engine, for its page.
fn show_api_key_group(app: &Rc<App>, plugin: &InstalledPlugin) -> adw::PreferencesGroup {
    let id = plugin.manifest.id.clone();
    let uses = cloud::Uses::of(&plugin.manifest.categories);
    let group = ApiKeyGroup::new(&id, &plugin.manifest.name, uses);
    group.connect_save(glib::clone!(
        #[weak]
        app,
        #[strong]
        id,
        move |key| save_api_key(&app, &id, Some(key))
    ));
    group.connect_remove(glib::clone!(
        #[weak]
        app,
        move || save_api_key(&app, &id, None)
    ));
    let widget = group.group.clone();
    app.api_keys.borrow_mut().push(group);
    widget
}

/// The options the plugin lists in its manifest, for its page. A change is
/// saved right away and reaches the plugin when it runs.
fn show_plugin_settings(app: &Rc<App>, plugin: &InstalledPlugin) -> Vec<adw::PreferencesGroup> {
    let id = plugin.manifest.id.clone();
    let values = app.settings.borrow().plugin_values(&id);
    let weak = Rc::downgrade(app);
    let read = id.clone();
    plugin_settings::groups(
        &plugin_settings::shown(&plugin.manifest),
        &values,
        glib::clone!(
            #[weak]
            app,
            move |key: &str, value: Value| save_plugin_setting(&app, &id, key, value)
        ),
        move |key: &str| {
            let app = weak.upgrade()?;
            let values = app.settings.borrow().plugin_values(&read);
            values.get(key).cloned()
        },
    )
}

fn save_plugin_setting(app: &Rc<App>, plugin: &str, key: &str, value: Value) {
    let saved = app
        .settings
        .borrow_mut()
        .set_plugin_value(plugin, key, value);
    match saved {
        Ok(()) => {
            app.request(Request::SettingsChanged(plugin.to_owned()));
            language_model::settings_changed(app, plugin);
            files::settings_changed(app, plugin);
        }
        Err(error) => app.notice(&tr_with(
            "The setting could not be saved: {error}",
            &[("error", &error.to_string())],
        )),
    }
}

/// The server profiles of the OpenAI-compatible engine, for its page.
fn show_server_profiles(app: &Rc<App>, plugin: &InstalledPlugin) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder()
        .title(tr("Servers"))
        .description(tr(
            "Servers with OpenAI's API, such as LM Studio, Ollama, vLLM or a cloud service. \
             Each profile has its own URL, API key and models.",
        ))
        .build();
    let values = app
        .settings
        .borrow()
        .plugin_values(tw_openai_compatible::PLUGIN_ID);
    let profiles = ServerProfiles::new(
        &group,
        &app.ui.window.window,
        plugin.clone(),
        &values,
        ServerHost(Rc::downgrade(app)),
    );
    app.state.borrow_mut().server_profiles = Some(profiles);
    group
}

/// Reads a cloud engine's key the first time its page opens, so that the
/// field shows a saved key while another engine is in use. A locked keyring
/// asks to be unlocked only then.
fn read_api_key(app: &Rc<App>, engine: &str) {
    // The page of a plugin that is off hides the key.
    if !app.settings.borrow().plugin_enabled(engine) {
        return;
    }
    let asked = app
        .api_keys
        .borrow()
        .iter()
        .any(|g| g.engine() == engine && g.should_read());
    if !asked {
        return;
    }
    let engine = engine.to_owned();
    glib::spawn_future_local(glib::clone!(
        #[strong]
        app,
        async move {
            let read = match secret_store(&app).await {
                Ok(store) => store.load(&engine, cloud::API_KEY).await,
                Err(error) => Err(error),
            };
            match read {
                Ok(key) => {
                    for group in app.api_keys.borrow().iter() {
                        if group.engine() == engine {
                            group.show_read_key(key.as_deref());
                        }
                    }
                }
                Err(error) => {
                    for group in app.api_keys.borrow().iter() {
                        if group.engine() == engine {
                            group.read_failed();
                        }
                    }
                    app.notice(&tr_with(
                        "The keyring could not be read: {error}",
                        &[("error", &error.to_string())],
                    ));
                }
            }
        }
    ));
}

/// Where the app remembers the hotkeys, in its state folder.
fn hotkeys_path() -> std::io::Result<std::path::PathBuf> {
    Ok(tw_platform::state_dir()?.join("hotkeys.json"))
}

/// What the app remembers of the hotkeys. The first version only left a
/// flag that its one shortcut was bound.
fn load_hotkeys() -> Stored {
    let Ok(dir) = tw_platform::state_dir() else {
        return Stored::default();
    };
    match std::fs::read_to_string(dir.join("hotkeys.json")) {
        Ok(text) => Stored::from_json(&text),
        Err(_) if dir.join("shortcut-bound").exists() => Stored::from_first_version(),
        Err(_) => Stored::default(),
    }
}

/// GNOME stores exactly the shortcuts a session binds, so a second session
/// for Esc would make it forget the others.
fn is_gnome() -> bool {
    std::env::var("XDG_CURRENT_DESKTOP")
        .is_ok_and(|desktops| desktops.split(':').any(|d| d.eq_ignore_ascii_case("GNOME")))
}

/// Connects to the desktop portals and binds the hotkeys. Binding waits for
/// the user while the desktop shows its dialog for new hotkeys; the engine
/// has started already, and a dictation from the status menu can run as soon
/// as the connection is there.
async fn initialize(app: Rc<App>, bus: Option<gio::DBusConnection>) {
    // Known before the hotkeys bind, which asks a portal for Esc elsewhere.
    submit_key::start(&app, bus.as_ref()).await;
    if let Some(bus) = bus {
        find_kglobalaccel(&app, &bus).await;
        if app.state.borrow().kglobalaccel.is_some() {
            // Started aside: in a Flatpak it waits for the Flatpak portal.
            glib::spawn_future_local(key_guard::start(bus.clone()));
        }
    }
    match tw_platform::portal::connection(APP_ID).await {
        Ok(connection) => {
            let token = tw_platform::state_dir()
                .map(|d| d.join("remote-desktop-token"))
                .unwrap_or_else(|_| "remote-desktop-token".into());
            glib::spawn_future_local(connect_focused_field(Rc::clone(&app), connection.clone()));
            let mut state = app.state.borrow_mut();
            state.inserter = Some(Rc::new(TextInserter::new(connection.clone(), token)));
            state.connection = Some(connection);
        }
        Err(error) => {
            {
                let mut state = app.state.borrow_mut();
                state.starting = false;
                state.portal_error = Some(error.to_string());
            }
            support::record_error(
                &app,
                &tr_with(
                    "No connection to the desktop: {error}",
                    &[("error", &error.to_string())],
                ),
                Category::General,
            );
            support::event(&app, "portals.failed", &[]);
            for access in app.access_rows() {
                access.button.set_sensitive(false);
            }
            for shortcut in app.shortcut_rows() {
                shortcut.button.set_sensitive(false);
            }
            app.refresh_hero();
            return;
        }
    }
    support::event(&app, "portals.connected", &[]);
    app.refresh_typing_row();
    app.refresh_escape_note();
    let list = app.hotkeys.borrow().startup_list();
    match list {
        Some(list) => bind_hotkeys(Rc::clone(&app), list).await,
        None => app.refresh_hotkeys(),
    }
    app.state.borrow_mut().starting = false;
    app.refresh_hero();
}

/// On KDE Plasma, Esc goes through KGlobalAccel. A shortcut that a run that
/// crashed left behind is removed first, so Esc does not stay taken.
async fn find_kglobalaccel(app: &Rc<App>, bus: &gio::DBusConnection) {
    let pressed = glib::clone!(
        #[weak]
        app,
        move || escape_pressed(&app)
    );
    if let Some(kglobalaccel) = KGlobalAccel::find(bus, pressed).await {
        kglobalaccel.release();
        app.state.borrow_mut().kglobalaccel = Some(Rc::new(kglobalaccel));
    }
}

/// Connects to the accessibility bus for app-aware formatting and terminals.
/// Without it, dictations are inserted unchanged, and only the app the desktop
/// reports tells a terminal apart.
async fn connect_focused_field(app: Rc<App>, session: zbus::Connection) {
    match FocusedField::connect(&session).await {
        Ok(field) => app.state.borrow_mut().focused_field = Some(Rc::new(field)),
        Err(error) => eprintln!("typewhisper: no accessibility bus: {error}"),
    }
}

/// Binds `list` in a new session, after closing the one that runs. The
/// desktop shows its dialog for shortcuts it does not know yet. When the
/// user closes it on GNOME, the session has no shortcuts at all, so the last
/// list that bound binds again, without a dialog.
async fn bind_hotkeys(app: Rc<App>, list: Vec<hotkeys::Id>) {
    let Some(connection) = app.state.borrow().connection.clone() else {
        return;
    };
    // A bind that waits goes first, as one that runs does.
    if app.hotkeys.borrow().is_binding()
        || workflow_hotkeys::bind_waits()
        || app.rebind_would_cut_recording()
    {
        return;
    }
    workflow_hotkeys::binding().await;
    // A recording or another bind may have begun meanwhile. From here on
    // nothing waits until the session that runs is closed.
    if app.hotkeys.borrow().is_binding() || app.rebind_would_cut_recording() {
        return;
    }
    let bind = app.hotkeys.borrow_mut().begin_bind(&list);
    app.refresh_hotkeys();
    let waiting = Rc::downgrade(&app);
    glib::spawn_future_local(async move {
        glib::timeout_future(HOTKEY_DIALOG_REVEAL).await;
        if let Some(app) = waiting.upgrade()
            && app.hotkeys.borrow_mut().still_binding(bind)
        {
            app.refresh_hotkeys();
        }
    });
    if let Some(session) = close_session(&app) {
        let _ = session.close().await;
    }
    let mut list = list;
    loop {
        let bindings = app.hotkeys.borrow().new_bindings(&list);
        match ShortcutSession::bind(&connection, &bindings).await {
            Ok((session, bindings, signals)) => {
                let configurable = session.can_configure();
                {
                    let mut hotkeys = app.hotkeys.borrow_mut();
                    hotkeys.bound(&list, &bindings, configurable);
                    hotkeys.set_taken(session.taken_keys());
                }
                let listener = glib::spawn_future_local(hear_hotkeys(Rc::clone(&app), signals));
                let mut state = app.state.borrow_mut();
                state.keys_generation += 1;
                state.session = Some(Rc::new(session));
                state.listener = Some(listener);
                break;
            }
            Err(BindError::Cancelled) => match app.hotkeys.borrow_mut().declined(&list) {
                Some(fallback) => list = fallback,
                None => break,
            },
            Err(error @ (BindError::Portal(_) | BindError::X11(_))) => {
                app.hotkeys.borrow_mut().failed(error.to_string());
                break;
            }
        }
    }
    app.save_hotkeys();
    app.refresh_hotkeys();
    // The desktop asks for Esc once, now rather than in the first dictation;
    // the session closes again right away. With cancelling turned off, Esc
    // is never asked for.
    if app.hotkeys.borrow().is_open()
        && app.escape_route() == EscapeRoute::Portal
        && app.cancellation_behavior().takes_escape()
    {
        open_escape_session(&app);
    }
    // The workflows may have changed while the desktop's dialog was open.
    workflow_hotkeys::sync(&app);
}

/// Carries out the hotkeys and follows key changes until the session closes.
async fn hear_hotkeys(app: Rc<App>, mut signals: impl futures_util::Stream<Item = Signal> + Unpin) {
    while let Some(signal) = signals.next().await {
        match signal {
            Signal::Key(id, event) => match hotkeys::Id::parse(&id) {
                Some(hotkeys::Id::Action(action)) => hotkey_event(&app, action, event),
                Some(hotkeys::Id::Workflow(workflow)) => {
                    workflow_hotkeys::pressed(&app, &workflow, event);
                }
                None => {}
            },
            Signal::Changed(bindings) => note_keys(&app, &bindings),
        }
    }
}

/// Reads the keys again when Hotkeys opens, in case a change passed
/// unnoticed.
async fn list_hotkeys(app: Rc<App>) {
    let (session, generation) = {
        let state = app.state.borrow();
        let Some(session) = state.session.clone() else {
            return;
        };
        (session, state.keys_generation)
    };
    match session.list().await {
        Ok(bindings) => {
            // A change or another session that came meanwhile is newer.
            let current = {
                let state = app.state.borrow();
                state.keys_generation == generation
                    && state
                        .session
                        .as_ref()
                        .is_some_and(|s| Rc::ptr_eq(s, &session))
            };
            if current {
                note_keys(&app, &bindings);
            }
        }
        Err(error) => eprintln!("typewhisper: listing the hotkeys: {error}"),
    }
}

/// Takes the keys the desktop reports for the open session.
fn note_keys(app: &App, bindings: &[tw_platform::shortcuts::Binding]) {
    app.state.borrow_mut().keys_generation += 1;
    app.hotkeys.borrow_mut().changed(bindings);
    app.save_hotkeys();
    app.refresh_hotkeys();
}

/// "Change…": the desktop's settings for the hotkeys. Changes come back as
/// a signal.
fn configure_hotkeys(app: &Rc<App>) {
    let Some(session) = app.state.borrow().session.clone() else {
        return;
    };
    app.configuring.set(true);
    app.refresh_hotkeys();
    // Lets the desktop's window take the focus.
    let token = gtk::gdk::Display::default()
        .and_then(|display| {
            display
                .app_launch_context()
                .startup_notify_id(None::<&gio::AppInfo>, &[])
        })
        .map(String::from);
    glib::spawn_future_local(glib::clone!(
        #[strong]
        app,
        async move {
            if let Err(error) = session.configure(token).await {
                app.notice(&error.to_string());
            }
            glib::timeout_add_local_once(CONFIGURE_PAUSE, move || {
                app.configuring.set(false);
                app.refresh_hotkeys();
            });
        }
    ));
}

/// Opens the session that takes Esc while a dictation runs, unless it is
/// open or opening.
fn open_escape_session(app: &Rc<App>) {
    let connection = {
        let mut state = app.state.borrow_mut();
        if state.escape_session.is_some() || state.escape_opening || state.escape_failed {
            return;
        }
        let Some(connection) = state.connection.clone() else {
            return;
        };
        state.escape_opening = true;
        connection
    };
    glib::spawn_future_local(glib::clone!(
        #[strong]
        app,
        async move {
            let bound = ShortcutSession::bind(&connection, &[hotkeys::escape_binding()]).await;
            app.state.borrow_mut().escape_opening = false;
            match bound {
                Ok((session, bindings, _)) if !escape_has_key(&bindings) => {
                    // The user cleared Esc in the dialog or in the desktop's
                    // settings; the next dictation looks again.
                    // In an X11 session, another app may hold Esc.
                    let taken = !session.taken_keys().is_empty();
                    let _ = session.close().await;
                    let mut state = app.state.borrow_mut();
                    state.escape_unassigned = true;
                    state.escape_taken = taken;
                    state.escape_failed = true;
                }
                Ok((session, _, mut signals)) => {
                    let mut state = app.state.borrow_mut();
                    state.escape_unassigned = false;
                    state.escape_taken = false;
                    drop(state);
                    let heard = glib::clone!(
                        #[strong]
                        app,
                        async move {
                            while let Some(signal) = signals.next().await {
                                if signal
                                    == Signal::Key(hotkeys::ESCAPE.into(), ShortcutEvent::Pressed)
                                {
                                    escape_pressed(&app);
                                }
                            }
                        }
                    );
                    let listener = glib::spawn_future_local(heard);
                    app.state.borrow_mut().escape_session = Some((Rc::new(session), listener));
                }
                Err(error) => {
                    app.state.borrow_mut().escape_failed = true;
                    eprintln!("typewhisper: no Esc while dictating: {error}");
                }
            }
            app.refresh_escape_note();
            // The dictation may have ended meanwhile, or not have started.
            app.refresh_cancel_key();
        }
    ));
}

/// The desktop gave the Esc session's shortcut a key.
fn escape_has_key(bindings: &[tw_platform::shortcuts::Binding]) -> bool {
    bindings
        .iter()
        .any(|b| b.id == hotkeys::ESCAPE && !b.trigger_description.is_empty())
}

/// Takes Esc through KGlobalAccel while `wanted` and gives it back
/// afterwards, on KDE Plasma.
fn grab_escape(app: &Rc<App>, wanted: bool) {
    let (kglobalaccel, step) = {
        let mut state = app.state.borrow_mut();
        let Some(kglobalaccel) = state.kglobalaccel.clone() else {
            return;
        };
        (kglobalaccel, state.escape_grab.want(wanted))
    };
    take_grab_step(app, &kglobalaccel, step);
}

fn take_grab_step(app: &Rc<App>, kglobalaccel: &Rc<KGlobalAccel>, step: GrabStep) {
    match step {
        GrabStep::Grab(grab) => kglobalaccel.grab(glib::clone!(
            #[weak]
            app,
            #[strong]
            kglobalaccel,
            move |answer| {
                let step = app.state.borrow_mut().escape_grab.answered(grab, answer);
                take_grab_step(&app, &kglobalaccel, step);
                app.refresh_escape_note();
            }
        )),
        GrabStep::Release => kglobalaccel.release(),
        GrabStep::Nothing => {}
    }
}

/// Gives Esc back to the other apps.
fn close_escape_session(app: &App) {
    let Some((session, listener)) = app.state.borrow_mut().escape_session.take() else {
        return;
    };
    listener.abort();
    glib::spawn_future_local(async move {
        let _ = session.close().await;
    });
}

async fn approve_typing(app: Rc<App>) {
    let Some(inserter) = app.state.borrow().inserter.clone() else {
        return;
    };
    for access in app.access_rows() {
        access.button.set_sensitive(false);
    }
    if let Err(error) = inserter.approve().await {
        app.notice(&error.to_string());
    }
    for access in app.access_rows() {
        access.button.set_sensitive(true);
    }
    app.refresh_typing_row();
}

type PluginStart = Result<(PluginProcess, Vec<ModelInfo>), String>;

/// Why there is no engine to dictate with. Inside Flatpak every engine is an
/// add-on of its own (`com.typewhisper.TypeWhisper.Plugin.*`) that the app
/// does not bring along, so this is what a new Flatpak user sees first; it
/// names the add-on of the default engine.
fn missing_plugin() -> String {
    if std::env::var_os("FLATPAK_ID").is_some() {
        tr_with(
            "No speech engine is installed. Install an engine add-on, such as {add_on}, which runs offline with no API key.",
            &[("add_on", "com.typewhisper.TypeWhisper.Plugin.Parakeet")],
        )
    } else {
        tr("No speech engine is installed.")
    }
}

/// Carries out the engine setup. Applies each request and step outcome to the
/// state machine in the order they come, and does what it asks for. Only
/// steps touch a plugin during setup, and the machine starts the next one only
/// once the last one's outcome is in.
async fn drive_setup(app: Rc<App>, inputs: async_channel::Receiver<Input<Plugin>>) {
    while let Ok(input) = inputs.recv().await {
        let effects = app.setup.borrow_mut().handle(input);
        apply_setup(&app, effects);
    }
}

/// Does what the engine setup asks for after a request, an outcome or the
/// start of a dictation, and tells those who wait for the setup.
fn apply_setup(app: &Rc<App>, effects: Vec<Effect<Plugin>>) {
    let mut pickers = false;
    for effect in effects {
        match effect {
            Effect::Run(generation, step) => {
                glib::spawn_future_local(run_step(Rc::clone(app), generation, step));
            }
            Effect::Stop(plugin) => {
                // Stopping waits for the process to exit, so it happens
                // off the main thread.
                drop(gio::spawn_blocking(move || drop(plugin)));
            }
            Effect::EnginesFound => show_plugin_pages(app),
            Effect::Pickers => pickers = true,
            Effect::EngineStarting(engine) => app.expect_api_key(&engine),
            // What the managed settings enforce is not the user's choice, so
            // the user's comes back once they no longer do. While they lock
            // the engine, one that takes the place of an engine that is gone
            // is not saved either.
            Effect::SaveEngine(_) | Effect::ReplaceEngine(_) | Effect::SaveModel { .. }
                if app.restrictions().locks_engine() => {}
            Effect::SaveEngine(id) => save_choice(app, settings::SELECTED_ENGINE, &id),
            Effect::ReplaceEngine(id) => {
                let keeps = {
                    let settings = app.settings.borrow();
                    let saved = settings.string(settings::SELECTED_ENGINE);
                    keeps_saved_engine(
                        saved.as_deref(),
                        app.setup.borrow().engines(),
                        pending_recommendation(app).is_some(),
                    )
                };
                if !keeps
                    && let Err(text) =
                        save_settings(app, vec![(settings::SELECTED_ENGINE, json!(id))])
                {
                    app.toast(&text);
                }
            }
            Effect::SaveModel {
                model,
                plugin_engine,
            } => {
                let engine = app.engine().map(|e| e.manifest.id);
                let values = {
                    let settings = app.settings.borrow();
                    let saved = settings.string(settings::SELECTED_ENGINE).is_some();
                    model_choice(&model, engine.as_deref().filter(|_| !saved))
                };
                save_values(app, values);
                if let Some(engine) = plugin_engine
                    && let Err(text) = app.save_plugin_model(&engine, &model)
                {
                    app.notice(&text);
                }
            }
            Effect::KeySaved { engine, key } => {
                // A plugin's language models are ready only with its key.
                language_model::keys_changed(app, &engine);
                files::settings_changed(app, &engine);
                app.show_api_key(&engine, key.as_deref());
                app.notice(&if key.is_some() {
                    tr("API key saved.")
                } else {
                    tr("API key removed.")
                });
            }
            Effect::KeyFailed(error) => app.notice(&error),
        }
    }
    if pickers {
        app.refresh_pickers();
    }
    apply_ready_recommendation(app);
    app.refresh_model();
    app.refresh_unload(false);
    files::refresh(app);
    for waiter in app.setup_waiters.take() {
        let _ = waiter.try_send(());
    }
}

/// Carries out one setup step and hands its outcome back to `drive_setup`.
async fn run_step(app: Rc<App>, generation: u64, step: Step<Plugin>) {
    let outcome = match step {
        Step::FindEngines => Outcome::Found(find_engines(&app).await),
        Step::Start(engine) => Outcome::Started(start_plugin(&app, engine).await),
        Step::Configure {
            engine,
            plugin,
            model,
        } => Outcome::Configured(configure_plugin(&app, &engine, plugin, model.as_ref()).await),
        Step::Load {
            engine,
            plugin,
            model,
        } => Outcome::Loaded(load_model(&engine, plugin, model).await),
        Step::Download {
            engine,
            plugin,
            model,
        } => {
            // One model of an engine downloads at a time, see
            // `files::download_refusal`.
            let refusal = app
                .restrictions()
                .model_downloads()
                .map(|refusal| refusal.text())
                .or_else(|| files::download_refusal(&app, &engine));
            let id = model.id.clone();
            let downloaded = match refusal {
                Some(text) => Err(CallError::Failed(text)),
                None => download_model(&app, generation, &engine, plugin, model).await,
            };
            if downloaded.is_ok() {
                files::model_downloaded(&app, &engine, &id);
            }
            Outcome::Downloaded(downloaded)
        }
        Step::SaveKey { engine, key } => {
            Outcome::KeySaved(store_api_key(&app, &engine, key.as_deref()).await)
        }
    };
    app.send(Input::Done(generation, outcome));
}

/// Finds the transcription plugins, or why there are none. Keeps every
/// plugin for the sidebar, also those that cannot run here.
/// Installs, updates and removes the plugins the catalog asked for first,
/// while nothing runs that uses them.
async fn find_engines(app: &Rc<App>) -> Result<Found, String> {
    let (store, changes) = installer::take_pending(app);
    let searched = gio::spawn_blocking(move || {
        let done = installer::apply(store.as_ref(), changes);
        let plugins = tw_platform::data_dir()
            .map_err(|e| e.to_string())
            .map(|data| {
                let host = Host::this(env!("CARGO_PKG_VERSION"));
                discover(&plugin_dirs(&data.join("plugins")), host)
            });
        (done, plugins)
    })
    .await;
    let plugins = match searched {
        Ok((done, plugins)) => {
            // A plugin installed, updated or removed again may list other
            // models than File Transcription remembers, also at the same
            // version, as a removal with data deletes its models.
            for (change, _) in &done {
                files::settings_changed(app, change.id());
            }
            installer::applied(app, done);
            plugins?
        }
        Err(_) => {
            installer::lost(app);
            return Err(tr("The plugin host crashed."));
        }
    };
    // By name, as the macOS app lists them.
    let mut listed = plugins.clone();
    listed.sort_by_cached_key(|p| p.manifest.name.to_lowercase());
    app.state.borrow_mut().plugins = listed;
    // Right away, so that no workflow request sees the new plugins with
    // the providers and processes of the old ones.
    language_model::plugins_found(app);
    let installed = plugins.iter().any(is_transcription);
    let engines = engines(plugins);
    if engines.is_empty() && installed {
        return Err(tr(
            "The installed speech engines do not run with this version of TypeWhisper. Their plugin pages say why.",
        ));
    }
    if engines.is_empty() {
        return Err(missing_plugin());
    }
    let stored = app.settings.borrow();
    let restrictions = app.restrictions();
    let refusal = |e: &InstalledPlugin| {
        restrictions
            .plugin(&e.manifest.id, &e.manifest.locality, &e.manifest.categories)
            .or_else(|| restrictions.engine(&e.manifest.id, &e.manifest.locality))
    };
    let disabled = engines
        .iter()
        .filter(|e| !stored.plugin_enabled(&e.manifest.id) || refusal(e).is_some())
        .map(|e| e.manifest.id.clone())
        .collect();
    let id_of = |pair: &crate::managed::Pair| {
        engines
            .iter()
            .find(|e| pair.names_engine(&e.manifest.id))
            .map(|e| e.manifest.id.clone())
    };
    let saved = if restrictions.locks_engine() {
        restrictions.enforced().and_then(id_of)
    } else {
        // A recommended engine runs while its recommendation waits, and is
        // saved once that applies.
        stored
            .string(settings::SELECTED_ENGINE)
            .or_else(|| pending_recommendation(app).as_ref().and_then(id_of))
    };
    let no_engine = if restrictions.locks_engine() {
        managed::pair_problem_of(app, &engines).map(|refusal| refusal.text())
    } else if engines.iter().all(|e| refusal(e).is_some()) {
        engines
            .first()
            .and_then(refusal)
            .map(|refusal| refusal.text())
    } else {
        None
    };
    let (reselect, restart) = {
        let mut managed = app.managed.borrow_mut();
        (
            std::mem::take(&mut managed.reselect),
            std::mem::take(&mut managed.restart),
        )
    };
    Ok(Found {
        engines,
        saved,
        disabled,
        reselect,
        restart,
        no_engine,
    })
}

/// Starts the engine's plugin, which lists its models.
async fn start_plugin(app: &App, engine: InstalledPlugin) -> Result<Started<Plugin>, String> {
    let starting = engine.clone();
    let started: PluginStart = gio::spawn_blocking(move || {
        let plugin_data =
            tw_platform::plugin_data_dir(&starting.manifest.id).map_err(|e| e.to_string())?;
        let (process, info) =
            PluginProcess::start(&starting, &plugin_data, env!("CARGO_PKG_VERSION"))
                .map_err(|e| e.to_string())?;
        let models = models(&info, process.spoken_languages()).unwrap_or_default();
        Ok((process, models))
    })
    .await
    .unwrap_or_else(|_| Err(tr("The plugin host crashed.")));
    let (process, mut models) = started?;
    if let Err(error) = managed_models(app, &engine, &mut models) {
        drop(gio::spawn_blocking(move || drop(process)));
        return Err(error);
    }
    let takes_settings = process.takes_settings();
    // A cloud engine keeps its model as its macOS plugin does.
    let saved_model = managed_model(app, &engine, &models).or_else(|| {
        takes_settings
            .then(|| app.plugin_model(&engine))
            .flatten()
            .or_else(|| app.settings.borrow().string(settings::SELECTED_MODEL))
    });
    Ok(Started {
        plugin: Arc::new(Mutex::new(process)),
        models,
        takes_settings,
        saved_model,
    })
}

/// Whether the engine that took the place of one that is gone stays
/// unsaved. The user's `saved` engine stays while it is installed: the
/// engine that is gone only ran in its place, as the managed settings
/// refuse it or its plugin is off. As on macOS, an engine that runs while a
/// recommendation is `waiting` is not saved either, as that would count as
/// the user's choice.
fn keeps_saved_engine(saved: Option<&str>, engines: &[InstalledPlugin], waiting: bool) -> bool {
    let installed = |id: &str| engines.iter().any(|e| e.manifest.id == id);
    waiting || saved.is_some_and(installed)
}

/// Saves a setting the user chose; a failure is a notice.
fn save_choice(app: &App, key: &str, value: &str) {
    save_values(app, vec![(key, json!(value))]);
}

/// Saves settings the user chose together; a failure is a notice.
fn save_values(app: &App, values: Vec<(&str, Value)>) {
    if let Err(text) = save_settings(app, values) {
        app.notice(&text);
    }
}

/// Saves settings, or says why they could not be saved.
fn save_settings(app: &App, values: Vec<(&str, Value)>) -> Result<(), String> {
    let saved = app.settings.borrow_mut().set_values(values);
    saved.map_err(|error| {
        tr_with(
            "The setting could not be saved: {error}",
            &[("error", &error.to_string())],
        )
    })
}

/// What a model the user chose saves: the model, and its `engine` when no
/// engine was saved. As on macOS, choosing a model chooses its engine, so a
/// recommendation, waiting or later, does not replace the model.
fn model_choice(model: &str, engine: Option<&str>) -> Vec<(&'static str, Value)> {
    let mut values = vec![(settings::SELECTED_MODEL, json!(model))];
    if let Some(engine) = engine {
        values.push((settings::SELECTED_ENGINE, json!(engine)));
    }
    values
}

/// Asks for the engine at `index` of the picker. The setup stops the running
/// plugin and starts the new one.
fn choose_engine(app: &App, index: u32) {
    if app.filling_pickers.get() {
        return;
    }
    let engine = app.setup.borrow().offered().nth(index as usize).cloned();
    if let Some(engine) = engine {
        app.request(Request::ChooseEngine(engine.manifest.id));
    }
}

/// Asks for the model at `index` of the picker. A downloaded model loads right
/// away; another one waits for the download.
fn choose_model(app: &App, index: u32) {
    if app.filling_pickers.get() {
        return;
    }
    let request = app.setup.borrow().choose_model(index as usize);
    if let Some(request) = request {
        app.request(request);
    }
}

/// Asks to save the API key typed for the engine with the ID `engine`, or to
/// remove it with `None`.
fn save_api_key(app: &App, engine: &str, key: Option<String>) {
    let key = key.filter(|k| !k.is_empty());
    app.request(Request::SaveKey {
        engine: engine.to_owned(),
        key,
    });
}

/// A cloud engine sends the audio to a service, so the window names where it
/// goes and asks for the key there.
fn is_cloud(engine: &InstalledPlugin) -> bool {
    engine.manifest.locality == "cloud"
}

/// The engine's name, for texts that name it.
fn engine_name(engine: Option<&InstalledPlugin>) -> String {
    engine.map(|e| e.manifest.name.clone()).unwrap_or_default()
}

/// The OpenAI-compatible engine, whose models are the user's server profiles.
fn is_server_engine(engine: &InstalledPlugin) -> bool {
    engine.manifest.id == tw_openai_compatible::PLUGIN_ID
}

/// The plugin setting that keeps the engine's model. For the OpenAI-compatible
/// engine it is a profile, which the macOS plugin keeps elsewhere; its
/// `selectedModel` means the default profile's transcription model there.
fn model_setting(engine: &InstalledPlugin) -> &'static str {
    if is_server_engine(engine) {
        tw_openai_compatible::SELECTED_PROFILE
    } else {
        SELECTED_PLUGIN_MODEL
    }
}

/// Who a failure is about, for the texts that explain it.
#[derive(Clone)]
struct Source {
    /// The engine's name, or the server profile's for the OpenAI-compatible engine.
    name: String,
    /// The OpenAI-compatible engine: settings it misses belong in a profile,
    /// not in an API key field.
    server: bool,
}

impl Source {
    fn new(engine: Option<&InstalledPlugin>, model: Option<&ModelInfo>) -> Self {
        let server = engine.is_some_and(is_server_engine);
        let name = match model {
            Some(model) if server => model.name.clone(),
            _ => engine_name(engine),
        };
        Self { name, server }
    }
}

fn keyring_failed(error: &SecretError) -> CallError {
    CallError::Failed(tr_with(
        "The keyring could not be read: {error}",
        &[("error", &error.to_string())],
    ))
}

/// The desktop's keyring, opened on first use. Opening it may ask the user
/// to unlock it.
async fn secret_store(app: &App) -> Result<Rc<SecretStore>, SecretError> {
    if let Some(store) = app.state.borrow().secrets.clone() {
        return Ok(store);
    }
    let store = Rc::new(SecretStore::open().await?);
    app.state.borrow_mut().secrets = Some(Rc::clone(&store));
    Ok(store)
}

/// Gives the plugin the engine's settings and secrets. Only a cloud engine
/// opens the keyring, so a local one never asks to unlock it.
async fn configure_plugin(
    app: &App,
    engine: &InstalledPlugin,
    plugin: Plugin,
    model: Option<&ModelInfo>,
) -> Result<Configured, CallError> {
    let id = &engine.manifest.id;
    let server_profiles = app.state.borrow().server_profiles.clone();
    let mut secrets = std::collections::BTreeMap::new();
    if let Some(profiles) = server_profiles.filter(|_| is_server_engine(engine)) {
        // The profiles keep their own keys, one for each server. Without the
        // keyring, servers that need no key still work, and the next setup
        // tries the keyring again.
        profiles.load_keys().await;
        secrets = profiles.plugin_settings().secrets;
    } else if is_cloud(engine) {
        let store = secret_store(app).await.map_err(|e| keyring_failed(&e))?;
        secrets = store.load_all(id).await.map_err(|e| keyring_failed(&e))?;
        app.show_api_key(id, secrets.get(cloud::API_KEY).map(String::as_str));
    }
    let settings = PluginSettings {
        values: app.settings.borrow().plugin_values(id),
        secrets,
    };
    let source = Source::new(Some(engine), model);
    let (answer, models) = gio::spawn_blocking(
        move || -> Result<(Value, Option<Vec<ModelInfo>>), CallError> {
            let mut process = plugin.lock().map_err(|_| CallError::Lost)?;
            let answer = process
                .configure(&settings)
                .map_err(|e| CallError::from_plugin(e, &source))?;
            let models = models(&answer, process.spoken_languages());
            Ok((answer, models))
        },
    )
    .await
    .unwrap_or(Err(CallError::Lost))?;
    let mut models = models;
    if let Some(models) = models.as_mut() {
        managed_models(app, engine, models).map_err(CallError::Failed)?;
    }
    let configured = answer["configured"].as_bool().unwrap_or(true);
    // Without a new list, the model picked when the plugin started.
    let listed = models.as_deref().or(model.map(std::slice::from_ref));
    let saved_model = listed
        .and_then(|models| managed_model(app, engine, models))
        .or_else(|| app.plugin_model(engine));
    Ok(Configured {
        configured,
        models,
        saved_model,
    })
}

/// Leaves the enforced model alone in the list of the enforced engine, or
/// says that the engine does not offer it. An empty list is left as it is,
/// as the engine lists its models only once it has its settings.
fn managed_models(
    app: &App,
    engine: &InstalledPlugin,
    models: &mut Vec<ModelInfo>,
) -> Result<(), String> {
    let restrictions = app.restrictions();
    let id = &engine.manifest.id;
    if let Some(refusal) = restrictions.model_problem(id, models.iter().map(|m| m.id.as_str())) {
        return Err(refusal.text());
    }
    if let Some(pair) = restrictions.enforced().filter(|pair| pair.names_engine(id)) {
        models.retain(|m| pair.names_model(&m.id));
    }
    Ok(())
}

/// The model the managed settings pick from the engine's list: the
/// enforced one, or the recommended one while the recommendation waits, see
/// [`pending_recommendation`]. The recommendation is saved once the model
/// is loaded, see [`apply_ready_recommendation`].
fn managed_model(app: &App, engine: &InstalledPlugin, models: &[ModelInfo]) -> Option<String> {
    let restrictions = app.restrictions();
    let id = &engine.manifest.id;
    if let Some(pair) = restrictions.enforced() {
        return pair.pick(id, models).map(|m| m.id.clone());
    }
    let (chosen, applied) = recommendation_state(app);
    restrictions
        .recommended_model(id, models, chosen, applied)
        .map(|m| m.id.clone())
}

/// Saves the waiting recommendation as the user's choice once the setup has
/// its engine set up and its model loaded, also a model the user downloaded
/// meanwhile. The recommendation and the user's choice are checked then,
/// see [`crate::managed::Restrictions::ready_recommendation`].
fn apply_ready_recommendation(app: &App) {
    let ready = {
        let setup = app.setup.borrow();
        app.restrictions()
            .ready_recommendation(&setup, &app.settings.borrow())
            .map(|(engine, model)| (engine.clone(), model.id.clone(), setup.takes_settings()))
    };
    if let Some((engine, model, takes_settings)) = ready {
        apply_recommendation(app, &engine, &model, takes_settings);
    }
}

/// The engine and model the managed settings recommend, while that waits to
/// be applied: once, for a user who never chose an engine, as on macOS.
fn pending_recommendation(app: &App) -> Option<crate::managed::Pair> {
    let (chosen, applied) = recommendation_state(app);
    app.restrictions()
        .waiting_recommendation(chosen, applied)
        .cloned()
}

/// Whether the user chose an engine, and whether the recommended engine and
/// model were applied.
fn recommendation_state(app: &App) -> (bool, bool) {
    crate::managed::recommendation_state(&app.settings.borrow())
}

/// Saves the recommended engine and model as the user's choice, and that
/// the recommendation was applied, so it applies only once, see
/// [`crate::managed::recommendation_saves`].
fn apply_recommendation(app: &App, engine: &InstalledPlugin, model: &str, takes_settings: bool) {
    let values = crate::managed::recommendation_saves(&engine.manifest.id, model);
    let saved = app.settings.borrow_mut().set_values(values);
    if let Err(error) = saved {
        app.toast(&tr_with(
            "The setting could not be saved: {error}",
            &[("error", &error.to_string())],
        ));
    }
    if takes_settings && let Err(text) = app.save_plugin_model(engine, model) {
        app.toast(&text);
    }
}

/// The `models` a plugin lists, each with what it does with spoken languages.
fn models(answer: &Value, languages: &SpokenLanguages) -> Option<Vec<ModelInfo>> {
    let models = answer["models"].as_array()?;
    Some(
        models
            .iter()
            .filter_map(|model| ModelInfo::from_json(model, languages))
            .collect(),
    )
}

/// Saves the API key of the engine with the ID `engine` in the keyring, or
/// removes it with `None`. Returns the text of a failure.
async fn store_api_key(app: &App, engine: &str, key: Option<&str>) -> Result<(), String> {
    let saved = match secret_store(app).await {
        Ok(store) => match key {
            Some(key) => store.store(engine, cloud::API_KEY, key).await,
            None => store.delete(engine, cloud::API_KEY).await,
        },
        Err(error) => Err(error),
    };
    saved.map_err(|error| {
        tr_with(
            "The API key could not be saved in the keyring: {error}",
            &[("error", &error.to_string())],
        )
    })
}

fn call_plugin(
    plugin: &Plugin,
    source: &Source,
    method: &str,
    params: Value,
) -> Result<Value, CallError> {
    let mut process = plugin.lock().map_err(|_| CallError::Lost)?;
    process
        .call(method, params, &mut |_, _| {})
        .map_err(|e| CallError::from_plugin(e, source))
}

async fn load_model(
    engine: &InstalledPlugin,
    plugin: Plugin,
    model: ModelInfo,
) -> Result<(), CallError> {
    let source = Source::new(Some(engine), Some(&model));
    gio::spawn_blocking(move || {
        call_plugin(
            &plugin,
            &source,
            "transcription.loadModel",
            json!({"modelId": model.id, "threads": engine_threads::for_local_engine()}),
        )
    })
    .await
    .unwrap_or(Err(CallError::Lost))
    .map(drop)
}

/// Downloads the model and hands the setup the progress as it comes.
async fn download_model(
    app: &App,
    generation: u64,
    engine: &InstalledPlugin,
    plugin: Plugin,
    model: ModelInfo,
) -> Result<(), CallError> {
    let source = Source::new(Some(engine), Some(&model));
    let inputs = app.setup_inputs.clone();
    gio::spawn_blocking(move || -> Result<Value, CallError> {
        let mut process = plugin.lock().map_err(|_| CallError::Lost)?;
        process
            .call(
                "models.download",
                json!({"modelId": model.id, "force": true}),
                &mut |method, params| {
                    if method != "models.progress" {
                        return;
                    }
                    let progress = if params["unpacking"].as_bool() == Some(true) {
                        None
                    } else {
                        let received = params["receivedBytes"].as_f64().unwrap_or(0.0);
                        let total = params["totalBytes"].as_f64().unwrap_or(1.0).max(1.0);
                        Some((received / total).clamp(0.0, 1.0))
                    };
                    let _ = inputs.send_blocking(Input::Progress(generation, progress));
                },
            )
            .map_err(|e| CallError::from_plugin(e, &source))
    })
    .await
    .unwrap_or(Err(CallError::Lost))
    .map(drop)
}

/// Starts a dictation, with the workflow the local API chose for it, by ID.
/// Returns its number, or why it did not start, which the indicator or a
/// toast has shown.
fn start_recording(app: &Rc<App>, workflow: Option<String>) -> Result<u64, String> {
    let fail = |text: String, category: Category| {
        app.dictation_failed(&text, category);
        Err(text)
    };
    if app.state.borrow().recovering.is_some() {
        return fail(
            tr("Still transcribing a recording from Recovery."),
            Category::Recording,
        );
    }
    if http_api::holds_engine(app) {
        return fail(
            tr("Still transcribing for another app."),
            Category::Transcription,
        );
    }
    // The app quits as soon as the new one has started.
    if discover::restarting(app) {
        return fail(tr("TypeWhisper is restarting."), Category::General);
    }
    // The app quits once the data is deleted. Not kept in the Error Log,
    // whose file goes with the rest.
    if backup::erasing() {
        let text = tr("Deleting all data…");
        app.notice(&text);
        return Err(text);
    }
    // Before the recording, so that the app in front chooses the workflow.
    // The workflow palette is not that app: the dictation is for the window
    // it opened over, and the recording closes it.
    let palette = palette::origin();
    let destination = match &palette {
        Some((_, destination)) => workflows::Destination {
            workflow,
            ..destination.clone()
        },
        None => workflows::Destination::now(app, workflow),
    };
    let mut state = app.state.borrow_mut();
    let setup = app.setup.borrow();
    // The setup may not have taken in the end of the last dictation yet.
    let busy = state.busy || setup.dictating();
    let refusal = if busy {
        Some(tr("Still working on the last dictation."))
    } else {
        match setup.state() {
            _ if setup.can_dictate() => None,
            ModelState::Searching | ModelState::Loading | ModelState::Ready => {
                Some(tr("Loading model…"))
            }
            ModelState::NeedsKey => Some(tr("An API key is required for transcription.")),
            _ => Some(tr("No model loaded")),
        }
    };
    drop(setup);
    if let Some(text) = refusal {
        drop(state);
        if busy {
            // The indicator already shows the running dictation. Error feedback
            // would replace it and hide it before the text is inserted.
            app.notice(&text);
            return Err(text);
        }
        return fail(text, Category::Transcription);
    }
    // The test does not run while a dictation records.
    microphone::stop_test(app);
    let source = microphone::source(app);
    let gain = microphone::dictation_gain(app, &destination);
    let cue = feedback::start_cue(app);
    let mut live = live::Live::start(app, &state);
    let (tap, phases, watched) = recording_tap(app, cue);
    let tap = live::with_feed(live.as_ref(), tap);
    // The microphone kept open between dictations, with the last half
    // second before the hotkey, or a stream of its own.
    let started = match preroll::record(app, &source, gain.shared(), tap) {
        Ok(recorder) => Ok(recorder),
        Err(tap) => Recorder::start_with(source.as_deref(), gain.shared(), tap),
    };
    match started {
        Ok(recorder) => {
            let meter = recorder.level_meter();
            // The engine and model that transcribe it stay until it ends, as
            // no setup step starts meanwhile.
            let run = state.runs.begin();
            if let Some(live) = live.as_mut() {
                live.follow(app, run);
            }
            state.live = live.as_ref().map(|live| live.control(run));
            let output = Preferences::load(&app.settings.borrow());
            // Only a locked paste needs to know where the recording began.
            let target = (output.delivery() == Delivery::Insert { locked: true }).then(|| {
                let app = Rc::clone(app);
                let palette = palette.as_ref().map(|(window, _)| window.clone());
                glib::spawn_future_local(async move {
                    // The palette's window may still have the focus. When the
                    // window it opened over does not get it back, the paste
                    // is held to that window.
                    if let Some(window) = palette
                        && !palette::back_at_origin(&app, &window).await
                    {
                        return Target::new(None, window);
                    }
                    current_target(&app).await
                })
            });
            state.silence_watch = watched.then_some(run);
            let focused = match palette {
                Some((window, _)) => window,
                None => state
                    .bridge
                    .as_ref()
                    .map(|b| b.focused_app())
                    .unwrap_or_default(),
            };
            state.destination = destination.clone();
            state.recorder = Some(Recording {
                recorder,
                source: app.source(),
                asked: app.transcription_options(),
                run,
                output,
                target,
                microphone: microphone::recording_device(app),
                began: Instant::now(),
                origin: usage::Origin::new(
                    &focused,
                    app.engine().as_ref(),
                    app.current_model().as_ref(),
                ),
                destination,
                live,
                gain,
            });
            drop(state);
            // No setup step starts until the dictation has ended, apart from
            // those that load an unloaded model again while the user speaks.
            let effects = app.setup.borrow_mut().begin_dictation();
            app.set_phase(Phase::Recording);
            app.indicator("recording", &tr("Recording"));
            app.announce(&announce::recording_started(), Urgency::Normal);
            let engine = app.engine().map(|e| e.manifest.id);
            support::event(
                app,
                "dictation.recording",
                &[("engine", engine.as_deref().unwrap_or_default())],
            );
            feedback::recording_began(app, run);
            apply_setup(app, effects);
            report_levels(app, meter);
            watch_silence(app, run, phases);
            Ok(run)
        }
        Err(error) => {
            drop(state);
            app.recovery.borrow_mut().discard_active();
            fail(error, Category::Recording)
        }
    }
}

/// What the recorder hands each chunk to: the recovery file, and the
/// silence detector while the silence stop is on. Both get the samples with
/// the microphone gain, as on macOS. The detector's phase changes come out
/// of the channel; the flag says whether it runs. The first chunk, which
/// comes once the microphone delivers, plays the `cue` with its stream name,
/// as on macOS.
fn recording_tap(
    app: &App,
    mut cue: Option<(Arc<Clip>, String)>,
) -> (
    impl FnMut(&[f32]) + Send + 'static,
    async_channel::Receiver<silence::Phase>,
    bool,
) {
    let mut detector = {
        let settings = app.settings.borrow();
        settings
            .bool(settings::TOGGLE_SILENCE_STOP_ENABLED, false)
            .then(|| {
                Detector::new(silence::clamped_duration(
                    settings.number(settings::TOGGLE_SILENCE_STOP_DURATION),
                ))
            })
    };
    let watched = detector.is_some();
    let retention = app.retention();
    let mut writer = app
        .recovery
        .borrow_mut()
        .begin(retention, SystemTime::now());
    let (sender, phases) = async_channel::unbounded();
    let tap = move |samples: &[f32]| {
        if let Some((clip, name)) = cue.take() {
            // It ends on its own.
            let _ = sound::play(clip, &name);
        }
        if let Some(file) = writer.as_mut()
            && let Err(error) = file.write(samples)
        {
            // The store does not keep a recording it could not write, as
            // on macOS.
            eprintln!("typewhisper: writing the recovery recording: {error}");
            writer = None;
        }
        if let Some(detector) = detector.as_mut() {
            let before = detector.phase();
            let after = detector.append(samples);
            if after != before {
                let _ = sender.try_send(after);
            }
        }
    };
    (tap, phases, watched)
}

/// Follows the silence detector of the recording `run` until it ends.
fn watch_silence(app: &Rc<App>, run: u64, phases: async_channel::Receiver<silence::Phase>) {
    let app = Rc::downgrade(app);
    glib::spawn_future_local(async move {
        while let Ok(phase) = phases.recv().await {
            let Some(app) = app.upgrade() else {
                return;
            };
            silence_phase(&app, run, phase);
        }
    });
}

/// Counts down and ends a recording in toggle mode, as on macOS. Push-to-talk
/// and a held hybrid shortcut end with the release instead, and a watch the
/// user ended by turning the setting off stays ended.
fn silence_phase(app: &Rc<App>, run: u64, phase: silence::Phase) {
    let (toggle, applies) = {
        let state = app.state.borrow();
        let toggle = state.phase == Phase::Recording
            && state.recorder.as_ref().is_some_and(|r| r.run == run)
            && !state.interpreter.holds_recording();
        (toggle, toggle && state.silence_watch == Some(run))
    };
    if applies && phase == silence::Phase::EndpointReached {
        // The same stop as a second press: the next press starts anew.
        app.state.borrow_mut().interpreter.reset();
        stop_recording(Rc::clone(app), true);
        return;
    }
    if toggle {
        app.show_countdown(phase.countdown().filter(|_| applies));
    }
}

/// Passes the input level to the indicator while the recording runs, and
/// ends a recording whose microphone failed.
fn report_levels(app: &Rc<App>, meter: LevelMeter) {
    let app = Rc::downgrade(app);
    glib::timeout_add_local(LEVEL_INTERVAL, move || {
        let Some(app) = app.upgrade() else {
            return glib::ControlFlow::Break;
        };
        let failed = {
            let state = app.state.borrow();
            if state.phase != Phase::Recording {
                return glib::ControlFlow::Break;
            }
            state
                .recorder
                .as_ref()
                .is_some_and(|r| r.recorder.failure().is_some())
        };
        if failed {
            // The same stop as the user's, which shows the error and keeps
            // the recovery recording: the next press starts anew.
            app.state.borrow_mut().interpreter.reset();
            stop_recording(app, false);
            return glib::ControlFlow::Break;
        }
        app.level(meter.level());
        glib::ControlFlow::Continue
    });
}

/// `after_silence` when the silence stop ended a toggle dictation.
fn stop_recording(app: Rc<App>, after_silence: bool) {
    let (recording, inserter) = {
        let mut state = app.state.borrow_mut();
        let Some(recording) = state.recorder.take() else {
            return;
        };
        state.busy = true;
        state.countdown = None;
        state.silence_watch = None;
        (recording, state.inserter.clone())
    };
    let Recording {
        recorder,
        source,
        asked,
        run,
        output,
        target,
        began,
        origin,
        destination,
        live,
        ..
    } = recording;
    live::recording_stopped(live.as_ref());
    let chosen_language = asked.options.language.clone();
    // As on macOS, the setting counts as it is when the recording stops.
    let aggressive = app
        .settings
        .borrow()
        .bool(settings::TRANSCRIBE_SHORT_QUIET_CLIPS_AGGRESSIVELY, true);
    // A model that loads again for the dictation says so once that takes
    // longer than a moment.
    let loading = matches!(app.setup.borrow().dictation_plugin(), ForDictation::Loading)
        && began.elapsed() >= MODEL_LOADING_REVEAL;
    http_api::recording_stopped(&app, run);
    let ran = began.elapsed();
    app.set_phase(Phase::Transcribing);
    app.indicator(
        "processing",
        &if loading {
            tr("Loading model…")
        } else {
            tr("Transcribing…")
        },
    );
    app.announce(&announce::recording_stopped(after_silence), Urgency::Normal);
    glib::spawn_future_local(async move {
        let heard = Heard::from_recording(recorder, ran, aggressive).await;
        // Even a silent recording reached MIN_SAMPLES. A short one may
        // have received nothing from the microphone.
        if matches!(heard, Ok(Ok(_) | Err(Heard::Silent))) {
            preroll::recorded(&app);
        }
        // As on macOS, right after the recorder stopped.
        feedback::recording_ended(&app, run);
        // How long it was, and the recording itself while History keeps
        // recordings.
        let mut recorded = None;
        let failed_category = failure_category(&heard);
        let (transcribed, plugin_id, processing) = match heard {
            Ok(Ok(samples)) => {
                let seconds = samples.len() as f64 / f64::from(SAMPLE_RATE);
                let audio = usage::keeps_audio(&app).then(|| samples.clone());
                recorded = Some((seconds, audio));
                let shown = Some((run, began));
                let workflow = Some((&destination, run));
                let dictation = Dictation {
                    shown,
                    loading,
                    workflow,
                    live,
                };
                transcribe_dictation(&app, samples, source, asked, dictation).await
            }
            // Nothing goes to the engine, so the stream ends now.
            Ok(Err(heard)) => {
                drop(live);
                (Ok(heard), None, None)
            }
            Err(error) => {
                drop(live);
                (Err(error), None, None)
            }
        };
        live::ended(&app, run);
        // A cancel already ended the dictation, also for the setup, but a
        // plugin that died in the dropped transcription is still replaced.
        if !app.state.borrow_mut().runs.finish(run) {
            if let (Err(CallError::Lost), Some(id)) = (&transcribed, plugin_id) {
                app.request(Request::PluginLost(id));
            }
            http_api::dictation_finished(&app, run, Err(tr("Cancelled")));
            return;
        }
        // From here on the dictation cannot be cancelled: a warning from a
        // first Esc goes, and Esc reaches the other apps again.
        app.clear_escape_warning();
        app.refresh_cancel_key();
        let ending = match &transcribed {
            Err(CallError::NeedsKey) => Ending::NeedsKey,
            Err(CallError::Lost) => Ending::Lost,
            _ => Ending::Done,
        };
        // Whether a workflow's language model failed, so that the text went
        // on without it.
        let workflow_failed = processing.as_ref().is_some_and(|p| p.workflow_failed);
        // Code from a workflow goes in without app-aware formatting.
        let as_written = processing.as_ref().is_some_and(|p| p.as_written);
        // When the workflow presses Enter after its text.
        let auto_enter = processing
            .as_ref()
            .map(|p| (p.auto_enter, p.enter_requested));
        let raw = processing.as_ref().map(|p| p.raw.clone());
        // The snippets and corrections first: a correction that removes
        // every word leaves no speech, and the recording is kept as failed.
        let transcribed = match processing {
            Some(processing) => {
                let app = &app;
                processed(transcribed, |text, language| async move {
                    processing.vocabulary(app, &text, language.as_deref()).await
                })
                .await
            }
            None => transcribed,
        };
        // The recording has ended, so its file is complete.
        let no_speech = tr("No speech detected");
        let lost = tr("The speech model stopped unexpectedly.");
        let needs_key = tr("An API key is required for transcription.");
        let kept = app.finish_recovery(recording_end(&transcribed, &no_speech, &needs_key, &lost));

        // What the indicator ends on: how the text left, or `Err` with the
        // reason it did not. As on macOS, the Error Log keeps errors, but not
        // a dictation without speech.
        let seconds = recorded.as_ref().map_or(0.0, |(seconds, _)| *seconds);
        let mut category = Some(failed_category);
        let outcome = match transcribed {
            Ok(Heard::TooShort | Heard::Silent) => {
                category = None;
                Err(no_speech)
            }
            Ok(Heard::Text(text, _)) if text.trim().is_empty() => {
                category = None;
                Err(no_speech)
            }
            Ok(Heard::Text(text, detected)) => {
                category = Some(Category::Insertion);
                let language =
                    chosen_language.or_else(|| detected.as_deref().and_then(usage::language_code));
                let (seconds, audio) = recorded.unwrap_or_default();
                usage::record_dictation(
                    &app,
                    usage::Dictated {
                        text: text.clone(),
                        raw: raw.clone(),
                        language,
                        seconds,
                        audio,
                        origin,
                    },
                );
                app.state.borrow_mut().last_transcription = Some(text.clone());
                app.refresh_status_menu();
                let then_enter = auto_enter.is_some_and(|(mode, requested)| {
                    tw_workflows::presses_enter_after_inserting(
                        mode,
                        requested,
                        &text,
                        workflow_failed,
                    )
                });
                deliver(
                    &app, &text, as_written, then_enter, inserter, output, target,
                )
                .await
                .map(|delivered| (delivered, text))
            }
            Err(CallError::Failed(error)) => Err(error),
            Err(CallError::NeedsKey) => Err(needs_key),
            // The setup starts a new process, which loads the model again.
            Err(CallError::Lost) => Err(tr("The speech model stopped. Starting it again…")),
        };
        http_api::dictation_finished(
            &app,
            run,
            match &outcome {
                Ok((_, text)) => Ok(http_api::Dictated {
                    raw_text: raw.unwrap_or_else(|| text.clone()),
                    text: text.clone(),
                    duration: seconds,
                }),
                Err(error) => Err(error.clone()),
            },
        );
        app.state.borrow_mut().busy = false;
        app.set_phase(Phase::Idle);
        // Whichever way the dictation ended, what was asked of the setup
        // meanwhile follows now.
        app.request(Request::DictationEnded(ending));
        if matches!(
            outcome,
            Ok((
                Delivered::Inserted
                    | Delivered::Copied
                    | Delivered::Review(ReviewReason::AutomaticPasteOff),
                _
            ))
        ) {
            feedback::play(&app, SoundEvent::TranscriptionSuccess);
        }
        if let Ok((delivered, _)) = &outcome {
            let delivery = match delivered {
                Delivered::Inserted => "inserted",
                Delivered::Copied => "copied",
                Delivered::Review(_) => "review",
            };
            support::timed(
                &app,
                "dictation.finished",
                began.elapsed(),
                &[("delivery", delivery)],
            );
        }
        match outcome {
            // As on macOS, the text went in, and the indicator says that the
            // language model failed or the managed settings refused it. The
            // macOS app then inserts the raw transcription; here the text
            // keeps the other steps, so the message names only the language
            // model.
            Ok((Delivered::Inserted, text)) if workflow_failed => app.dictation_feedback(
                "error",
                &tr("Inserted without AI processing."),
                &text,
                WORKFLOW_FAILED_FEEDBACK,
            ),
            Ok((Delivered::Copied, text)) if workflow_failed => app.dictation_feedback(
                "error",
                &tr("Copied to the clipboard without AI processing."),
                &text,
                WORKFLOW_FAILED_FEEDBACK,
            ),
            Ok((Delivered::Inserted, text)) => {
                let duration = appearance::result_duration(&app);
                app.dictation_feedback("inserting", &tr("Inserted"), &text, duration);
            }
            Ok((Delivered::Copied, text)) => {
                let copied = tr("Copied to clipboard");
                app.dictation_feedback("copied", &copied, &text, COPIED_FEEDBACK);
            }
            Ok((Delivered::Review(reason), text)) => {
                let window =
                    review::show(app.ui.window.window.application().as_ref(), &text, reason);
                // As on macOS, a failed language model is named first.
                let failed = workflow_failed.then(|| tr("AI post-processing failed."));
                if reason == ReviewReason::PasteBlocked {
                    // The window may open behind the app in front, so the
                    // indicator says where the text is. Without the
                    // indicator, the window that shows by now says it.
                    let blocked = tr("Not inserted. Copy the text from the review window.");
                    let message = match &failed {
                        Some(failed) => format!("{failed} {blocked}"),
                        None => blocked,
                    };
                    app.failure_feedback(&message, Some(&text), Category::Insertion);
                } else {
                    // The indicator hides at once, so the window says it.
                    app.indicator("idle", "");
                    let (message, urgency) = match &failed {
                        Some(failed) => announce::feedback("error", failed, Some(&text)),
                        None => (announce::transcription_complete(&text), Urgency::Normal),
                    };
                    app.announce_in(&window, &message, urgency);
                    if let Some(failed) = &failed {
                        app.notice(failed);
                    }
                }
            }
            // As on macOS, the indicator says below the error where the
            // recording went, and stays longer; the window offers to open it.
            Err(error) if kept.is_some() => {
                if let Some(category) = category {
                    support::record_error(&app, &error, category);
                }
                let saved = tr("The recording was saved to Dictation Recovery.");
                let text = format!("{error}\n{saved}");
                app.indicator_feedback("error", &text, RECOVERY_FEEDBACK);
                feedback::play(&app, SoundEvent::Error);
                if app.window_shows() {
                    app.ui.window.toast_with_action(
                        &saved,
                        &tr("Open Recovery"),
                        "app.open-recovery",
                    );
                }
            }
            Err(error) => match category {
                Some(category) => app.dictation_failed(&error, category),
                None => {
                    support::event(&app, "dictation.empty", &[]);
                    app.show_failure(&error, None);
                }
            },
        }
    });
}

/// A dictation's text after `process`, which gets the text and the language
/// the engine reported. Text that the engine or the rules left empty does
/// not go through it.
async fn processed<F, Fut>(
    transcribed: Result<Heard, CallError>,
    process: F,
) -> Result<Heard, CallError>
where
    F: FnOnce(String, Option<String>) -> Fut,
    Fut: std::future::Future<Output = String>,
{
    match transcribed {
        Ok(Heard::Text(text, language)) if !text.is_empty() => {
            let text = process(text, language.clone()).await;
            Ok(Heard::Text(text, language))
        }
        other => other,
    }
}

/// How a dictation's recording ends for the recovery, judged on its text
/// after snippets and corrections, as the indicator judges it.
fn recording_end<'a>(
    transcribed: &'a Result<Heard, CallError>,
    no_speech: &'a str,
    needs_key: &'a str,
    lost: &'a str,
) -> End<'a> {
    match transcribed {
        Ok(Heard::TooShort) => End::TooShort,
        Ok(Heard::Silent) => End::Silent,
        // A correction can leave nothing but spaces.
        Ok(Heard::Text(text, _)) if text.trim().is_empty() => End::Empty(no_speech),
        Ok(Heard::Text(..)) => End::Transcribed,
        Err(CallError::Failed(error)) => End::Failed(error),
        Err(CallError::NeedsKey) => End::Failed(needs_key),
        Err(CallError::Lost) => End::Failed(lost),
    }
}

impl Heard {
    /// Stops the recording, which ran for `ran` until its stop, and judges
    /// it before it goes to the engine, as on macOS: its samples, or what it
    /// gave without the engine.
    async fn from_recording(
        recorder: Recorder,
        ran: Duration,
        aggressive: bool,
    ) -> Result<Result<Vec<f32>, Heard>, CallError> {
        gio::spawn_blocking(move || {
            let recorded = recorder.stop().map_err(CallError::Failed)?;
            let samples = recorded.samples;
            // As on macOS, the input before the microphone gain tells
            // whether there is speech.
            Ok(if too_short(ran, samples.len()) {
                Err(Heard::TooShort)
            } else if silence::no_speech(&samples, recorded.input_peak, aggressive) {
                Err(Heard::Silent)
            } else {
                Ok(samples)
            })
        })
        .await
        .unwrap_or(Err(CallError::Lost))
    }
}

/// The Error Log's category for a dictation that fails before its text goes
/// anywhere, from what the recorder gave: as on macOS, a recording error
/// when the recorder failed, as when the microphone's stream stopped, and
/// else a transcription error.
fn failure_category<T>(heard: &Result<T, CallError>) -> Category {
    match heard {
        Err(_) => Category::Recording,
        Ok(_) => Category::Transcription,
    }
}

/// Whether a recording that ran for `ran` and gave `samples` samples was an
/// accidental press. The time between start and stop decides: the samples
/// also hold the pre-roll and the tail after the stop, so they alone would
/// let a tap through. A stream that gave less than the minimum has too
/// little for the engine however long it ran.
fn too_short(ran: Duration, samples: usize) -> bool {
    ran < MIN_RECORDING || samples < MIN_SAMPLES
}

/// How a dictation's samples go to the engine.
struct Dictation<'a> {
    /// Its number and start, as `shown_for` of `plugin_for_dictation`.
    shown: Option<(u64, Instant)>,
    /// The indicator already says that the model loads, as `shown` there.
    loading: bool,
    /// Where the dictation goes and its number, for its workflow.
    workflow: Option<(&'a workflows::Destination, u64)>,
    /// The stream that got the samples while the user spoke, whose text is
    /// the result unless it failed.
    live: Option<live::Live>,
}

/// Transcribes a dictation's samples, once the plugin has its model, and
/// applies the rules to the text. With a workflow, the matching workflow's
/// language model then runs on the text, as on macOS between its steps 200
/// and 500. Also returns the ID of the plugin the samples went to, and the
/// steps for the text once the model is ready.
async fn transcribe_dictation(
    app: &Rc<App>,
    samples: Vec<f32>,
    source: Source,
    asked: Asked,
    dictation: Dictation<'_>,
) -> (Result<Heard, CallError>, Option<u64>, Option<Processing>) {
    let Dictation {
        shown: shown_for,
        loading: shown,
        workflow,
        live,
    } = dictation;
    let (plugin, id) = match plugin_for_dictation(app, shown_for, shown).await {
        Ok(found) => found,
        Err(error) => return (Err(error), None, None),
    };
    let Asked {
        options: asked,
        text_languages,
    } = asked;
    // The managed settings may have changed while the user spoke.
    let mut options = match dictation_options(app, asked.clone()) {
        Ok(options) => options,
        Err(refusal) => return (Err(CallError::Failed(refusal.text())), Some(id), None),
    };
    // The text runs through the steps with the settings and the engine of
    // the moment the model is ready.
    let auto_enter = workflow
        .and_then(|(destination, _)| {
            let workflows = app.workflows.borrow();
            workflows::for_dictation(&workflows, destination)
                .map(|workflow| workflow.output.auto_enter_mode())
        })
        .unwrap_or(tw_workflows::AutoEnter::Never);
    let processing = Processing {
        options: text_processing::options(app),
        engine_id: app.engine().map(|e| e.manifest.id),
        model_id: app.current_model().map(|m| m.id),
        text_languages,
        translate: options.translate,
        raw: String::new(),
        previewed: Vec::new(),
        workflow_failed: false,
        as_written: false,
        auto_enter,
        enter_requested: false,
        submitted: workflow.is_some_and(|(_, run)| submit_key::submitted(run)),
    };
    // The stream's text, unless it failed or was stopped.
    let streamed = match live {
        // The preview ends here; the engine transcribes the whole recording.
        Some(live) if live.previews() => None,
        Some(live) => {
            let (plugin, options, length) = (Arc::clone(&plugin), options.clone(), samples.len());
            let finished =
                gio::spawn_blocking(move || live.finish(length, &options, &plugin)).await;
            Some(finished.unwrap_or_else(|_| Err("the live transcription ended".into())))
        }
        None => None,
    };
    let streamed = match streamed {
        Some(Ok(result)) => Some(result),
        Some(Err(reason)) => {
            // A cancel stops the stream; nothing more goes to the engine.
            if let Some((run, _)) = shown_for
                && !app.state.borrow().runs.is_current(run)
            {
                return (Err(CallError::Failed(tr("Cancelled"))), Some(id), None);
            }
            // The managed settings stop the stream when they change, and
            // they decide again for the whole recording.
            options = match dictation_options(app, asked.clone()) {
                Ok(options) => options,
                Err(refusal) => return (Err(CallError::Failed(refusal.text())), Some(id), None),
            };
            eprintln!(
                "typewhisper: transcribing the whole recording, as the live transcription could not: {reason}"
            );
            None
        }
        None => None,
    };
    // A plugin that died while the user spoke, as in a stream, starts again
    // for the whole recording.
    let exited = streamed.is_none() && has_exited(&plugin).await;
    // The check may have waited for a preview whose plugin ended meanwhile,
    // as when the watchdog stopped it. A cancel already ended the dictation,
    // also in the indicator, so nothing starts for it; the setup replaces
    // the plugin, see stop_recording.
    if exited
        && let Some((run, _)) = shown_for
        && !app.state.borrow().runs.is_current(run)
    {
        return (Err(CallError::Lost), Some(id), None);
    }
    let (plugin, id) = if exited {
        eprintln!("typewhisper: the speech model stopped during the recording; starting it again");
        if shown_for.is_some() {
            app.show_step(&tr("Loading model…"));
        }
        let effects = app.setup.borrow_mut().restart_for_dictation(id);
        apply_setup(app, effects);
        match plugin_for_dictation(app, shown_for, true).await {
            Ok(found) => found,
            Err(error) => return (Err(error), Some(id), None),
        }
    } else {
        (plugin, id)
    };
    // The check waits for a preview that still runs, and a new process for
    // its model: a cancel and the managed settings count also meanwhile.
    if streamed.is_none() {
        if let Some((run, _)) = shown_for
            && !app.state.borrow().runs.is_current(run)
        {
            return (Err(CallError::Failed(tr("Cancelled"))), Some(id), None);
        }
        options = match dictation_options(app, asked) {
            Ok(options) => options,
            Err(refusal) => return (Err(CallError::Failed(refusal.text())), Some(id), None),
        };
    }
    let transcribed = gio::spawn_blocking(move || {
        let mut processing = processing;
        let heard = match streamed {
            Some(result) => Ok(heard_from(&result, &mut processing)),
            None => heard_with_rules(&plugin, &samples, &options, &source, &mut processing),
        };
        (heard, processing)
    })
    .await;
    let Ok((heard, mut processing)) = transcribed else {
        return (Err(CallError::Lost), Some(id), None);
    };
    let heard = heard.map(|(heard, raw)| {
        processing.raw = raw;
        heard
    });
    // The workflow's steps 250 and 300 run on the main loop, which only
    // waits for the language model, while the dictation can still be
    // cancelled. Text the engine or the rules left empty skips them.
    let heard = match (heard, workflow) {
        (Ok(Heard::Text(text, detected)), Some((destination, run))) if !text.is_empty() => {
            let (detected_language, language) = workflow_languages(
                processing.translate,
                detected.as_deref(),
                processing.text_languages.language.as_deref(),
            );
            let done =
                workflows::process(app, text, destination, detected_language, language, run).await;
            processing.previewed = done.previewed;
            processing.workflow_failed = done.failed;
            processing.as_written = done.as_written;
            Ok(Heard::Text(done.text, detected))
        }
        (heard, _) => heard,
    };
    (heard, Some(id), Some(processing))
}

/// The languages a workflow's prompt names for a dictation's text: the one
/// the engine detected and the one the dictation asked for. A translation is
/// in English, whatever language was spoken, so that a workflow does not ask
/// for the result in the spoken language.
fn workflow_languages<'a>(
    translate: bool,
    detected: Option<&'a str>,
    configured: Option<&'a str>,
) -> (Option<&'a str>, Option<&'a str>) {
    if translate {
        (Some("en"), Some("en"))
    } else {
        (detected, configured)
    }
}

/// What the engine made of a dictation's samples, with the rules applied
/// to its text, off the main thread, and its raw text, see
/// [`Processing::raw`]. The plugin is free again while the rules run, so a
/// panic in them does not poison its lock.
fn heard_with_rules(
    plugin: &Plugin,
    samples: &[f32],
    options: &TranscriptionOptions,
    source: &Source,
    processing: &mut Processing,
) -> Result<(Heard, String), CallError> {
    let result = plugin
        .lock()
        .map_err(|_| CallError::Lost)?
        .transcribe_with(samples, options)
        .map_err(|e| CallError::from_plugin(e, source))?;
    Ok(heard_from(&result, processing))
}

/// The text of the engine's `result` with the rules applied, and its raw
/// text, as for [`heard_with_rules`].
fn heard_from(result: &Value, processing: &mut Processing) -> (Heard, String) {
    let text = result["text"].as_str().unwrap_or_default();
    let language = result["language"].as_str();
    // Text the engine left empty gets no steps.
    let (text, raw) = if text.is_empty() {
        (String::new(), String::new())
    } else {
        // A spoken "press enter" comes off before the steps, as on macOS.
        let request =
            tw_workflows::resolve_auto_enter(text, processing.auto_enter, processing.submitted);
        processing.enter_requested = request.press_enter;
        (
            processing.rules(&request.text, language),
            processing.raw(text, language),
        )
    };
    (Heard::Text(text, language.map(str::to_owned)), raw)
}

/// What a dictation's text goes through after the engine, as it was when
/// the model was ready.
struct Processing {
    options: postprocessing::Options,
    engine_id: Option<String>,
    model_id: Option<String>,
    text_languages: TextLanguages,
    translate: bool,
    /// The engine's text with numbers, dates and times written as in every
    /// transcription, before the other steps: the raw text macOS keeps of a
    /// dictation, which `/v1/dictation/transcription` gives as `raw_text`.
    raw: String,
    /// The IDs of the dictionary corrections that changed the text before a
    /// workflow's language model (250), which count with those after it.
    previewed: Vec<String>,
    /// The workflow's language model failed, so the text went on without it.
    workflow_failed: bool,
    /// The workflow's language model wrote code, which goes in as it is.
    as_written: bool,
    /// When the workflow for the dictation presses Enter after its text.
    auto_enter: tw_workflows::AutoEnter,
    /// The dictation asked for Enter: it ended with a spoken "press enter",
    /// which came off, or the workflow always presses it.
    enter_requested: bool,
    /// Enter stopped the recording, for a workflow that submits with it.
    submitted: bool,
}

impl Processing {
    /// Where the text comes from; `detected` is the language the engine
    /// reported.
    fn source<'a>(&'a self, detected: Option<&'a str>) -> postprocessing::Source<'a> {
        postprocessing::Source {
            engine_id: self.engine_id.as_deref(),
            model_id: self.model_id.as_deref(),
            language: self.text_languages.language.as_deref(),
            language_hints: &self.text_languages.candidates,
            detected_language: detected,
            translate: self.translate,
        }
    }

    /// The text after `postprocessing::apply_rules`, which runs where the
    /// engine answers.
    fn rules(&self, text: &str, detected: Option<&str>) -> String {
        postprocessing::apply_rules(text, &self.source(detected), &self.options)
    }

    /// The engine's text as macOS keeps it raw: after
    /// `postprocessing::normalize_transcription`, which macOS applies where
    /// its engine answers, and without the steps of its pipeline.
    fn raw(&self, text: &str, detected: Option<&str>) -> String {
        postprocessing::normalize_transcription(text, &self.source(detected), &self.options)
            .trim()
            .to_owned()
    }

    /// The text after `postprocessing::apply_vocabulary`, the snippets and
    /// the corrections, which need the main thread.
    async fn vocabulary(&self, app: &Rc<App>, text: &str, detected: Option<&str>) -> String {
        let source = self.source(detected);
        let mut steps = vocabulary::Steps {
            app,
            previewed: &self.previewed,
        };
        postprocessing::apply_vocabulary(text, &source, &mut steps).await
    }
}

/// What the managed settings let a dictation send to the engine that runs
/// and the model it has loaded, checked right before it is sent, see
/// [`crate::managed::Restrictions::dictation_options`]: why they no longer
/// let its audio go there, else `options` without the dictionary terms
/// where these have to stay on the computer.
fn dictation_options(
    app: &App,
    options: TranscriptionOptions,
) -> Result<TranscriptionOptions, crate::managed::Refusal> {
    let setup = app.setup.borrow();
    app.restrictions()
        .dictation_options(setup.running(), options)
}

/// The plugin for the dictation that runs, and its ID, once the model the
/// dictation began with is loaded again, if it was unloaded. With the
/// dictation's number and start, the indicator says that the model loads in
/// place of "Transcribing…" once the load has taken longer than
/// `MODEL_LOADING_REVEAL`, as on macOS; `shown` when it says so already. A
/// cancelled dictation gets an error that goes nowhere.
async fn plugin_for_dictation(
    app: &Rc<App>,
    shown_for: Option<(u64, Instant)>,
    mut shown: bool,
) -> Result<(Plugin, u64), CallError> {
    let cancelled = || CallError::Failed(tr("Cancelled"));
    loop {
        if let Some((run, _)) = shown_for
            && !app.state.borrow().runs.is_current(run)
        {
            return Err(cancelled());
        }
        let changed = app.setup_changed();
        let now = app.setup.borrow().dictation_plugin();
        match now {
            ForDictation::Ready { plugin, id } => {
                if shown {
                    app.show_step(&tr("Transcribing…"));
                }
                return Ok((plugin, id));
            }
            ForDictation::Failed(state) => return Err(CallError::Failed(reload_error(&state))),
            ForDictation::None => return Err(cancelled()),
            ForDictation::Loading => {}
        }
        let reveal = shown_for
            .filter(|_| !shown)
            .map(|(_, began)| MODEL_LOADING_REVEAL.saturating_sub(began.elapsed()));
        match reveal {
            Some(left) if left.is_zero() => {
                shown = true;
                app.show_step(&tr("Loading model…"));
            }
            Some(left) => {
                let changed = std::pin::pin!(changed.recv());
                futures_util::future::select(changed, glib::timeout_future(left)).await;
            }
            None => {
                let _ = changed.recv().await;
            }
        }
    }
}

/// Whether the plugin's process has ended. A preview may still hold the
/// plugin for a moment, so this waits off the main thread.
async fn has_exited(plugin: &Plugin) -> bool {
    let plugin = Arc::clone(plugin);
    gio::spawn_blocking(move || plugin.lock().is_ok_and(|process| process.has_exited()))
        .await
        .unwrap_or(false)
}

/// Why a model that was unloaded could not be loaded again for a dictation.
fn reload_error(state: &ModelState) -> String {
    match state {
        ModelState::Unavailable(error) | ModelState::Failed(error) => error.clone(),
        ModelState::Lost => tr("The speech model stopped unexpectedly."),
        ModelState::NeedsKey => tr("An API key is required for transcription."),
        _ => tr("The speech model is not loaded."),
    }
}

/// Recovers the recording of a dictation that the app did not live to end,
/// removes recordings past their time, now and every hour, and wires up
/// Recovery.
fn start_recovery(app: &Rc<App>) {
    let retention = app.retention();
    let recovered = app.recovery.borrow_mut().recover_crashed(
        &tr("TypeWhisper quit before the dictation finished."),
        retention,
        SystemTime::now(),
    );
    if let Some(path) = recovered {
        eprintln!("typewhisper: recovered {}", path.display());
    }
    app.clean_up_recovery();
    let weak = Rc::downgrade(app);
    glib::timeout_add_local(RECOVERY_CLEANUP, move || {
        let Some(app) = weak.upgrade() else {
            return glib::ControlFlow::Break;
        };
        let removed = app
            .recovery
            .borrow()
            .apply_retention(app.retention(), SystemTime::now());
        if removed {
            app.refresh_recovery();
        }
        glib::ControlFlow::Continue
    });

    let open = gio::SimpleAction::new("open-recovery", None);
    open.connect_activate(glib::clone!(
        #[weak]
        app,
        move |_, _| app.present(Some(window::RECOVERY), None)
    ));
    if let Some(application) = app.ui.window.window.application() {
        application.add_action(&open);
    }

    let page = &app.ui.recovery;
    page.show_retention(retention);
    page.retention.connect_selected_notify(glib::clone!(
        #[weak]
        app,
        move |_| {
            let retention = app.ui.recovery.chosen_retention();
            let previous = app.retention();
            if retention == previous {
                return;
            }
            let saved = app.settings.borrow_mut().set_integer(
                settings::DICTATION_RECOVERY_RETENTION_DAYS,
                retention.value(),
            );
            if let Err(error) = saved {
                // Nothing is deleted under a choice that would not survive a
                // restart; the picker goes back to the saved one.
                let _ = app.settings.borrow_mut().set_integer(
                    settings::DICTATION_RECOVERY_RETENTION_DAYS,
                    previous.value(),
                );
                app.ui.recovery.show_retention(previous);
                app.notice(&tr_with(
                    "The setting could not be saved: {error}",
                    &[("error", &error.to_string())],
                ));
                return;
            }
            app.clean_up_recovery();
        }
    ));
    let weak = Rc::downgrade(app);
    page.connect_requests(move |request| {
        let Some(app) = weak.upgrade() else {
            return;
        };
        match request {
            recovery_page::Request::Transcribe(path) => transcribe_recovery(&app, path),
            recovery_page::Request::Discard(path) => {
                if app.state.borrow().recovering.is_none() {
                    discard_recoveries(&app, &[path]);
                }
            }
        }
    });
    page.discard_all.connect_clicked(glib::clone!(
        #[weak]
        app,
        move |_| {
            glib::spawn_future_local(discard_all_recoveries(Rc::clone(&app)));
        }
    ));
}

/// Asks before every recovery recording goes, as on macOS.
/// Only the recordings the dialog counted go, not one that a dictation
/// added meanwhile.
async fn discard_all_recoveries(app: Rc<App>) {
    let paths: Vec<PathBuf> = app
        .state
        .borrow()
        .recordings
        .iter()
        .map(|r| r.path.clone())
        .collect();
    let alert = adw::AlertDialog::new(
        Some(&tr("Discard All Recordings?")),
        Some(&tr_with(
            "This will permanently delete all {count} recovery recordings.",
            &[("count", &paths.len().to_string())],
        )),
    );
    alert.add_responses(&[("cancel", &tr("Cancel")), ("discard", &tr("Discard All"))]);
    alert.set_response_appearance("discard", adw::ResponseAppearance::Destructive);
    alert.set_default_response(Some("cancel"));
    alert.set_close_response("cancel");
    if alert.choose_future(Some(&app.ui.window.window)).await != "discard" {
        return;
    }
    if app.state.borrow().recovering.is_none() {
        discard_recoveries(&app, &paths);
    }
}

/// Removes recovery recordings and says so when one stays on disk.
fn discard_recoveries(app: &App, paths: &[PathBuf]) {
    let removed = app.recovery.borrow().discard(paths);
    if let Err(error) = removed {
        app.notice(&tr_with(
            "A recording could not be deleted: {error}",
            &[("error", &error.to_string())],
        ));
    }
    app.refresh_recovery();
}

/// Transcribes a recovery recording with the dictation's engine, language
/// and task, and shows the text for review. It counts as a dictation for
/// the engine setup, so neither a dictation nor a setup step runs
/// meanwhile. A failed dictation's recording has served its purpose once it
/// gives text; a recent success stays for another try, as on macOS.
fn transcribe_recovery(app: &Rc<App>, path: PathBuf) {
    if !app.can_transcribe_recovery() {
        return;
    }
    let found = app
        .state
        .borrow()
        .recordings
        .iter()
        .find(|r| r.path == path)
        .map(|r| (r.kind, r.time));
    let Some((kind, recorded_at)) = found else {
        return;
    };
    let source = app.source();
    let Asked {
        options,
        text_languages,
    } = app.transcription_options();
    let effects = app.setup.borrow_mut().begin_dictation();
    {
        let mut state = app.state.borrow_mut();
        state.recovering = Some(path.clone());
        state.recovery_errors.remove(&path);
    }
    apply_setup(app, effects);
    let app = Rc::clone(app);
    glib::spawn_future_local(async move {
        // An unloaded model loads again first.
        let plugin = plugin_for_dictation(&app, None, false).await;
        let origin = usage::Origin::recovered(app.engine().as_ref(), app.current_model().as_ref());
        let chosen_language = options.language.clone();
        let processing = text_processing::options(&app);
        let file = path.clone();
        let translate = options.translate;
        let languages = text_languages.clone();
        let samples = gio::spawn_blocking(move || {
            recovery::read_samples(&file).map_err(|e| {
                CallError::Failed(tr_with(
                    "The recording could not be read: {error}",
                    &[("error", &e.to_string())],
                ))
            })
        })
        .await
        .unwrap_or(Err(CallError::Lost));
        // How long it is, and the recording itself while History keeps
        // recordings.
        let recorded = samples.as_ref().ok().map(|samples| {
            let seconds = samples.len() as f64 / f64::from(SAMPLE_RATE);
            (seconds, usage::keeps_audio(&app).then(|| samples.clone()))
        });
        // The managed settings may have changed while the model loaded or
        // the file was read. As for a dictation, they are checked right
        // before the audio goes to the engine, once it is read.
        let ready = samples.and_then(|samples| {
            let (plugin, _) = plugin?;
            let options = dictation_options(&app, options)
                .map_err(|refusal| CallError::Failed(refusal.text()))?;
            Ok((plugin, samples, options))
        });
        let transcribed = match ready {
            Ok((plugin, audio, options)) => gio::spawn_blocking(move || -> Result<_, CallError> {
                let result = plugin
                    .lock()
                    .map_err(|_| CallError::Lost)?
                    .transcribe_with(&audio, &options)
                    .map_err(|e| CallError::from_plugin(e, &source))?;
                // As on macOS, numbers, dates and times as in every
                // transcription. Of the other steps for dictations, only the
                // snippets and corrections follow, and the times they wrote.
                let detected = result["language"].as_str();
                let origin = postprocessing::Source {
                    language: languages.language.as_deref(),
                    language_hints: &languages.candidates,
                    detected_language: detected,
                    translate: options.translate,
                    ..postprocessing::Source::default()
                };
                let text = result["text"].as_str().unwrap_or_default();
                let text = postprocessing::normalize_transcription(text, &origin, &processing);
                Ok((text.trim().to_owned(), detected.map(str::to_owned)))
            })
            .await
            .unwrap_or(Err(CallError::Lost)),
            Err(error) => Err(error),
        };
        // Snippets and corrections first: a correction that removes every
        // word leaves no speech, and the recording stays for another try.
        let transcribed = match transcribed {
            Ok((text, detected)) if !text.is_empty() => {
                let origin = postprocessing::Source {
                    language: text_languages.language.as_deref(),
                    language_hints: &text_languages.candidates,
                    detected_language: detected.as_deref(),
                    translate,
                    ..postprocessing::Source::default()
                };
                let steps = &mut vocabulary::Steps {
                    app: &app,
                    previewed: &[],
                };
                let processed = postprocessing::apply_vocabulary(&text, &origin, steps).await;
                // The engine's text stays as the original, as for a dictation.
                Ok((processed, text, detected))
            }
            other => other.map(|(text, detected)| (text.clone(), text, detected)),
        };
        let ending = match &transcribed {
            Err(CallError::NeedsKey) => Ending::NeedsKey,
            Err(CallError::Lost) => Ending::Lost,
            _ => Ending::Done,
        };
        // Recovery stays busy until History has the text, so the recording
        // cannot be transcribed a second time while its audio is written.
        let error = match transcribed {
            Ok((text, raw, detected)) if !text.trim().is_empty() => {
                review::show(
                    app.ui.window.window.application().as_ref(),
                    &text,
                    ReviewReason::Recovered,
                );
                let (seconds, audio) = recorded.unwrap_or_default();
                let language =
                    chosen_language.or_else(|| detected.as_deref().and_then(usage::language_code));
                let dictated = usage::Dictated {
                    text,
                    raw: Some(raw),
                    language,
                    seconds,
                    audio,
                    origin,
                };
                let kept = usage::record_recovered(&app, dictated, recorded_at).await;
                // As on macOS, once History has the text and the recording;
                // one History could not save stays for another try.
                if kind == Kind::Failed && kept {
                    discard_recoveries(&app, std::slice::from_ref(&path));
                }
                None
            }
            Ok(_) => Some(tr("No speech detected")),
            Err(CallError::Failed(error)) => Some(error),
            Err(CallError::NeedsKey) => Some(tr("An API key is required for transcription.")),
            Err(CallError::Lost) => Some(tr("The speech model stopped unexpectedly.")),
        };
        app.state.borrow_mut().recovering = None;
        app.request(Request::DictationEnded(ending));
        if let Some(error) = error {
            app.notice(&error);
            app.state.borrow_mut().recovery_errors.insert(path, error);
        }
        app.refresh_recovery();
    });
}

/// The silence stop on Dictation: the switch, and the duration while it is
/// on.
fn bind_silence_stop(app: &Rc<App>) {
    let dictation = &app.ui.dictation;
    let (enabled, duration) = {
        let settings = app.settings.borrow();
        (
            settings.bool(settings::TOGGLE_SILENCE_STOP_ENABLED, false),
            silence::clamped_duration(settings.number(settings::TOGGLE_SILENCE_STOP_DURATION)),
        )
    };
    bind_setting(
        app,
        &dictation.silence_stop,
        settings::TOGGLE_SILENCE_STOP_ENABLED,
        false,
    );
    dictation.silence_duration.set_visible(enabled);
    dictation.silence_duration.set_value(duration);
    dictation.silence_stop.connect_active_notify(glib::clone!(
        #[weak]
        app,
        move |row| {
            app.ui
                .dictation
                .silence_duration
                .set_visible(row.is_active());
            // Turned off, it also ends the watch and the countdown of the
            // recording that runs. Turned on, it applies from the next one.
            if !row.is_active() {
                app.state.borrow_mut().silence_watch = None;
                app.show_countdown(None);
            }
        }
    ));
    // The duration applies from the next recording, as on macOS.
    dictation
        .silence_duration
        .connect_value_notify(glib::clone!(
            #[weak]
            app,
            move |row| {
                let duration = silence::clamped_duration(Some(row.value()));
                let saved = app
                    .settings
                    .borrow_mut()
                    .set_number(settings::TOGGLE_SILENCE_STOP_DURATION, duration);
                if let Err(error) = saved {
                    app.notice(&tr_with(
                        "The setting could not be saved: {error}",
                        &[("error", &error.to_string())],
                    ));
                }
            }
        ));
}

impl CallError {
    /// Sorts a plugin error; a failure the service reports is explained in
    /// the app's words with the engine's name.
    fn from_plugin(error: PluginError, source: &Source) -> Self {
        match error {
            PluginError::Io(_) | PluginError::Protocol(_) | PluginError::TimedOut(_) => {
                CallError::Lost
            }
            other if source.server => {
                CallError::Failed(server_profiles::explain(&other, &source.name))
            }
            PluginError::Plugin {
                kind: Some(ref kind),
                ..
            } if kind == error_kind::NOT_CONFIGURED => CallError::NeedsKey,
            other => CallError::Failed(cloud::explain(&other, &source.name)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_raw_text_has_numbers_but_not_the_later_steps() {
        let processing = |language: &str| Processing {
            options: postprocessing::Options {
                numbers: Some(postprocessing::DEFAULT_MINIMUM_NUMBER),
                keep_short_phrase_punctuation: false,
                punctuation: postprocessing::punctuation::profiles::Profiles::default(),
                native_punctuation: false,
            },
            engine_id: Some("com.typewhisper.whisper-cpp".to_owned()),
            model_id: Some("base".to_owned()),
            text_languages: TextLanguages {
                language: Some(language.to_owned()),
                candidates: Vec::new(),
            },
            translate: false,
            raw: String::new(),
            previewed: Vec::new(),
            workflow_failed: false,
            as_written: false,
            auto_enter: tw_workflows::AutoEnter::Never,
            enter_requested: false,
            submitted: false,
        };
        let english = processing("en");
        // Numbers, as macOS normalizes them where its engine answers.
        assert_eq!(english.raw(" twenty three ", Some("en")), "23");
        // Not the spoken punctuation or the short phrases of the pipeline.
        let german = processing("de");
        assert_eq!(
            german.raw("hallo komma welt", Some("de")),
            "hallo komma welt"
        );
        assert_eq!(german.rules("hallo komma welt", Some("de")), "hallo, welt");
        assert_eq!(english.raw("Thanks.", Some("en")), "Thanks.");
        assert_eq!(english.rules("Thanks.", Some("en")), "Thanks");
    }

    #[test]
    fn a_translated_dictation_tells_the_workflow_it_is_english() {
        assert_eq!(
            workflow_languages(true, Some("de"), Some("de")),
            (Some("en"), Some("en"))
        );
        assert_eq!(
            workflow_languages(false, Some("de"), Some("auto")),
            (Some("de"), Some("auto"))
        );
        // The prompt then asks for an English result.
        let workflow = tw_workflows::Workflow::new(
            "W".to_owned(),
            "Clean".to_owned(),
            tw_workflows::Template::CleanedText,
            tw_workflows::Trigger::always(Vec::new()),
            "",
        );
        let (detected_language, configured_language) =
            workflow_languages(true, Some("de"), Some("de"));
        let prompt = workflow
            .system_prompt(&tw_workflows::PromptContext {
                detected_language,
                configured_language,
                ..Default::default()
            })
            .unwrap();
        assert!(prompt.contains("Write the result in English (en)."));
        assert!(!prompt.contains("German"));
    }

    #[test]
    fn a_failed_recorder_is_a_recording_error() {
        // As when the microphone's stream stopped during the recording.
        let stopped: Result<Vec<f32>, CallError> =
            Err(CallError::Failed("Stream disconnected".to_owned()));
        assert_eq!(failure_category(&stopped), Category::Recording);
        assert_eq!(
            failure_category::<Vec<f32>>(&Err(CallError::Lost)),
            Category::Recording
        );
        // The recording worked; the engine may still fail.
        assert_eq!(
            failure_category(&Ok(vec![0.0_f32])),
            Category::Transcription
        );
    }

    #[test]
    fn a_dictation_that_corrections_empty_is_kept_as_failed() {
        let context = glib::MainContext::new();
        let corrected =
            |transcribed| context.block_on(processed(transcribed, |_, _| async { " ".to_owned() }));
        let emptied = corrected(Ok(Heard::Text("um".to_owned(), None)));
        assert!(matches!(
            recording_end(&emptied, "none", "key", "lost"),
            End::Empty("none")
        ));
        let kept = context.block_on(processed(
            Ok(Heard::Text("hello".to_owned(), Some("en".to_owned()))),
            |text, language| async move {
                assert_eq!(language.as_deref(), Some("en"));
                text.to_uppercase()
            },
        ));
        assert!(matches!(
            &kept,
            Ok(Heard::Text(text, Some(language))) if text == "HELLO" && language == "en"
        ));
        assert!(matches!(
            recording_end(&kept, "none", "key", "lost"),
            End::Transcribed
        ));
        // Empty text and failures do not go through the steps.
        let empty = corrected(Ok(Heard::Text(String::new(), None)));
        assert!(matches!(&empty, Ok(Heard::Text(text, _)) if text.is_empty()));
        assert!(matches!(
            recording_end(&corrected(Err(CallError::Lost)), "none", "key", "lost"),
            End::Failed("lost")
        ));
    }

    fn plugin(id: &str, name: &str, category: &str) -> InstalledPlugin {
        let manifest = json!({
            "id": id, "name": name, "version": "0.1.0", "protocolVersion": 1,
            "minHostVersion": "0.1.0", "executable": "bin/plugin", "categories": [category],
            "locality": "local", "architectures": ["x64", "arm64"]
        });
        InstalledPlugin {
            manifest: serde_json::from_value(manifest).unwrap(),
            dir: id.into(),
            origin: tw_plugin_host::Origin::Catalog,
            incompatible: None,
        }
    }

    #[test]
    fn a_model_choice_chooses_its_engine_once_none_is_saved() {
        let whisper = "com.typewhisper.whisper-cpp";
        assert_eq!(
            model_choice("small", Some(whisper)),
            [
                (settings::SELECTED_MODEL, json!("small")),
                (settings::SELECTED_ENGINE, json!(whisper)),
            ]
        );
        assert_eq!(
            model_choice("small", None),
            [(settings::SELECTED_MODEL, json!("small"))]
        );
        // Once the engine is saved, a recommendation waits no longer.
        let snapshot = tw_platform::policy::validate(tw_platform::policy::Reading::Object(
            json!({"Recommended": {
                "TranscriptionProviderId": whisper,
                "TranscriptionModelId": "base",
            }})
            .as_object()
            .unwrap()
            .clone(),
            Vec::new(),
        ));
        let restrictions = crate::managed::Restrictions::new(&snapshot);
        assert!(restrictions.waiting_recommendation(false, false).is_some());
        assert!(restrictions.waiting_recommendation(true, false).is_none());
    }

    #[test]
    fn an_engine_that_replaces_a_fallback_keeps_the_saved_one() {
        let whisper = "com.typewhisper.whisper-cpp";
        let engines = [
            plugin(whisper, "Whisper", "transcription"),
            plugin(PARAKEET, "NVIDIA Parakeet", "transcription"),
        ];
        // The saved engine is installed: another one only ran in its place.
        assert!(keeps_saved_engine(Some(whisper), &engines, false));
        // The saved engine is gone, or none was saved: the new one is saved.
        assert!(!keeps_saved_engine(
            Some("com.example.gone"),
            &engines,
            false
        ));
        assert!(!keeps_saved_engine(None, &engines, false));
        // Not while a recommendation waits.
        assert!(keeps_saved_engine(None, &engines, true));
    }

    #[test]
    fn a_dictation_is_under_way_until_its_text_is_delivered() {
        assert!(!dictation_under_way(Phase::Idle, false));
        assert!(dictation_under_way(Phase::Recording, false));
        assert!(dictation_under_way(Phase::Transcribing, false));
        assert!(dictation_under_way(Phase::Idle, true));
    }

    #[test]
    fn esc_counts_only_with_a_key() {
        let binding = |id: &str, key: &str| tw_platform::shortcuts::Binding {
            id: id.to_owned(),
            trigger_description: key.to_owned(),
        };
        assert!(escape_has_key(&[binding("escape", "Esc")]));
        // KDE registers a shortcut without a key when the user clears it.
        assert!(!escape_has_key(&[binding("escape", "")]));
        // The desktop may leave it out altogether.
        assert!(!escape_has_key(&[]));
        assert!(!escape_has_key(&[binding("dictate", "Ctrl+Alt+D")]));
    }

    #[test]
    fn a_tap_is_too_short_whatever_the_recorder_added() {
        let second = SAMPLE_RATE as usize;
        // A tap with the pre-roll and the tail: three quarters of a second
        // of samples, but the key was down for a moment only.
        assert!(too_short(Duration::from_millis(40), second * 3 / 4));
        assert!(too_short(Duration::from_millis(249), second * 3 / 4));
        assert!(!too_short(Duration::from_millis(250), second * 3 / 4));
        assert!(!too_short(Duration::from_secs(2), second * 2));
        // A stream that delivered next to nothing while the key was held.
        assert!(too_short(Duration::from_secs(2), MIN_SAMPLES - 1));
        assert!(!too_short(Duration::from_secs(2), MIN_SAMPLES));
    }

    #[test]
    fn lists_parakeet_first_and_only_transcription_engines() {
        let mut newer = plugin("com.example.newer", "Newer", "transcription");
        newer.incompatible = Some(tw_plugin_host::Incompatible::HostVersion("9.0".into()));
        let found = engines(vec![
            plugin("com.typewhisper.whisper-cpp", "Whisper", "transcription"),
            plugin("com.example.formatter", "Formatter", "llm"),
            plugin(PARAKEET, "NVIDIA Parakeet", "transcription"),
            plugin("com.example.another", "Another", "transcription"),
            newer,
        ]);
        let ids: Vec<&str> = found.iter().map(|p| p.manifest.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                PARAKEET,
                "com.example.another",
                "com.typewhisper.whisper-cpp"
            ]
        );
    }
}
