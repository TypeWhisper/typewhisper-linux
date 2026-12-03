//! A page for each installed plugin, as on macOS: where it runs and its
//! version, the button that makes a transcription plugin the engine, where
//! the plugin comes from, its own settings, details, the switch that turns
//! it on or off, its update and how to uninstall it.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;
use tw_platform::i18n::{tr, tr_with};
use tw_plugin_host::{ARCHITECTURE, Incompatible, InstalledPlugin, Origin};

use super::job::JobControl;
use super::{button, granted, row};
use crate::catalog::job::JobState;
use crate::sandbox::{self, SoftwareCenter};

/// How the page removes a plugin's system package.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackageRemoval {
    /// The catalog does not name the plugin's package, or this system has
    /// no command for it.
    Unknown,
    /// PackageKit removes it.
    PackageKit,
    /// The package manager's command removes it.
    Command,
}

/// How the catalog's newer version reaches the plugin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateOffer {
    /// The app downloads it, for a plugin from the catalog.
    Download,
    /// With the Flatpak add-ons, through GNOME Software or Discover.
    Software,
    /// With the system's updates, for a package.
    System,
    /// A copy in the user's plugin folder, where this build takes the
    /// add-on: installing it brings the newer version.
    AddOn,
    /// A copy in the user's plugin folder on a native install: installing
    /// the package brings the newer version.
    Command,
}

/// A newer version in the catalog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Update {
    /// As people read it, such as `0.2`.
    pub version: String,
    pub offer: UpdateOffer,
}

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
    /// The plugin's own groups, such as its API key and the options its
    /// manifest lists. They show only while the plugin can run, as macOS hides
    /// the settings of a disabled plugin.
    settings: Vec<adw::PreferencesGroup>,
    /// Why the plugin does not run.
    notices: adw::PreferencesGroup,
    disabled_row: adw::ActionRow,
    /// Why the managed settings refuse the plugin, it as an engine, or its
    /// language models.
    managed_row: adw::ActionRow,
    /// The managed settings refuse the plugin: it is off, whatever the
    /// switch was set to, and the switch is locked.
    refused: Cell<bool>,
    /// The managed settings refuse it as an engine.
    engine_refused: Cell<bool>,
    /// The managed settings refuse its language models to workflows.
    models_refused: Cell<bool>,
    /// Whether the user has the plugin on.
    user_enabled: Cell<bool>,
    enabled: adw::SwitchRow,
    /// Set while the app sets the switch, so that only the user's changes
    /// count.
    showing: Rc<Cell<bool>>,
    compatible: bool,
    /// "Use as Engine" and the switch work, see [`Self::set_use_sensitive`].
    engine_controls: Cell<bool>,
    /// The plugin as the page shows it; a page of another version or folder
    /// is made anew.
    pub plugin: InstalledPlugin,
    update_row: adw::ActionRow,
    update_job: JobControl,
    /// Opens GNOME Software or Discover, for an add-on's update.
    update_software: gtk::Button,
    /// Shows the command that installs the newer version as a package.
    update_command: gtk::Button,
    uninstall: Option<Uninstall>,
    /// The update the row showed last, for a download that still runs when
    /// the catalog no longer offers it.
    shown_update: RefCell<Option<Update>>,
}

/// The row that uninstalls the plugin, or says how, by where it comes from.
struct Uninstall {
    row: adw::ActionRow,
    /// "Uninstall…" for a plugin from the catalog, "Open in Software" for an
    /// add-on, "Copy Command" for a package whose name the catalog knows.
    button: gtk::Button,
}

/// "Add-ons are removed in GNOME Software."
fn removed_in_software() -> String {
    match sandbox::software_center() {
        SoftwareCenter::GnomeSoftware => tr("Add-ons are removed in GNOME Software."),
        SoftwareCenter::Discover => tr("Add-ons are removed in Discover."),
        SoftwareCenter::Either => tr("Add-ons are removed in GNOME Software or Discover."),
    }
}

