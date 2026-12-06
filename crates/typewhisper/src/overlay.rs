//! The dictation indicator on compositors with wlr-layer-shell, such as KDE
//! Plasma, Sway and Hyprland.
//!
//! GNOME has no layer shell; there the GNOME Shell extension draws the
//! indicator from the `StateChanged` signal. This window draws the same dark
//! pill with the same states, as a layer surface above all windows that takes
//! neither the keyboard focus nor clicks. Its style, place and content follow
//! the [`Layout`] the user set on Appearance; a second surface shows the
//! notice card beside it, and a third the text of a dictation while the user
//! speaks, between the two, or as a card of its own with a title at the
//! position the user chose for it.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use gtk::prelude::*;
use gtk::{cairo, gdk, gio, glib};
use gtk4_layer_shell::{Edge as Anchor, KeyboardMode, Layer, LayerShell};

use crate::indicator::{
    Alignment, Content, Details, Edge, Layout, LiveLook, Placement, Screen, Style,
};
use crate::waveform::{self, BarModel};

/// Distance from the edge of the area that panels leave free.
const EDGE_INSET: i32 = 20;
/// Minimal sits closer to the edge, as on Windows.
const MINIMAL_EDGE_INSET: i32 = 8;
/// Distance from the left or right edge when aligned there.
const SIDE_INSET: i32 = 24;
/// Transparent room around the pill for its shadow.
const SHADOW_ROOM: i32 = 16;
/// Room between the indicator and the notice card, and the card with the
/// text so far.
const NOTICE_GAP: i32 = 8;
/// The width of the card with the text so far, in characters, beside the
/// indicator and on its own, where it is as wide as the floating window on
/// Windows.
const LIVE_CHARS: i32 = 44;
const FLOATING_LIVE_CHARS: i32 = 56;
/// How long a message may grow before it is cut off, in characters.
const MESSAGE_CHARS: i32 = 60;
/// How long a workflow or model name may grow, in characters.
const CHIP_CHARS: i32 = 24;
const APP_NAME_CHARS: i32 = 18;

/// The look of the GNOME Shell extension's `stylesheet.css`, in GTK's terms.
const CSS: &str = "
window.tw-overlay { background: none; }

/* A dark pill, the same in the light and dark style. */
.tw-indicator {
  background-color: rgba(0, 0, 0, 0.85);
  border: 1px solid rgba(255, 255, 255, 0.15);
  border-radius: 24px;
  min-width: 238px;
  min-height: 46px;
  padding: 0 20px;
  box-shadow: 0 5px 10px rgba(0, 0, 0, 0.3);
  color: #ffffff;
}

.tw-indicator.tw-state-error {
  min-width: 298px;
  border-color: rgba(255, 69, 58, 0.55);
}

/* Compact: a slimmer pill with the same content. */
.tw-indicator.tw-style-compact {
  min-width: 170px;
  min-height: 34px;
  border-radius: 18px;
  padding: 0 14px;
}

.tw-indicator.tw-style-compact.tw-state-error { min-width: 220px; }

/* Minimal: a small capsule that grows only for a message. */
.tw-indicator.tw-style-minimal {
  min-width: 0;
  min-height: 28px;
  border-radius: 14px;
  padding: 0 10px;
}

.tw-indicator.tw-style-minimal.tw-state-ready,
.tw-indicator.tw-style-minimal.tw-state-recording,
.tw-indicator.tw-style-minimal.tw-state-processing,
.tw-indicator.tw-style-minimal.tw-state-inserting { min-width: 8px; }

.tw-indicator.tw-style-minimal.tw-state-error { min-width: 0; }

@keyframes tw-pulse {
  from { opacity: 1; }
  to { opacity: 0.55; }
}

.tw-dot {
  min-width: 8px;
  min-height: 8px;
  border-radius: 4px;
  background-color: #ff453a;
  box-shadow: 0 0 6px rgba(255, 214, 10, 0.8);
  animation: tw-pulse 1s ease-in-out infinite alternate;
}

.tw-style-minimal .tw-dot {
  min-width: 6px;
  min-height: 6px;
  border-radius: 3px;
}

/* Between dictations, when the indicator always shows. */
.tw-dot.tw-ready {
  background-color: rgba(255, 255, 255, 0.4);
  box-shadow: none;
  animation: none;
}

