//! The Error Log window, as in the macOS app: the errors the app recorded,
//! newest first, each with its category and time; "Export Diagnostics" for
//! a support report, and "Clear All".

use adw::prelude::*;
use gtk::glib;
use tw_platform::i18n::tr;

use crate::diagnostics::error_log::{Category, Entry};

pub struct ErrorLogWindow {
    pub window: adw::Window,
    stack: gtk::Stack,
    list: gtk::ListBox,
    pub export: gtk::Button,
    pub clear: gtk::Button,
    toasts: adw::ToastOverlay,
}

impl ErrorLogWindow {
    pub fn new(application: &adw::Application) -> Self {
        let empty = adw::StatusPage::builder()
            .icon_name("object-select-symbolic")
            .title(tr("No errors recorded."))
            .build();
        let list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .css_classes(["boxed-list"])
            .valign(gtk::Align::Start)
            .build();
        list.update_property(&[gtk::accessible::Property::Label(&tr("Error Log"))]);
        let clamp = adw::Clamp::builder()
            .maximum_size(720)
            .margin_top(12)
            .margin_bottom(12)
            .margin_start(12)
            .margin_end(12)
            .child(&list)
            .build();
        let scrolled = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&clamp)
            .build();
        let stack = gtk::Stack::new();
        stack.add_named(&empty, Some("empty"));
        stack.add_named(&scrolled, Some("list"));

        let export = gtk::Button::builder()
            .icon_name("document-save-symbolic")
            .tooltip_text(tr("Export Diagnostics"))
            .build();
        export.update_property(&[gtk::accessible::Property::Label(&tr("Export Diagnostics"))]);
        let clear = gtk::Button::builder()
            .icon_name("user-trash-symbolic")
            .tooltip_text(tr("Clear All"))
            .build();
        clear.update_property(&[gtk::accessible::Property::Label(&tr("Clear All"))]);
        let header = adw::HeaderBar::new();
        header.pack_start(&export);
        header.pack_end(&clear);
        let toasts = adw::ToastOverlay::new();
        toasts.set_child(Some(&stack));
        let view = adw::ToolbarView::builder().content(&toasts).build();
        view.add_top_bar(&header);
        let window = adw::Window::builder()
            .application(application)
            .title(tr("Error Log"))
            .default_width(560)
            .default_height(520)
            .width_request(360)
            .height_request(300)
            .hide_on_close(true)
            .content(&view)
            .build();
        Self {
            window,
            stack,
            list,
            export,
            clear,
            toasts,
        }
    }

    /// Lists `entries`, newest first.
    pub fn show(&self, entries: &[Entry]) {
        while let Some(child) = self.list.first_child() {
            self.list.remove(&child);
        }
        for entry in entries {
            self.list.append(&entry_row(entry));
        }
        self.stack
            .set_visible_child_name(if entries.is_empty() { "empty" } else { "list" });
        self.clear.set_sensitive(!entries.is_empty());
    }

    pub fn toast(&self, text: &str) {
        self.toasts
            .add_toast(adw::Toast::builder().title(text).use_markup(false).build());
    }
}

/// One entry: its message, then its category and time, as one row for
/// screen readers.
fn entry_row(entry: &Entry) -> adw::ActionRow {
    let when = local_time(&entry.timestamp);
    let row = adw::ActionRow::builder()
        .title(&entry.message)
        .use_markup(false)
        .title_lines(3)
        .title_selectable(true)
        .build();
    // Plain text once built, see `pages::row`.
    row.set_subtitle(&format!("{} · {when}", entry.category.title()));
    let icon = gtk::Image::from_icon_name(entry.category.icon());
    icon.add_css_class("error");
    row.add_prefix(&icon);
    if entry.category == Category::General {
        icon.set_icon_name(Some("dialog-warning-symbolic"));
    }
    row
}

/// The entry's time in the local time zone, with the date unless it is
/// today.
fn local_time(iso8601: &str) -> String {
    let Some(time) = glib::DateTime::from_iso8601(iso8601, None)
        .ok()
        .and_then(|t| t.to_local().ok())
    else {
        return iso8601.to_owned();
    };
    let today = glib::DateTime::now_local()
        .ok()
        .is_some_and(|now| now.ymd() == time.ymd());
    let format = if today { "%X" } else { "%x %X" };
    time.format(format)
        .map(|text| text.to_string())
        .unwrap_or_else(|_| iso8601.to_owned())
}
