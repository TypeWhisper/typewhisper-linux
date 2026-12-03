mod api;
mod app;
mod catalog;
mod cli;
mod cloud;
mod dbusmenu;
mod engine_setup;
mod formatting;
mod hotkeys;
mod kglobalaccel;
mod kwin_script;
mod languages;
mod login1;
mod microphone_priority;
mod output;
mod overlay;
mod pages;
mod paste_key;
mod recovery;
mod restart;
mod review;
mod sandbox;
mod server_profiles;
mod shell_bridge;
mod silence;
mod sounds;
mod status_menu;
mod terminals;
mod tray;
mod waveform;
mod window;

use adw::prelude::*;

pub const APP_ID: &str = "com.typewhisper.TypeWhisper";

fn main() -> gtk::glib::ExitCode {
    // A command runs the command line tool, without the app. A name that is
    // not UTF-8 is not found rather than a panic.
    let args: Vec<String> = std::env::args_os()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    if cli::wanted(&args) {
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
    let application = adw::Application::builder().application_id(APP_ID).build();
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
    application.connect_handle_local_options(app::handle_local_options);
    application.connect_startup(move |application| {
        app::startup(application, restart_page.as_deref());
    });
    application.connect_activate(app::activate);
    let code = application.run();
    restart::run_if_requested(code)
}
