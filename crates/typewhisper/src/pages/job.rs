//! The control at the end of a row that downloads a plugin: a button, then
//! the progress with Cancel, then a spinner while the plugin is put in
//! place. A package shows a spinner while the desktop asks for the password,
//! then one while PackageKit installs it. After a failure the button says
//! Retry; the row says why.

use adw::prelude::*;
use tw_platform::i18n::{tr, tr_with};

use crate::catalog::job::{JobState, percent};

pub struct JobControl {
    pub widget: gtk::Stack,
    /// Install, Update or Retry.
    pub button: gtk::Button,
    pub cancel: gtk::Button,
    progress: gtk::ProgressBar,
    label: String,
}

impl JobControl {
    /// `label` is the button's word while nothing runs; `about` names the
    /// plugin for screen readers.
    pub fn new(label: &str, about: &str) -> Self {
        let button = gtk::Button::builder()
            .label(label)
            .valign(gtk::Align::Center)
            .build();
        button.add_css_class("suggested-action");
        button.update_property(&[gtk::accessible::Property::Description(about)]);
        let progress = gtk::ProgressBar::builder()
            .show_text(true)
            .valign(gtk::Align::Center)
            .width_request(110)
            .build();
        progress.update_property(&[gtk::accessible::Property::Label(&tr_with(
            "Downloading {plugin}",
            &[("plugin", about)],
        ))]);
        let cancel = gtk::Button::builder()
            .label(tr("Cancel"))
            .valign(gtk::Align::Center)
            .build();
        cancel.add_css_class("flat");
        cancel.update_property(&[gtk::accessible::Property::Description(about)]);
        let downloading = gtk::Box::builder()
            .spacing(6)
            .valign(gtk::Align::Center)
            .build();
        downloading.append(&progress);
        downloading.append(&cancel);
        let installing = gtk::Box::builder()
            .spacing(8)
            .valign(gtk::Align::Center)
            .build();
        installing.append(&adw::Spinner::new());
        installing.append(
            &gtk::Label::builder()
                .label(tr("Installing…"))
                .css_classes(["dim-label"])
                .build(),
        );
        let authorizing = gtk::Box::builder()
            .spacing(8)
            .valign(gtk::Align::Center)
            .build();
        authorizing.append(&adw::Spinner::new());
        authorizing.append(
            &gtk::Label::builder()
                .label(tr("Waiting for authentication…"))
                .css_classes(["dim-label"])
                .wrap(true)
                .max_width_chars(18)
                .build(),
        );
        let widget = gtk::Stack::builder()
            .valign(gtk::Align::Center)
            .hhomogeneous(false)
            .vhomogeneous(false)
            .build();
        widget.add_named(&button, Some("button"));
        widget.add_named(&downloading, Some("downloading"));
        widget.add_named(&installing, Some("installing"));
        widget.add_named(&authorizing, Some("authorizing"));
        Self {
            widget,
            button,
            cancel,
            progress,
            label: label.to_owned(),
        }
    }

    /// Shows where the download is; `None` when none runs.
    pub fn show(&self, state: Option<JobState>) {
        // Keep the keyboard focus inside the row when its control changes.
        let focused = self.widget.focus_child().is_some();
        let page = match state {
            None => {
                self.button.set_label(&self.label);
                self.button.add_css_class("suggested-action");
                "button"
            }
            Some(JobState::Failed(_)) => {
                self.button.set_label(&tr("Retry"));
                self.button.remove_css_class("suggested-action");
                "button"
            }
            Some(JobState::Downloading(fraction)) => {
                self.progress.set_fraction(fraction.clamp(0.0, 1.0));
                self.progress.set_text(Some(&tr_with(
                    "{percent}%",
                    &[("percent", &percent(fraction).to_string())],
                )));
                "downloading"
            }
            Some(JobState::Authorizing) => "authorizing",
            Some(JobState::Installing) => "installing",
        };
        if self.widget.visible_child_name().as_deref() != Some(page) {
            self.widget.set_visible_child_name(page);
            if focused {
                match page {
                    "button" => self.button.grab_focus(),
                    "downloading" => self.cancel.grab_focus(),
                    _ => false,
                };
            }
        }
    }
}
