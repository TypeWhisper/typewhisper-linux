//! Appearance: how the dictation indicator looks, where it shows and when, as
//! on macOS, with the Windows app's styles, six positions and result preview
//! duration. A sketch of the screen picks the position, in place of the
//! Windows app's editor window. The text of a dictation while the user
//! speaks has its own group: the engine that previews it and its size, as on
//! macOS, and where it shows, as on Windows.

use std::cell::Cell;
use std::time::Duration;

use adw::prelude::*;
use tw_platform::i18n::{n_, tr};

use super::show_full_choices;
use crate::indicator::{
    Content, LIVE_TEXT_LARGER, LIVE_TEXT_SIZE, Layout, LiveLook, POSITION_TITLES, POSITIONS,
    Placement, RESULT_DURATIONS, Screen, Style, Visibility, result_duration_index,
};

/// The engine chosen to preview the text, where it cannot: removed, without
/// a downloaded model, turned off, or one that does not run on this
/// computer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unavailable {
    /// Its plugin's name, or its ID once the plugin is gone.
    pub name: String,
    pub why: Why,
}

/// Why the engine chosen to preview the text cannot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    NotInstalled,
    NoModel,
    /// Turned off, or it does not run on this computer.
    Off,
    /// The managed settings do not allow it.
    NotAllowed,
}

/// How the dictation's engine shows the text while the user speaks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DictationLive {
    /// It runs on this computer and previews it.
    Local,
    /// Its model streams the text; no preview engine runs then.
    Streams,
    /// A service without a stream: only a preview engine of its own shows
    /// the text.
    Silent,
}

/// What the row of the preview engine says: why the engine chosen, if it
/// is `chosen`, does not preview, `why`, or what it does beside the
/// `dictation`'s engine.
fn engine_subtitle(why: Option<Why>, chosen: bool, dictation: DictationLive) -> String {
    // A model that streams sends its own text, and no preview engine runs.
    if dictation == DictationLive::Streams && (chosen || why.is_some()) {
        return tr(
            "Your dictation model streams its own live text. The chosen engine previews only dictations with a model that does not stream.",
        );
    }
    match why {
        Some(Why::NotInstalled) => {
            tr("The chosen engine is not installed, so no preview is shown.")
        }
        Some(Why::NoModel) => tr(
            "The chosen engine has no downloaded model, so no preview is shown. Download one on its engine page.",
        ),
        Some(Why::Off) => tr(
            "The chosen engine is turned off or does not run on this computer, so no preview is shown.",
        ),
        Some(Why::NotAllowed) => {
            tr("Your organization does not allow the chosen engine, so no preview is shown.")
        }
        None if chosen => tr(
            "The live preview runs on this engine while the final transcription still uses your dictation engine. A fast local engine avoids extra network requests while you speak.",
        ),
        None if dictation != DictationLive::Silent => String::new(),
        None => tr(
            "Your dictation engine has no live stream. So that your audio is not uploaded again every few seconds, no preview is shown. Choose a local engine to see one.",
        ),
    }
}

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
    /// The engine that previews it for a model that does not stream.
    pub live_engine: adw::ComboRow,
    /// The plugin IDs and titles of the engines it offers after "Match
    /// dictation engine", in its order.
    live_engines: std::cell::RefCell<Vec<(String, String)>>,
    pub live_size: adw::SpinRow,
    pub live_placement: adw::ComboRow,
    pub live_position: adw::ComboRow,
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

