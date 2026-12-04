//! Premium, as on macOS and Windows: the access this device has, and the
//! Premium features. None of them is on Linux yet, so each says that it
//! comes later; the license already counts once they arrive.

use adw::prelude::*;
use tw_platform::i18n::{n_, tr};

/// The features in the order of the macOS app's overview, with its texts.
/// Paired iPhones and Android devices are left out: Linux has no way to
/// pair them yet.
const FEATURES: &[(&str, &str, &str)] = &[
    (
        n_("Sync Dictionary & Snippets"),
        n_("Keeps your personal terms and text snippets available across your devices."),
        "network-transmit-receive-symbolic",
    ),
    (
        n_("Learn from Corrections"),
        n_("Remembers confident edits after insertion and improves future text."),
        "tools-check-spelling-symbolic",
    ),
    (
        n_("Speaker Detection"),
        n_("See who said what in recordings and transcribed files."),
        "system-users-symbolic",
    ),
    (
        n_("Meeting Automation"),
        n_(
            "Reminds you before a scheduled meeting or starts recording automatically when you join.",
        ),
        "x-office-calendar-symbolic",
    ),
];

/// The access this device has.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    None,
    /// A supporter key alone, which unlocks no feature.
    Supporter,
    Commercial,
}

pub struct PremiumPage {
    pub page: adw::PreferencesPage,
    access_row: adw::ActionRow,
    access_icon: gtk::Image,
    /// Opens License.
    pub manage: gtk::Button,
}

impl PremiumPage {
    pub fn new() -> Self {
        let access_icon = gtk::Image::from_icon_name("starred-symbolic");
        let access_row = adw::ActionRow::builder()
            .title(tr("Premium access"))
            .use_markup(false)
            .subtitle_lines(0)
            .build();
        access_row.add_css_class("property");
        access_row.add_prefix(&access_icon);
        let manage = gtk::Button::builder()
            .label(tr("Manage License…"))
            .valign(gtk::Align::Center)
            .build();
        access_row.add_suffix(&manage);
        let access = adw::PreferencesGroup::new();
        access.add(&access_row);

        let features = adw::PreferencesGroup::builder()
            .title(tr("Premium features"))
            .description(tr(
                "Premium features come to Linux one at a time. An active commercial license unlocks each one as it arrives.",
            ))
            .build();
        for (title, description, icon) in FEATURES {
            // "Sync Dictionary & Snippets" is no markup.
            let row = adw::ActionRow::builder()
                .title(tr(title))
                .subtitle(tr(description))
                .use_markup(false)
                .subtitle_lines(0)
                .build();
            row.add_prefix(&gtk::Image::from_icon_name(icon));
            row.add_suffix(
                &gtk::Label::builder()
                    .label(tr("Coming later"))
                    .css_classes(["tw-badge", "caption"])
                    .valign(gtk::Align::Center)
                    .build(),
            );
            features.add(&row);
        }

        let page = adw::PreferencesPage::new();
        page.add(&access);
        page.add(&features);
        let page = Self {
            page,
            access_row,
            access_icon,
            manage,
        };
        page.show_access(Access::None);
        page
    }

    pub fn show_access(&self, access: Access) {
        let (text, icon_class) = match access {
            Access::None => (tr("Not unlocked"), "dim-label"),
            Access::Supporter => (tr("Supporter active · Premium not unlocked"), "dim-label"),
            Access::Commercial => (tr("Commercial license active"), "success"),
        };
        self.access_row.set_subtitle(&text);
        self.access_icon.set_css_classes(&[icon_class]);
    }
}
