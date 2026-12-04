//! License, as on macOS and Windows: what this device is licensed for, one
//! field for any TypeWhisper key, the activated keys with their tier, and
//! the way to the plans and to Polar's customer portal.

use adw::prelude::*;
use tw_platform::i18n::tr;

/// What the card at the top says.
pub struct Summary {
    pub icon: &'static str,
    /// Style class of the icon: `success`, `warning` or `dim-label`.
    pub tone: &'static str,
    pub title: String,
    pub text: String,
}

/// One kind of key, commercial or supporter, while it is activated here.
pub struct KeyGroup {
    pub group: adw::PreferencesGroup,
    row: adw::ActionRow,
    icon: gtk::Image,
    /// The key, masked, once the keyring was read.
    hint: gtk::Label,
    pub refresh: gtk::Button,
    refreshing: adw::Spinner,
    pub deactivate: adw::ButtonRow,
}

/// What a key's group shows.
pub struct KeyStatus {
    pub title: String,
    pub subtitle: String,
    /// The status icon and its style class.
    pub icon: &'static str,
    pub tone: &'static str,
    /// Where Polar lists this device, for the group's description.
    pub device: String,
}

impl KeyGroup {
    fn new(title: &str) -> Self {
        let icon = gtk::Image::from_icon_name("object-select-symbolic");
        let hint = gtk::Label::builder()
            .css_classes(["dim-label", "monospace"])
            .valign(gtk::Align::Center)
            .selectable(false)
            .visible(false)
            .build();
        let row = adw::ActionRow::builder()
            .use_markup(false)
            .subtitle_lines(0)
            .build();
        row.add_prefix(&icon);
        row.add_suffix(&hint);
        let refresh = gtk::Button::builder()
            .icon_name("view-refresh-symbolic")
            .tooltip_text(tr("Refresh Status"))
            .valign(gtk::Align::Center)
            .build();
        refresh.add_css_class("flat");
        refresh.update_property(&[gtk::accessible::Property::Label(&tr("Refresh Status"))]);
        let refreshing = adw::Spinner::builder()
            .valign(gtk::Align::Center)
            .visible(false)
            .build();
        let suffix = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        suffix.append(&refresh);
        suffix.append(&refreshing);
        let deactivate = adw::ButtonRow::builder()
            .title(tr("Deactivate on This Device…"))
            .build();
        // Added, not set: the row's own style class must stay.
        deactivate.add_css_class("destructive-action");
        let group = adw::PreferencesGroup::builder()
            .title(title)
            .header_suffix(&suffix)
            .visible(false)
            .build();
        group.add(&row);
        group.add(&deactivate);
        Self {
            group,
            row,
            icon,
            hint,
            refresh,
            refreshing,
            deactivate,
        }
    }

    /// Shows the key's status, or hides the group while no key of its kind
    /// is activated.
    pub fn show(&self, status: Option<&KeyStatus>) {
        self.group.set_visible(status.is_some());
        let Some(status) = status else {
            self.show_hint(None);
            return;
        };
        self.row.set_title(&status.title);
        self.row.set_subtitle(&status.subtitle);
        self.icon.set_icon_name(Some(status.icon));
        self.icon.set_css_classes(&[status.tone]);
        self.group
            .set_description(Some(&plain_description(&status.device)));
    }

    pub fn show_hint(&self, hint: Option<&str>) {
        self.hint.set_label(hint.unwrap_or_default());
        self.hint.set_visible(hint.is_some());
        let description = hint.map(|hint| {
            tw_platform::i18n::tr_with("Key ending in {suffix}", &[("suffix", last_four(hint))])
        });
        match description {
            Some(description) => self
                .hint
                .update_property(&[gtk::accessible::Property::Label(&description)]),
            None => self.hint.reset_property(gtk::AccessibleProperty::Label),
        }
    }

    /// While a request about this key runs, its buttons wait.
    pub fn set_busy(&self, busy: bool, checking: bool) {
        self.refresh.set_visible(!checking);
        self.refreshing.set_visible(checking);
        self.refresh.set_sensitive(!busy);
        self.deactivate.set_sensitive(!busy);
    }
}

/// A group's description takes markup, and the name of a computer or user
/// may hold an `&` or a `<`, so the whole text is escaped.
fn plain_description(text: &str) -> gtk::glib::GString {
    gtk::glib::markup_escape_text(text)
}

fn last_four(hint: &str) -> &str {
    let start = hint
        .char_indices()
        .rev()
        .nth(3)
        .map_or(0, |(index, _)| index);
    &hint[start..]
}

pub struct LicensePage {
    pub page: adw::PreferencesPage,
    summary_icon: gtk::Image,
    summary_title: gtk::Label,
    summary_text: gtk::Label,
    pub key: adw::PasswordEntryRow,
    pub activate: gtk::Button,
    activating: adw::Spinner,
    notice: adw::ActionRow,
    notice_icon: gtk::Image,
    pub commercial: KeyGroup,
    pub supporter: KeyGroup,
    pub see_plans: adw::ActionRow,
    pub manage_purchases: adw::ActionRow,
}

