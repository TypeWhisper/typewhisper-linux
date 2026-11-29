//! Hotkeys: for now only the dictation hotkey, which the desktop's global
//! shortcuts portal binds.

use adw::prelude::*;
use tw_platform::i18n::tr;

use super::ShortcutRow;

pub struct HotkeysPage {
    pub page: adw::PreferencesPage,
    pub shortcut: ShortcutRow,
}

impl HotkeysPage {
    pub fn new() -> Self {
        let shortcut = ShortcutRow::new();
        let hotkeys = adw::PreferencesGroup::builder()
            .title(tr("Hotkeys"))
            .build();
        hotkeys.add(&shortcut.row);
        let page = adw::PreferencesPage::new();
        page.add(&hotkeys);
        Self { page, shortcut }
    }
}
