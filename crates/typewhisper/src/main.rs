mod app;
mod cloud;
mod engine_setup;
mod formatting;
mod kwin_script;
mod overlay;
mod pages;
mod server_profiles;
mod shell_bridge;
mod terminals;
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