.tw-icon.tw-inserting, .tw-icon.tw-copied { color: #32d74b; }
.tw-icon.tw-error { color: #ff453a; }
.tw-icon.tw-cancelled { color: rgba(255, 255, 255, 0.8); }

.tw-timer {
  font-size: 13px;
  font-weight: 500;
  font-feature-settings: \"tnum\";
  color: rgba(255, 255, 255, 0.8);
}

.tw-message {
  font-size: 13px;
  font-weight: 500;
  color: rgba(255, 255, 255, 0.92);
}

.tw-phase {
  font-size: 13px;
  color: rgba(255, 255, 255, 0.7);
}

/* The workflow or the model, as a chip. */
.tw-chip {
  font-size: 11px;
  font-weight: 500;
  padding: 2px 7px;
  border-radius: 999px;
  background-color: rgba(255, 255, 255, 0.14);
  color: #ffffff;
}

.tw-app-name {
  font-size: 12px;
  font-weight: 500;
  color: rgba(255, 255, 255, 0.85);
}

.tw-style-compact .tw-timer, .tw-style-compact .tw-message, .tw-style-compact .tw-phase,
.tw-style-minimal .tw-timer, .tw-style-minimal .tw-message, .tw-style-minimal .tw-phase {
  font-size: 12px;
}

/* The notice card, at the indicator's place, as on Windows. */
.tw-notice {
  background-color: rgba(0, 0, 0, 0.88);
  border: 1px solid rgba(255, 255, 255, 0.15);
  border-radius: 14px;
  padding: 12px 16px 10px 16px;
  box-shadow: 0 5px 10px rgba(0, 0, 0, 0.3);
  color: #ffffff;
}

.tw-notice-title {
  font-size: 12px;
  font-weight: 600;
  color: #ff9f0a;
}

.tw-notice-text {
  font-size: 13px;
  color: rgba(255, 255, 255, 0.92);
}

/* The text of a dictation while the user speaks. */
.tw-live {
  background-color: rgba(0, 0, 0, 0.85);
  border: 1px solid rgba(255, 255, 255, 0.15);
  border-radius: 14px;
  padding: 10px 14px;
  box-shadow: 0 5px 10px rgba(0, 0, 0, 0.3);
  color: #ffffff;
}

.tw-live-text {
  font-size: 13px;
  color: rgba(255, 255, 255, 0.92);
}

.tw-live-title {
  font-size: 11px;
  font-weight: 600;
  color: rgba(255, 255, 255, 0.6);
}

.tw-notice progressbar trough {
  min-height: 2px;
  background-color: rgba(255, 255, 255, 0.12);
  border-radius: 1px;
}

.tw-notice progressbar progress {
  min-height: 2px;
  background-color: #ff9f0a;
  border-radius: 1px;
}
";

/// The states the app sends; see `ShellBridge::set_state`.
const STATES: [&str; 7] = [
    "ready",
    "recording",
    "processing",
    "inserting",
    "copied",
    "error",
    "cancelled",
];

/// What the pill shows in a state, as in the GNOME Shell extension. Left:
/// what is happening (dot, spinner or icon), then while recording the left
/// side's content. Right: the step the app names while it works, or the
/// right side's content while recording.
#[derive(Debug, PartialEq)]
struct Parts {
    /// Style class of the pill.
    class: &'static str,
    /// The pulsing dot and the sides' content.
    recording: bool,
    /// The spinner and, on the right, the step.
    working: bool,
    /// The dimmed dot between dictations.
    ready: bool,
    /// The result icon and its style class.
    icon: Option<(&'static str, &'static str)>,
    /// The error message, which takes the room of the step.
    message: bool,
}

impl Parts {
    fn for_state(state: &str) -> Self {
        // A state from a newer app shows its text, like a step of processing.
        let state = if STATES.contains(&state) {
            state
        } else {
            "processing"
        };
        Self {
            class: match state {
                "ready" => "tw-state-ready",
                "recording" => "tw-state-recording",
                "inserting" => "tw-state-inserting",
                "copied" => "tw-state-copied",
                "error" => "tw-state-error",
                "cancelled" => "tw-state-cancelled",
                _ => "tw-state-processing",
            },
            recording: state == "recording",
            working: state == "processing",
            ready: state == "ready",
            icon: match state {
                "inserting" => Some(("object-select-symbolic", "tw-inserting")),
                "copied" => Some(("edit-copy-symbolic", "tw-copied")),
                "error" => Some(("dialog-error-symbolic", "tw-error")),
                "cancelled" => Some(("window-close-symbolic", "tw-cancelled")),
                _ => None,
            },
            message: matches!(state, "copied" | "error" | "cancelled"),
        }
    }
}

/// Whether `state` after `before` is the start of a dictation: recording,
/// after the indicator showed something else, such as the dimmed dot between
/// dictations or the last result.
fn begins_dictation(before: &str, state: &str) -> bool {
    Parts::for_state(state).recording && !Parts::for_state(before).recording
}

/// Minutes and seconds, as in `0:07` or `12:30`.
fn elapsed_label(elapsed: Duration) -> String {
    let seconds = elapsed.as_secs();
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

/// The gap between the parts of the pill in a style.
fn spacing(style: Style) -> i32 {
    match style {
        Style::Standard => 12,
        Style::Compact | Style::Minimal => 8,
    }
}

fn edge_inset(style: Style) -> i32 {
    match style {
        Style::Minimal => MINIMAL_EDGE_INSET,
        _ => EDGE_INSET,
    }
}

/// Anchors a layer surface at the layout's edge and alignment, `offset`
/// further from the edge.
fn anchor(window: &gtk::Window, layout: &Layout, offset: i32) {
    let top = layout.edge == Edge::Top;
    window.set_anchor(Anchor::Top, top);
    window.set_anchor(Anchor::Bottom, !top);
    window.set_anchor(Anchor::Left, layout.alignment == Alignment::Left);
    window.set_anchor(Anchor::Right, layout.alignment == Alignment::Right);
    let edge = edge_inset(layout.style) - SHADOW_ROOM + offset;
    window.set_margin(Anchor::Top, if top { edge } else { 0 });
    window.set_margin(Anchor::Bottom, if top { 0 } else { edge });
    window.set_margin(Anchor::Left, SIDE_INSET - SHADOW_ROOM);
    window.set_margin(Anchor::Right, SIDE_INSET - SHADOW_ROOM);
}

/// A layer surface above all windows that takes neither the keyboard focus
/// nor clicks, which go to the windows below, as with the Mac app's
/// indicator.
fn layer_window(namespace: &str, child: &impl IsA<gtk::Widget>) -> gtk::Window {
    // Not part of the application: GtkApplication would list it among its
    // windows, and activating the app presents the first of them. The
    // compositor closes a layer surface whose screen goes away; the window
    // then hides rather than going for good, and maps again on another
    // screen, see `Overlay::screens_changed`.
    let window = gtk::Window::builder()
        .css_classes(["tw-overlay"])
        .decorated(false)
        .resizable(false)
        .hide_on_close(true)
        .child(child)
        .build();
    window.init_layer_shell();
    window.set_namespace(Some(namespace));
    window.set_layer(Layer::Overlay);
    window.set_keyboard_mode(KeyboardMode::None);
    window.connect_realize(|window| {
        if let Some(surface) = window.surface() {
            surface.set_input_region(Some(&cairo::Region::create()));
        }
    });
    window
}

/// The screen the compositor put `window` on, as it told GTK, or `None` from
/// a map until it names the screen, see [`map_window`]. Once that screen is
/// gone, GTK no longer names it for the surface but guesses one from the
/// surface's position, which a layer surface does not have.
fn track_screen(window: &gtk::Window) -> Rc<RefCell<Option<gdk::Monitor>>> {
    let screen = Rc::new(RefCell::new(None));
    let tracked = Rc::clone(&screen);
    window.connect_realize(move |window| {
        if let Some(surface) = window.surface() {
            let tracked = Rc::clone(&tracked);
            surface.connect_enter_monitor(move |_, monitor| {
                tracked.replace(Some(monitor.clone()));
            });
        }
    });
    screen
}

/// Whether GDK knows a screen. GTK quits when a window maps without one
/// (gtk4-layer-shell issue 79), and KWin reports none while its only screen
/// sleeps, as its placeholder output is no output for clients.
fn has_screens() -> bool {
    gdk::Display::default().is_some_and(|display| display.monitors().n_items() > 0)
}

/// Whether the layer shell library maps `window` again itself when screens
/// come or go. From 1.1.1 on it does so for a surface without a screen of its
/// own, on the compositor's active screen; one that is set on a screen
/// follows only that screen.
fn follows_screens_itself(window: &gtk::Window) -> bool {
    let version = (
        gtk4_layer_shell::major_version(),
        gtk4_layer_shell::minor_version(),
        gtk4_layer_shell::micro_version(),
    );
    version >= (1, 1, 1) && window.monitor().is_none()
}

/// A visible surface whose screen went away. The compositor closed it, and a
/// layer shell library before 1.1.1 leaves it so.
fn lost_screen(window: &gtk::Window, screen: &RefCell<Option<gdk::Monitor>>) -> bool {
    window.is_visible()
        && !follows_screens_itself(window)
        && screen.borrow().as_ref().is_some_and(|m| !m.is_valid())
}

/// Maps `window` on `monitor`, or on the compositor's active screen without
/// one; a visible window maps again, as the compositor places a layer
/// surface only when it maps. Its screen is unknown until the compositor
/// names it.
fn map_window(
    window: &gtk::Window,
    screen: &RefCell<Option<gdk::Monitor>>,
    monitor: Option<&gdk::Monitor>,
) {
    window.set_visible(false);
    screen.replace(None);
    window.set_monitor(monitor);
    window.set_visible(true);
}

/// Whether a surface maps in [`Overlay::map_on_screen`]: one that shows maps
/// again when it is not on the screen the layout names, as the compositor
/// keeps it there otherwise, and one that is hidden when `show` asks for it.
fn maps_on_screen(visible: bool, show: bool, elsewhere: bool) -> bool {
    if visible { elsewhere } else { show }
}

/// Whether the card with the text so far shows: with the indicator, while
/// the running dictation has text.
fn live_card_shows(indicator: bool, text: &str) -> bool {
    indicator && !text.is_empty()
}

/// One side of the pill: a widget for each content, of which it shows one.
struct Slot {
    container: gtk::Box,
    dot: gtk::Box,
    timer: gtk::Label,
    waveform: gtk::DrawingArea,
    chip: gtk::Label,
    app: gtk::Box,
    app_icon: gtk::Image,
    app_name: gtk::Label,
}

impl Slot {
    fn new(heights: &Rc<Cell<[f64; waveform::BAR_COUNT]>>) -> Self {
        let dot = gtk::Box::builder()
            .css_classes(["tw-dot"])
            .valign(gtk::Align::Center)
            .build();
        let timer = gtk::Label::builder()
            .css_classes(["tw-timer"])
            .valign(gtk::Align::Center)
            .build();
        // Decoration: the pill's name already says that it records.
        let waveform = gtk::DrawingArea::builder()
            .content_width(waveform::WIDTH as i32)
            .content_height(waveform::MAX_HEIGHT as i32)
            .valign(gtk::Align::Center)
            .accessible_role(gtk::AccessibleRole::Presentation)
            .build();
        let drawn = Rc::clone(heights);
        waveform.set_draw_func(move |_, cr, _, height| {
            // White, as in the macOS app.
            let white = gdk::RGBA::new(1.0, 1.0, 1.0, 0.9);
            waveform::draw_bars(cr, f64::from(height), &drawn.get(), &white);
        });
        let chip = gtk::Label::builder()
            .css_classes(["tw-chip"])
            .valign(gtk::Align::Center)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .max_width_chars(CHIP_CHARS)
            .build();
        let app_icon = gtk::Image::builder()
            .pixel_size(16)
            .valign(gtk::Align::Center)
            .accessible_role(gtk::AccessibleRole::Presentation)
            .build();
        let app_name = gtk::Label::builder()
            .css_classes(["tw-app-name"])
            .valign(gtk::Align::Center)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .max_width_chars(APP_NAME_CHARS)
            .build();
        let app = gtk::Box::builder()
            .spacing(6)
            .valign(gtk::Align::Center)
            .build();
        app.append(&app_icon);
        app.append(&app_name);
        let container = gtk::Box::builder().valign(gtk::Align::Center).build();
        for child in [
            dot.upcast_ref::<gtk::Widget>(),
            timer.upcast_ref(),
            waveform.upcast_ref(),
            chip.upcast_ref(),
            app.upcast_ref(),
        ] {
            container.append(child);
        }
        Self {
            container,
            dot,
            timer,
            waveform,
            chip,
            app,
            app_icon,
            app_name,
        }
    }

    /// Shows `content`; the side stays empty when there is nothing to name,
    /// such as a workflow while none runs.
    fn show(&self, content: Content, details: &Details) {
        let text = match content {
            Content::Workflow => details.workflow.as_str(),
            Content::Model => details.model.as_str(),
            _ => "",
        };
        let chip = matches!(content, Content::Workflow | Content::Model) && !text.is_empty();
        let app = details.app.as_ref().filter(|_| content == Content::App);
        self.dot.set_visible(content == Content::Indicator);
        self.timer.set_visible(content == Content::Timer);
        self.waveform.set_visible(content == Content::Waveform);
        self.chip.set_visible(chip);
        self.chip.set_label(text);
        self.app.set_visible(app.is_some());
        if let Some(app) = app {
            self.app_name.set_label(&app.name);
            let icon = app
                .icon
                .as_deref()
                .and_then(|icon| gio::Icon::for_string(icon).ok());
            match icon {
                Some(icon) => self.app_icon.set_from_gicon(&icon),
                None => self
                    .app_icon
                    .set_icon_name(Some("application-x-executable-symbolic")),
            }
        }
        let shown = match content {
            Content::None => false,
            Content::Workflow | Content::Model => chip,
            Content::App => app.is_some(),
            _ => true,
        };
        self.container.set_visible(shown);
    }

    fn hide(&self) {
        self.container.set_visible(false);
    }
}

/// The card for notices, beside the indicator.
struct NoticeCard {
    window: gtk::Window,
    card: gtk::Box,
    title: gtk::Label,
    text: gtk::Label,
    countdown: gtk::ProgressBar,
    /// Counts the notices, so that a timer only ends its own.
    generation: Rc<Cell<u64>>,
    /// See [`track_screen`].
    screen: Rc<RefCell<Option<gdk::Monitor>>>,
}

impl NoticeCard {
    fn new() -> Self {
        let title = gtk::Label::builder()
            .css_classes(["tw-notice-title"])
            .xalign(0.0)
            .build();
        let text = gtk::Label::builder()
            .css_classes(["tw-notice-text"])
            .xalign(0.0)
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::WordChar)
            .max_width_chars(48)
            .width_chars(36)
            .build();
        let countdown = gtk::ProgressBar::builder()
            .fraction(1.0)
            .margin_top(8)
            .accessible_role(gtk::AccessibleRole::Presentation)
            .build();
        let card = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(4)
            .accessible_role(gtk::AccessibleRole::Alert)
            .css_classes(["tw-notice"])
            .margin_top(SHADOW_ROOM)
            .margin_bottom(SHADOW_ROOM)
            .margin_start(SHADOW_ROOM)
            .margin_end(SHADOW_ROOM)
            .build();
        card.append(&title);
        card.append(&text);
        card.append(&countdown);
        let window = layer_window("typewhisper-notice", &card);
        let screen = track_screen(&window);
        Self {
            window,
            card,
            title,
            text,
            countdown,
            generation: Rc::default(),
            screen,
        }
    }
}

/// The card with the text of a dictation so far, beside the indicator or on
/// its own.
struct LiveCard {
    window: gtk::Window,
    card: gtk::Box,
    title: gtk::Label,
    text: gtk::Label,
    /// See [`track_screen`].
    screen: Rc<RefCell<Option<gdk::Monitor>>>,
    look: Cell<LiveLook>,
}

impl LiveCard {
    fn new() -> Self {
        let title = gtk::Label::builder()
            .css_classes(["tw-live-title"])
            .xalign(0.0)
            .margin_bottom(4)
            .visible(false)
            .build();
        let text = gtk::Label::builder()
            .css_classes(["tw-live-text"])
            .xalign(0.0)
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::WordChar)
            .width_chars(LIVE_CHARS)
            .max_width_chars(LIVE_CHARS)
            .build();
        let card = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .css_classes(["tw-live"])
            .margin_top(SHADOW_ROOM)
            .margin_bottom(SHADOW_ROOM)
            .margin_start(SHADOW_ROOM)
            .margin_end(SHADOW_ROOM)
            .build();
        card.append(&title);
        card.append(&text);
        let window = layer_window("typewhisper-live-text", &card);
        let screen = track_screen(&window);
        Self {
            window,
            card,
            title,
            text,
            screen,
            look: Cell::new(LiveLook::default()),
        }
    }

    /// A card of its own, apart from the indicator.
    fn floating(&self) -> bool {
        self.look.get().placement == Placement::Floating
    }

    /// The layout the card is anchored by when it is on its own: the
    /// indicator's screen, at its own position.
    fn floating_layout(&self, indicator: &Layout) -> Layout {
        let (edge, alignment) = self.look.get().floating();
        Layout {
            style: Style::Standard,
            edge,
            alignment,
            ..*indicator
        }
    }

    /// Its height for the text it has now, also before it was drawn.
    fn height(&self) -> i32 {
        self.card.measure(gtk::Orientation::Vertical, -1).1
    }
}

pub struct Overlay {
    window: gtk::Window,
    pill: gtk::Box,
    dot: gtk::Box,
    ready: gtk::Box,
    spinner: adw::Spinner,
    icon: gtk::Image,
    left: Slot,
    message: gtk::Label,
    spacer: gtk::Box,
    phase: gtk::Label,
    right: Slot,
    /// The latest input level, from 0 to 1.
    level: Rc<Cell<f64>>,
    /// The waveform's bar heights, which both sides draw.
    heights: Rc<Cell<[f64; waveform::BAR_COUNT]>>,
    /// Updates the elapsed time while recording.
    ticker: RefCell<Option<glib::SourceId>>,
    /// Moves the waveform's bars on every frame while recording.
    bars: RefCell<Option<gtk::TickCallbackId>>,
    /// The state and text shown, for a warning that comes and goes.
    shown: RefCell<(String, String)>,
    /// The app sent a state other than `idle`. Without a screen, the
    /// indicator waits for one.
    wanted: Cell<bool>,
    /// See [`track_screen`].
    screen: Rc<RefCell<Option<gdk::Monitor>>>,
    warning: RefCell<String>,
    layout: Cell<Layout>,
    details: RefCell<Details>,
    /// The connector name of the primary output, where the compositor names
    /// one, see `crate::output_order`.
    primary: RefCell<Option<String>>,
    notice: NoticeCard,
    live: LiveCard,
}

impl Overlay {
    /// `None` when the compositor has no layer shell, as on GNOME and X11.
    pub fn new() -> Option<Self> {
        let display = gdk::Display::default()?;
        // gtk-layer-shell asks for the Wayland display with an assertion,
        // which logs a CRITICAL on X11 before it says it has no layer shell.
        if display.type_().name() != "GdkWaylandDisplay" || !gtk4_layer_shell::is_supported() {
            return None;
        }
        let css = gtk::CssProvider::new();
        css.load_from_string(CSS);
        gtk::style_context_add_provider_for_display(
            &display,
            &css,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );

        let dot = gtk::Box::builder()
            .css_classes(["tw-dot"])
            .valign(gtk::Align::Center)
            .build();
        let ready = gtk::Box::builder()
            .css_classes(["tw-dot", "tw-ready"])
            .valign(gtk::Align::Center)
            .build();
        let spinner = adw::Spinner::builder()
            .width_request(16)
            .height_request(16)
            .valign(gtk::Align::Center)
            .build();
        let icon = gtk::Image::builder()
            .pixel_size(16)
            .valign(gtk::Align::Center)
            .build();
        let heights = Rc::new(Cell::new([0.0; waveform::BAR_COUNT]));
        let left = Slot::new(&heights);
        let right = Slot::new(&heights);
        let message = gtk::Label::builder()
            .css_classes(["tw-message"])
            .valign(gtk::Align::Center)
            .hexpand(true)
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .max_width_chars(MESSAGE_CHARS)
            .build();
        let spacer = gtk::Box::builder().hexpand(true).build();
        let phase = gtk::Label::builder()
            .css_classes(["tw-phase"])
            .valign(gtk::Align::Center)
            .build();

        // The role and the name tell screen readers what the pill shows, as the
        // extension's notification role does on GNOME.
        let pill = gtk::Box::builder()
            .accessible_role(gtk::AccessibleRole::Alert)
            .css_classes(["tw-indicator"])
            .spacing(spacing(Style::Standard))
            .margin_top(SHADOW_ROOM)
            .margin_bottom(SHADOW_ROOM)
            .margin_start(SHADOW_ROOM)
            .margin_end(SHADOW_ROOM)
            .build();
        for child in [
            dot.upcast_ref::<gtk::Widget>(),
            ready.upcast_ref(),
            spinner.upcast_ref(),
            icon.upcast_ref(),
            left.container.upcast_ref(),
            message.upcast_ref(),
            spacer.upcast_ref(),
            phase.upcast_ref(),
            right.container.upcast_ref(),
        ] {
            pill.append(child);
        }

        let window = layer_window("typewhisper-indicator", &pill);
        let screen = track_screen(&window);
        let overlay = Self {
            window,
            screen,
            wanted: Cell::new(false),
            pill,
            dot,
            ready,
            spinner,
            icon,
            left,
            message,
            spacer,
            phase,
            right,
            level: Rc::default(),
            heights,
            ticker: RefCell::default(),
            bars: RefCell::default(),
            shown: RefCell::default(),
            warning: RefCell::default(),
            layout: Cell::new(Layout::default()),
            details: RefCell::default(),
            primary: RefCell::default(),
            notice: NoticeCard::new(),
            live: LiveCard::new(),
        };
        anchor(&overlay.window, &Layout::default(), 0);
        anchor(&overlay.notice.window, &Layout::default(), 0);
        anchor(&overlay.live.window, &Layout::default(), 0);
        Some(overlay)
    }

    /// Maps the visible surfaces again, so that the compositor takes them as
    /// new windows, which none of its scripts marked yet.
    pub fn map_again(&self) {
        if !has_screens() {
            return;
        }
        for (window, screen) in [
            (&self.window, &self.screen),
            (&self.notice.window, &self.notice.screen),
            (&self.live.window, &self.live.screen),
        ] {
            if window.is_visible() {
                map_window(window, screen, window.monitor().as_ref());
            }
        }
    }

    /// The input level while recording, from 0 to 1.
    pub fn set_level(&self, level: f32) {
        self.level.set(f64::from(level));
    }

    /// Takes a new layout, or new details for its content, and shows them
    /// at once. A new screen takes effect at once too, for the indicator and
    /// a notice card; otherwise a visible indicator stays on its screen.
    pub fn set_layout(&self, layout: &Layout, details: &Details) {
        let screen_changed = self.layout.get().screen != layout.screen;
        self.layout.set(*layout);
        *self.details.borrow_mut() = details.clone();
        anchor(&self.window, layout, 0);
        if screen_changed {
            self.map_on_screen(false);
        }
        self.pill.set_spacing(spacing(layout.style));
        if self.window.is_visible() {
            self.show_parts();
        }
        self.place_notice();
    }

    /// Shows the text of the running dictation so far beside the indicator,
    /// on its screen, or in its card of its own; empty text hides it. Beside
    /// the indicator, the card keeps the text while the indicator is away,
    /// and comes back with it.
    pub fn set_live_text(&self, text: &str) {
        let live = &self.live;
        live.text.set_label(text);
        if !self.live_shows(self.window.is_visible(), text) || !has_screens() {
            live.window.set_visible(false);
        } else if !live.window.is_visible() {
            let monitor = self.indicator_monitor().or_else(|| self.layout_monitor());
            map_window(&live.window, &live.screen, monitor.as_ref());
        }
        // Once the card shows, so that the notice card goes below it.
        self.place_notice();
    }

    /// Takes how the text so far shows: its size, and beside the indicator
    /// or on its own with `title`.
    pub fn set_live_look(&self, look: &LiveLook, title: &str) {
        let live = &self.live;
        live.look.set(*look);
        let floating = live.floating();
        live.title.set_label(title);
        live.title.set_visible(floating);
        let width = if floating {
            FLOATING_LIVE_CHARS
        } else {
            LIVE_CHARS
        };
        live.text.set_width_chars(width);
        live.text.set_max_width_chars(width);
        let attributes = gtk::pango::AttrList::new();
        attributes.insert(gtk::pango::AttrSize::new_size_absolute(
            look.font_size() as i32 * gtk::pango::SCALE,
        ));
        live.text.set_attributes(Some(&attributes));
        self.place_notice();
    }

    /// Whether the card with the text so far shows: beside the indicator
    /// while it shows and the text is there, on its own while the text is.
    fn live_shows(&self, indicator: bool, text: &str) -> bool {
        if self.live.floating() {
            !text.is_empty()
        } else {
            live_card_shows(indicator, text)
        }
    }

    /// The output the compositor counts as primary, by its connector name.
    /// A visible indicator on the primary screen follows it, with a notice
    /// card: the user picked another primary screen, or the indicator showed
    /// at startup before the compositor named it.
    pub fn set_primary_output(&self, name: Option<String>) {
        if *self.primary.borrow() == name {
            return;
        }
        *self.primary.borrow_mut() = name;
        if self.layout.get().screen == Screen::Primary {
            self.map_on_screen(false);
        }
    }

    /// Screens came or went. The compositor closes a layer surface whose
    /// screen is gone, so a surface that was there maps again on a screen
    /// that is there, see [`lost_screen`]. An indicator that waited for a
    /// screen, or that hid as the compositor closed its surface, maps too. On the
    /// active screen, the others stay where they are, also during a
    /// dictation. A primary screen that comes back may be named before GTK
    /// knows it, so any change moves them to the primary one.
    pub fn screens_changed(&self) {
        if !has_screens() {
            return;
        }
        let missing = self.wanted.get() && !self.window.is_visible();
        let moves = match self.layout.get().screen {
            Screen::Primary => true,
            Screen::Active => {
                missing
                    || lost_screen(&self.window, &self.screen)
                    || lost_screen(&self.notice.window, &self.notice.screen)
                    || lost_screen(&self.live.window, &self.live.screen)
            }
        };
        if moves {
            self.map_on_screen(missing);
        }
    }

    /// Maps the indicator, when it shows or `show` asks for it, a visible
    /// notice card, and the card with the text so far while it has text, on
    /// the screen the layout names. The compositor places a layer surface
    /// only when it maps, so a surface on another screen, or on the
    /// compositor's active screen, maps again. They map together, so that
    /// they share the active screen. Without a screen nothing maps;
    /// [`Self::screens_changed`] does it once one is there.
    fn map_on_screen(&self, show: bool) {
        if !has_screens() {
            return;
        }
        let monitor = self.layout_monitor();
        // The card comes back with the indicator, as after the compositor
        // closed both on a screen that went away.
        let live = self.live_shows(show || self.window.is_visible(), &self.live.text.label());
        for (window, screen, show) in [
            (&self.window, &self.screen, show),
            (&self.notice.window, &self.notice.screen, false),
            (&self.live.window, &self.live.screen, live),
        ] {
            let elsewhere = monitor.is_none() || window.monitor() != monitor;
            if maps_on_screen(window.is_visible(), show, elsewhere) {
                map_window(window, screen, monitor.as_ref());
            }
        }
        self.place_notice();
    }

    /// The screen the layout names: the primary one, or none for the
    /// compositor's active screen.
    fn layout_monitor(&self) -> Option<gdk::Monitor> {
        match self.layout.get().screen {
            Screen::Active => None,
            Screen::Primary => self.primary_monitor(),
        }
    }

    /// The screen a visible indicator is on, as the compositor told GTK.
    fn indicator_monitor(&self) -> Option<gdk::Monitor> {
        let surface = self.window.surface()?;
        surface.display().monitor_at_surface(&surface)
    }

    /// The output named primary, or the first one GTK knows where the
    /// compositor names none, as wlroots compositors do.
    fn primary_monitor(&self) -> Option<gdk::Monitor> {
        let monitors = gdk::Display::default()?.monitors();
        let all = (0..monitors.n_items())
            .filter_map(|i| monitors.item(i).and_downcast::<gdk::Monitor>())
            .collect::<Vec<_>>();
        let primary = self.primary.borrow();
        all.iter()
            .find(|monitor| {
                primary.is_some() && monitor.connector().as_deref() == primary.as_deref()
            })
            .or(all.first())
            .cloned()
    }

    /// Shows `state` with `text`, the same arguments as the bus signal;
    /// `idle` hides the indicator.
    pub fn set_state(&self, state: &str, text: &str) {
        self.stop_timer();
        // A new state ends a warning; the app sends it again if it lasts.
        self.warning.borrow_mut().clear();
        self.wanted.set(state != "idle");
        // The card of its own comes and goes with its text alone.
        let attached = !self.live.floating();
        if state == "idle" {
            self.window.set_visible(false);
            if attached {
                self.live.text.set_label("");
                self.live.window.set_visible(false);
            }
            self.place_notice();
            return;
        }
        let began = begins_dictation(&self.shown.borrow().0, state);
        if began && attached {
            // No text of the last dictation comes back with the indicator.
            self.live.text.set_label("");
            self.live.window.set_visible(false);
        }
        *self.shown.borrow_mut() = (state.to_owned(), text.to_owned());
        for slot in [&self.left, &self.right] {
            slot.timer.set_label(&elapsed_label(Duration::ZERO));
        }
        self.show_parts();
        // The compositor picks the screen when the window maps. A dictation
        // that begins counts as that too, also while the indicator always
        // shows; during a dictation it stays where it is, so that it does not
        // jump between screens.
        let active = self.layout.get().screen == Screen::Active;
        if !self.window.is_visible() || (began && active) {
            self.map_on_screen(true);
        }
        if Parts::for_state(state).recording {
            self.start_timer();
            self.start_waveform();
        }
        self.place_notice();
    }

    /// What says an announcement to a screen reader while the indicator
    /// shows: the window, not the pill. GTK 4.24 sent nothing for the pill,
    /// which never has the focus, but does for the window.
    pub fn speaker(&self) -> Option<gtk::Widget> {
        self.window
            .is_visible()
            .then(|| self.window.clone().upcast())
    }

    /// Shows `text` in place of the waveform or the step while recording or
    /// transcribing, such as "Press Esc again to cancel recording"; empty
    /// text shows them again.
    pub fn set_warning(&self, text: &str) {
        *self.warning.borrow_mut() = text.to_owned();
        if self.window.is_visible() {
            self.show_parts();
        }
    }

    fn show_parts(&self) {
        let (state, text) = self.shown.borrow().clone();
        let warning = self.warning.borrow().clone();
        let layout = self.layout.get();
        let minimal = layout.style == Style::Minimal;
        let parts = Parts::for_state(&state);
        let warned = !warning.is_empty() && (parts.recording || parts.working);
        let text = if warned { &warning } else { &text };
        let message = parts.message || (warned && parts.recording);
        self.pill.set_css_classes(&[
            "tw-indicator",
            parts.class,
            &format!("tw-style-{}", layout.style.name()),
        ]);
        self.pill
            .update_property(&[gtk::accessible::Property::Label(text)]);
        self.dot.set_visible(parts.recording);
        self.ready.set_visible(parts.ready);
        self.spinner.set_visible(parts.working);
        // Minimal shows the step only as a warning, as on macOS.
        self.phase
            .set_visible(parts.working && (!minimal || warned));
        self.phase.set_label(text);
        self.icon.set_visible(parts.icon.is_some());
        if let Some((name, class)) = parts.icon {
            self.icon.set_icon_name(Some(name));
            self.icon.set_css_classes(&["tw-icon", class]);
        }
        self.message.set_visible(message);
        self.message.set_label(text);
        // Minimal keeps to its content; the pills spread theirs to the ends.
        self.spacer.set_visible(!message && !minimal);
        let details = self.details.borrow();
        if parts.recording {
            self.left.show(layout.shown_left(), &details);
        } else {
            self.left.hide();
        }
        if parts.recording && !warned {
            self.right.show(layout.right, &details);
        } else {
            self.right.hide();
        }
    }

    /// Moves the bars from a fresh model on every frame while the pill is
    /// on screen; each side that shows the waveform draws them.
    fn start_waveform(&self) {
        self.level.set(0.0);
        self.heights.set([0.0; waveform::BAR_COUNT]);
        let model = RefCell::new(BarModel::new());
        let level = Rc::clone(&self.level);
        let heights = Rc::clone(&self.heights);
        let areas = [self.left.waveform.clone(), self.right.waveform.clone()];
        let since = Instant::now();
        let tick = self.pill.add_tick_callback(move |pill, clock| {
            let now = clock.frame_time() as f64 / 1_000_000.0;
            let level = level.get();
            let bounce = since.elapsed().as_secs_f64() < waveform::BOUNCE_SECONDS
                && level < waveform::BOUNCE_LEVEL;
            let animate = pill.settings().is_gtk_enable_animations();
            heights.set(model.borrow_mut().advance(now, level, bounce, animate));
            for area in areas.iter().filter(|area| area.is_visible()) {
                area.queue_draw();
            }
            glib::ControlFlow::Continue
        });
        self.bars.replace(Some(tick));
    }

    fn start_timer(&self) {
        let since = Instant::now();
        let timers = [self.left.timer.clone(), self.right.timer.clone()];
        let source = glib::timeout_add_local(Duration::from_millis(250), move || {
            let text = elapsed_label(since.elapsed());
            for timer in &timers {
                if timer.label() != text {
                    timer.set_label(&text);
                }
            }
            glib::ControlFlow::Continue
        });
        self.ticker.replace(Some(source));
    }

    fn stop_timer(&self) {
        if let Some(source) = self.ticker.take() {
            source.remove();
        }
        if let Some(tick) = self.bars.take() {
            tick.remove();
        }
    }

    /// Shows the notice card for `duration`, or hides it for empty text. It
    /// sits beside a visible indicator, on the same screen.
    pub fn show_notice(&self, title: &str, text: &str, duration: Duration) {
        let notice = &self.notice;
        let generation = notice.generation.get() + 1;
        notice.generation.set(generation);
        // Without a screen, the toast in the window has to do.
        if text.is_empty() || !has_screens() {
            notice.window.set_visible(false);
            return;
        }
        notice.title.set_label(title);
        notice.text.set_label(text);
        notice
            .card
            .update_property(&[gtk::accessible::Property::Label(&format!(
                "{title}: {text}"
            ))]);
        notice.countdown.set_fraction(1.0);
        self.place_notice();
        if !notice.window.is_visible() {
            // Beside a visible indicator, on its screen, which the compositor
            // may no longer count as active; else where the indicator would
            // show.
            let monitor = self
                .window
                .is_visible()
                .then(|| self.indicator_monitor())
                .flatten()
                .or_else(|| self.layout_monitor());
            map_window(&notice.window, &notice.screen, monitor.as_ref());
        }
        let window = notice.window.clone();
        let countdown = notice.countdown.clone();
        let current = Rc::clone(&notice.generation);
        let started = Instant::now();
        glib::timeout_add_local(Duration::from_millis(50), move || {
            if current.get() != generation {
                return glib::ControlFlow::Break;
            }
            let left = 1.0 - started.elapsed().as_secs_f64() / duration.as_secs_f64().max(0.001);
            if left <= 0.0 {
                window.set_visible(false);
                return glib::ControlFlow::Break;
            }
            countdown.set_fraction(left);
            glib::ControlFlow::Continue
        });
    }

    /// Keeps the card with the text so far and the notice card beside the
    /// indicator while it shows, without covering it or each other. The card
    /// on its own sits at its own position, and beside the indicator only
    /// where the user put both at the same place.
    fn place_notice(&self) {
        let layout = self.layout.get();
        let mut offset = if self.window.is_visible() {
            let height = self.pill.height();
            let height = if height > 0 {
                height
            } else {
                self.pill.measure(gtk::Orientation::Vertical, -1).1
            };
            height + NOTICE_GAP
        } else {
            0
        };
        let place = self.live.look.get().floating();
        let together = !self.live.floating() || place == (layout.edge, layout.alignment);
        if together {
            anchor(&self.live.window, &layout, offset);
        } else {
            anchor(&self.live.window, &self.live.floating_layout(&layout), 0);
        }
        if together && self.live.window.is_visible() {
            offset += self.live.height() + NOTICE_GAP;
        }
        anchor(&self.notice.window, &layout, offset);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn states_show_what_the_extension_shows() {
        assert_eq!(
            Parts::for_state("recording"),
            Parts {
                class: "tw-state-recording",
                recording: true,
                working: false,
                ready: false,
                icon: None,
                message: false,
            }
        );
        assert_eq!(
            Parts::for_state("processing"),
            Parts {
                class: "tw-state-processing",
                recording: false,
                working: true,
                ready: false,
                icon: None,
                message: false,
            }
        );
        assert_eq!(
            Parts::for_state("inserting"),
            Parts {
                class: "tw-state-inserting",
                recording: false,
                working: false,
                ready: false,
                icon: Some(("object-select-symbolic", "tw-inserting")),
                message: false,
            }
        );
        assert_eq!(
            Parts::for_state("error"),
            Parts {
                class: "tw-state-error",
                recording: false,
                working: false,
                ready: false,
                icon: Some(("dialog-error-symbolic", "tw-error")),
                message: true,
            }
        );
    }

    #[test]
    fn between_dictations_it_shows_a_dimmed_dot() {
        assert_eq!(
            Parts::for_state("ready"),
            Parts {
                class: "tw-state-ready",
                recording: false,
                working: false,
                ready: true,
                icon: None,
                message: false,
            }
        );
    }

    #[test]
    fn a_cancel_shows_its_text_with_an_icon() {
        assert_eq!(
            Parts::for_state("cancelled"),
            Parts {
                class: "tw-state-cancelled",
                recording: false,
                working: false,
                ready: false,
                icon: Some(("window-close-symbolic", "tw-cancelled")),
                message: true,
            }
        );
    }

    #[test]
    fn a_copy_shows_its_text_with_an_icon() {
        assert_eq!(
            Parts::for_state("copied"),
            Parts {
                class: "tw-state-copied",
                recording: false,
                working: false,
                ready: false,
                icon: Some(("edit-copy-symbolic", "tw-copied")),
                message: true,
            }
        );
    }

    #[test]
    fn unknown_states_show_their_text_as_a_step() {
        assert_eq!(
            Parts::for_state("translating"),
            Parts::for_state("processing")
        );
    }

    #[test]
    fn a_dictation_begins_when_recording_follows_another_state() {
        assert!(begins_dictation("ready", "recording"));
        assert!(begins_dictation("inserting", "recording"));
        assert!(begins_dictation("", "recording"));
        assert!(!begins_dictation("recording", "recording"));
        assert!(!begins_dictation("recording", "processing"));
        assert!(!begins_dictation("ready", "copied"));
    }

    #[test]
    fn the_card_with_the_text_so_far_comes_back_with_the_indicator() {
        // The compositor closed the indicator and the card; the indicator
        // maps again, and the card with it while it has text.
        let shows = live_card_shows(true, "Hello there");
        assert!(maps_on_screen(false, shows, true));
        assert!(!maps_on_screen(false, live_card_shows(true, ""), true));
        // Not without the indicator.
        assert!(!maps_on_screen(
            false,
            live_card_shows(false, "Hello"),
            true
        ));
        // A card that shows stays where the compositor put it, unless the
        // layout names another screen.
        assert!(!maps_on_screen(true, shows, false));
        assert!(maps_on_screen(true, shows, true));
    }

    #[test]
    fn elapsed_time_reads_as_minutes_and_seconds() {
        assert_eq!(elapsed_label(Duration::ZERO), "0:00");
        assert_eq!(elapsed_label(Duration::from_millis(7_900)), "0:07");
        assert_eq!(elapsed_label(Duration::from_secs(65)), "1:05");
        assert_eq!(elapsed_label(Duration::from_secs(750)), "12:30");
    }
}
