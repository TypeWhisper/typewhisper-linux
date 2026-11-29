//! The app: the settings window, the dictation shortcut, and the flow from
//! recording to transcription to insertion.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use adw::prelude::*;
use futures_util::StreamExt;
use gtk::{gio, glib};
use serde_json::{Value, json};
use tw_platform::accessibility::{Focus, FocusedField};
use tw_platform::audio::{LevelMeter, Recorder, SAMPLE_RATE};
use tw_platform::i18n::{n_, tr, tr_with};
use tw_platform::insert::{PasteKeys, TextInserter};
use tw_platform::secrets::{SecretError, SecretStore};
use tw_platform::settings::{self, Settings};
use tw_platform::shortcuts::{self, BoundShortcut, Command, PressInterpreter};
use tw_platform::zbus;
use tw_plugin_host::{InstalledPlugin, PluginError, PluginProcess, discover, plugin_dirs};
use tw_plugin_protocol::{PluginSettings, SpokenLanguages, TranscriptionOptions, error_kind};

use crate::APP_ID;
use crate::cloud::{self, ApiKeyGroup};
use crate::engine_setup::{
    CallError, Configured, Effect, Ending, EngineSetup, Found, Input, ModelInfo, ModelState,
    Outcome, Request, Started, Step,
};
use crate::formatting;
use crate::kwin_script;
use crate::languages::{self, LanguageSelection, Task};
use crate::overlay::Overlay;
use crate::pages::dictation::DictationPage;
use crate::pages::home::{Hero, HomePage};
use crate::pages::hotkeys::HotkeysPage;
use crate::pages::plugin::{self, PluginPage};
use crate::pages::{AccessRow, ShortcutRow};
use crate::server_profiles::{self, ServerProfiles};
use crate::shell_bridge::ShellBridge;
use crate::status_menu::{Action, Activity, Choice, LanguageChoice, Menu, MenuState, Status};
use crate::terminals::{self, TerminalApps};
use crate::tray::{self, Tray};
use crate::window::{self, SettingsWindow};

/// The default engine, and its name while no engine is found.
const PARAKEET: &str = "com.typewhisper.parakeet";
const PARAKEET_NAME: &str = "NVIDIA Parakeet";
const SHORTCUT_DESCRIPTION: &str = n_("Start and stop dictation");
/// Shorter recordings are treated as accidental presses.
const MIN_SAMPLES: usize = SAMPLE_RATE as usize / 4;

const MODEL_SUMMARY: &str = n_("Runs offline with no API key.");
const CLOUD_MODEL_SUMMARY: &str = n_("Runs in the cloud with your API key.");
const SERVER_SUMMARY: &str = n_("Runs on a server of your choice.");
/// The macOS plugins' setting for the model a cloud engine uses.
const SELECTED_PLUGIN_MODEL: &str = "selectedModel";
/// How long the indicator keeps the result of a dictation on screen.
const INSERTED_FEEDBACK: Duration = Duration::from_millis(900);
const ERROR_FEEDBACK: Duration = Duration::from_secs(3);
/// How often the indicator gets the input level while recording, as on macOS.
const LEVEL_INTERVAL: Duration = Duration::from_millis(33);

/// The window and the pages whose content the app keeps up to date.
struct Ui {
    window: Rc<SettingsWindow>,
    home: HomePage,
    dictation: DictationPage,
    hotkeys: HotkeysPage,
}

/// Transcription plugins, NVIDIA Parakeet first as the default, then by name.
fn engines(mut plugins: Vec<InstalledPlugin>) -> Vec<InstalledPlugin> {
    plugins.retain(|p| p.manifest.categories.iter().any(|c| c == "transcription"));
    plugins.sort_by_cached_key(|p| (p.manifest.id != PARAKEET, p.manifest.name.to_lowercase()));
    plugins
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
    shortcut: Option<BoundShortcut>,
    interpreter: PressInterpreter,
    /// The recording that runs, who transcribes it, for the texts that
    /// explain a failure, and the language and task as they were when it began.
    recorder: Option<(Recorder, Source, TranscriptionOptions)>,
    /// The desktop's keyring, opened when an engine first needs it.
    secrets: Option<Rc<SecretStore>>,
    /// Every installed plugin, by name, as the sidebar lists them.
    plugins: Vec<InstalledPlugin>,
    phase: Phase,
    busy: bool,
    /// True until the portals have answered at startup.
    starting: bool,
    /// Why the desktop portals cannot be reached.
    portal_error: Option<String>,
    /// Counts indicator updates, so that a feedback timer only hides its own state.
    indicator_generation: u64,
    bridge: Option<ShellBridge>,
    /// The indicator on desktops with a layer shell; GNOME has the extension.
    overlay: Option<Overlay>,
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
    /// What the user does with the tray icon, for `handle_tray`.
    tray_events: async_channel::Sender<tray::Event>,
}

