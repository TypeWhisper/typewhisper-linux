//! How the dictation indicator looks and when it shows, as the user sets it on
//! Appearance. The settings use the macOS app's keys and values where it has
//! them, see [`tw_platform::settings::INDICATOR_STYLE`] and the keys after it.
//!
//! The GNOME Shell extension gets the layout as JSON, see [`protocol_json`];
//! the overlay on other desktops takes the same [`Layout`] and [`Details`].

use std::path::{Path, PathBuf};
use std::time::Duration;

use gtk::glib;
use serde_json::{Value, json};
use tw_platform::i18n::n_;
use tw_platform::settings::{self, Settings};

/// The looks of the indicator, as the Windows app names them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Style {
    /// The pill the macOS app calls Overlay.
    #[default]
    Standard,
    /// A slimmer pill with the same content.
    Compact,
    /// A small capsule with the status and the right side only.
    Minimal,
}

impl Style {
    pub const ALL: [Self; 3] = [Self::Standard, Self::Compact, Self::Minimal];

    /// The macOS `notch` and unknown values show as the standard pill.
    fn from_value(value: Option<&str>) -> Self {
        match value {
            Some("compact") => Self::Compact,
            Some("minimal") => Self::Minimal,
            _ => Self::Standard,
        }
    }

    /// The stored value.
    pub fn value(self) -> &'static str {
        match self {
            Self::Standard => "overlay",
            Self::Compact => "compact",
            Self::Minimal => "minimal",
        }
    }

    /// The name in the extension's protocol, also the overlay's style class.
    pub fn name(self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::Compact => "compact",
            Self::Minimal => "minimal",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::Standard => n_("Standard"),
            Self::Compact => n_("Compact"),
            Self::Minimal => n_("Minimal"),
        }
    }

    /// What the style shows.
    pub fn description(self) -> &'static str {
        match self {
            Self::Standard => n_("A pill with the status, the time and the waveform."),
            Self::Compact => n_("A slimmer pill with the same content."),
            Self::Minimal => n_("Only the status and the right side, in a small capsule."),
        }
    }

    /// Minimal has no left side, as on macOS.
    pub fn has_left(self) -> bool {
        self != Self::Minimal
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Edge {
    Top,
    #[default]
    Bottom,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Alignment {
    Left,
    #[default]
    Center,
    Right,
}

/// The screen the indicator shows on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Screen {
    /// Where the user works: the focused window's screen on GNOME, the one
    /// the compositor counts as active on others.
    #[default]
    Active,
    Primary,
}

impl Screen {
    pub const ALL: [Self; 2] = [Self::Active, Self::Primary];

    /// The macOS `builtInScreen` and unknown values count as active.
    fn from_value(value: Option<&str>) -> Self {
        match value {
            Some("primaryScreen") => Self::Primary,
            _ => Self::Active,
        }
    }

    fn value(self) -> &'static str {
        match self {
            Self::Active => "activeScreen",
            Self::Primary => "primaryScreen",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::Active => n_("Active Screen"),
            Self::Primary => n_("Primary Screen"),
        }
    }
}

/// What one side of the indicator shows while recording.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Content {
    /// The pulsing red dot.
    Indicator,
    Timer,
    Waveform,
    /// The name of the workflow that runs, the macOS `profile`.
    Workflow,
    /// The name of the model that transcribes.
    Model,
    /// The icon and name of the app the text goes to.
    App,
    None,
}

impl Content {
    /// In the order of the macOS pickers, with App before None.
    pub const ALL: [Self; 7] = [
        Self::Indicator,
        Self::Timer,
        Self::Waveform,
        Self::Workflow,
        Self::Model,
        Self::App,
        Self::None,
    ];

    fn from_value(value: Option<&str>, default: Self) -> Self {
        match value {
            Some("indicator") => Self::Indicator,
            Some("timer") => Self::Timer,
            Some("waveform") => Self::Waveform,
            Some("profile") => Self::Workflow,
            Some("model") => Self::Model,
            Some("app") => Self::App,
            Some("none") => Self::None,
            _ => default,
        }
    }