impl PluginPage {
    /// `engine` is true for a transcription plugin that can run here.
    /// `summary` says what using it means; `settings` are the plugin's own
    /// groups, such as its API key.
    pub fn new(
        plugin: &InstalledPlugin,
        engine: bool,
        summary: &str,
        settings: &[adw::PreferencesGroup],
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
            .tooltip_text(plugin.dir.display().to_string())
            .build();
        source.add_css_class("dim-label");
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
        let managed_row = row("", "", "changes-prevent-symbolic");
        managed_row.set_visible(false);
        notices.add(&managed_row);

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
        let update_job = JobControl::new(&tr("Update"), &manifest.name);
        let update_software = gtk::Button::builder()
            .label(tr("Open in Software"))
            .valign(gtk::Align::Center)
            .build();
        let update_command = gtk::Button::builder()
            .label(tr("Copy Command"))
            .valign(gtk::Align::Center)
            .build();
        let update_row = adw::ActionRow::builder()
            .use_markup(false)
            .title_lines(0)
            .subtitle_lines(0)
            .visible(false)
            .build();
        update_row.add_suffix(&update_job.widget);
        update_row.add_suffix(&update_software);
        update_row.add_suffix(&update_command);
        plugin_group.add(&update_row);
        let uninstall = Self::uninstall_row(plugin);
        if let Some(uninstall) = &uninstall {
            plugin_group.add(&uninstall.row);
        }

        let page = adw::PreferencesPage::new();
        page.add(&head_group);
        page.add(&notices);
        for group in settings {
            page.add(group);
        }
        page.add(&details);
        page.add(&plugin_group);
        let this = Self {
            id: manifest.id.clone(),
            page,
            use_button,
            active,
            model_row,
            settings: settings.to_vec(),
            notices,
            disabled_row,
            managed_row,
            refused: Cell::new(false),
            engine_refused: Cell::new(false),
            models_refused: Cell::new(false),
            user_enabled: Cell::new(true),
            enabled,
            showing: Rc::default(),
            compatible: plugin.is_compatible(),
            engine_controls: Cell::new(true),
            plugin: plugin.clone(),
            update_row,
            update_job,
            update_software,
            update_command,
            uninstall,
            shown_update: RefCell::default(),
        };
        this.show_enabled(true);
        this
    }

    fn uninstall_row(plugin: &InstalledPlugin) -> Option<Uninstall> {
        let (subtitle, label) = match plugin.origin {
            Origin::Development => return None,
            Origin::Catalog => (
                tr("Removes the plugin from this computer."),
                tr("Uninstall…"),
            ),
            Origin::AddOn => (removed_in_software(), tr("Open in Software")),
            Origin::Package => (
                tr("Remove it with your package manager."),
                tr("Copy Command"),
            ),
        };
        let button = gtk::Button::builder()
            .label(label)
            .valign(gtk::Align::Center)
            .build();
        button.update_property(&[gtk::accessible::Property::Description(
            &plugin.manifest.name,
        )]);
        match plugin.origin {
            Origin::Catalog => button.add_css_class("destructive-action"),
            // Shown once the catalog names the package.
            Origin::Package => button.set_visible(false),
            _ => {}
        }
        let row = adw::ActionRow::builder()
            .title(tr("Uninstall"))
            .subtitle(subtitle)
            .use_markup(false)
            .subtitle_lines(0)
            .build();
        row.add_suffix(&button);
        Some(Uninstall { row, button })
    }

    /// `update` runs for Update and Retry, `cancel` for Cancel.
    pub fn connect_update(&self, update: impl Fn() + 'static, cancel: impl Fn() + 'static) {
        self.update_job.button.connect_clicked(move |_| update());
        self.update_job.cancel.connect_clicked(move |_| cancel());
    }

    /// `copy` runs for "Copy Command" on the update row.
    pub fn connect_update_command(&self, copy: impl Fn() + 'static) {
        self.update_command.connect_clicked(move |_| copy());
    }

