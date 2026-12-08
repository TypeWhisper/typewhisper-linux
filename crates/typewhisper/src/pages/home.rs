//! Home: what the app is doing, the setup steps that are still open, and,
//! as on macOS, the hint on commercial licenses, the activity and the last
//! transcriptions.

use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;
use tw_platform::i18n::tr;

use super::statistics::{Card, card_grid};
use super::{AccessRow, ShortcutRow, keycap};
use crate::history::Record;
use crate::history_window::meta_line;
use crate::statistics::{self, Summary};

/// Where Home's requests for recent transcriptions go.
type Listener = RefCell<Option<Box<dyn Fn(Recent)>>>;

/// What a click on a recent transcription asks for.
pub enum Recent {
    Open(String),
    Copy(String),
}

/// What the status card shows, translated.
pub struct Hero {
    /// `None` shows a spinner instead.
    pub icon: Option<&'static str>,
    /// Style class of the icon: `accent`, `error`, `warning` or `dim-label`.
    pub tone: &'static str,
    pub title: String,
    pub text: String,
    /// A key shown after `text`, followed by `text_after`.
    pub key: String,
    pub text_after: String,
}

impl Hero {
    pub fn new(
        icon: Option<&'static str>,
        tone: &'static str,
        title: String,
        text: String,
    ) -> Self {
        Self {
            icon,
            tone,
            title,
            text,
            key: String::new(),
            text_after: String::new(),
        }
    }
}

pub struct HomePage {
    pub page: adw::PreferencesPage,
    hero_icon: gtk::Image,
    hero_spinner: adw::Spinner,
    hero_title: gtk::Label,
    hero_text: gtk::Label,
    hero_key: gtk::Label,
    hero_text_after: gtk::Label,
    steps: adw::PreferencesGroup,
    pub access: AccessRow,
    pub shortcut: ShortcutRow,
    /// "Need commercial license terms?", until a license is active or the
    /// user dismisses it.
    pub license_hint: adw::PreferencesGroup,
    /// Opens the plans on the website.
    pub see_licensing: gtk::Button,
    pub dismiss_license_hint: gtk::Button,
    activity: adw::PreferencesGroup,
    pub view_statistics: gtk::Button,
    words: Card,
    wpm: Card,
    apps: Card,
    saved: Card,
    recent: adw::PreferencesGroup,
    pub view_history: gtk::Button,
    recent_rows: RefCell<Vec<adw::ActionRow>>,
    recent_requests: Rc<Listener>,
}

impl HomePage {
    pub fn new() -> Self {
        // What the app is doing and what is still missing, in one place.
        let hero_icon = gtk::Image::builder().pixel_size(48).build();
        let hero_spinner = adw::Spinner::builder()
            .width_request(48)
            .height_request(48)
            .halign(gtk::Align::Center)
            .build();
        let hero_title = gtk::Label::builder()
            .css_classes(["title-2"])
            .wrap(true)
            .justify(gtk::Justification::Center)
            .build();
        let hero_label = || {
            gtk::Label::builder()
                .css_classes(["dim-label"])
                .wrap(true)
                .justify(gtk::Justification::Center)
                .build()
        };
        let hero_text = hero_label();
        let hero_key = keycap();
        let hero_text_after = hero_label();
        // The line keeps its height when it is empty, so the rows below stay put.
        let hero_line = gtk::Box::builder()
            .spacing(6)
            .height_request(28)
            .halign(gtk::Align::Center)
            .build();
        hero_line.append(&hero_text);
        hero_line.append(&hero_key);
        hero_line.append(&hero_text_after);
        let hero = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(12)
            .margin_top(24)
            .margin_bottom(24)
            .margin_start(18)
            .margin_end(18)
            .build();
        hero.append(&hero_icon);
        hero.append(&hero_spinner);
        hero.append(&hero_title);
        hero.append(&hero_line);
        let hero_card = adw::Bin::builder()
            .css_classes(["card"])
            .child(&hero)
            .build();
        let status = adw::PreferencesGroup::new();
        status.add(&hero_card);

        // The same steps as on Dictation and Hotkeys, here only while open.
        let access = AccessRow::new();
        let shortcut = ShortcutRow::new();
        let steps = adw::PreferencesGroup::builder().visible(false).build();
        steps.add(&access.row);
        steps.add(&shortcut.row);

        let see_licensing = gtk::Button::builder()
            .label(tr("See Licensing"))
            .tooltip_text(tr("See licensing on the website"))
            .valign(gtk::Align::Center)
            .build();
        let dismiss_license_hint = gtk::Button::builder()
            .icon_name("window-close-symbolic")
            .tooltip_text(tr("Not Now"))
            .valign(gtk::Align::Center)
            .build();
        dismiss_license_hint.add_css_class("flat");
        dismiss_license_hint.update_property(&[gtk::accessible::Property::Label(&tr("Not Now"))]);
        let license_row = adw::ActionRow::builder()
            .use_markup(false)
            .title(tr("Need commercial license terms?"))
            .subtitle(tr(
                "Pricing, lifetime options, procurement, and support are clearer on the website.",
            ))
            .subtitle_lines(0)
            .build();
        license_row.add_prefix(&gtk::Image::from_icon_name(
            "application-certificate-symbolic",
        ));
        license_row.add_suffix(&see_licensing);
        license_row.add_suffix(&dismiss_license_hint);
        let license_hint = adw::PreferencesGroup::builder().visible(false).build();
        license_hint.add(&license_row);

        let view_statistics = header_button(&tr("View all statistics"));
        let words = Card::new(&tr("Words"));
        let wpm = Card::new(&tr("Avg. WPM"));
        let apps = Card::new(&tr("Apps Used"));
        let saved = Card::new(&tr("Time Saved"));
        let activity = adw::PreferencesGroup::builder()
            .title(tr("Your Activity"))
            .header_suffix(&view_statistics)
            .visible(false)
            .build();
        activity.add(&card_grid(&[&words, &wpm, &apps, &saved], 4));

        let view_history = header_button(&tr("View all history"));
        let recent = adw::PreferencesGroup::builder()
            .title(tr("Recent Transcriptions"))
            .header_suffix(&view_history)
            .visible(false)
            .build();

        let page = adw::PreferencesPage::new();
        page.add(&status);
        page.add(&steps);
        page.add(&license_hint);
        page.add(&activity);
        page.add(&recent);
        Self {
            page,
            hero_icon,
            hero_spinner,
            hero_title,
            hero_text,
            hero_key,
            hero_text_after,
            steps,
            access,
            shortcut,
            license_hint,
            see_licensing,
            dismiss_license_hint,
            activity,
            view_statistics,
            words,
            wpm,
            apps,
            saved,
            recent,
            view_history,
            recent_rows: RefCell::default(),
            recent_requests: Rc::default(),
        }
    }

