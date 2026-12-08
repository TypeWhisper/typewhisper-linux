mod announce;
mod api;
mod app;
mod backup;
mod backup_dialog;
mod catalog;
mod cli;
mod cloud;
mod dbusmenu;
mod diagnostics;
mod dictionary;
mod engine_setup;
mod engine_threads;
mod error_log_window;
mod file_queue;
mod formatting;
mod history;
mod history_diff;
mod history_list;
mod history_window;
mod hotkeys;
mod indicator;
mod key_guard;
mod kglobalaccel;
mod kwin_capture;
mod kwin_script;
mod languages;
mod launch;
mod live_window;
mod login1;
mod managed;
mod microphone_priority;
mod output;
mod output_order;
mod overlay;
mod pages;
mod paste_key;
mod plugin_settings;
mod postprocessing;
mod recorder;
mod recovery;
mod restart;
mod review;
mod sandbox;
mod server_profiles;
mod setup_wizard;
mod shell_bridge;
mod signals;
mod silence;
mod snippets;
mod sounds;
mod statistics;
mod status_menu;
mod terminals;
mod transcript_export;
mod tray;
mod user_data;
mod watch_folder;
mod waveform;
mod window;

use adw::prelude::*;

pub const APP_ID: &str = "com.typewhisper.TypeWhisper";

fn main() -> gtk::glib::ExitCode {
    // A command runs the command line tool, without the app. The words are
    // routed as they are, since a file's name need not be UTF-8; the tool
    // takes them lossily, so a name that is not UTF-8 is not found rather
    // than a panic.
    let args: Vec<std::ffi::OsString> = std::env::args_os().collect();
    // The app's guard, which gives Esc and Enter back once the app is gone.
    if key_guard::wanted(&args) {
        std::process::exit(key_guard::run());
    }
    if cli::wanted(&args) {
        let args: Vec<String> = args
            .iter()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        std::process::exit(cli::run(&args));
    }
    let settings = tw_platform::settings::Settings::load();
    let language = settings.string(tw_platform::settings::PREFERRED_APP_LANGUAGE);
    // The app sets the locale itself, so that a chosen language also shows
    // where the system's locale has no translations.
    gtk::disable_setlocale();
    // SAFETY: nothing has started a thread yet; GLib's first bus connection
    // below does.
    let restart_page = unsafe {
        tw_platform::i18n::use_app_language(language.as_deref());
        restart::take_page()
    };
    if restart_page.is_some() {
        restart::wait_for_previous(APP_ID);
        restart::collect_previous_children();
    }
    tw_platform::i18n::init();
    // Files given to the app, as Open With in the file manager passes them,
    // go to File Transcription.
    let application = adw::Application::builder()
        .application_id(APP_ID)
        .flags(gtk::gio::ApplicationFlags::HANDLES_OPEN)
        .build();
    // GLib 2.80 and later answer --version with it.
    if application.find_property("version").is_some() {
        application.set_property("version", env!("CARGO_PKG_VERSION"));
    }
    application.add_main_option(
        tw_platform::autostart::BACKGROUND_OPTION.trim_start_matches('-'),
        gtk::glib::Char::from(0),
        gtk::glib::OptionFlags::NONE,
        gtk::glib::OptionArg::None,
        &tw_platform::i18n::tr("Start without opening the window, as at login"),
        None,
    );
    launch::add_options(&application);
    application.connect_handle_local_options(app::handle_local_options);
    application.connect_open(app::open);
    application.connect_startup(move |application| {
        app::startup(application, restart_page.as_deref());
    });
    application.connect_activate(app::activate);
    let code = application.run();
    restart::run_if_requested(code)
}