/// The engines the preview engine row offers after "Match dictation
/// engine", by ID and title: those that can preview, and after them the
/// `chosen` one where it cannot, as on macOS, so that "Match dictation
/// engine" stays a choice of its own.
fn live_choices(
    engines: &[(String, String)],
    chosen: &str,
    unavailable: Option<&Unavailable>,
) -> Vec<(String, String)> {
    let mut offered = engines.to_vec();
    if let Some(unavailable) = unavailable {
        let title = format!("{} ({})", unavailable.name, tr("not ready"));
        offered.push((chosen.to_owned(), title));
    }
    offered
}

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

        let live_engine = combo(
            &tr("Live preview engine"),
            "system-run-symbolic",
            &[tr("Match dictation engine")],
        );
        let live_size = adw::SpinRow::builder()
            .title(tr("Live transcript size"))
            .adjustment(&gtk::Adjustment::new(
                LIVE_TEXT_SIZE as f64,
                LIVE_TEXT_SIZE as f64,
                (LIVE_TEXT_SIZE + LIVE_TEXT_LARGER) as f64,
                1.0,
                1.0,
                0.0,
            ))
            .build();
        live_size.add_prefix(&gtk::Image::from_icon_name("format-text-larger-symbolic"));
        let live_placement = combo(
            &tr("Live text position"),
            "view-dual-symbolic",
            &Placement::ALL.map(|p| tr(p.title())),
        );
        let live_position = combo(
            &tr("Floating window position"),
            "view-grid-symbolic",
            &POSITION_TITLES.map(tr),
        );
        let live_group = adw::PreferencesGroup::builder()
            .title(tr("Live transcription"))
            .build();
        live_group.add(&live);
        live_group.add(&live_engine);
        live_group.add(&live_size);
        live_group.add(&live_placement);
        live_group.add(&live_position);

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
        page.add(&live_group);
        page.add(&capture_group);
        Self {
            page,
            status,
            style,
            visibility,
            result,
            live,
            live_engine,
            live_engines: std::cell::RefCell::default(),
            live_size,
            live_placement,
            live_position,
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

    /// Shows whether the indicator shows the text while the user speaks,
    /// and how. `engines` are the local engines that can preview it, by ID
    /// and name, `chosen` the ID of the one chosen or empty to match the
    /// dictation's engine, `unavailable` the chosen one where it cannot
    /// preview, and `dictation` how the dictation's engine shows its text.
    /// text itself: it runs on this computer, or its model streams. On
    /// `x11` nothing is beside an indicator, and the window manager places
    /// the floating window.
    #[allow(clippy::too_many_arguments)]
    pub fn show_live(
        &self,
        enabled: bool,
        look: &LiveLook,
        engines: &[(String, String)],
        chosen: &str,
        unavailable: Option<&Unavailable>,
        dictation: DictationLive,
        x11: bool,
    ) {
        self.showing.set(true);
        self.live.set_active(enabled);
        let offered = live_choices(engines, chosen, unavailable);
        if *self.live_engines.borrow() != offered {
            let mut titles = vec![tr("Match dictation engine")];
            titles.extend(offered.iter().map(|(_, title)| title.clone()));
            let titles: Vec<&str> = titles.iter().map(String::as_str).collect();
            self.live_engine
                .set_model(Some(&gtk::StringList::new(&titles)));
            *self.live_engines.borrow_mut() = offered;
        }
        let index = self
            .live_engines
            .borrow()
            .iter()
            .position(|(id, _)| id == chosen)
            .map_or(0, |found| found + 1);
        self.live_engine.set_selected(index as u32);
        self.live_engine.set_subtitle(&engine_subtitle(
            unavailable.map(|u| u.why),
            index > 0,
            dictation,
        ));
        self.live_size.set_value(look.font_size() as f64);
        let floating = look.placement == Placement::Floating;
        self.live_placement.set_selected(u32::from(floating));
        self.live_placement.set_subtitle(&match (x11, floating) {
            (true, false) => tr("X11 has no indicator. Choose Floating window to see the text."),
            (true, true) => tr("On X11 the window manager places the window, and you can move it."),
            (false, _) => String::new(),
        });
        self.live_position.set_selected(look.position as u32);
        // On X11 the window manager places the window.
        self.live_position.set_visible(floating && !x11);
        for row in [
            self.live_engine.upcast_ref::<gtk::Widget>(),
            self.live_size.upcast_ref(),
            self.live_placement.upcast_ref(),
            self.live_position.upcast_ref(),
        ] {
            row.set_sensitive(enabled);
        }
        self.showing.set(false);
    }

    /// The engine chosen to preview the text: a plugin ID, or empty to
    /// match the dictation's engine.
    pub fn chosen_live_engine(&self) -> String {
        let index = self.live_engine.selected() as usize;
        index
            .checked_sub(1)
            .and_then(|index| {
                self.live_engines
                    .borrow()
                    .get(index)
                    .map(|(id, _)| id.clone())
            })
            .unwrap_or_default()
    }

    /// The look of the text as the rows set it.
    pub fn chosen_live_look(&self) -> LiveLook {
        let size = self.live_size.value().round() as i64;
        LiveLook {
            larger: (size - LIVE_TEXT_SIZE).clamp(0, LIVE_TEXT_LARGER),
            placement: Placement::ALL
                .get(self.live_placement.selected() as usize)
                .copied()
                .unwrap_or_default(),
            position: (self.live_position.selected() as usize).min(POSITIONS.len() - 1),
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dictation_model_that_streams_uses_no_preview_engine() {
        let streams = engine_subtitle(None, true, DictationLive::Streams);
        assert!(streams.contains("streams its own live text"));
        // Also a chosen engine that could not preview is not used then.
        let no_model = engine_subtitle(Some(Why::NoModel), true, DictationLive::Streams);
        assert_eq!(no_model, streams);
        assert!(engine_subtitle(None, false, DictationLive::Streams).is_empty());
        let local = engine_subtitle(None, true, DictationLive::Local);
        assert!(local.contains("runs on this engine"));
        let silent = engine_subtitle(None, false, DictationLive::Silent);
        assert!(silent.contains("no live stream"));
    }

    #[test]
    fn an_unavailable_engine_is_a_choice_of_its_own() {
        let engines = [(
            "com.typewhisper.parakeet".to_owned(),
            "NVIDIA Parakeet".to_owned(),
        )];
        assert_eq!(live_choices(&engines, "", None), engines);
        let gone = Unavailable {
            name: "com.example.gone".into(),
            why: Why::NotInstalled,
        };
        let offered = live_choices(&engines, "com.example.gone", Some(&gone));
        assert_eq!(offered.len(), 2);
        assert_eq!(offered[0], engines[0]);
        // After "Match dictation engine" and the engines that can preview,
        // so that choosing "Match dictation engine" changes the choice.
        assert_eq!(offered[1].0, "com.example.gone");
        assert_eq!(offered[1].1, "com.example.gone (not ready)");
    }
}