impl LicensePage {
    pub fn new() -> Self {
        let summary_icon = gtk::Image::builder().pixel_size(48).build();
        let summary_title = gtk::Label::builder()
            .css_classes(["title-2"])
            .wrap(true)
            .justify(gtk::Justification::Center)
            .build();
        let summary_text = gtk::Label::builder()
            .css_classes(["dim-label"])
            .wrap(true)
            .justify(gtk::Justification::Center)
            .build();
        let summary = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(12)
            .margin_top(24)
            .margin_bottom(24)
            .margin_start(18)
            .margin_end(18)
            .build();
        summary.append(&summary_icon);
        summary.append(&summary_title);
        summary.append(&summary_text);
        let summary_group = adw::PreferencesGroup::new();
        summary_group.add(
            &adw::Bin::builder()
                .css_classes(["card"])
                .child(&summary)
                .build(),
        );

        let key = adw::PasswordEntryRow::builder()
            .title(tr("License Key"))
            .build();
        key.add_prefix(&gtk::Image::from_icon_name("dialog-password-symbolic"));
        let activate = gtk::Button::builder()
            .label(tr("Activate"))
            .valign(gtk::Align::Center)
            .sensitive(false)
            .build();
        activate.add_css_class("suggested-action");
        let activating = adw::Spinner::builder()
            .valign(gtk::Align::Center)
            .visible(false)
            .build();
        key.add_suffix(&activating);
        key.add_suffix(&activate);
        let notice_icon = gtk::Image::new();
        let notice = adw::ActionRow::builder()
            .use_markup(false)
            .title_lines(0)
            .visible(false)
            .build();
        notice.add_prefix(&notice_icon);
        let key_group = adw::PreferencesGroup::builder()
            .title(tr("License Key"))
            .description(tr(
                "Enter a commercial or supporter key from your purchase email. TypeWhisper detects which kind it is.",
            ))
            .build();
        key_group.add(&key);
        key_group.add(&notice);

        let commercial = KeyGroup::new(&tr("Commercial License"));
        let supporter = KeyGroup::new(&tr("Supporter"));

        let link = |title: &str, subtitle: &str| {
            let row = adw::ActionRow::builder()
                .title(title)
                .subtitle(subtitle)
                .use_markup(false)
                .activatable(true)
                .build();
            row.add_suffix(&gtk::Image::from_icon_name("adw-external-link-symbolic"));
            row
        };
        let see_plans = link(
            &tr("See Plans"),
            &tr(
                "Prices, lifetime licenses and what each plan includes, on the TypeWhisper website.",
            ),
        );
        let manage_purchases = link(
            &tr("Manage Purchases"),
            &tr("Subscriptions, invoices and your keys, in Polar's customer portal."),
        );
        let links = adw::PreferencesGroup::builder()
            .title(tr("Plans and Purchases"))
            .build();
        links.add(&see_plans);
        links.add(&manage_purchases);

        let page = adw::PreferencesPage::new();
        page.add(&summary_group);
        page.add(&key_group);
        page.add(&commercial.group);
        page.add(&supporter.group);
        page.add(&links);
        let page = Self {
            page,
            summary_icon,
            summary_title,
            summary_text,
            key,
            activate,
            activating,
            notice,
            notice_icon,
            commercial,
            supporter,
            see_plans,
            manage_purchases,
        };
        let activate = page.activate.clone();
        page.key.connect_changed(move |key| {
            activate.set_sensitive(!key.text().trim().is_empty());
        });
        page
    }

    pub fn show_summary(&self, summary: &Summary) {
        self.summary_icon.set_icon_name(Some(summary.icon));
        self.summary_icon.set_css_classes(&[summary.tone]);
        self.summary_title.set_label(&summary.title);
        self.summary_text.set_label(&summary.text);
    }

    /// Says how the last activation or deactivation went; `None` clears it.
    pub fn show_notice(&self, notice: Option<(&str, bool)>) {
        self.notice.set_visible(notice.is_some());
        if let Some((text, failed)) = notice {
            self.notice.set_title(text);
            let (icon, tone) = if failed {
                ("dialog-error-symbolic", "error")
            } else {
                ("object-select-symbolic", "success")
            };
            self.notice_icon.set_icon_name(Some(icon));
            self.notice_icon.set_css_classes(&[tone]);
        }
    }

    /// While a key is being activated, the field waits.
    pub fn set_activating(&self, activating: bool, busy: bool) {
        self.activating.set_visible(activating);
        self.activate.set_visible(!activating);
        self.key.set_sensitive(!busy);
        self.activate
            .set_sensitive(!busy && !self.key.text().trim().is_empty());
    }

    /// The key the user entered, without spaces around it.
    pub fn entered_key(&self) -> String {
        self.key.text().trim().to_owned()
    }

    pub fn clear_key(&self) {
        self.key.set_text("");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shows_the_device_description_as_plain_text() {
        assert_eq!(
            plain_description("Activated on this device as “workstation (R&D)”."),
            "Activated on this device as “workstation (R&amp;D)”."
        );
        assert_eq!(plain_description("<b>ada</b>"), "&lt;b&gt;ada&lt;/b&gt;");
    }

    #[test]
    fn names_the_last_four_characters_of_a_hint() {
        assert_eq!(last_four("TYPEWHISPER-••••-1A2B"), "1A2B");
        assert_eq!(last_four("••••"), "••••");
        assert_eq!(last_four("AB"), "AB");
    }
}
