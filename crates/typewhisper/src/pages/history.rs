//! History & Sync: where History opens, whether and how long it keeps
//! dictations, and deleting it, as on macOS. Sync follows with Premium.

use adw::prelude::*;
use tw_platform::i18n::tr;

use crate::history::Retention;

pub struct HistoryPage {
    pub page: adw::PreferencesPage,
    pub open: gtk::Button,
    /// "Save history".
    pub enabled: adw::SwitchRow,
    pub save_audio: adw::SwitchRow,
    /// "Auto-delete after", in the order of `Retention::ALL`.
    pub retention: adw::ComboRow,
    /// "Delete History", which asks first.
    pub delete: adw::ButtonRow,
}

impl HistoryPage {
    pub fn new() -> Self {
        let open = gtk::Button::builder()
            .label(tr("Open History"))
            .valign(gtk::Align::Center)
            .build();
        open.add_css_class("suggested-action");
        let workspace_row = adw::ActionRow::builder()
            .title(tr("History"))
            .subtitle(tr(
                "Search, review, edit, export, and delete your transcriptions in a dedicated window.",
            ))
            .build();
        workspace_row.add_prefix(&gtk::Image::from_icon_name("document-open-recent-symbolic"));
        workspace_row.add_suffix(&open);
        workspace_row.set_activatable_widget(Some(&open));
        let workspace = adw::PreferencesGroup::builder()
            .title(tr("History Workspace"))
            .build();
        workspace.add(&workspace_row);

        let enabled = adw::SwitchRow::builder().title(tr("Save history")).build();
        let save_audio = adw::SwitchRow::builder()
            .title(tr("Save audio with transcriptions"))
            .build();
        let titles: Vec<String> = Retention::ALL.iter().map(|r| r.title()).collect();
        let titles: Vec<&str> = titles.iter().map(String::as_str).collect();
        let retention = adw::ComboRow::builder()
            .title(tr("Auto-delete after"))
            .model(&gtk::StringList::new(&titles))
            .build();
        let local = adw::PreferencesGroup::builder()
            .title(tr("Local History"))
            .build();
        local.add(&enabled);
        local.add(&save_audio);
        local.add(&retention);

        let delete = adw::ButtonRow::builder()
            .title(tr("Delete History"))
            .build();
        // Added to the row's own style classes, which keep it a button.
        delete.add_css_class("destructive-action");
        let removal = adw::PreferencesGroup::new();
        removal.add(&delete);

        let page = adw::PreferencesPage::new();
        page.add(&workspace);
        page.add(&local);
        page.add(&removal);
        Self {
            page,
            open,
            enabled,
            save_audio,
            retention,
            delete,
        }
    }

    /// Shows the settings; as on macOS, the audio and the retention show
    /// only while History is on.
    pub fn show(&self, enabled: bool, save_audio: bool, retention: Retention) {
        self.enabled.set_active(enabled);
        self.save_audio.set_active(save_audio);
        let index = Retention::ALL
            .iter()
            .position(|r| *r == retention)
            .unwrap_or_default();
        self.retention.set_selected(index as u32);
        self.show_enabled(enabled);
    }

    pub fn show_enabled(&self, enabled: bool) {
        self.save_audio.set_visible(enabled);
        self.retention.set_visible(enabled);
    }

    /// The retention the user picked.
    pub fn chosen_retention(&self) -> Retention {
        Retention::ALL
            .get(self.retention.selected() as usize)
            .copied()
            .unwrap_or(Retention::DEFAULT)
    }
}