    fn value(self) -> &'static str {
        match self {
            Self::Workflow => "profile",
            other => other.name(),
        }
    }

    /// The name in the extension's protocol.
    pub fn name(self) -> &'static str {
        match self {
            Self::Indicator => "indicator",
            Self::Timer => "timer",
            Self::Waveform => "waveform",
            Self::Workflow => "workflow",
            Self::Model => "model",
            Self::App => "app",
            Self::None => "none",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::Indicator => n_("Recording Indicator"),
            Self::Timer => n_("Timer"),
            Self::Waveform => n_("Waveform"),
            Self::Workflow => n_("Workflow"),
            Self::Model => n_("Model"),
            Self::App => n_("App"),
            Self::None => n_("None"),
        }
    }
}

/// When the indicator shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Visibility {
    /// Also between dictations.
    Always,
    #[default]
    DuringActivity,
    /// Only errors and text that went to the clipboard instead.
    Never,
}

impl Visibility {
    pub const ALL: [Self; 3] = [Self::Always, Self::DuringActivity, Self::Never];

    fn from_value(value: Option<&str>) -> Self {
        match value {
            Some("always") => Self::Always,
            Some("never") => Self::Never,
            _ => Self::DuringActivity,
        }
    }

    fn value(self) -> &'static str {
        match self {
            Self::Always => "always",
            Self::DuringActivity => "duringActivity",
            Self::Never => "never",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::Always => n_("Always visible"),
            Self::DuringActivity => n_("Only during activity"),
            Self::Never => n_("Never"),
        }
    }

    /// Whether the indicator shows the app's state `state`, other than
    /// `idle`. With `Never`, a failed dictation and text that was copied
    /// instead of inserted still show: otherwise nothing would say where the
    /// text went.
    pub fn shows(self, state: &str) -> bool {
        self != Self::Never || matches!(state, "error" | "copied")
    }
}

/// Where the indicator is and what it shows on its sides.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout {
    pub style: Style,
    pub edge: Edge,
    pub alignment: Alignment,
    pub screen: Screen,
    pub left: Content,
    pub right: Content,
}

impl Default for Layout {
    /// The indicator as before there were settings, the macOS defaults.
    fn default() -> Self {
        Self {
            style: Style::Standard,
            edge: Edge::Bottom,
            alignment: Alignment::Center,
            screen: Screen::Active,
            left: Content::Timer,
            right: Content::Waveform,
        }
    }
}

/// The six positions in reading order, as the position picker lays them out.
pub const POSITIONS: [(Edge, Alignment); 6] = [
    (Edge::Top, Alignment::Left),
    (Edge::Top, Alignment::Center),
    (Edge::Top, Alignment::Right),
    (Edge::Bottom, Alignment::Left),
    (Edge::Bottom, Alignment::Center),
    (Edge::Bottom, Alignment::Right),
];

/// The names of the positions, in the order of [`POSITIONS`].
pub const POSITION_TITLES: [&str; 6] = [
    n_("Top Left"),
    n_("Top Center"),
    n_("Top Right"),
    n_("Bottom Left"),
    n_("Bottom Center"),
    n_("Bottom Right"),
];

impl Layout {
    pub fn load(settings: &Settings) -> Self {
        let string = |key| settings.string(key);
        let defaults = Self::default();
        Self {
            style: Style::from_value(string(settings::INDICATOR_STYLE).as_deref()),
            edge: match string(settings::OVERLAY_POSITION).as_deref() {
                Some("top") => Edge::Top,
                _ => Edge::Bottom,
            },
            alignment: match string(settings::OVERLAY_ALIGNMENT).as_deref() {
                Some("left") => Alignment::Left,
                Some("right") => Alignment::Right,
                _ => Alignment::Center,
            },
            screen: Screen::from_value(string(settings::INDICATOR_DISPLAY).as_deref()),
            left: Content::from_value(
                string(settings::INDICATOR_LEFT_CONTENT).as_deref(),
                defaults.left,
            ),
            right: Content::from_value(
                string(settings::INDICATOR_RIGHT_CONTENT).as_deref(),
                defaults.right,
            ),
        }
    }