    pub fn show_hero(&self, hero: &Hero) {
        self.hero_icon.set_visible(hero.icon.is_some());
        self.hero_spinner.set_visible(hero.icon.is_none());
        if let Some(icon) = hero.icon {
            self.hero_icon.set_icon_name(Some(icon));
            self.hero_icon.set_css_classes(&[hero.tone]);
        }
        self.hero_title.set_label(&hero.title);
        for (label, text) in [
            (&self.hero_text, &hero.text),
            (&self.hero_key, &hero.key),
            (&self.hero_text_after, &hero.text_after),
        ] {
            label.set_label(text);
            label.set_visible(!text.is_empty());
        }
    }

    /// Shows the setup steps that are still open.
    pub fn show_steps(&self, access: bool, shortcut: bool) {
        self.access.row.set_visible(access);
        self.shortcut.row.set_visible(shortcut);
        self.steps.set_visible(access || shortcut);
    }

    /// Shows the totals of the period that Statistics shows, while there
    /// are any, as on macOS.
    pub fn show_activity(&self, has_any: bool, summary: &Summary) {
        self.activity.set_visible(has_any);
        self.words.show(Some(summary.words.to_string()), None);
        let wpm = summary.wpm();
        self.wpm
            .show((wpm > 0.0).then(|| (wpm as u64).to_string()), None);
        self.apps.show(Some(summary.apps.len().to_string()), None);
        self.saved
            .show(statistics::time_saved(summary.saved_minutes()), None);
    }

    /// Calls `requests` when a recent transcription is opened or copied.
    pub fn connect_recent(&self, requests: impl Fn(Recent) + 'static) {
        *self.recent_requests.borrow_mut() = Some(Box::new(requests));
    }

    /// Shows the newest entries of History; none hides the group.
    pub fn show_recent(&self, records: &[&Record]) {
        for row in self.recent_rows.borrow_mut().drain(..) {
            self.recent.remove(&row);
        }
        self.recent.set_visible(!records.is_empty());
        let mut rows = Vec::new();
        for record in records {
            let row = adw::ActionRow::builder()
                .title(record.preview())
                .use_markup(false)
                .title_lines(1)
                .activatable(true)
                .build();
            // Not in the builder: the row would read an app name such as
            // "Tom & Jerry" as markup before `use_markup` applies.
            row.set_subtitle(&meta_line(record, false));
            let copy = gtk::Button::builder()
                .icon_name("edit-copy-symbolic")
                .tooltip_text(tr("Copy"))
                .valign(gtk::Align::Center)
                .build();
            copy.add_css_class("flat");
            row.add_suffix(&copy);
            row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
            let requests = Rc::clone(&self.recent_requests);
            let id = record.id.clone();
            row.connect_activated(move |_| {
                if let Some(requests) = requests.borrow().as_ref() {
                    requests(Recent::Open(id.clone()));
                }
            });
            let requests = Rc::clone(&self.recent_requests);
            let id = record.id.clone();
            copy.connect_clicked(move |_| {
                if let Some(requests) = requests.borrow().as_ref() {
                    requests(Recent::Copy(id.clone()));
                }
            });
            self.recent.add(&row);
            rows.push(row);
        }
        *self.recent_rows.borrow_mut() = rows;
    }
}

/// A link in a group's header, such as "View all history".
fn header_button(label: &str) -> gtk::Button {
    let content = gtk::Box::builder().spacing(4).build();
    content.append(&gtk::Label::new(Some(label)));
    content.append(&gtk::Image::from_icon_name("go-next-symbolic"));
    let button = gtk::Button::builder()
        .child(&content)
        .valign(gtk::Align::Center)
        .css_classes(["flat"])
        .build();
    button.update_property(&[gtk::accessible::Property::Label(label)]);
    button
}