/// A running plugin, shared with the worker threads that call it.
type Plugin = Arc<Mutex<PluginProcess>>;

pub fn startup(application: &adw::Application) {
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

    // libadwaita has no style for a key that is named in running text.
    let css = gtk::CssProvider::new();
    css.load_from_string(
        ".tw-key { padding: 2px 8px; border-radius: 6px; font-weight: 500; \
         background-color: color-mix(in srgb, var(--accent-bg-color) 18%, transparent); }",
    );
    if let Some(display) = gtk::gdk::Display::default() {
        gtk::style_context_add_provider_for_display(
            &display,
            &css,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    }

    let ui = build_ui(application);
    let bridge = application
        .dbus_connection()
        .and_then(|c| ShellBridge::register(c).ok());
    let (setup_inputs, inputs) = async_channel::unbounded();
    let (tray_events, tray_inputs) = async_channel::unbounded();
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
        settings: RefCell::new(Settings::load()),
        filling_pickers: Cell::new(false),
        setup: RefCell::default(),
        setup_inputs,
        status_menu: RefCell::default(),
        tray_events,
    });
    app.refresh_model();
    app.refresh_typing_row();
    app.refresh_shortcut_row(None);

    for shortcut in app.shortcut_rows() {
        shortcut.button.connect_clicked(glib::clone!(
            #[strong]
            app,
            move |_| {
                glib::spawn_future_local(bind_shortcut(Rc::clone(&app)));
            }
        ));
    }
    for access in app.access_rows() {
        access.button.connect_clicked(glib::clone!(
            #[strong]
            app,
            move |_| {
                glib::spawn_future_local(approve_typing(Rc::clone(&app)));
            }
        ));
    }
    let dictation = &app.ui.dictation;
    dictation.model_button.connect_clicked(glib::clone!(
        #[weak]
        app,
        move |_| {
            let request = app.setup.borrow().press_button();
            if let Some(request) = request {
                app.request(request);
            }
        }
    ));
    dictation.set_up_button.connect_clicked(glib::clone!(
        #[weak]
        app,
        move |_| app.open_engine_page()
    ));
    dictation
        .engine_picker
        .connect_selected_notify(glib::clone!(
            #[weak]
            app,
            move |picker| choose_engine(&app, picker.selected())
        ));
    dictation.model_picker.connect_selected_notify(glib::clone!(
        #[weak]
        app,
        move |picker| choose_model(&app, picker.selected())
    ));
    app.ui.window.connect_shown(glib::clone!(
        #[weak]
        app,
        move |page| {
            if let Some(engine) = window::plugin_of(page) {
                read_api_key(&app, engine);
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
    ] {
        bind_setting(&app, row, key, default);
    }
    let spoken_language = &dictation.spoken_language;
    spoken_language.show(&app.language_selection(), app.task());
    spoken_language.connect_selection(glib::clone!(
        #[weak]
        app,
        move |selection| {
            save_choice(&app, settings::SELECTED_LANGUAGE, &selection.stored());
            app.refresh_status_menu();
        }
    ));
    spoken_language.connect_task(glib::clone!(
        #[weak]
        app,
        move |task| save_choice(&app, settings::SELECTED_TASK, task.stored())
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
                    app.toast(&tr_with(
                        "The setting could not be saved: {error}",
                        &[("error", &error.to_string())],
                    ));
                }
            }
        ),
    );
    app.state.borrow_mut().terminal_apps = Some(terminal_apps);
    application.connect_shutdown(glib::clone!(
        #[weak]
        app,
        move |application| {
            if app.state.borrow().kwin_script
                && let Some(connection) = application.dbus_connection()
            {
                kwin_script::unload(&connection);
            }
        }
    ));
    if let Some(connection) = application.dbus_connection() {
        glib::spawn_future_local(start_kwin_script(Rc::clone(&app), connection));
    }
    glib::spawn_future_local(drive_setup(Rc::clone(&app), inputs));
    glib::spawn_future_local(handle_tray(Rc::clone(&app), tray_inputs));
    show_status_menu(&app);
    // The window shows the engines while the portals answer.
    app.request(Request::FindEngines);
    glib::spawn_future_local(initialize(app));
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
                app.toast(&tr_with(
                    "The setting could not be saved: {error}",
                    &[("error", &error.to_string())],
                ));
            }
        }
    ));
}

