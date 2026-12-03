//! Hotkeys, grouped as on macOS: the dictation hotkeys and Cancel, then the
//! last transcription's. The desktop's global shortcuts portal binds them,
//! so each row shows the keys the desktop gave the action, and "Change…"
//! opens the desktop's settings for them.

use adw::prelude::*;
use tw_platform::i18n::tr;

use super::{ShortcutRow, keycap};
use crate::hotkeys::{Action, Row};

/// One action with its keys.
struct HotkeyRow {
    action: Action,
    keys: gtk::Box,
}

impl HotkeyRow {
    fn new(action: Action) -> (Self, adw::ActionRow) {
        let row = adw::ActionRow::builder()
            .title(action.title())
            .subtitle(action.subtitle())
            .build();
        let keys = gtk::Box::builder()
            .spacing(6)
            .valign(gtk::Align::Center)
            .build();
        row.add_suffix(&keys);
        (Self { action, keys }, row)
    }

    fn show(&self, row: &Row) {
        while let Some(child) = self.keys.first_child() {
            self.keys.remove(&child);
        }
        for key in &row.keys {
            let cap = keycap();
            cap.set_label(key);
            cap.set_visible(true);
            self.keys.append(&cap);
        }
        if row.keys.is_empty() {
            self.keys.append(
                &gtk::Label::builder()
                    .label(&row.missing)
                    .css_classes(["dim-label"])
                    .build(),
            );
        }
    }
}

pub struct HotkeysPage {
    pub page: adw::PreferencesPage,
    /// What still needs doing, such as setting up or resuming; hidden while
    /// all is set.
    pub notice: ShortcutRow,
    notice_group: adw::PreferencesGroup,
    pub change: gtk::Button,
    rows: Vec<HotkeyRow>,
}

impl HotkeysPage {
    pub fn new() -> Self {
        let notice = ShortcutRow::new();
        let notice_group = adw::PreferencesGroup::builder().visible(false).build();
        notice_group.add(&notice.row);

        let change = gtk::Button::builder()
            .label(tr("Change…"))
            .valign(gtk::Align::Center)
            .build();
        change.add_css_class("flat");
        let hotkeys = adw::PreferencesGroup::builder()
            .title(tr("Hotkeys"))
            .description(tr("The keys are assigned in the desktop's settings."))
            .header_suffix(&change)
            .build();
        let recent = adw::PreferencesGroup::builder()
            .title(tr("Recent Transcriptions"))
            .build();
        let mut rows = Vec::new();
        for action in Action::ALL {
            let (hotkey, row) = HotkeyRow::new(action);
            match action {
                Action::CopyLast | Action::PasteLast => recent.add(&row),
                _ => hotkeys.add(&row),
            }
            rows.push(hotkey);
        }

        let page = adw::PreferencesPage::new();
        page.add(&notice_group);
        page.add(&hotkeys);
        page.add(&recent);
        let page = Self {
            page,
            notice,
            notice_group,
            change,
            rows,
        };
        page.show_change(false, false);
        page
    }

    /// Shows each action's keys, or why it has none.
    pub fn show_rows(&self, row: impl Fn(Action) -> Row) {
        for hotkey in &self.rows {
            hotkey.show(&row(hotkey.action));
        }
    }

    pub fn show_notice(&self, visible: bool) {
        self.notice_group.set_visible(visible);
    }

    /// "Change…" shows where the desktop has settings for the session, and
    /// works while the session is open.
    pub fn show_change(&self, visible: bool, sensitive: bool) {
        self.change.set_visible(visible);
        self.change.set_sensitive(sensitive);
    }
}
