mod app;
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
mod review;
mod server_profiles;
mod shell_bridge;
mod silence;
mod status_menu;
mod terminals;
mod tray;
mod waveform;
mod window;

use adw::prelude::*;

pub const APP_ID: &str = "com.typewhisper.TypeWhisper";

fn main() -> gtk::glib::ExitCode {
    tw_platform::i18n::init();
    let application = adw::Application::builder().application_id(APP_ID).build();
    application.connect_startup(app::startup);
    application.connect_activate(app::activate);
    application.run()
}
