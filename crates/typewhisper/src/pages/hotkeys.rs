//! Hotkeys, grouped as on macOS: the dictation hotkeys and Cancel, then the
//! workflow palette's, then the last transcription's, then the workflows'
//! own. The desktop's global
//! shortcuts portal binds them, so each row shows the keys the desktop gave
//! the action, and "Change…" opens the desktop's settings for them.

use std::cell::RefCell;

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
        let keys = keys_box();
        row.add_suffix(&keys);
        (Self { action, keys }, row)
    }

    fn show(&self, row: &Row) {
        show_keys(&self.keys, row);
    }
}

/// The box that shows a hotkey's keys.
pub fn keys_box() -> gtk::Box {
    gtk::Box::builder()
        .spacing(6)
        .valign(gtk::Align::Center)
        .build()
}

/// Shows `row`'s keys as keycaps in `keys`, or why it has none.
pub fn show_keys(keys: &gtk::Box, row: &Row) {
    while let Some(child) = keys.first_child() {
        keys.remove(&child);
    }
    for key in &row.keys {
        let cap = keycap();
        cap.set_label(key);
        cap.set_visible(true);
        keys.append(&cap);
    }
    if row.keys.is_empty() {
        keys.append(
            &gtk::Label::builder()
                .label(&row.missing)
                .css_classes(["dim-label"])
                .build(),
        );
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
    /// The workflows with a hotkey of their own; hidden without one.
    workflows: adw::PreferencesGroup,
    workflow_rows: RefCell<Vec<adw::ActionRow>>,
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
        let palette = adw::PreferencesGroup::builder()
            .title(tr("Workflow Palette"))
            .build();
        let recent = adw::PreferencesGroup::builder()
            .title(tr("Recent Transcriptions"))
            .build();
        let mut rows = Vec::new();
        for action in Action::ALL {
            let (hotkey, row) = HotkeyRow::new(action);
            match action {
                Action::WorkflowPalette => palette.add(&row),
                Action::CopyLast | Action::PasteLast => recent.add(&row),
                _ => hotkeys.add(&row),
            }
            rows.push(hotkey);
        }

        let workflows = adw::PreferencesGroup::builder()
            .title(tr("Workflows"))
            .description(tr(
                "Each starts a dictation through its workflow, or runs it on the selected text. Turn a workflow's hotkey on in its trigger.",
            ))
            .visible(false)
            .build();

        let page = adw::PreferencesPage::new();
        page.add(&notice_group);
        page.add(&hotkeys);
        page.add(&palette);
        page.add(&recent);
        page.add(&workflows);
        let page = Self {
            page,
            notice,
            notice_group,
            change,
            rows,
            workflows,
            workflow_rows: RefCell::default(),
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

    /// Shows the workflows with a hotkey of their own, by name, with their
    /// keys or why they have none.
    pub fn show_workflows(&self, workflows: Vec<(String, Row)>) {
        for row in self.workflow_rows.take() {
            self.workflows.remove(&row);
        }
        self.workflows.set_visible(!workflows.is_empty());
        let mut rows = Vec::new();
        for (name, keys) in workflows {
            let row = adw::ActionRow::builder()
                .title(&name)
                .use_markup(false)
                .build();
            let shown = keys_box();
            show_keys(&shown, &keys);
            row.add_suffix(&shown);
            self.workflows.add(&row);
            rows.push(row);
        }
        *self.workflow_rows.borrow_mut() = rows;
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
