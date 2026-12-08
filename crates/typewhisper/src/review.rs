//! The window that shows a dictation for review, as on Windows: why it was not
//! pasted, and its text to edit and copy. Each result opens its own window, so
//! the results of several dictations can stay open side by side.
//!
//! The window pastes nothing itself. Wayland lets no app give the focus back
//! to another, so the user copies the text and pastes it where they want it.

use adw::prelude::*;
use gtk::glib;
use tw_platform::i18n::tr;

use crate::announce;
use crate::output::ReviewReason;

/// Opens a window with `text`, and returns it.
pub fn show(
    application: Option<&gtk::Application>,
    text: &str,
    reason: ReviewReason,
) -> adw::Window {
    let message = gtk::Label::builder()
        .label(reason.message())
        .wrap(true)
        .xalign(0.0)
        .css_classes(["dim-label"])
        .build();
    let buffer = gtk::TextBuffer::new(None);
    buffer.set_text(text);
    let view = gtk::TextView::builder()
        .buffer(&buffer)
        .wrap_mode(gtk::WrapMode::WordChar)
        .top_margin(12)
        .bottom_margin(12)
        .left_margin(12)
        .right_margin(12)
        .build();
    view.update_property(&[gtk::accessible::Property::Label(&tr("Dictation result"))]);
    let scrolled = gtk::ScrolledWindow::builder()
        .child(&view)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vexpand(true)
        .build();
    let frame = gtk::Frame::builder().child(&scrolled).build();
    let copied = gtk::Label::builder()
        .wrap(true)
        .xalign(0.0)
        .visible(false)
        .build();
    let close = gtk::Button::with_label(&tr("Close"));
    let copy = gtk::Button::with_label(&tr("Copy text"));
    copy.add_css_class("suggested-action");
    let buttons = gtk::Box::builder()
        .spacing(12)
        .halign(gtk::Align::End)
        .build();
    buttons.append(&close);
    buttons.append(&copy);

    let body = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(12)
        .margin_top(6)
        .margin_bottom(18)
        .margin_start(18)
        .margin_end(18)
        .build();
    body.append(&message);
    body.append(&frame);
    body.append(&copied);
    body.append(&buttons);
    let content = adw::ToolbarView::new();
    content.add_top_bar(&adw::HeaderBar::new());
    content.set_content(Some(&body));

    let window = adw::Window::builder()
        .title(reason.title())
        .default_width(520)
        .default_height(380)
        .content(&content)
        .build();
    // The desktop then shows the window under the app's ID.
    window.set_application(application);
    let escape = gtk::ShortcutController::new();
    escape.add_shortcut(gtk::Shortcut::new(
        gtk::ShortcutTrigger::parse_string("Escape"),
        Some(gtk::NamedAction::new("window.close")),
    ));
    window.add_controller(escape);

    // The window has the focus when its button is pressed, so the app may set
    // the clipboard itself, and keeps serving it while it runs.
    copy.connect_clicked(glib::clone!(
        #[weak]
        buffer,
        #[weak]
        copied,
        move |button| {
            let (start, end) = buffer.bounds();
            button
                .clipboard()
                .set_text(&buffer.text(&start, &end, false));
            let confirmation =
                tr("Copied. Switch to the field you want to use and paste the text.");
            copied.set_label(&confirmation);
            copied.set_visible(true);
            announce::say(
                button,
                &confirmation,
                gtk::AccessibleAnnouncementPriority::Medium,
            );
        }
    ));
    close.connect_clicked(glib::clone!(
        #[weak]
        window,
        move |_| window.close()
    ));
    // The copy button has the focus, as on Windows, so Enter copies at once.
    GtkWindowExt::set_focus(&window, Some(&copy));
    window.present();
    window
}