pub fn activate(application: &adw::Application) {
    if let Some(window) = application.windows().first() {
        window.present();
    }
}

/// Builds the pages with content and the window around them; the plugins'
/// pages follow once the plugins are found.
fn build_ui(application: &adw::Application) -> Ui {
    let home = HomePage::new();
    let dictation = DictationPage::new();
    let hotkeys = HotkeysPage::new();
    let window = SettingsWindow::new(
        application,
        &[
            (window::HOME, home.page.clone().upcast()),
            (window::DICTATION, dictation.page.clone().upcast()),
            (window::HOTKEYS, hotkeys.page.clone().upcast()),
        ],
    );
    Ui {
        window,
        home,
        dictation,
        hotkeys,
    }
}

/// The key without the words GNOME puts around it, as in `Press Ctrl+Alt+D`.
fn key_label(trigger: &str) -> &str {
    trigger.strip_prefix("Press ").unwrap_or(trigger)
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

    fn toast(&self, text: &str) {
        self.ui.window.toast(text);
    }

    /// Dictation always shows the access row, Home while access is missing.
    fn access_rows(&self) -> [&AccessRow; 2] {
        [&self.ui.dictation.access, &self.ui.home.access]
    }

    /// Hotkeys always shows the hotkey, Home while none is set.
    fn shortcut_rows(&self) -> [&ShortcutRow; 2] {
        [&self.ui.hotkeys.shortcut, &self.ui.home.shortcut]
    }

    /// Sends a state to the indicator; `idle` hides it. The GNOME Shell
    /// extension draws it from the bus signal, the overlay on other desktops.
    fn indicator(&self, state: &str, text: &str) {
        let mut app_state = self.state.borrow_mut();
        app_state.indicator_generation += 1;
        if let Some(bridge) = app_state.bridge.as_ref() {
            bridge.set_state(state, text);
        }
        if let Some(overlay) = app_state.overlay.as_ref() {
            overlay.set_state(state, text);
        }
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
    /// another state has replaced it by then.
    fn indicator_feedback(self: &Rc<Self>, state: &str, text: &str, duration: Duration) {
        self.indicator(state, text);
        let generation = self.state.borrow().indicator_generation;
        let app = Rc::clone(self);
        glib::timeout_add_local_once(duration, move || {
            if app.state.borrow().indicator_generation == generation {
                app.indicator("idle", "");
            }
        });
    }

    /// Reports a failed dictation where the user is looking: in the indicator
    /// and, for when the window is open, as a toast.
    fn dictation_failed(self: &Rc<Self>, text: &str) {
        self.toast(text);
        self.indicator_feedback("error", text, ERROR_FEEDBACK);
    }

    /// True when the app the desktop reports as focused is a terminal.
    fn focused_app_is_terminal(&self) -> bool {
        let Some(focused) = self.state.borrow().bridge.as_ref().map(|b| b.focused_app()) else {
            return false;
        };
        let added = self.settings.borrow().strings(settings::TERMINAL_APPS);
        terminals::is_terminal(&focused.app_id, &added)
    }

    /// The app the last text went to, when the GNOME Shell extension or the
    /// KWin script reports it.
    fn focused_target(&self) -> String {
        let focused = self
            .state
            .borrow()
            .bridge
            .as_ref()
            .map(|b| b.focused_app())
            .unwrap_or_default();
        if focused.title.is_empty() {
            focused.app_id
        } else {
            focused.title
        }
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

    /// Shows the bound key, or why there is none.
    fn refresh_shortcut_row(&self, error: Option<&str>) {
        let trigger = self
            .state
            .borrow()
            .shortcut
            .as_ref()
            .map(|s| shortcuts::readable_trigger(&s.trigger_description));
        let key = trigger.as_deref().map(key_label).unwrap_or_default();
        let subtitle = match (error, trigger.as_deref()) {
            (Some(error), _) => tr_with("Not set: {error}", &[("error", error)]),
            (None, Some("")) => {
                tr("No key assigned. Assign one in the desktop's keyboard settings.")
            }
            _ => tr("Short press to toggle, hold to push-to-talk."),
        };
        for shortcut in self.shortcut_rows() {
            shortcut.show(key, trigger.is_some(), &subtitle);
        }
        self.refresh_hero();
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

    /// What the next dictation asks of the engine: the spoken language and the
    /// task, as far as the model in use takes them.
    fn transcription_options(&self) -> TranscriptionOptions {
        match self.spoken_languages() {
            Some(support) => languages::options(&self.language_selection(), self.task(), &support),
            None => TranscriptionOptions::default(),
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
        let engines: Vec<&str> = setup
            .engines()
            .iter()
            .map(|e| e.manifest.name.as_str())
            .collect();
        let models: Vec<String> = setup.models().iter().map(ModelInfo::label).collect();
        let models: Vec<&str> = models.iter().map(String::as_str).collect();
        self.filling_pickers.set(true);
        self.ui.dictation.show_pickers(
            &engines,
            setup.engine_index(),
            &models,
            setup.model_index(),
        );
        self.filling_pickers.set(false);
    }

    /// The pickers, "Use as Engine" and the API keys work while nothing runs:
    /// no dictation, download, start or keyring access. The setup does not
    /// depend on it, but a choice that cannot take effect at once would only
    /// confuse.
    fn refresh_picker_sensitivity(&self) {
        let state = self.state.borrow();
        let sensitive = self.setup.borrow().settled() && state.phase == Phase::Idle && !state.busy;
        self.ui.dictation.set_pickers_sensitive(sensitive);
        for page in self.plugin_pages.borrow().iter() {
            page.set_use_sensitive(sensitive);
        }
        for group in self.api_keys.borrow().iter() {
            group.set_sensitive(sensitive);
        }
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
            (None, None) => PARAKEET_NAME.to_owned(),
        };
        let subtitle = match &model {
            ModelState::Searching => tr("Starting…"),
            ModelState::Unavailable(error) | ModelState::Failed(error) => error.clone(),
            ModelState::Lost => tr("The speech model stopped unexpectedly."),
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
        };
        let set_up =
            model == ModelState::NeedsKey && engine.as_ref().is_some_and(|e| server || is_cloud(e));
        self.ui
            .dictation
            .show_model(&title, &subtitle, &model, button, set_up);
        self.ui.dictation.spoken_language.show_engine(
            self.spoken_languages().as_ref(),
            &engine_name(engine.as_ref()),
        );
        self.refresh_plugin_pages();
        self.refresh_picker_sensitivity();
        self.refresh_hero();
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

    fn save_plugin_model(&self, engine: &InstalledPlugin, model: &str) {
        let saved = self.settings.borrow_mut().set_plugin_value(
            &engine.manifest.id,
            model_setting(engine),
            json!(model),
        );
        if let Err(error) = saved {
            self.toast(&tr_with(
                "The setting could not be saved: {error}",
                &[("error", &error.to_string())],
            ));
        }
    }

    fn set_phase(&self, phase: Phase) {
        self.state.borrow_mut().phase = phase;
        self.refresh_picker_sensitivity();
        self.refresh_hero();
    }

    /// Picks the one thing the status card says: an activity first, then the
    /// first setup step that is still open, then the invitation to dictate.
    /// Below it, Home lists the setup steps that are still open.
    fn refresh_hero(&self) {
        let approved = self.typing_approved();
        let state = self.state.borrow();
        let setup = self.setup.borrow();
        let trigger = state
            .shortcut
            .as_ref()
            .map(|s| shortcuts::readable_trigger(&s.trigger_description));
        let key = trigger.as_deref().map(key_label);
        let no_hotkey = key.is_none_or(str::is_empty);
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
        } else if state.starting {
            Hero::new(None, "", tr("Starting…"), String::new())
        } else if !approved {
            Hero::new(
                Some("edit-paste-symbolic"),
                "dim-label",
                tr("Needs Access"),
                tr("Access is still needed before text can be pasted into other apps."),
            )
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
                ModelState::Ready => {
                    // One text, so that a translation can put the key anywhere.
                    let invitation = tr("Press {key} in any app to begin.");
                    let (before, after) = invitation
                        .split_once("{key}")
                        .unwrap_or((invitation.as_str(), ""));
                    Hero {
                        key: key.unwrap_or_default().to_owned(),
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
        let open = !state.starting;
        self.ui
            .home
            .show_steps(open && !approved, open && no_hotkey);
        drop((state, setup));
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
        let hotkey = state
            .shortcut
            .as_ref()
            .map(|s| key_label(&shortcuts::readable_trigger(&s.trigger_description)).to_owned())
            .unwrap_or_default();
        let engines = setup
            .engines()
            .iter()
            .enumerate()
            .map(|(index, engine)| Choice {
                id: engine.manifest.id.clone(),
                label: engine.manifest.name.clone(),
                selected: setup.engine_index() == Some(index),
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
        MenuState {
            status: Status::new(state.portal_error.is_some(), activity, setup.state()),
            hotkey,
            activity,
            can_start: idle && state.portal_error.is_none() && setup.can_dictate(),
            engines,
            models,
            choices_enabled: idle && setup.settled(),
            language: self.language_selection(),
            languages: languages::choices(&self.spoken_languages().unwrap_or_default()),
            has_last_transcription: state.last_transcription.is_some(),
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

    /// Opens the window, on `page` if given. `token` comes with the click in
    /// a menu or on the tray icon and lets the window take the focus, which
    /// Wayland refuses an app in the background otherwise.
    fn present(&self, page: Option<&str>, token: Option<String>) {
        if let Some(page) = page {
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
    bridge.watch_extension(glib::clone!(
        #[weak]
        app,
        move |shown| app.show_tray(!shown)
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
        Action::CopyLastTranscription => copy_last_transcription(app),
        Action::Settings => app.present(Some(window::HOME), token),
        Action::About => {
            app.present(None, token);
            if let Some(application) = app.ui.window.window.application() {
                application.activate_action("about", None);
            }
        }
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
    app.refresh_status_menu();
}

/// Starts a dictation from the menu, or stops the one that records. The
/// hotkey's next press ends a recording that the menu started.
fn toggle_dictation(app: &Rc<App>) {
    let phase = app.state.borrow().phase;
    match phase {
        Phase::Idle => {
            start_recording(app);
            let mut state = app.state.borrow_mut();
            if state.phase == Phase::Recording {
                state.interpreter.started_elsewhere();
            }
        }
        Phase::Recording => {
            app.state.borrow_mut().interpreter.reset();
            stop_recording(Rc::clone(app));
        }
        Phase::Transcribing => {}
    }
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
        app.dictation_failed(&tr("No connection to the desktop portals."));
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
                app.dictation_failed(&error.to_string());
            }
        }
    ));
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
        }
    }
}

/// Adds a page for each installed plugin once the plugins are found. A cloud
/// engine's page holds its API key, the OpenAI-compatible engine's page its
/// server profiles.
fn show_plugin_pages(app: &Rc<App>) {
    if !app.plugin_pages.borrow().is_empty() {
        return;
    }
    let plugins = app.state.borrow().plugins.clone();
    let engines: Vec<String> = app
        .setup
        .borrow()
        .engines()
        .iter()
        .map(|e| e.manifest.id.clone())
        .collect();
    for plugin in plugins {
        let id = plugin.manifest.id.clone();
        let settings = if is_server_engine(&plugin) {
            Some(show_server_profiles(app, &plugin))
        } else if is_cloud(&plugin) {
            Some(show_api_key_group(app, &plugin))
        } else {
            None
        };
        let page = PluginPage::new(
            &plugin,
            engines.contains(&id),
            &tr(plugin_summary(&plugin)),
            settings.as_ref(),
        );
        // The same request as the engine picker's.
        page.connect_use(glib::clone!(
            #[weak]
            app,
            #[strong]
            id,
            move || app.request(Request::ChooseEngine(id.clone()))
        ));
        app.ui.window.add_plugin_page(
            &id,
            &plugin.manifest.name,
            plugin::icon(&plugin),
            page.page.upcast_ref(),
        );
        app.plugin_pages.borrow_mut().push(page);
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
    let group = ApiKeyGroup::new(&id, &plugin.manifest.name);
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
                    app.toast(&tr_with(
                        "The keyring could not be read: {error}",
                        &[("error", &error.to_string())],
                    ));
                }
            }
        }
    ));
}

fn shortcut_flag() -> Option<std::path::PathBuf> {
    tw_platform::state_dir()
        .ok()
        .map(|d| d.join("shortcut-bound"))
}

async fn initialize(app: Rc<App>) {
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
    app.refresh_typing_row();
    if shortcut_flag().is_some_and(|f| f.exists()) {
        bind_shortcut(Rc::clone(&app)).await;
    }
    app.state.borrow_mut().starting = false;
    app.refresh_hero();
    app.request(Request::Start);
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

async fn bind_shortcut(app: Rc<App>) {
    let Some(connection) = app.state.borrow().connection.clone() else {
        return;
    };
    for shortcut in app.shortcut_rows() {
        shortcut.button.set_sensitive(false);
    }
    match shortcuts::bind(&connection, &tr(SHORTCUT_DESCRIPTION)).await {
        Ok((bound, mut events)) => {
            if let Some(flag) = shortcut_flag() {
                let _ = std::fs::write(flag, "");
            }
            app.state.borrow_mut().shortcut = Some(bound);
            app.refresh_shortcut_row(None);
            glib::spawn_future_local(glib::clone!(
                #[strong]
                app,
                async move {
                    while let Some(event) = events.next().await {
                        let command = app
                            .state
                            .borrow_mut()
                            .interpreter
                            .on_event(event, Instant::now());
                        match command {
                            Some(Command::Start) => start_recording(&app),
                            Some(Command::Stop) => stop_recording(Rc::clone(&app)),
                            None => {}
                        }
                    }
                }
            ));
        }
        Err(error) => app.refresh_shortcut_row(Some(&error.to_string())),
    }
    for shortcut in app.shortcut_rows() {
        shortcut.button.set_sensitive(true);
    }
}

async fn approve_typing(app: Rc<App>) {
    let Some(inserter) = app.state.borrow().inserter.clone() else {
        return;
    };
    for access in app.access_rows() {
        access.button.set_sensitive(false);
    }
    if let Err(error) = inserter.approve().await {
        app.toast(&error.to_string());
    }
    for access in app.access_rows() {
        access.button.set_sensitive(true);
    }
    app.refresh_typing_row();
}

type PluginStart = Result<(PluginProcess, Vec<ModelInfo>), String>;

fn missing_plugin() -> String {
    if std::env::var_os("FLATPAK_ID").is_some() {
        tr_with(
            "The Parakeet add-on is not installed. Install {add_on}.",
            &[("add_on", "com.typewhisper.TypeWhisper.Plugin.Parakeet")],
        )
    } else {
        tr("The Parakeet plugin is not installed.")
    }
}

/// Carries out the engine setup. Applies each request and step outcome to the
/// state machine in the order they come, and does what it asks for. Only
/// steps touch a plugin during setup, and the machine starts the next one only
/// once the last one's outcome is in.
async fn drive_setup(app: Rc<App>, inputs: async_channel::Receiver<Input<Plugin>>) {
    while let Ok(input) = inputs.recv().await {
        let effects = app.setup.borrow_mut().handle(input);
        let mut pickers = false;
        for effect in effects {
            match effect {
                Effect::Run(generation, step) => {
                    glib::spawn_future_local(run_step(Rc::clone(&app), generation, step));
                }
                Effect::Stop(plugin) => {
                    // Stopping waits for the process to exit, so it happens
                    // off the main thread.
                    drop(gio::spawn_blocking(move || drop(plugin)));
                }
                Effect::EnginesFound => show_plugin_pages(&app),
                Effect::Pickers => pickers = true,
                Effect::EngineStarting(engine) => app.expect_api_key(&engine),
                Effect::SaveEngine(id) => save_choice(&app, settings::SELECTED_ENGINE, &id),
                Effect::SaveModel {
                    model,
                    plugin_engine,
                } => {
                    save_choice(&app, settings::SELECTED_MODEL, &model);
                    if let Some(engine) = plugin_engine {
                        app.save_plugin_model(&engine, &model);
                    }
                }
                Effect::KeySaved { engine, key } => {
                    app.show_api_key(&engine, key.as_deref());
                    app.toast(&if key.is_some() {
                        tr("API key saved.")
                    } else {
                        tr("API key removed.")
                    });
                }
                Effect::KeyFailed(error) => app.toast(&error),
            }
        }
        if pickers {
            app.refresh_pickers();
        }
        app.refresh_model();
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
        } => Outcome::Downloaded(download_model(&app, generation, &engine, plugin, model).await),
        Step::SaveKey { engine, key } => {
            Outcome::KeySaved(store_api_key(&app, &engine, key.as_deref()).await)
        }
    };
    app.send(Input::Done(generation, outcome));
}

/// Finds the transcription plugins, or why there are none. Keeps every
/// plugin for the sidebar.
async fn find_engines(app: &App) -> Result<Found, String> {
    let plugins = gio::spawn_blocking(|| -> Result<Vec<InstalledPlugin>, String> {
        let data = tw_platform::data_dir().map_err(|e| e.to_string())?;
        Ok(discover(&plugin_dirs(&data.join("plugins"))))
    })
    .await
    .unwrap_or_else(|_| Err(tr("The plugin host crashed.")))?;
    // By name, as the macOS app lists them.
    let mut listed = plugins.clone();
    listed.sort_by_cached_key(|p| p.manifest.name.to_lowercase());
    app.state.borrow_mut().plugins = listed;
    let engines = engines(plugins);
    if engines.is_empty() {
        return Err(missing_plugin());
    }
    let saved = app.settings.borrow().string(settings::SELECTED_ENGINE);
    Ok(Found { engines, saved })
}

/// Starts the engine's plugin, which lists its models.
async fn start_plugin(app: &App, engine: InstalledPlugin) -> Result<Started<Plugin>, String> {
    let starting = engine.clone();
    let started: PluginStart = gio::spawn_blocking(move || {
        let data = tw_platform::data_dir().map_err(|e| e.to_string())?;
        let plugin_data = data.join("plugin-data").join(&starting.manifest.id);
        let (process, info) =
            PluginProcess::start(&starting, &plugin_data, env!("CARGO_PKG_VERSION"))
                .map_err(|e| e.to_string())?;
        let models = models(&info, process.spoken_languages()).unwrap_or_default();
        Ok((process, models))
    })
    .await
    .unwrap_or_else(|_| Err(tr("The plugin host crashed.")));
    let (process, models) = started?;
    let takes_settings = process.takes_settings();
    // A cloud engine keeps its model as its macOS plugin does.
    let saved_model = takes_settings
        .then(|| app.plugin_model(&engine))
        .flatten()
        .or_else(|| app.settings.borrow().string(settings::SELECTED_MODEL));
    Ok(Started {
        plugin: Arc::new(Mutex::new(process)),
        models,
        takes_settings,
        saved_model,
    })
}

/// Saves a setting the user chose; a failure shows as a toast.
fn save_choice(app: &App, key: &str, value: &str) {
    let saved = app.settings.borrow_mut().set_string(key, value);
    if let Err(error) = saved {
        app.toast(&tr_with(
            "The setting could not be saved: {error}",
            &[("error", &error.to_string())],
        ));
    }
}

/// Asks for the engine at `index` of the picker. The setup stops the running
/// plugin and starts the new one.
fn choose_engine(app: &App, index: u32) {
    if app.filling_pickers.get() {
        return;
    }
    let engine = app.setup.borrow().engines().get(index as usize).cloned();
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
    Ok(Configured {
        configured: answer["configured"].as_bool().unwrap_or(true),
        models,
        saved_model: app.plugin_model(engine),
    })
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
            json!({"modelId": model.id, "threads": 4}),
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

fn start_recording(app: &Rc<App>) {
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
        state.interpreter.reset();
        drop(state);
        if busy {
            // The indicator already shows the running dictation. Error feedback
            // would replace it and hide it before the text is inserted.
            app.toast(&text);
        } else {
            app.dictation_failed(&text);
        }
        return;
    }
    match Recorder::start() {
        Ok(recorder) => {
            let meter = recorder.level_meter();
            // The engine and model that transcribe it stay until it ends, as
            // no setup step starts meanwhile.
            state.recorder = Some((recorder, app.source(), app.transcription_options()));
            drop(state);
            // No setup step starts until the dictation has ended.
            app.setup.borrow_mut().begin_dictation();
            app.set_phase(Phase::Recording);
            app.indicator("recording", &tr("Recording"));
            report_levels(app, meter);
        }
        Err(error) => {
            state.interpreter.reset();
            drop(state);
            app.dictation_failed(&error);
        }
    }
}

/// Passes the input level to the indicator while the recording runs.
fn report_levels(app: &Rc<App>, meter: LevelMeter) {
    let app = Rc::downgrade(app);
    glib::timeout_add_local(LEVEL_INTERVAL, move || {
        let Some(app) = app.upgrade() else {
            return glib::ControlFlow::Break;
        };
        if app.state.borrow().phase != Phase::Recording {
            return glib::ControlFlow::Break;
        }
        app.level(meter.level());
        glib::ControlFlow::Continue
    });
}

fn stop_recording(app: Rc<App>) {
    let (recorder, source, options, inserter) = {
        let mut state = app.state.borrow_mut();
        let Some((recorder, source, options)) = state.recorder.take() else {
            return;
        };
        state.busy = true;
        (recorder, source, options, state.inserter.clone())
    };
    let plugin = app.setup.borrow().plugin().cloned();
    app.set_phase(Phase::Transcribing);
    app.indicator("processing", &tr("Transcribing…"));
    glib::spawn_future_local(async move {
        let transcribed = gio::spawn_blocking(move || -> Result<String, CallError> {
            let samples = recorder.stop().map_err(CallError::Failed)?;
            if samples.len() < MIN_SAMPLES {
                return Ok(String::new());
            }
            let plugin =
                plugin.ok_or_else(|| CallError::Failed(tr("The speech model is not loaded.")))?;
            let mut process = plugin.lock().map_err(|_| CallError::Lost)?;
            let result = process
                .transcribe_with(&samples, &options)
                .map_err(|e| CallError::from_plugin(e, &source))?;
            Ok(result["text"].as_str().unwrap_or_default().to_owned())
        })
        .await
        .unwrap_or(Err(CallError::Lost));
        let ending = match &transcribed {
            Err(CallError::NeedsKey) => Ending::NeedsKey,
            Err(CallError::Lost) => Ending::Lost,
            _ => Ending::Done,
        };

        // What the indicator ends on: `Ok` for inserted text, `Err` with the reason otherwise.
        let outcome = match transcribed {
            Ok(text) if text.is_empty() => Err(tr("No speech detected")),
            Ok(text) => {
                app.ui.home.show_last(&text);
                app.state.borrow_mut().last_transcription = Some(text.clone());
                app.refresh_status_menu();
                match inserter {
                    Some(inserter) => {
                        let (preserve, app_formatting, standalone_value_period) = {
                            let stored = app.settings.borrow();
                            (
                                stored.bool(settings::PRESERVE_CLIPBOARD, false),
                                stored.bool(settings::APP_FORMATTING, true),
                                stored.bool(settings::STRIP_STANDALONE_VALUE_PERIOD, true),
                            )
                        };
                        // While TypeWhisper's own window is active, the paste goes there.
                        let own_window = app.ui.window.window.is_active();
                        let field = app.state.borrow().focused_field.clone();
                        let focus = match field {
                            Some(field) if !own_window => field.focus(app_formatting).await,
                            _ => Focus::Unknown,
                        };
                        let terminal = match &focus {
                            Focus::Terminal => true,
                            Focus::Field(_) => false,
                            // The app shows nothing over AT-SPI: ask the desktop.
                            Focus::Unknown => !own_window && app.focused_app_is_terminal(),
                        };
                        let context = match focus {
                            Focus::Field(context) => context,
                            Focus::Terminal | Focus::Unknown => None,
                        };
                        let formatted = formatting::text_for_insertion(
                            &text,
                            context.as_ref(),
                            app_formatting,
                            standalone_value_period,
                        );
                        let keys = if terminal {
                            PasteKeys::ControlShiftV
                        } else {
                            PasteKeys::ControlV
                        };
                        let inserted = inserter.insert(&formatted, preserve, keys).await;
                        app.refresh_typing_row();
                        match inserted {
                            Ok(()) => {
                                app.ui.home.show_last_target(&app.focused_target());
                                Ok(())
                            }
                            Err(error) => Err(error.to_string()),
                        }
                    }
                    None => Err(tr("No connection to the desktop portals.")),
                }
            }
            Err(CallError::Failed(error)) => Err(error),
            Err(CallError::NeedsKey) => Err(tr("An API key is required for transcription.")),
            // The setup starts a new process, which loads the model again.
            Err(CallError::Lost) => Err(tr("The speech model stopped. Starting it again…")),
        };
        app.state.borrow_mut().busy = false;
        app.set_phase(Phase::Idle);
        // Whichever way the dictation ended, what was asked of the setup
        // meanwhile follows now.
        app.request(Request::DictationEnded(ending));
        match outcome {
            Ok(()) => app.indicator_feedback("inserting", &tr("Inserted"), INSERTED_FEEDBACK),
            Err(error) => app.dictation_failed(&error),
        }
    });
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

    fn plugin(id: &str, name: &str, category: &str) -> InstalledPlugin {
        let manifest = json!({
            "id": id, "name": name, "version": "0.1.0", "protocolVersion": 1,
            "minHostVersion": "0.1.0", "executable": "bin/plugin", "categories": [category],
            "locality": "local", "architectures": ["x64", "arm64"]
        });
        InstalledPlugin {
            manifest: serde_json::from_value(manifest).unwrap(),
            dir: id.into(),
            is_system: false,
        }
    }

    #[test]
    fn lists_parakeet_first_and_only_transcription_engines() {
        let found = engines(vec![
            plugin("com.typewhisper.whisper-cpp", "Whisper", "transcription"),
            plugin("com.example.formatter", "Formatter", "llm"),
            plugin(PARAKEET, "NVIDIA Parakeet", "transcription"),
            plugin("com.example.another", "Another", "transcription"),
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