    /// The settings that store it.
    pub fn values(&self) -> Vec<(&'static str, Value)> {
        vec![
            (settings::INDICATOR_STYLE, self.style.value().into()),
            (
                settings::OVERLAY_POSITION,
                match self.edge {
                    Edge::Top => "top",
                    Edge::Bottom => "bottom",
                }
                .into(),
            ),
            (
                settings::OVERLAY_ALIGNMENT,
                match self.alignment {
                    Alignment::Left => "left",
                    Alignment::Center => "center",
                    Alignment::Right => "right",
                }
                .into(),
            ),
            (settings::INDICATOR_DISPLAY, self.screen.value().into()),
            (settings::INDICATOR_LEFT_CONTENT, self.left.value().into()),
            (settings::INDICATOR_RIGHT_CONTENT, self.right.value().into()),
        ]
    }

    /// Shows `content` on the left side, or on the right one. When the other
    /// side shows it already, the two swap, as in the Windows app.
    pub fn with_content(self, left: bool, content: Content) -> Self {
        let other = if left { self.right } else { self.left };
        if content != Content::None && content == other {
            return self.swapped();
        }
        if left {
            Self {
                left: content,
                ..self
            }
        } else {
            Self {
                right: content,
                ..self
            }
        }
    }

    pub fn swapped(self) -> Self {
        Self {
            left: self.right,
            right: self.left,
            ..self
        }
    }

    /// Back to the active screen, the bottom center and the default content,
    /// as Reset Layout does on Windows. The style stays.
    pub fn reset(self) -> Self {
        Self {
            style: self.style,
            ..Self::default()
        }
    }

    /// The position's place in [`POSITIONS`].
    pub fn position(&self) -> usize {
        POSITIONS
            .iter()
            .position(|p| *p == (self.edge, self.alignment))
            .unwrap_or(4)
    }

    pub fn with_position(self, index: usize) -> Self {
        let (edge, alignment) = POSITIONS.get(index).copied().unwrap_or_default();
        Self {
            edge,
            alignment,
            ..self
        }
    }

    /// The left side as it shows: Minimal has none.
    pub fn shown_left(&self) -> Content {
        if self.style.has_left() {
            self.left
        } else {
            Content::None
        }
    }
}

/// The app a dictation's text goes to, for the App content.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TargetApp {
    /// The ID GNOME Shell or KWin reported, such as `org.gnome.TextEditor`.
    pub id: String,
    pub name: String,
    /// Its icon as `gio::Icon::to_string` gives it, if the app has one.
    pub icon: Option<String>,
}

impl TargetApp {
    /// The app `id` with the name and icon of its desktop file, the first
    /// `applications/<id>.desktop` in `dirs`. KWin may report a window class
    /// such as `Firefox` or `zoom`, so the ID in lower case counts too, and
    /// last a desktop file whose name differs only in case, such as
    /// `Zoom.desktop`. Without a desktop file, the ID is the name.
    pub fn find(id: &str, dirs: &[PathBuf]) -> Self {
        let file = glib::KeyFile::new();
        let found = desktop_id(id)
            && ([id.to_owned(), id.to_lowercase()].iter().any(|name| {
                let path = Path::new("applications").join(format!("{name}.desktop"));
                file.load_from_dirs(path, dirs, glib::KeyFileFlags::NONE)
                    .is_ok()
            }) || other_case(id, dirs)
                .is_some_and(|path| file.load_from_file(path, glib::KeyFileFlags::NONE).is_ok()));
        let entry = |key| {
            found
                .then(|| file.locale_string("Desktop Entry", key, None).ok())
                .flatten()
        };
        Self {
            id: id.to_owned(),
            name: entry("Name")
                .filter(|name| !name.is_empty())
                .map_or_else(|| id.to_owned(), String::from),
            icon: entry("Icon")
                .filter(|icon| !icon.is_empty())
                .map(|icon| icon_name(&icon)),
        }
    }
}

