//! Appearance: how the dictation indicator looks, where it shows and when, as
//! on macOS, with the Windows app's styles, six positions and result preview
//! duration. A sketch of the screen picks the position, in place of the
//! Windows app's editor window.

use std::cell::Cell;
use std::time::Duration;

use adw::prelude::*;
use tw_platform::i18n::{n_, tr};

use super::show_full_choices;
use crate::indicator::{
    Content, Layout, POSITION_TITLES, POSITIONS, RESULT_DURATIONS, Screen, Style, Visibility,
    result_duration_index,
};

/// What the page says about the indicator on this desktop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Support {
    /// The overlay or an up-to-date GNOME Shell extension draws it.
    Full,
    /// The GNOME Shell extension draws it as it did before these settings.
    OldExtension,
    /// Nothing draws it: GNOME without the extension, or X11.
    None,
}

pub struct AppearancePage {
    pub page: adw::PreferencesPage,
    /// Says when the settings do not apply here.
    status: adw::ActionRow,
    pub style: adw::ComboRow,
    pub visibility: adw::ComboRow,
    pub result: adw::ComboRow,
    /// Whether the indicator shows the text while the user speaks.
    pub live: adw::SwitchRow,
    /// In the order of [`POSITIONS`].
    pub positions: Vec<gtk::ToggleButton>,
    position_title: gtk::Label,
    pub screen: adw::ComboRow,
    pub left: adw::ComboRow,
    pub right: adw::ComboRow,
    pub swap: gtk::Button,
    pub reset: gtk::Button,
    /// Shows only where the desktop can leave the indicator out of captures.
    capture_group: adw::PreferencesGroup,
    pub capture: adw::SwitchRow,
    /// Set while the app itself fills the rows, so that only the user's
    /// changes count.
    showing: Cell<bool>,
}

fn combo(title: &str, icon: &str, choices: &[String]) -> adw::ComboRow {
    let choices: Vec<&str> = choices.iter().map(String::as_str).collect();
    let row = adw::ComboRow::builder()
        .title(title)
        .model(&gtk::StringList::new(&choices))
        .use_subtitle(false)
        .build();
    row.add_prefix(&gtk::Image::from_icon_name(icon));
    show_full_choices(&row);
    row
}

fn content_titles() -> Vec<String> {
    Content::ALL.iter().map(|c| tr(c.title())).collect()
}

/// The choices of Result Preview Duration, as on Windows, in the order of
/// [`RESULT_DURATIONS`].
const DURATION_TITLES: [&str; 7] = [
    n_("Immediately"),
    n_("0.5 seconds"),
    n_("1 second"),
    n_("1.5 seconds"),
    n_("2 seconds"),
    n_("3 seconds"),
    n_("5 seconds"),
];

/// The sketch of the screen and its places, in the colors of the window.
const CSS: &str = "
.tw-screen {
  padding: 8px;
  border-radius: 10px;
  border: 1px solid color-mix(in srgb, currentColor 15%, transparent);
  background-color: color-mix(in srgb, currentColor 5%, transparent);
}
.tw-spot-button { padding: 6px; min-width: 0; min-height: 0; }
.tw-spot {
  min-width: 44px;
  min-height: 12px;
  border-radius: 6px;
  background-color: color-mix(in srgb, currentColor 25%, transparent);
}
.tw-spot-button:checked .tw-spot { background-color: var(--accent-bg-color); }
";