    /// `open` runs for "Open in Software": with false on the update row, with
    /// true on an add-on's Uninstall row.
    pub fn connect_open_software(&self, open: impl Fn(bool) + 'static) {
        let open = Rc::new(open);
        let update = Rc::clone(&open);
        self.update_software.connect_clicked(move |_| update(false));
        if let Some(uninstall) = &self.uninstall
            && self.plugin.origin == Origin::AddOn
        {
            uninstall.button.connect_clicked(move |_| open(true));
        }
    }

    /// `uninstall` runs for "Uninstall…" of a plugin from the catalog or of
    /// a package, and for "Copy Command" of a package.
    pub fn connect_uninstall(&self, uninstall: impl Fn() + 'static) {
        if let Some(row) = &self.uninstall
            && matches!(self.plugin.origin, Origin::Catalog | Origin::Package)
        {
            row.button.connect_clicked(move |_| uninstall());
        }
    }

    /// Shows the catalog's newer version and how it comes, and the download
    /// of an update while it runs or after it failed.
    pub fn show_update(&self, update: Option<&Update>, job: Option<JobState>) {
        let last = self.shown_update.borrow().clone();
        let shown = update_to_show(update, last.as_ref(), job);
        *self.shown_update.borrow_mut() = shown.clone();
        let Some(update) = &shown else {
            self.update_row.set_visible(false);
            return;
        };
        self.update_row.set_title(&tr_with(
            "Version {version} is available",
            &[("version", &update.version)],
        ));
        let failed = match job {
            Some(JobState::Failed(problem)) => Some(problem.text()),
            _ => None,
        };
        let subtitle = match (&update.offer, &failed) {
            (_, Some(problem)) => problem.clone(),
            (UpdateOffer::Download, None) => tr("Updating restarts only this plugin."),
            (UpdateOffer::Software, None) => tr("It arrives with your software updates."),
            (UpdateOffer::System, None) => tr("It arrives with your system updates."),
            (UpdateOffer::AddOn, None) => tr("Install its add-on in Software to update it."),
            (UpdateOffer::Command, None) => {
                tr("Install its package with your package manager to update it.")
            }
        };
        self.update_row.set_subtitle(&subtitle);
        if failed.is_some() {
            self.update_row.add_css_class("tw-failed");
        } else {
            self.update_row.remove_css_class("tw-failed");
        }
        self.update_job
            .widget
            .set_visible(update.offer == UpdateOffer::Download);
        self.update_job.show(job);
        self.update_software.set_visible(matches!(
            update.offer,
            UpdateOffer::Software | UpdateOffer::AddOn
        ));
        self.update_command
            .set_visible(update.offer == UpdateOffer::Command);
        self.update_row.set_visible(true);
    }

    /// Shows how a package is removed, once the catalog names it:
    /// "Uninstall…" through PackageKit, or "Copy Command".
    pub fn show_package_removal(&self, removal: PackageRemoval) {
        let Some(uninstall) = &self.uninstall else {
            return;
        };
        if self.plugin.origin != Origin::Package {
            return;
        }
        let (subtitle, label, destructive) = match removal {
            PackageRemoval::Unknown => {
                uninstall.button.set_visible(false);
                return;
            }
            PackageRemoval::PackageKit => (
                tr("Removes the plugin from this computer."),
                tr("Uninstall…"),
                true,
            ),
            PackageRemoval::Command => (
                tr("Remove it with your package manager."),
                tr("Copy Command"),
                false,
            ),
        };
        uninstall.row.set_subtitle(&subtitle);
        uninstall.button.set_label(&label);
        if destructive {
            uninstall.button.add_css_class("destructive-action");
        } else {
            uninstall.button.remove_css_class("destructive-action");
        }
        uninstall.button.set_visible(true);
    }

    /// An operation runs for the plugin, such as its update or removal, so
    /// Uninstall waits until it is over.
    pub fn show_busy(&self, busy: bool) {
        if let Some(uninstall) = &self.uninstall {
            uninstall.button.set_sensitive(!busy);
        }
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
        self.user_enabled.set(enabled);
        self.refresh_enabled();
    }