/// Whether `id` can name a desktop file: letters, digits, `.`, `_` and `-`,
/// without `..`. The focused window names its own ID, also from a sandbox,
/// and it must not lead out of the folders: GLib looks for `kde-foo` also
/// as `kde/foo.desktop`, so `..-outside` would find `../outside.desktop`.
fn desktop_id(id: &str) -> bool {
    !id.is_empty()
        && !id.contains("..")
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// The first `applications/<name>.desktop` in `dirs` whose name is `id` in
/// other case.
fn other_case(id: &str, dirs: &[PathBuf]) -> Option<PathBuf> {
    dirs.iter().find_map(|dir| {
        std::fs::read_dir(dir.join("applications"))
            .ok()?
            .flatten()
            .find(|entry| {
                entry
                    .file_name()
                    .to_str()
                    .and_then(|name| name.strip_suffix(".desktop"))
                    .is_some_and(|name| desktop_id(name) && name.eq_ignore_ascii_case(id))
            })
            .map(|entry| entry.path())
    })
}

/// The icon of a desktop file as `gio::Icon::for_string` takes it: a path,
/// or a name from the icon theme, which some desktop files give with the
/// extension of a file.
fn icon_name(icon: &str) -> String {
    if Path::new(icon).is_absolute() {
        return icon.to_owned();
    }
    [".png", ".svg", ".xpm"]
        .iter()
        .find_map(|extension| icon.strip_suffix(extension))
        .unwrap_or(icon)
        .to_owned()
}

/// What the content of the sides names.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Details {
    pub model: String,
    pub workflow: String,
    pub app: Option<TargetApp>,
}

/// The layout and its details for the GNOME Shell extension, as JSON, with
/// the look of the live text and the floating card's `title`. An extension
/// without the feature `live-text-layout` leaves `liveText` out.
pub fn protocol_json(layout: &Layout, details: &Details, live: &LiveLook, title: &str) -> String {
    json!({
        "style": layout.style.name(),
        "position": edge_name(layout.edge),
        "alignment": alignment_name(layout.alignment),
        "screen": match layout.screen {
            Screen::Active => "active",
            Screen::Primary => "primary",
        },
        "left": layout.shown_left().name(),
        "right": layout.right.name(),
        "model": details.model,
        "workflow": details.workflow,
        "app": details.app.as_ref().map(|app| json!({
            "id": app.id,
            "name": app.name,
            "icon": app.icon,
        })),
        "liveText": live_json(live, title),
    })
    .to_string()
}

/// Where the text of a dictation shows while the user speaks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Placement {
    /// In a card beside the indicator.
    #[default]
    Attached,
    /// In a card of its own with a title, at one of the six positions, as
    /// the floating window on Windows.
    Floating,
}

impl Placement {
    pub const ALL: [Self; 2] = [Self::Attached, Self::Floating];

    /// The names on Windows.
    pub fn title(self) -> &'static str {
        match self {
            Self::Attached => n_("Attached to recording"),
            Self::Floating => n_("Floating window"),
        }
    }

    fn value(self) -> &'static str {
        match self {
            Self::Attached => "attached",
            Self::Floating => "floating",
        }
    }

    fn name(self) -> &'static str {
        self.value()
    }
}

/// The size of the text of a dictation while the user speaks, in pixels,
/// and how much larger the user may make it, as on macOS.
pub const LIVE_TEXT_SIZE: i64 = 13;
pub const LIVE_TEXT_LARGER: i64 = 8;

