//! A page for each installed plugin, as on macOS: where it runs and its
//! version, the button that makes a transcription plugin the engine, where
//! the plugin comes from, its own settings, details, and the switch that turns
//! it on or off.

use std::cell::Cell;
use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;
use tw_platform::i18n::{tr, tr_with};
use tw_plugin_host::{ARCHITECTURE, Incompatible, InstalledPlugin, Origin};

use super::{button, granted, row};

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

/// Where the plugin comes from, which tells who updates and removes it.
fn origin(origin: Origin) -> String {
    match origin {
        Origin::Development => tr("Development folder"),
        Origin::Catalog => tr("From the TypeWhisper catalog"),
        Origin::AddOn => tr("Flatpak add-on"),
        Origin::Package => tr("System package"),
    }
}

/// A processor in the manifests' names, as people know it, the way the
/// plugin catalog names it.
fn architecture_name(architecture: &str) -> &str {
    match architecture {
        "x64" => "x86-64",
        "arm64" => "ARM",
        other => other,
    }
}

/// Why the plugin does not run here: a title and the line below it.
fn incompatibility(reason: &Incompatible) -> (String, String) {
    let update = || tr("It does not run until you update TypeWhisper.");
    match reason {
        Incompatible::HostVersion(version) => (
            tr_with(
                "This plugin requires TypeWhisper {version} or later.",
                &[("version", version)],
            ),
            update(),
        ),
        Incompatible::Protocol(_) => (
            tr("This plugin requires a newer version of TypeWhisper."),
            update(),
        ),
        Incompatible::Architecture(_) => (
            tr_with(
                "This plugin is not built for {architecture}.",
                &[("architecture", architecture_name(ARCHITECTURE))],
            ),
            tr("It does not run on this computer."),
        ),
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
    /// The plugin's own group, such as its API key. It shows only while the
    /// plugin can run, as macOS hides the settings of a disabled plugin.
    settings: Option<adw::PreferencesGroup>,
    /// Why the plugin does not run.
    notices: adw::PreferencesGroup,
    disabled_row: adw::ActionRow,
    enabled: adw::SwitchRow,
    /// Set while the app sets the switch, so that only the user's changes
    /// count.
    showing: Rc<Cell<bool>>,
    compatible: bool,
    /// "Use as Engine" and the switch work, see [`Self::set_use_sensitive`].
    engine_controls: Cell<bool>,
}

impl PluginPage {
    /// `engine` is true for a transcription plugin that can run here.
    /// `summary` says what using it means; `settings` is the plugin's own
    /// group, such as its API key.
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
        // Under the head, where the plugin comes from; the tooltip names its
        // folder.
        let source = gtk::Box::builder()
            .spacing(6)
            .css_classes(["dim-label"])
            .tooltip_text(plugin.dir.display().to_string())
            .build();
        source.append(&gtk::Image::from_icon_name("package-x-generic-symbolic"));
        source.append(
            &gtk::Label::builder()
                .label(origin(plugin.origin))
                .xalign(0.0)
                .wrap(true)
                .build(),
        );
        let head_box = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(12)
            .build();
        head_box.append(&head);
        head_box.append(&source);
        let head_group = adw::PreferencesGroup::new();
        head_group.add(&head_box);

        let notices = adw::PreferencesGroup::new();
        if let Some(reason) = &plugin.incompatible {
            let (title, subtitle) = incompatibility(reason);
            notices.add(&row(&title, &subtitle, "dialog-warning-symbolic"));
        }
        let disabled_row = row(
            &tr("This plugin is disabled."),
            &if engine {
                tr("It does not run and is not offered as an engine.")
            } else {
                tr("It does not run.")
            },
            "system-shutdown-symbolic",
        );
        notices.add(&disabled_row);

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

        let enabled = adw::SwitchRow::builder()
            .title(tr("Enabled"))
            .active(true)
            .build();
        let plugin_group = adw::PreferencesGroup::builder().title(tr("Plugin")).build();
        plugin_group.add(&enabled);

        let page = adw::PreferencesPage::new();
        page.add(&head_group);
        page.add(&notices);
        if let Some(settings) = settings {
            page.add(settings);
        }
        page.add(&details);
        page.add(&plugin_group);
        let this = Self {
            id: manifest.id.clone(),
            page,
            use_button,
            active,
            model_row,
            settings: settings.cloned(),
            notices,
            disabled_row,
            enabled,
            showing: Rc::default(),
            compatible: plugin.is_compatible(),
            engine_controls: Cell::new(true),
        };
        this.show_enabled(true);
        this
    }

    /// `choose` runs when "Use as Engine" is pressed.
    pub fn connect_use(&self, choose: impl Fn() + 'static) {
        if let Some(use_button) = &self.use_button {
            use_button.connect_clicked(move |_| choose());
        }
    }

    /// `changed` runs when the user turns the switch on or off. It runs once
    /// the switch has finished its change, so that it may set the switch
    /// back: set back during the change, the switch kept reporting the
    /// user's position to screen readers.
    pub fn connect_enabled(&self, changed: impl Fn(bool) + 'static) {
        let showing = Rc::clone(&self.showing);
        let changed = Rc::new(changed);
        self.enabled.connect_active_notify(move |row| {
            if !showing.get() {
                let changed = Rc::clone(&changed);
                let enabled = row.is_active();
                glib::idle_add_local_once(move || changed(enabled));
            }
        });
    }

    /// Shows whether the plugin is on. A plugin that is off, or cannot run
    /// here, says so and hides its settings.
    pub fn show_enabled(&self, enabled: bool) {
        self.showing.set(true);
        self.enabled.set_active(enabled);
        self.showing.set(false);
        self.disabled_row.set_visible(!enabled);
        self.notices.set_visible(!enabled || !self.compatible);
        if let Some(settings) = &self.settings {
            settings.set_visible(enabled && self.compatible);
        }
        self.refresh_engine_controls();
    }

    /// Why the plugin does not run, for its entry in the sidebar, or `None`
    /// while it runs.
    pub fn sidebar_note(&self) -> Option<String> {
        if !self.compatible {
            Some(tr("Not compatible"))
        } else if !self.enabled.is_active() {
            Some(tr("Disabled"))
        } else {
            None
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

    /// "Use as Engine" and an engine's switch work while the engine picker
    /// does: switching off the engine in use changes the engine. A plugin
    /// that is off cannot become the engine.
    pub fn set_use_sensitive(&self, sensitive: bool) {
        self.engine_controls.set(sensitive);
        self.refresh_engine_controls();
    }

    fn refresh_engine_controls(&self) {
        let sensitive = self.engine_controls.get();
        if let Some(use_button) = &self.use_button {
            use_button.set_sensitive(sensitive && self.enabled.is_active());
            self.enabled.set_sensitive(sensitive);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_processors_as_the_catalog_does() {
        assert_eq!(architecture_name("x64"), "x86-64");
        assert_eq!(architecture_name("arm64"), "ARM");
        assert_eq!(architecture_name("riscv64"), "riscv64");
    }
}