impl AppearancePage {
    pub fn new() -> Self {
        let css = gtk::CssProvider::new();
        css.load_from_string(CSS);
        if let Some(display) = gtk::gdk::Display::default() {
            gtk::style_context_add_provider_for_display(
                &display,
                &css,
                gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
            );
        }
        let status = adw::ActionRow::builder()
            .use_markup(false)
            .visible(false)
            .css_classes(["tw-disconnected"])
            .build();
        status.add_prefix(&gtk::Image::from_icon_name("dialog-warning-symbolic"));

        let style = combo(
            &tr("Style"),
            "view-paged-symbolic",
            &Style::ALL.map(|s| tr(s.title())),
        );
        let visibility = combo(
            &tr("Visibility"),
            "view-reveal-symbolic",
            &Visibility::ALL.map(|v| tr(v.title())),
        );
        let result = combo(
            &tr("Result Preview Duration"),
            "preferences-system-time-symbolic",
            &DURATION_TITLES.map(tr),
        );
        result.set_subtitle(&tr(
            "How long the indicator shows that the text was inserted.",
        ));
        let live = super::switch_row(
            &tr("Show live transcript preview"),
            &tr(
                "When disabled, TypeWhisper skips live transcript requests for the indicator and only runs the final transcription after you stop recording.",
            ),
            "media-view-subtitles-symbolic",
        );
        let indicator = adw::PreferencesGroup::builder()
            .title(tr("Indicator"))
            .description(tr(
                "While this page is open, the indicator shows a preview.",
            ))
            .build();
        indicator.add(&status);
        indicator.add(&style);
        indicator.add(&visibility);
        indicator.add(&result);
        indicator.add(&live);

        let (position_row, positions, position_title) = position_row();
        let screen = combo(
            &tr("Display"),
            "video-display-symbolic",
            &Screen::ALL.map(|s| tr(s.title())),
        );
        let left = combo(&tr("Left Side"), "go-first-symbolic", &content_titles());
        let right = combo(&tr("Right Side"), "go-last-symbolic", &content_titles());
        let swap = gtk::Button::builder()
            .label(tr("Swap Left and Right"))
            .build();
        let reset = gtk::Button::builder().label(tr("Reset Layout")).build();
        let buttons = gtk::Box::builder()
            .spacing(12)
            .halign(gtk::Align::End)
            .margin_top(12)
            .build();
        buttons.append(&swap);
        buttons.append(&reset);
        let layout = adw::PreferencesGroup::builder().title(tr("Layout")).build();
        layout.add(&position_row);
        layout.add(&screen);
        layout.add(&left);
        layout.add(&right);
        // Widgets that are not rows go below the list.
        layout.add(&buttons);

        let capture = super::switch_row(
            &tr("Show indicator in screen recordings and screen shares"),
            &tr(
                "Turn this off to hide the indicator from supported capture apps while keeping it visible on your display.",
            ),
            "camera-video-symbolic",
        );
        let capture_group = adw::PreferencesGroup::builder()
            .title(tr("Screen Recording"))
            .visible(false)
            .build();
        capture_group.add(&capture);

        let page = adw::PreferencesPage::new();
        page.add(&indicator);
        page.add(&layout);
        page.add(&capture_group);
        Self {
            page,
            status,
            style,
            visibility,
            result,
            live,
            positions,
            position_title,
            screen,
            left,
            right,
            swap,
            reset,
            capture_group,
            capture,
            showing: Cell::new(false),
        }
    }

    /// True while the app fills the rows.
    pub fn showing(&self) -> bool {
        self.showing.get()
    }

    /// Shows the settings as they are.
    pub fn show(&self, layout: &Layout, visibility: Visibility, result: Duration) {
        self.showing.set(true);
        let index = |found: Option<usize>| found.unwrap_or_default() as u32;
        self.style
            .set_selected(index(Style::ALL.iter().position(|s| *s == layout.style)));
        self.style.set_subtitle(&tr(layout.style.description()));
        self.visibility
            .set_selected(index(Visibility::ALL.iter().position(|v| *v == visibility)));
        self.visibility.set_subtitle(&match visibility {
            Visibility::Always => tr("Also shows between dictations."),
            Visibility::DuringActivity => tr("Shows while a dictation runs."),
            Visibility::Never => tr("Shows only errors and text copied to the clipboard."),
        });
        self.result
            .set_selected(result_duration_index(result) as u32);
        let position = layout.position();
        for (index, button) in self.positions.iter().enumerate() {
            button.set_active(index == position);
        }
        self.position_title
            .set_label(&tr(POSITION_TITLES[position]));
        self.screen
            .set_selected(index(Screen::ALL.iter().position(|s| *s == layout.screen)));
        self.screen.set_subtitle(&match layout.screen {
            Screen::Active => tr("Where you work, picked when the indicator appears."),
            Screen::Primary => tr("The screen the desktop names as primary."),
        });
        let content = |c: Content| index(Content::ALL.iter().position(|a| *a == c));
        self.left.set_selected(content(layout.left));
        self.right.set_selected(content(layout.right));
        let has_left = layout.style.has_left();
        self.left.set_sensitive(has_left);
        self.left.set_subtitle(&if has_left {
            String::new()
        } else {
            tr("Minimal shows only the right side.")
        });
        self.swap.set_sensitive(has_left);
        self.showing.set(false);
    }

    /// Shows whether the indicator shows the text while the user speaks.
    pub fn show_live(&self, enabled: bool) {
        self.showing.set(true);
        self.live.set_active(enabled);
        self.showing.set(false);
    }