    /// Shows why the managed settings refuse the plugin (`plugin`), or only
    /// as an engine (`engine`) or its language models to workflows
    /// (`language_models`). A refused plugin shows as off, with its switch
    /// locked, as on macOS; the user's setting stays for later.
    pub fn show_managed(
        &self,
        plugin: Option<String>,
        engine: Option<String>,
        language_models: Option<String>,
    ) {
        self.refused.set(plugin.is_some());
        self.engine_refused.set(engine.is_some());
        self.models_refused.set(language_models.is_some());
        let models = || tr("Its language models are not offered to workflows.");
        let shown = match (&plugin, &engine, &language_models) {
            (Some(reason), ..) => Some((reason, tr("It does not run."))),
            (None, Some(reason), None) => Some((reason, tr("It is not offered as an engine."))),
            (None, Some(reason), Some(_)) => Some((
                reason,
                format!("{} {}", tr("It is not offered as an engine."), models()),
            )),
            (None, None, Some(reason)) => Some((reason, models())),
            (None, None, None) => None,
        };
        match shown {
            Some((reason, subtitle)) => {
                self.managed_row.set_title(reason);
                self.managed_row.set_subtitle(&subtitle);
                self.managed_row.set_visible(true);
            }
            None => self.managed_row.set_visible(false),
        }
        self.enabled.set_subtitle(&if plugin.is_some() {
            crate::managed::managed_text()
        } else {
            String::new()
        });
        self.refresh_enabled();
    }

    fn refresh_enabled(&self) {
        let enabled = self.user_enabled.get() && !self.refused.get();
        self.showing.set(true);
        self.enabled.set_active(enabled);
        self.showing.set(false);
        self.disabled_row
            .set_visible(!self.user_enabled.get() && !self.refused.get());
        let managed = self.refused.get() || self.engine_refused.get() || self.models_refused.get();
        self.notices
            .set_visible(!enabled || !self.compatible || managed);
        for group in &self.settings {
            group.set_visible(enabled && self.compatible);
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
        let refused = self.refused.get();
        if let Some(use_button) = &self.use_button {
            use_button
                .set_sensitive(sensitive && self.enabled.is_active() && !self.engine_refused.get());
            self.enabled.set_sensitive(sensitive && !refused);
        } else {
            self.enabled.set_sensitive(!refused);
        }
    }
}

/// The update the row shows: the catalog's offer, or while its download
/// runs or waits to be put in place, the one it started from, also when a
/// newer catalog no longer offers it.
fn update_to_show(
    offer: Option<&Update>,
    last: Option<&Update>,
    job: Option<JobState>,
) -> Option<Update> {
    match (offer, job) {
        (Some(offer), _) => Some(offer.clone()),
        (None, Some(JobState::Downloading(_) | JobState::Installing)) => last.cloned(),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::job::Problem;

    #[test]
    fn keeps_an_update_in_view_while_its_download_runs() {
        let update = Update {
            version: "0.1.1".into(),
            offer: UpdateOffer::Download,
        };
        let running = Some(JobState::Downloading(0.4));
        assert_eq!(
            update_to_show(Some(&update), None, None),
            Some(update.clone())
        );
        // The catalog dropped the offer while the download runs.
        assert_eq!(
            update_to_show(None, Some(&update), running),
            Some(update.clone())
        );
        assert_eq!(
            update_to_show(None, Some(&update), Some(JobState::Installing)),
            Some(update.clone())
        );
        // Without a download, or after one failed, the row goes with the offer.
        assert_eq!(update_to_show(None, Some(&update), None), None);
        let failed = Some(JobState::Failed(Problem::Interrupted));
        assert_eq!(update_to_show(None, Some(&update), failed), None);
        assert_eq!(update_to_show(None, None, running), None);
    }

    #[test]
    fn names_processors_as_the_catalog_does() {
        assert_eq!(architecture_name("x64"), "x86-64");
        assert_eq!(architecture_name("arm64"), "ARM");
        assert_eq!(architecture_name("riscv64"), "riscv64");
    }
}