/// The names under which the floating card's positions are saved, in the
/// order of [`POSITIONS`].
const POSITION_VALUES: [&str; 6] = [
    "topLeft",
    "topCenter",
    "topRight",
    "bottomLeft",
    "bottomCenter",
    "bottomRight",
];

/// How the text of a dictation shows while the user speaks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LiveLook {
    /// Pixels added to [`LIVE_TEXT_SIZE`], up to [`LIVE_TEXT_LARGER`].
    pub larger: i64,
    pub placement: Placement,
    /// The floating card's place in [`POSITIONS`].
    pub position: usize,
}

impl Default for LiveLook {
    /// Beside the indicator; the floating card at the top right, away from
    /// the indicator's default place.
    fn default() -> Self {
        Self {
            larger: 0,
            placement: Placement::Attached,
            position: 2,
        }
    }
}

impl LiveLook {
    pub fn load(settings: &Settings) -> Self {
        let defaults = Self::default();
        let position = settings
            .string(settings::LIVE_TEXT_FLOATING_POSITION)
            .and_then(|value| POSITION_VALUES.iter().position(|v| *v == value))
            .unwrap_or(defaults.position);
        Self {
            larger: settings
                .integer(settings::INDICATOR_TRANSCRIPT_PREVIEW_FONT_SIZE_OFFSET)
                .unwrap_or(0)
                .clamp(0, LIVE_TEXT_LARGER),
            placement: match settings.string(settings::LIVE_TEXT_PLACEMENT).as_deref() {
                Some("floating") => Placement::Floating,
                _ => Placement::Attached,
            },
            position,
        }
    }

    /// The settings that store it.
    pub fn values(&self) -> Vec<(&'static str, Value)> {
        vec![
            (
                settings::INDICATOR_TRANSCRIPT_PREVIEW_FONT_SIZE_OFFSET,
                self.larger.into(),
            ),
            (settings::LIVE_TEXT_PLACEMENT, self.placement.value().into()),
            (
                settings::LIVE_TEXT_FLOATING_POSITION,
                POSITION_VALUES[self.position.min(5)].into(),
            ),
        ]
    }

    /// The size of the text, in pixels.
    pub fn font_size(&self) -> i64 {
        LIVE_TEXT_SIZE + self.larger.clamp(0, LIVE_TEXT_LARGER)
    }

    /// The floating card's edge and alignment.
    pub fn floating(&self) -> (Edge, Alignment) {
        POSITIONS
            .get(self.position)
            .copied()
            .unwrap_or(POSITIONS[2])
    }

    /// How many letters of the text show: about four lines beside the
    /// indicator and eight in the floating card, fewer of larger text.
    pub fn room(&self) -> usize {
        let letters = match self.placement {
            Placement::Attached => 200,
            Placement::Floating => 480,
        };
        letters * LIVE_TEXT_SIZE as usize / self.font_size() as usize
    }
}

/// The look of the text of a dictation while the user speaks, for the GNOME
/// Shell extension, with the floating card's `title`.
fn live_json(look: &LiveLook, title: &str) -> Value {
    let (edge, alignment) = look.floating();
    json!({
        "fontSize": look.font_size(),
        "placement": look.placement.name(),
        "position": edge_name(edge),
        "alignment": alignment_name(alignment),
        "title": title,
    })
}

fn edge_name(edge: Edge) -> &'static str {
    match edge {
        Edge::Top => "top",
        Edge::Bottom => "bottom",
    }
}

fn alignment_name(alignment: Alignment) -> &'static str {
    match alignment {
        Alignment::Left => "left",
        Alignment::Center => "center",
        Alignment::Right => "right",
    }
}

/// The choices for how long "Inserted" shows, in milliseconds, as on Windows.
pub const RESULT_DURATIONS: [i64; 7] = [0, 500, 1000, 1500, 2000, 3000, 5000];
const DEFAULT_RESULT_DURATION: i64 = 1500;

