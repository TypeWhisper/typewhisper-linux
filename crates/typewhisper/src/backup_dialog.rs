//! The dialogs of "Export Settings" and "Import Settings", as on macOS: the
//! categories with how many items each holds, Select All and Select None,
//! and on import whether to replace what is there. A category without items
//! cannot be chosen, nor one this app does not have.

use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;
use tw_platform::i18n::{n_, tr, tr_plural, tr_with};

use crate::backup::{Backup, Category};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Purpose {
    Export,
    Import,
}

/// What the user chose.
pub struct Chosen {
    pub categories: HashSet<Category>,
    /// "Replace existing items", on import.
    pub replace: bool,
}

pub fn title(category: Category) -> String {
    tr(match category {
        Category::Workflows => n_("Workflows"),
        Category::Dictionary => n_("Dictionary"),
        Category::Snippets => n_("Snippets"),
        Category::Profiles => n_("Profiles"),
        Category::PromptActions => n_("Prompt Actions"),
        Category::Hotkeys => n_("Hotkeys"),
        Category::Plugins => n_("Plugins"),
        Category::History => n_("History"),
        Category::Preferences => n_("Preferences"),
    })
}

fn info(category: Category) -> String {
    tr(match category {
        Category::Workflows => n_("Custom workflow triggers, templates, and output rules."),
        Category::Dictionary => n_("Recognition corrections and replacement terms."),
        Category::Snippets => n_("Trigger-to-text expansion shortcuts."),
        Category::Profiles => n_("Per-app / per-URL settings profiles."),
        Category::PromptActions => {
            n_("Custom AI prompt actions. Built-in presets are never exported.")
        }
        Category::Hotkeys => n_("Global keyboard shortcuts."),
        Category::Plugins => n_(
            "Installed plugins. Missing ones are named after the import, to install from Discover Plugins.",
        ),
        Category::History => {
            n_("Transcription history text and metadata. Saved audio is never included.")
        }
        Category::Preferences => n_(
            "Portable preferences such as language, sounds, clipboard, microphone gain and the Escape key. Preferences only another device uses are kept for it.",
        ),
    })
}

pub fn items(count: usize) -> String {
    tr_plural(
        "{count} item",
        "{count} items",
        count,
        &[("count", &count.to_string())],
    )
}

struct Choice {
    category: Category,
    check: gtk::CheckButton,
}

/// Shows the dialog over `parent` and calls `done` with the choice when the
/// user exports or imports. Cancelling calls nothing.
pub fn present(
    parent: &impl IsA<gtk::Widget>,
    backup: &Backup,
    purpose: Purpose,
    done: impl FnOnce(Chosen) + 'static,
) {
    let export = purpose == Purpose::Export;
    let (heading, description, action) = if export {
        (
            tr("Export Settings"),
            tr("Choose what to include in the backup file."),
            tr("Export…"),
        )
    } else {
        (
            tr("Import Settings"),
            tr("Choose what to restore from this file."),
            tr("Import…"),
        )
    };
    let group = adw::PreferencesGroup::builder()
        .description(description)
        .build();
    let select_all = gtk::Button::builder()
        .label(tr("Select All"))
        .css_classes(["flat"])
        .valign(gtk::Align::Center)
        .build();
    let select_none = gtk::Button::builder()
        .label(tr("Select None"))
        .css_classes(["flat"])
        .valign(gtk::Align::Center)
        .build();
    let selection = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    selection.append(&select_all);
    selection.append(&select_none);
    group.set_header_suffix(Some(&selection));

    let mut choices = Vec::new();
    for category in Category::ALL {
        if export && !category.on_linux() {
            continue;
        }
        let count = category.count(backup);
        let available = category.on_linux() && count > 0;
        let subtitle = if category.on_linux() {
            info(category)
        } else {
            tr("Not available on Linux. Skipped on import.")
        };
        let check = gtk::CheckButton::builder()
            .active(available)
            .sensitive(available)
            .valign(gtk::Align::Center)
            .build();
        let row = adw::ActionRow::builder()
            .title(title(category))
            .subtitle(subtitle)
            .use_markup(false)
            .activatable_widget(&check)
            .sensitive(available)
            .build();
        row.add_prefix(&check);
        row.add_suffix(
            &gtk::Label::builder()
                .label(items(count))
                .css_classes(["dim-label"])
                .build(),
        );
        group.add(&row);
        if available {
            choices.push(Choice { category, check });
        }
    }
    let choices = Rc::new(choices);

    let page = adw::PreferencesPage::new();
    page.add(&group);
    let replace = adw::SwitchRow::builder()
        .title(tr("Replace existing items"))
        .use_markup(false)
        .subtitle(tr(
            "Overwrites workflows with the same name. Nothing is deleted. When off, only new items are added.",
        ))
        .build();
    if !export {
        let options = adw::PreferencesGroup::new();
        options.add(&replace);
        page.add(&options);
    }

    let cancel = gtk::Button::with_label(&tr("Cancel"));
    let confirm = gtk::Button::builder()
        .label(action)
        .css_classes(["suggested-action"])
        .build();
    let header = adw::HeaderBar::builder()
        .show_start_title_buttons(false)
        .show_end_title_buttons(false)
        .build();
    header.pack_start(&cancel);
    header.pack_end(&confirm);
    let status = gtk::Label::builder()
        .css_classes(["dim-label"])
        .margin_top(9)
        .margin_bottom(9)
        .build();
    let view = adw::ToolbarView::new();
    view.add_top_bar(&header);
    view.set_content(Some(&page));
    view.add_bottom_bar(&status);
    let dialog = adw::Dialog::builder()
        .title(heading)
        .content_width(520)
        .content_height(if export { 560 } else { 840 })
        .child(&view)
        .build();

    let update = {
        let choices = Rc::clone(&choices);
        let confirm = confirm.clone();
        let status = status.clone();
        move || {
            let selected = choices.iter().filter(|c| c.check.is_active()).count();
            status.set_label(&tr_with(
                "{selected} of {total} categories selected",
                &[
                    ("selected", &selected.to_string()),
                    ("total", &choices.len().to_string()),
                ],
            ));
            confirm.set_sensitive(selected > 0);
        }
    };
    let update = Rc::new(update);
    for choice in choices.iter() {
        let update = Rc::clone(&update);
        choice.check.connect_toggled(move |_| update());
    }
    update();
    let set_all = |active: bool| {
        let choices = Rc::clone(&choices);
        move |_: &gtk::Button| {
            for choice in choices.iter() {
                choice.check.set_active(active);
            }
        }
    };
    select_all.connect_clicked(set_all(true));
    select_none.connect_clicked(set_all(false));
    cancel.connect_clicked(glib::clone!(
        #[weak]
        dialog,
        move |_| {
            dialog.close();
        }
    ));
    let done = RefCell::new(Some(done));
    // The switch is not in the dialog on export, so nothing else keeps it.
    confirm.connect_clicked(glib::clone!(
        #[weak]
        dialog,
        #[strong]
        replace,
        move |_| {
            let categories = choices
                .iter()
                .filter(|c| c.check.is_active())
                .map(|c| c.category)
                .collect();
            dialog.close();
            if let Some(done) = done.borrow_mut().take() {
                done(Chosen {
                    categories,
                    replace: replace.is_active(),
                });
            }
        }
    ));
    dialog.present(Some(parent));
}
