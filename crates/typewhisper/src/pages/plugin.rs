//! A page for each installed plugin, as on macOS: where it runs and its
//! version, the button that makes a transcription plugin the engine, the
//! plugin's own settings, and details.

use adw::prelude::*;
use tw_platform::i18n::{tr, tr_with};
use tw_plugin_host::InstalledPlugin;

use super::{button, granted};

/// The icon in the sidebar and in the page's head: where the plugin runs.
pub fn icon(plugin: &InstalledPlugin) -> &'static str {
    match plugin.manifest.locality.as_str() {
        "cloud" => "weather-overcast-symbolic",
        "configurable" => "network-server-symbolic",
        _ => "computer-symbolic",
    }
}

/// Where the plugin runs, in the words of the macOS app's badges.
fn locality(plugin: &InstalledPlugin) -> String {
    match plugin.manifest.locality.as_str() {
        "cloud" => tr("Cloud"),
        // A server of the user's choice, on this computer or elsewhere.
        "configurable" => tr("Local or Cloud"),
        _ => tr("Local"),
    }
}

pub struct PluginPage {
    pub id: String,
    pub page: adw::PreferencesPage,
    /// Only for a transcription plugin.
    use_button: Option<gtk::Button>,
    active: gtk::Box,
    /// The model the engine runs, while this plugin is the engine.
    model_row: adw::ActionRow,
}

impl PluginPage {
    /// `engine` is true for a transcription plugin. `summary` says what using
    /// it means; `settings` is the plugin's own group, such as its API key.
    pub fn new(
        plugin: &InstalledPlugin,
        engine: bool,
        summary: &str,
        settings: Option<&adw::PreferencesGroup>,
    ) -> Self {
        let manifest = &plugin.manifest;
        let image = gtk::Image::builder()
            .icon_name(icon(plugin))
            .pixel_size(32)
            .valign(gtk::Align::Center)
            .build();
        let name = gtk::Label::builder()
            .label(&manifest.name)
            .css_classes(["title-2"])
            .xalign(0.0)
            .wrap(true)
            .build();
        let version = tr_with("Version {version}", &[("version", &manifest.version)]);
        let meta = gtk::Label::builder()
            .label(format!("{} · {version}", locality(plugin)))
            .css_classes(["dim-label"])
            .xalign(0.0)
            .wrap(true)
            .build();
        let text = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(4)
            .hexpand(true)
            .valign(gtk::Align::Center)
            .build();
        text.append(&name);
        text.append(&meta);
        let head = gtk::Box::builder().spacing(12).build();
        head.append(&image);
        head.append(&text);
        let use_button = engine.then(|| {
            let use_button = button(&tr("Use as Engine"));
            head.append(&use_button);
            use_button
        });
        let active = granted(&tr("Active Engine"));
        head.append(&active);
        let head_group = adw::PreferencesGroup::new();
        head_group.add(&head);

        let summary = adw::ActionRow::builder()
            .title(summary)
            .title_lines(0)
            .use_markup(false)
            .build();
        let model_row = adw::ActionRow::builder()
            .title(tr("Model"))
            .use_markup(false)
            .css_classes(["property"])
            .visible(false)
            .build();
        let details = adw::PreferencesGroup::builder()
            .title(tr("Details"))
            .build();
        details.add(&summary);
        details.add(&model_row);

        let page = adw::PreferencesPage::new();
        page.add(&head_group);
        if let Some(settings) = settings {
            page.add(settings);
        }
        page.add(&details);
        Self {
            id: manifest.id.clone(),
            page,
            use_button,
            active,
            model_row,
        }
    }

    /// `choose` runs when "Use as Engine" is pressed.
    pub fn connect_use(&self, choose: impl Fn() + 'static) {
        if let Some(use_button) = &self.use_button {
            use_button.connect_clicked(move |_| choose());
        }
    }

    /// Shows whether the plugin is the engine in use, and the model it runs.
    pub fn show_engine(&self, active: bool, model: Option<&str>) {
        if let Some(use_button) = &self.use_button {
            use_button.set_visible(!active);
        }
        self.active.set_visible(active);
        let model = model.filter(|_| active);
        self.model_row.set_subtitle(model.unwrap_or_default());
        self.model_row.set_visible(model.is_some());
    }

    /// The button works while the engine picker does.
    pub fn set_use_sensitive(&self, sensitive: bool) {
        if let Some(use_button) = &self.use_button {
            use_button.set_sensitive(sensitive);
        }
    }
}
