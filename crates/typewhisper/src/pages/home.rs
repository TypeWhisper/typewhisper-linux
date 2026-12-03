//! Home: what the app is doing, the setup steps that are still open, the
//! hint on commercial licenses as on macOS, and the last transcription.

use adw::prelude::*;
use tw_platform::i18n::tr;

use super::{AccessRow, ShortcutRow, keycap};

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
    last_group: adw::PreferencesGroup,
    last_row: adw::ActionRow,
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
            .css_classes(["flat"])
            .build();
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

        let last_row = adw::ActionRow::builder()
            .use_markup(false)
            .title_lines(0)
            .title_selectable(true)
            .build();
        let last_group = adw::PreferencesGroup::builder()
            .title(tr("Last Transcription"))
            .visible(false)
            .build();
        last_group.add(&last_row);

        let page = adw::PreferencesPage::new();
        page.add(&status);
        page.add(&steps);
        page.add(&license_hint);
        page.add(&last_group);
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
            last_group,
            last_row,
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

    /// Shows a new transcription; where it went follows once it is inserted.
    pub fn show_last(&self, text: &str) {
        self.last_row.set_title(text);
        self.last_row.set_subtitle("");
        self.last_group.set_visible(true);
    }

    /// Names the app the last transcription went to.
    pub fn show_last_target(&self, target: &str) {
        self.last_row.set_subtitle(target);
    }
}