    /// Shows the switch for screen captures, where the desktop can leave the
    /// indicator out of them.
    pub fn show_capture(&self, visible_in_captures: bool) {
        self.showing.set(true);
        self.capture.set_active(visible_in_captures);
        self.capture_group.set_visible(true);
        self.showing.set(false);
    }

    /// Says whether the settings apply on this desktop.
    pub fn show_support(&self, support: Support) {
        let (title, subtitle) = match support {
            Support::Full => {
                self.status.set_visible(false);
                return;
            }
            Support::OldExtension => (
                tr("The GNOME Shell extension needs an update"),
                tr("Until then, the indicator keeps its old look and ignores these settings."),
            ),
            Support::None => (
                tr("No indicator on this desktop"),
                tr("On GNOME, the TypeWhisper GNOME Shell extension shows the indicator."),
            ),
        };
        self.status.set_title(&title);
        self.status.set_subtitle(&subtitle);
        self.status.set_visible(true);
    }

    pub fn chosen_style(&self) -> Style {
        Style::ALL
            .get(self.style.selected() as usize)
            .copied()
            .unwrap_or_default()
    }

    pub fn chosen_visibility(&self) -> Visibility {
        Visibility::ALL
            .get(self.visibility.selected() as usize)
            .copied()
            .unwrap_or_default()
    }

    pub fn chosen_result(&self) -> i64 {
        RESULT_DURATIONS
            .get(self.result.selected() as usize)
            .copied()
            .unwrap_or(1500)
    }

    pub fn chosen_screen(&self) -> Screen {
        Screen::ALL
            .get(self.screen.selected() as usize)
            .copied()
            .unwrap_or_default()
    }

    /// The content picked for the left side, or the right one.
    pub fn chosen_content(&self, left: bool) -> Content {
        let row = if left { &self.left } else { &self.right };
        Content::ALL
            .get(row.selected() as usize)
            .copied()
            .unwrap_or(Content::None)
    }
}

/// "Position", with a sketch of the screen and a button at each of the six
/// places, which the keyboard reaches in reading order.
fn position_row() -> (adw::PreferencesRow, Vec<gtk::ToggleButton>, gtk::Label) {
    let title = gtk::Label::builder()
        .label(tr("Position"))
        .xalign(0.0)
        .hexpand(true)
        .build();
    let chosen = gtk::Label::builder()
        .xalign(1.0)
        .css_classes(["dim-label"])
        .build();
    let header = gtk::Box::builder().spacing(12).build();
    header.append(&gtk::Image::from_icon_name("view-grid-symbolic"));
    header.append(&title);
    header.append(&chosen);

    let mut buttons: Vec<gtk::ToggleButton> = Vec::with_capacity(POSITIONS.len());
    let rows = [
        gtk::Box::new(gtk::Orientation::Horizontal, 0),
        gtk::Box::new(gtk::Orientation::Horizontal, 0),
    ];
    for (index, name) in POSITION_TITLES.iter().enumerate() {
        let spot = gtk::Box::builder()
            .css_classes(["tw-spot"])
            .halign(gtk::Align::Center)
            .valign(gtk::Align::Center)
            .build();
        let button = gtk::ToggleButton::builder()
            .child(&spot)
            .tooltip_text(tr(name))
            .css_classes(["flat", "tw-spot-button"])
            .hexpand(true)
            .halign(match index % 3 {
                0 => gtk::Align::Start,
                1 => gtk::Align::Center,
                _ => gtk::Align::End,
            })
            .build();
        button.update_property(&[gtk::accessible::Property::Label(&tr(name))]);
        if let Some(first) = buttons.first() {
            button.set_group(Some(first));
        }
        rows[index / 3].append(&button);
        buttons.push(button);
    }
    // A group of the six positions, which screen readers name "Position".
    let screen = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .accessible_role(gtk::AccessibleRole::Group)
        .css_classes(["tw-screen"])
        .width_request(260)
        .height_request(150)
        .halign(gtk::Align::Center)
        .build();
    let [top, bottom] = rows;
    let middle = gtk::Box::builder().vexpand(true).build();
    screen.append(&top);
    screen.append(&middle);
    screen.append(&bottom);
    screen.update_property(&[gtk::accessible::Property::Label(&tr("Position"))]);

    let content = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(12)
        .margin_top(12)
        .margin_bottom(12)
        .margin_start(12)
        .margin_end(12)
        .build();
    content.append(&header);
    content.append(&screen);
    let row = adw::PreferencesRow::builder()
        .title(tr("Position"))
        .activatable(false)
        .focusable(false)
        .child(&content)
        .build();
    (row, buttons, chosen)
}