/// How long the indicator shows that a dictation was inserted.
pub fn result_duration(settings: &Settings) -> Duration {
    let millis = settings
        .integer(settings::RESULT_PREVIEW_MILLISECONDS)
        .unwrap_or(DEFAULT_RESULT_DURATION)
        .clamp(0, 5000);
    Duration::from_millis(millis as u64)
}

/// The choice of [`RESULT_DURATIONS`] closest to the saved duration.
pub fn result_duration_index(duration: Duration) -> usize {
    let millis = duration.as_millis() as i64;
    RESULT_DURATIONS
        .iter()
        .enumerate()
        .min_by_key(|(_, choice)| (**choice - millis).abs())
        .map_or(3, |(index, _)| index)
}

pub fn visibility(settings: &Settings) -> Visibility {
    Visibility::from_value(settings.string(settings::INDICATOR_VISIBILITY).as_deref())
}

pub fn visibility_value(visibility: Visibility) -> &'static str {
    visibility.value()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A folder of its own for a test, removed again when it ends.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            static COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let count = COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let dir =
                std::env::temp_dir().join(format!("tw-indicator-{}-{count}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Settings read from `values`; the tests only read them, so the file
    /// goes right away.
    fn settings(values: &str) -> Settings {
        let dir = TempDir::new();
        let path = dir.0.join("settings.json");
        std::fs::write(&path, values).unwrap();
        Settings::load_from(path)
    }

    #[test]
    fn reads_the_macos_values() {
        let layout = Layout::load(&settings(
            r#"{"indicatorStyle":"minimal","overlayPosition":"top",
                "notchIndicatorDisplay":"primaryScreen",
                "notchIndicatorLeftContent":"profile","notchIndicatorRightContent":"model"}"#,
        ));
        assert_eq!(layout.style, Style::Minimal);
        assert_eq!(layout.edge, Edge::Top);
        assert_eq!(layout.alignment, Alignment::Center);
        assert_eq!(layout.screen, Screen::Primary);
        assert_eq!(layout.left, Content::Workflow);
        assert_eq!(layout.right, Content::Model);
    }

    #[test]
    fn macos_styles_and_screens_without_a_linux_match_show_the_defaults() {
        let layout = Layout::load(&settings(
            r#"{"indicatorStyle":"notch","notchIndicatorDisplay":"builtInScreen",
                "notchIndicatorLeftContent":"clock"}"#,
        ));
        assert_eq!(layout, Layout::default());
    }

    #[test]
    fn values_round_trip() {
        let layout = Layout {
            style: Style::Compact,
            edge: Edge::Top,
            alignment: Alignment::Right,
            screen: Screen::Primary,
            left: Content::App,
            right: Content::Workflow,
        };
        let stored: serde_json::Map<String, Value> = layout
            .values()
            .into_iter()
            .map(|(key, value)| (key.to_owned(), value))
            .collect();
        let read = Layout::load(&settings(&Value::Object(stored.clone()).to_string()));
        assert_eq!(read, layout);
        assert_eq!(stored[settings::INDICATOR_RIGHT_CONTENT], "profile");
        assert_eq!(stored[settings::INDICATOR_STYLE], "compact");
    }

    #[test]
    fn the_same_content_on_both_sides_swaps_them() {
        let layout = Layout::default();
        let swapped = layout.with_content(true, Content::Waveform);
        assert_eq!(
            (swapped.left, swapped.right),
            (Content::Waveform, Content::Timer)
        );
        let both_empty = layout
            .with_content(true, Content::None)
            .with_content(false, Content::None);
        assert_eq!(
            (both_empty.left, both_empty.right),
            (Content::None, Content::None)
        );
        let model = layout.with_content(false, Content::Model);
        assert_eq!((model.left, model.right), (Content::Timer, Content::Model));
    }

    #[test]
    fn reset_keeps_the_style() {
        let layout = Layout {
            style: Style::Minimal,
            edge: Edge::Top,
            alignment: Alignment::Left,
            screen: Screen::Primary,
            left: Content::None,
            right: Content::App,
        };
        assert_eq!(
            layout.reset(),
            Layout {
                style: Style::Minimal,
                ..Layout::default()
            }
        );
    }

    #[test]
    fn positions_read_from_top_left_to_bottom_right() {
        let layout = Layout::default();
        assert_eq!(layout.position(), 4);
        let top_right = layout.with_position(2);
        assert_eq!(
            (top_right.edge, top_right.alignment),
            (Edge::Top, Alignment::Right)
        );
        assert_eq!(top_right.position(), 2);
    }

    #[test]
    fn minimal_shows_no_left_side() {
        let layout = Layout {
            style: Style::Minimal,
            ..Layout::default()
        };
        assert_eq!(layout.shown_left(), Content::None);
        let live = LiveLook::default();
        let json: Value =
            serde_json::from_str(&protocol_json(&layout, &Details::default(), &live, "")).unwrap();
        assert_eq!(json["left"], "none");
        assert_eq!(json["right"], "waveform");
        assert_eq!(json["style"], "minimal");
        assert_eq!(json["app"], Value::Null);
    }

    #[test]
    fn the_extension_gets_every_field_of_the_layout() {
        // Each field differs from the default, so that none can fall back to it.
        let layout = Layout {
            style: Style::Compact,
            edge: Edge::Top,
            alignment: Alignment::Right,
            screen: Screen::Primary,
            left: Content::App,
            right: Content::Workflow,
        };
        let details = Details {
            model: "Parakeet TDT 0.6B v3".to_owned(),
            workflow: "Polish Dictation".to_owned(),
            app: Some(TargetApp {
                id: "org.gnome.TextEditor".to_owned(),
                name: "Text Editor".to_owned(),
                icon: Some("org.gnome.TextEditor".to_owned()),
            }),
        };
        let live = LiveLook {
            larger: 4,
            placement: Placement::Floating,
            position: 3,
        };
        let json: Value =
            serde_json::from_str(&protocol_json(&layout, &details, &live, "LIVE TRANSCRIPT"))
                .unwrap();
        let expected: Value = serde_json::from_str(
            r#"{
                "style": "compact",
                "position": "top",
                "alignment": "right",
                "screen": "primary",
                "left": "app",
                "right": "workflow",
                "model": "Parakeet TDT 0.6B v3",
                "workflow": "Polish Dictation",
                "app": {
                    "id": "org.gnome.TextEditor",
                    "name": "Text Editor",
                    "icon": "org.gnome.TextEditor"
                },
                "liveText": {
                    "fontSize": 17,
                    "placement": "floating",
                    "position": "bottom",
                    "alignment": "left",
                    "title": "LIVE TRANSCRIPT"
                }
            }"#,
        )
        .unwrap();
        assert_eq!(json, expected);
    }

    #[test]
    fn the_live_text_look_is_saved_and_read_back() {
        let dir = TempDir::new();
        let mut settings = Settings::load_from(dir.0.join("settings.json"));
        assert_eq!(LiveLook::load(&settings), LiveLook::default());
        let look = LiveLook {
            larger: 8,
            placement: Placement::Floating,
            position: 5,
        };
        settings.set_values(look.values()).unwrap();
        assert_eq!(LiveLook::load(&settings), look);
        assert_eq!(look.font_size(), 21);
        assert_eq!(look.floating(), (Edge::Bottom, Alignment::Right));
        // Values from elsewhere stay within the range.
        settings
            .set_values(vec![
                (
                    settings::INDICATOR_TRANSCRIPT_PREVIEW_FONT_SIZE_OFFSET,
                    40.into(),
                ),
                (settings::LIVE_TEXT_FLOATING_POSITION, "middle".into()),
            ])
            .unwrap();
        let loaded = LiveLook::load(&settings);
        assert_eq!(loaded.larger, 8);
        assert_eq!(loaded.position, 2);
    }

    #[test]
    fn larger_live_text_shows_fewer_letters() {
        let attached = LiveLook::default();
        let floating = LiveLook {
            placement: Placement::Floating,
            ..attached
        };
        assert_eq!(attached.room(), 200);
        assert!(floating.room() > attached.room());
        let larger = LiveLook {
            larger: 8,
            ..floating
        };
        assert!(larger.room() < floating.room());
    }

    #[test]
    fn the_target_app_comes_from_its_desktop_file() {
        let dir = TempDir::new();
        let applications = dir.0.join("applications");
        std::fs::create_dir_all(&applications).unwrap();
        std::fs::write(
            applications.join("org.example.Editor.desktop"),
            "[Desktop Entry]\nType=Application\nName=Example Editor\nIcon=org.example.Editor\n",
        )
        .unwrap();
        std::fs::write(
            applications.join("firefox.desktop"),
            "[Desktop Entry]\nType=Application\nName=Firefox\nIcon=firefox.png\n",
        )
        .unwrap();
        std::fs::write(
            applications.join("Zoom.desktop"),
            "[Desktop Entry]\nType=Application\nName=Zoom Workplace\nIcon=Zoom\n",
        )
        .unwrap();
        std::fs::create_dir_all(applications.join("kde")).unwrap();
        std::fs::write(
            applications.join("kde").join("foo.desktop"),
            "[Desktop Entry]\nType=Application\nName=KDE Foo\nIcon=foo\n",
        )
        .unwrap();
        std::fs::write(
            dir.0.join("outside.desktop"),
            "[Desktop Entry]\nType=Application\nName=Outside\nIcon=outside\n",
        )
        .unwrap();
        let dirs = [dir.0.join("missing"), dir.0.clone()];

        let editor = TargetApp::find("org.example.Editor", &dirs);
        assert_eq!(editor.name, "Example Editor");
        assert_eq!(editor.icon.as_deref(), Some("org.example.Editor"));
        // A window class in other case, and an icon named with its extension.
        let firefox = TargetApp::find("Firefox", &dirs);
        assert_eq!(firefox.id, "Firefox");
        assert_eq!(firefox.icon.as_deref(), Some("firefox"));
        // A window class in lower case, with a desktop file in mixed case.
        let zoom = TargetApp::find("zoom", &dirs);
        assert_eq!(
            (zoom.id.as_str(), zoom.name.as_str()),
            ("zoom", "Zoom Workplace")
        );
        // GLib finds `kde-foo` in a folder of its own.
        assert_eq!(TargetApp::find("kde-foo", &dirs).name, "KDE Foo");
        // No desktop file, or an ID that would lead out of the folders.
        let unknown = TargetApp::find("org.example.Unknown", &dirs);
        assert_eq!(
            (unknown.name.as_str(), unknown.icon),
            ("org.example.Unknown", None)
        );
        for id in ["../outside", "..-outside"] {
            let app = TargetApp::find(id, &dirs);
            assert_eq!((app.name.as_str(), app.icon), (id, None), "{id}");
        }
    }

    #[test]
    fn never_still_shows_errors_and_copies() {
        assert!(Visibility::Never.shows("error"));
        assert!(Visibility::Never.shows("copied"));
        assert!(!Visibility::Never.shows("recording"));
        assert!(!Visibility::Never.shows("inserting"));
        assert!(Visibility::DuringActivity.shows("recording"));
        assert!(Visibility::Always.shows("cancelled"));
    }

    #[test]
    fn result_duration_defaults_to_one_and_a_half_seconds() {
        assert_eq!(
            result_duration(&settings("{}")),
            Duration::from_millis(1500)
        );
        assert_eq!(
            result_duration(&settings(r#"{"previewBubbleAutoHideMilliseconds":9000}"#)),
            Duration::from_secs(5)
        );
        assert_eq!(result_duration_index(Duration::from_millis(1500)), 3);
        assert_eq!(result_duration_index(Duration::from_millis(0)), 0);
        assert_eq!(result_duration_index(Duration::from_millis(2600)), 5);
    }
}
