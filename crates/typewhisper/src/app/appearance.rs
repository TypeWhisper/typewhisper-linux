//! Appearance: the indicator as the user sets it, when it shows, how long a
//! result stays, the preview while the page is open, the notice card, and the
//! text of a dictation while the user speaks: beside the indicator, or in a
//! card of its own.
//!
//! The app's code sends the states of a dictation as before; this module
//! decides what the indicator shows of them: nothing with Never (apart from
//! errors and copied text), and `ready` between dictations with Always.

use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

use adw::prelude::*;
use gtk::{gio, glib};
use tw_platform::i18n::{tr, tr_with};
use tw_platform::settings;

use super::{App, LEVEL_INTERVAL, Phase, workflows};
use crate::APP_ID;
use crate::indicator::{
    self, Content, Details, Layout, LiveLook, Placement, Style, TargetApp, Visibility,
};
use crate::kwin_capture;
use crate::live_window::{self, LiveWindow};
use crate::output_order;
use crate::pages::appearance::{DictationLive, Support, Unavailable, Why};
use crate::window;

/// How long the notice card shows a notice, and a long one, as on Windows.
const NOTICE: Duration = Duration::from_secs(6);
const LONG_NOTICE: Duration = Duration::from_secs(12);
/// How long the window may lose the focus before the preview stops.
const PREVIEW_GRACE: Duration = Duration::from_millis(400);

pub(super) struct Appearance {
    app: Weak<App>,
    layout: Layout,
    visibility: Visibility,
    result: Duration,
    /// The state the app sent last and its text, before Visibility applies.
    state: (String, String),
    /// The app the running dictation's text goes to, for the App content.
    target: Option<TargetApp>,
    /// Whether the indicator shows the text while the user speaks.
    live_enabled: bool,
    /// How and where that text shows.
    live_look: LiveLook,
    /// The window that shows it on X11, once it has shown.
    live_window: Option<LiveWindow>,
    /// The running dictation's text so far, and what the indicator got
    /// last.
    live: String,
    live_sent: Option<String>,
    /// The timer of the preview's level, while the preview runs.
    preview: Option<glib::SourceId>,
    /// The wait before the preview stops, see [`refresh_preview`].
    stopping: Option<glib::SourceId>,
    /// The changes of the switch for screen captures, one at a time.
    capture: CaptureQueue,
    /// KWin may have the script that shows or hides the indicator in
    /// captures: from the first change on, also when it failed, see
    /// [`run_capture`].
    capture_loaded: bool,
}

/// The changes of the switch for screen captures. They share KWin's script
/// and its file, so a change waits until the one before has ended, and only
/// the last one the user made counts.
#[derive(Debug, Default)]
struct CaptureQueue {
    /// Whether the switch asks to hide the indicator in captures.
    hidden: bool,
    /// The user changed the switch, rather than the app applying the
    /// setting at its start.
    asked: bool,
    /// A change runs.
    running: bool,
}

impl CaptureQueue {
    /// Takes the switch's new state; true when a run has to start for it.
    fn request(&mut self, hidden: bool, asked: bool) -> bool {
        self.hidden = hidden;
        self.asked = asked;
        !std::mem::replace(&mut self.running, true)
    }

    /// A run could not apply its change and ends: the indicator shows in
    /// captures again, whatever the switch asked for meanwhile.
    fn failed(&mut self) {
        self.hidden = false;
        self.running = false;
    }

    /// A run has applied `hidden`. Returns what to apply next when the
    /// switch changed meanwhile, or ends the run.
    fn applied(&mut self, hidden: bool) -> Option<bool> {
        if self.hidden == hidden {
            self.running = false;
            None
        } else {
            Some(self.hidden)
        }
    }
}

impl Appearance {
    pub(super) fn new() -> Self {
        Self {
            app: Weak::new(),
            layout: Layout::default(),
            visibility: Visibility::default(),
            result: Duration::from_millis(1500),
            state: ("idle".to_owned(), String::new()),
            target: None,
            live_enabled: true,
            live_look: LiveLook::default(),
            live_window: None,
            live: String::new(),
            live_sent: None,
            preview: None,
            stopping: None,
            capture: CaptureQueue::default(),
            capture_loaded: false,
        }
    }
}

pub(super) fn start(app: &Rc<App>) {
    {
        let settings = app.settings.borrow();
        let mut appearance = app.appearance.borrow_mut();
        appearance.app = Rc::downgrade(app);
        appearance.layout = Layout::load(&settings);
        appearance.visibility = indicator::visibility(&settings);
        appearance.result = indicator::result_duration(&settings);
        appearance.live_enabled =
            settings.bool(settings::INDICATOR_TRANSCRIPT_PREVIEW_ENABLED, true);
        appearance.live_look = LiveLook::load(&settings);
    }
    show_page(app);
    refresh_support(app);
    connect_page(app);
    send_layout(app);
    show(app, true);

    app.ui.window.connect_shown(glib::clone!(
        #[weak]
        app,
        move |page| {
            // The engines may have changed since the page showed last.
            if page == window::APPEARANCE {
                list_live_engines(&app);
                show_live(&app);
            }
            refresh_preview(&app);
        }
    ));
    app.ui.window.window.connect_is_active_notify(glib::clone!(
        #[weak]
        app,
        move |_| refresh_preview(&app)
    ));
    if let Some(connection) = app
        .ui
        .window
        .window
        .application()
        .and_then(|a| a.dbus_connection())
    {
        glib::spawn_future_local(start_capture(Rc::clone(app), connection));
    }
    if app.state.borrow().overlay.is_some() {
        watch_screens(app);
    }
}

/// Tells the overlay which output KWin names primary, where it names one;
/// elsewhere the overlay takes the first. And when screens come or go, the
/// overlay maps its surfaces again where they belong.
fn watch_screens(app: &Rc<App>) {
    let outputs = output_order::watch();
    let weak = Rc::downgrade(app);
    glib::spawn_future_local(async move {
        while let Ok(primary) = outputs.recv().await {
            // The app may quit while this waits.
            let Some(app) = weak.upgrade() else {
                return;
            };
            if let Some(overlay) = app.state.borrow().overlay.as_ref() {
                overlay.set_primary_output(primary);
            }
        }
    });
    let Some(display) = gtk::gdk::Display::default() else {
        return;
    };
    let weak = Rc::downgrade(app);
    // Once GTK has taken in the change.
    let changed = move || {
        let weak = weak.clone();
        glib::idle_add_local_once(move || {
            if let Some(app) = weak.upgrade()
                && let Some(overlay) = app.state.borrow().overlay.as_ref()
            {
                overlay.screens_changed();
            }
        });
    };
    display
        .monitors()
        .connect_items_changed(move |monitors, position, _, added| {
            // GTK lists a new screen before the compositor names it, and the
            // overlay knows the primary one by its name.
            for index in position..position + added {
                if let Some(monitor) = monitors.item(index).and_downcast::<gtk::gdk::Monitor>() {
                    let changed = changed.clone();
                    monitor.connect_connector_notify(move |_| changed());
                }
            }
            changed();
        });
}

fn show_page(app: &App) {
    {
        let appearance = app.appearance.borrow();
        app.ui
            .appearance
            .show(&appearance.layout, appearance.visibility, appearance.result);
    }
    show_live(app);
}

/// Lists the models of the local engines that may preview the text, so
/// that the page offers only those with a downloaded model. The setup knows
/// the models of the dictation's engine.
fn list_live_engines(app: &App) {
    let restrictions = app.restrictions();
    let engines: Vec<_> = {
        let settings = app.settings.borrow();
        let state = app.state.borrow();
        let dictation = app.setup.borrow().engine().map(|e| e.manifest.id.clone());
        // A plugin the managed settings do not allow does not start.
        state
            .plugins
            .iter()
            .filter(|p| super::live::previews(p) && settings.plugin_enabled(&p.manifest.id))
            .filter(|p| super::live::preview_refusal(&restrictions, p).is_none())
            .filter(|p| dictation.as_ref() != Some(&p.manifest.id))
            .cloned()
            .collect()
    };
    for engine in &engines {
        super::files::list_models(app, engine);
    }
}

/// A dictation begins: the window on X11 shows its text again, also after
/// the user closed it for the last dictation or a sample.
pub(super) fn dictation_begins(app: &App) {
    if let Some(window) = app.appearance.borrow().live_window.as_ref() {
        window.reopen();
    }
}

/// The models of an engine were listed, which may now preview the text or
/// no longer.
pub(super) fn models_listed(app: &App) {
    show_live(app);
}

/// Shows the rows of the text while the user speaks, with the local engines
/// installed and on now that have a downloaded model.
fn show_live(app: &App) {
    let restrictions = app.restrictions();
    let (engines, chosen, unavailable) = {
        let settings = app.settings.borrow();
        let state = app.state.borrow();
        let chosen = settings
            .string(settings::LIVE_PREVIEW_ENGINE_ID)
            .unwrap_or_default();
        let (engines, unavailable) = live_engines(
            &state.plugins,
            &chosen,
            |id| settings.plugin_enabled(id),
            |engine| super::live::preview_refusal(&restrictions, engine).is_none(),
            |engine| super::live::has_model(app, engine),
        );
        (engines, chosen, unavailable)
    };
    let dictation = if app.current_model().is_some_and(|model| model.streams) {
        DictationLive::Streams
    } else if app.engine().is_none_or(|e| super::live::is_local(&e)) {
        DictationLive::Local
    } else {
        DictationLive::Silent
    };
    let appearance = app.appearance.borrow();
    app.ui.appearance.show_live(
        appearance.live_enabled,
        &appearance.live_look,
        &engines,
        &chosen,
        unavailable.as_ref(),
        dictation,
        live_window::is_x11(),
    );
}

/// The engines of `plugins` that can preview the text, local ones the user
/// has on, the managed settings have `allowed` and that `has_model` to
/// preview with, by ID and name, and the engine `chosen` to preview it where
/// it cannot: it stays in the list on its own, so that "Match dictation
/// engine" is still a choice that saves. An engine whose models are not
/// known yet is offered until they are.
fn live_engines(
    plugins: &[tw_plugin_host::InstalledPlugin],
    chosen: &str,
    enabled: impl Fn(&str) -> bool,
    allowed: impl Fn(&tw_plugin_host::InstalledPlugin) -> bool,
    has_model: impl Fn(&tw_plugin_host::InstalledPlugin) -> Option<bool>,
) -> (Vec<(String, String)>, Option<Unavailable>) {
    let runs =
        |p: &tw_plugin_host::InstalledPlugin| super::live::previews(p) && enabled(&p.manifest.id);
    let engines: Vec<(String, String)> = plugins
        .iter()
        .filter(|p| runs(p) && allowed(p) && has_model(p) != Some(false))
        .map(|p| (p.manifest.id.clone(), p.manifest.name.clone()))
        .collect();
    let unavailable = (chosen != super::live::MATCH_DICTATION
        && !engines.iter().any(|(id, _)| id == chosen))
    .then(|| {
        let installed = plugins.iter().find(|p| p.manifest.id == chosen);
        Unavailable {
            name: installed.map_or_else(|| chosen.to_owned(), |p| p.manifest.name.clone()),
            why: match installed {
                None => Why::NotInstalled,
                Some(p) if !runs(p) => Why::Off,
                Some(p) if !allowed(p) => Why::NotAllowed,
                Some(_) => Why::NoModel,
            },
        }
    });
    (engines, unavailable)
}

/// Saves a new look of the text while the user speaks and shows it.
fn change_live_look(app: &App, look: LiveLook) {
    {
        let mut appearance = app.appearance.borrow_mut();
        if appearance.live_look == look {
            return;
        }
        appearance.live_look = look;
        // Another place or size shows the text anew.
        appearance.live_sent = None;
    }
    save(app, look.values());
    show_live(app);
    send_layout(app);
    send_live(app);
}

/// Whether the text of a dictation would show while the user speaks: the
/// card of its own shows wherever something draws it, and the card beside
/// the indicator where the indicator shows a dictation with its text. The
/// app's `state` is borrowed while the dictation begins.
pub(super) fn shows_live_text(app: &App, state: &super::State) -> bool {
    let appearance = app.appearance.borrow();
    if !appearance.live_enabled {
        return false;
    }
    if appearance.live_look.placement == Placement::Floating && floats(state) {
        // On X11 the user may close the window for the dictation.
        return !appearance
            .live_window
            .as_ref()
            .is_some_and(LiveWindow::is_closed);
    }
    appearance.layout.style != Style::Minimal
        && appearance.visibility.shows("recording")
        && (state.overlay.is_some() || state.bridge.as_ref().is_some_and(|b| b.takes_live_text()))
}

/// Whether something here draws the card of its own: the overlay, an
/// extension that takes its look, or the window on X11. An extension from
/// before that card shows the text beside its indicator instead.
fn floats(state: &super::State) -> bool {
    state.overlay.is_some()
        || state
            .bridge
            .as_ref()
            .is_some_and(|b| b.takes_live_text_layout())
        || live_window::is_x11()
}

/// Saves a new layout, shows it on the page and in the indicator.
fn change_layout(app: &App, change: impl FnOnce(Layout) -> Layout) {
    let layout = {
        let mut appearance = app.appearance.borrow_mut();
        appearance.layout = change(appearance.layout);
        appearance.layout
    };
    save(app, layout.values());
    show_page(app);
    send_layout(app);
    // Minimal shows no text.
    send_live(app);
}

fn save(app: &App, values: Vec<(&'static str, serde_json::Value)>) {
    let saved = app.settings.borrow_mut().set_values(values);
    if let Err(error) = saved {
        app.notice(&tr_with(
            "The setting could not be saved: {error}",
            &[("error", &error.to_string())],
        ));
    }
}

fn connect_page(app: &Rc<App>) {
    let page = &app.ui.appearance;
    page.style.connect_selected_notify(glib::clone!(
        #[weak]
        app,
        move |_| {
            if !app.ui.appearance.showing() {
                let style = app.ui.appearance.chosen_style();
                change_layout(&app, |layout| Layout { style, ..layout });
            }
        }
    ));
    page.visibility.connect_selected_notify(glib::clone!(
        #[weak]
        app,
        move |_| {
            if app.ui.appearance.showing() {
                return;
            }
            let visibility = app.ui.appearance.chosen_visibility();
            app.appearance.borrow_mut().visibility = visibility;
            save(
                &app,
                vec![(
                    settings::INDICATOR_VISIBILITY,
                    indicator::visibility_value(visibility).into(),
                )],
            );
            show_page(&app);
            show(&app, true);
        }
    ));
    page.live.connect_active_notify(glib::clone!(
        #[weak]
        app,
        move |row| {
            if app.ui.appearance.showing() {
                return;
            }
            let enabled = row.is_active();
            app.appearance.borrow_mut().live_enabled = enabled;
            save(
                &app,
                vec![(
                    settings::INDICATOR_TRANSCRIPT_PREVIEW_ENABLED,
                    enabled.into(),
                )],
            );
            // The preview shows it at once. Off, the dictation that runs
            // sends no more audio while the user speaks, and the whole
            // recording goes to the engine after it.
            if !enabled {
                super::live::preview_off(&app);
            }
            show_live(&app);
            send_live(&app);
        }
    ));
    page.live_engine.connect_selected_notify(glib::clone!(
        #[weak]
        app,
        move |_| {
            if app.ui.appearance.showing() {
                return;
            }
            let chosen = app.ui.appearance.chosen_live_engine();
            save(
                &app,
                vec![(settings::LIVE_PREVIEW_ENGINE_ID, chosen.into())],
            );
            show_live(&app);
        }
    ));
    page.live_size.connect_value_notify(glib::clone!(
        #[weak]
        app,
        move |_| {
            if !app.ui.appearance.showing() {
                change_live_look(&app, app.ui.appearance.chosen_live_look());
            }
        }
    ));
    for row in [&page.live_placement, &page.live_position] {
        row.connect_selected_notify(glib::clone!(
            #[weak]
            app,
            move |_| {
                if !app.ui.appearance.showing() {
                    change_live_look(&app, app.ui.appearance.chosen_live_look());
                }
            }
        ));
    }
    page.result.connect_selected_notify(glib::clone!(
        #[weak]
        app,
        move |_| {
            if app.ui.appearance.showing() {
                return;
            }
            let milliseconds = app.ui.appearance.chosen_result();
            app.appearance.borrow_mut().result = Duration::from_millis(milliseconds as u64);
            save(
                &app,
                vec![(settings::RESULT_PREVIEW_MILLISECONDS, milliseconds.into())],
            );
        }
    ));
    for (index, button) in page.positions.iter().enumerate() {
        button.connect_toggled(glib::clone!(
            #[weak]
            app,
            move |button| {
                if button.is_active() && !app.ui.appearance.showing() {
                    change_layout(&app, |layout| layout.with_position(index));
                }
            }
        ));
    }
    page.screen.connect_selected_notify(glib::clone!(
        #[weak]
        app,
        move |_| {
            if !app.ui.appearance.showing() {
                let screen = app.ui.appearance.chosen_screen();
                change_layout(&app, |layout| Layout { screen, ..layout });
            }
        }
    ));
    for left in [true, false] {
        let row = if left { &page.left } else { &page.right };
        row.connect_selected_notify(glib::clone!(
            #[weak]
            app,
            move |_| {
                if !app.ui.appearance.showing() {
                    let content = app.ui.appearance.chosen_content(left);
                    change_layout(&app, |layout| layout.with_content(left, content));
                }
            }
        ));
    }
    page.swap.connect_clicked(glib::clone!(
        #[weak]
        app,
        move |_| change_layout(&app, Layout::swapped)
    ));
    page.reset.connect_clicked(glib::clone!(
        #[weak]
        app,
        move |_| change_layout(&app, Layout::reset)
    ));
}

/// Offers the switch for screen captures where KWin can leave the indicator
/// out of them, and does so when the user turned it off.
async fn start_capture(app: Rc<App>, connection: gio::DBusConnection) {
    // Without the layer shell, as on X11, the indicator is no window of its own.
    let layer_shell = app.state.borrow().overlay.is_some();
    if !layer_shell || !kwin_capture::supported(&connection).await {
        return;
    }
    // A script that an earlier run left behind goes before the switch shows.
    kwin_capture::clear(&connection).await;
    let visible = app
        .settings
        .borrow()
        .bool(settings::INDICATOR_VISIBLE_IN_SCREEN_CAPTURES, true);
    app.ui.appearance.show_capture(visible);
    app.ui
        .appearance
        .capture
        .connect_active_notify(glib::clone!(
            #[weak]
            app,
            #[strong]
            connection,
            move |row| {
                if app.ui.appearance.showing() {
                    return;
                }
                let visible = row.is_active();
                save(
                    &app,
                    vec![(
                        settings::INDICATOR_VISIBLE_IN_SCREEN_CAPTURES,
                        visible.into(),
                    )],
                );
                request_capture(&app, &connection, !visible, true);
            }
        ));
    if let Some(application) = app.ui.window.window.application() {
        application.connect_shutdown(glib::clone!(
            #[weak]
            app,
            #[strong]
            connection,
            move |_| {
                if app.appearance.borrow().capture_loaded {
                    kwin_capture::unload(&connection);
                }
            }
        ));
    }
    if !visible {
        request_capture(&app, &connection, true, false);
    }
}

/// Hides the indicator in captures, or shows it again, after a change that
/// still runs, see [`CaptureQueue`]. `asked` when the user changed the
/// switch.
fn request_capture(app: &Rc<App>, connection: &gio::DBusConnection, hidden: bool, asked: bool) {
    if app.appearance.borrow_mut().capture.request(hidden, asked) {
        glib::spawn_future_local(run_capture(Rc::clone(app), connection.clone(), hidden));
    }
}

async fn run_capture(app: Rc<App>, connection: gio::DBusConnection, mut hidden: bool) {
    loop {
        // KWin may have a script from here on, also when the change fails: a
        // file that cannot be written leaves the script before it, and a
        // start that timed out may still run the new one.
        app.appearance.borrow_mut().capture_loaded = true;
        if let Err(error) = kwin_capture::apply(&connection, hidden).await {
            capture_failed(&app, &connection, hidden, &error).await;
            return;
        }
        let mut appearance = app.appearance.borrow_mut();
        match appearance.capture.applied(hidden) {
            Some(next) => hidden = next,
            None => return,
        }
    }
}

/// A change of the switch for screen captures failed, so it is unclear which
/// surfaces KWin leaves out. The indicator shows in captures again, as
/// without a script, and the switch and the setting say so: the script goes,
/// and the surfaces map again as new windows, which no script marked.
async fn capture_failed(
    app: &App,
    connection: &gio::DBusConnection,
    hidden: bool,
    error: &glib::Error,
) {
    eprintln!("typewhisper: KWin does not apply the switch for screen captures: {error}");
    kwin_capture::clear(connection).await;
    if let Some(overlay) = app.state.borrow().overlay.as_ref() {
        overlay.map_again();
    }
    let asked = {
        let mut appearance = app.appearance.borrow_mut();
        appearance.capture.failed();
        appearance.capture.asked
    };
    app.ui.appearance.show_capture(true);
    save(
        app,
        vec![(settings::INDICATOR_VISIBLE_IN_SCREEN_CAPTURES, true.into())],
    );
    // Showing it again is what the user asked for, or what the app did.
    if hidden {
        let text = tr_with(
            "The indicator could not be hidden in screen recordings and screen shares: {error}",
            &[("error", error.message())],
        );
        if asked {
            app.notice(&text);
        } else {
            app.toast(&text);
        }
    }
}

/// How long the indicator shows that a dictation was inserted.
pub(super) fn result_duration(app: &App) -> Duration {
    app.appearance.borrow().result
}

/// Takes the state the app's code sends, see [`App::indicator`], and shows
/// what Visibility lets through. A dictation ends the preview.
pub(super) fn show_state(app: &App, state: &str, text: &str) {
    let recording = state == "recording";
    {
        let mut appearance = app.appearance.borrow_mut();
        // The text so far lasts from the recording to the result.
        let begins = recording && appearance.state.0 != "recording";
        if begins || !matches!(state, "recording" | "processing") {
            appearance.live.clear();
        }
        appearance.state = (state.to_owned(), text.to_owned());
        if state != "idle"
            && let Some(preview) = appearance.preview.take()
        {
            preview.remove();
        }
    }
    if recording {
        // The App content names where the text goes, as it was when the
        // recording began, and the Model content the model that runs.
        let target = target_app(app);
        app.appearance.borrow_mut().target = target;
        send_layout(app);
    }
    show(app, true);
    if state == "idle"
        && let Some(app) = app.appearance.borrow().app.upgrade()
    {
        // Back between dictations, the preview may go on; it runs from the
        // main loop, as the app may hold its state now.
        glib::idle_add_local_once(move || refresh_preview(&app));
    }
}

/// The state the indicator shows, and its text: the preview's, the app's
/// `state`, or `idle` where Visibility hides it. The text is also what screen
/// readers hear of the indicator.
fn shown(preview: bool, state: &(String, String), visibility: Visibility) -> (String, String) {
    if preview {
        return ("recording".to_owned(), tr("Indicator preview"));
    }
    let (state, text) = state.clone();
    if state == "idle" {
        if visibility == Visibility::Always {
            return ("ready".to_owned(), tr("Ready"));
        }
        return (state, text);
    }
    if visibility.shows(&state) {
        (state, text)
    } else {
        ("idle".to_owned(), String::new())
    }
}

/// What the extension gets of a state: one that does not take the layout
/// knows no `ready`, and shows nothing between dictations, as before.
fn for_extension<'a>(state: &'a str, text: &'a str, takes_layout: bool) -> (&'a str, &'a str) {
    if state == "ready" && !takes_layout {
        ("idle", "")
    } else {
        (state, text)
    }
}

/// Takes the running dictation's text so far, see [`App::live_text`].
pub(super) fn live_text(app: &App, text: &str) {
    app.appearance.borrow_mut().live = text.to_owned();
    send_live(app);
}

/// The text that shows: the dictation's text so far while it records or is
/// transcribed, or the preview's sample, cut to the room it has. Beside the
/// indicator it shows while the indicator shows the dictation, `shown_state`,
/// and Minimal shows none, as on macOS; the card of its own shows it while
/// the dictation runs, whatever the indicator does, where something `floats`
/// it.
fn live_shown(appearance: &Appearance, shown_state: &str, floats: bool) -> String {
    let mut look = appearance.live_look;
    if !floats {
        look.placement = Placement::Attached;
    }
    let floating = look.placement == Placement::Floating;
    if !appearance.live_enabled || (!floating && appearance.layout.style == Style::Minimal) {
        return String::new();
    }
    if appearance.preview.is_some() {
        return tr("Hello, this is a live preview of the streaming text...");
    }
    let state = if floating {
        appearance.state.0.as_str()
    } else {
        shown_state
    };
    if matches!(state, "recording" | "processing") {
        super::live::shown_text(&appearance.live, look.room())
    } else {
        String::new()
    }
}

/// Hands the text beside the indicator to the extension and the overlay
/// when it changed. A preview of the dictation that runs waits while its
/// text shows nowhere.
fn send_live(app: &App) {
    let shows = shows_live_text(app, &app.state.borrow());
    super::live::shows(app, shows);
    let floats = floats(&app.state.borrow());
    let text = {
        let appearance = app.appearance.borrow();
        let (state, _) = shown(
            appearance.preview.is_some(),
            &appearance.state,
            appearance.visibility,
        );
        live_shown(&appearance, &state, floats)
    };
    {
        let mut appearance = app.appearance.borrow_mut();
        if appearance.live_sent.as_ref() == Some(&text) {
            return;
        }
        appearance.live_sent = Some(text.clone());
    }
    let state = app.state.borrow();
    if let Some(bridge) = state.bridge.as_ref() {
        bridge.set_live_text(&text);
    }
    if let Some(overlay) = state.overlay.as_ref() {
        overlay.set_live_text(&text);
    }
    let x11 = state.overlay.is_none()
        && !state
            .bridge
            .as_ref()
            .is_some_and(|b| b.takes_live_text_layout())
        && live_window::is_x11();
    drop(state);
    // X11 has no indicator, so the text shows only in its own window.
    let mut appearance = app.appearance.borrow_mut();
    let floating = appearance.live_look.placement == Placement::Floating;
    if x11 && (floating || appearance.live_window.is_some()) {
        let look = appearance.live_look;
        let text = if floating { text } else { String::new() };
        let weak = appearance.app.clone();
        appearance
            .live_window
            .get_or_insert_with(|| {
                let window = LiveWindow::new();
                // Closed, its text shows nowhere: a preview pauses at once.
                window.connect_closed(move || {
                    if let Some(app) = weak.upgrade() {
                        send_live(&app);
                    }
                });
                window
            })
            .set_text(&text, &look, &tr("LIVE TRANSCRIPT"));
    }
}

/// Sends the state to the extension and, with `overlay`, to the overlay.
fn show(app: &App, overlay: bool) {
    let (state, text) = {
        let appearance = app.appearance.borrow();
        shown(
            appearance.preview.is_some(),
            &appearance.state,
            appearance.visibility,
        )
    };
    let app_state = app.state.borrow();
    if let Some(bridge) = app_state.bridge.as_ref() {
        let (state, text) = for_extension(&state, &text, bridge.takes_indicator_layout());
        bridge.set_state(state, text);
    }
    if overlay && let Some(shown) = app_state.overlay.as_ref() {
        shown.set_state(&state, &text);
    }
    drop(app_state);
    send_live(app);
}

/// What the content of the sides names: the model, the workflow of the
/// dictation and the app the text goes to; in the preview, a workflow and
/// TypeWhisper as the app, as on macOS.
fn details(app: &App) -> Details {
    let appearance = app.appearance.borrow();
    let preview = appearance.preview.is_some();
    let model = {
        let setup = app.setup.borrow();
        setup
            .current_model()
            .map(|model| model.name.clone())
            .or_else(|| setup.engine().map(|engine| engine.manifest.name.clone()))
            .unwrap_or_default()
    };
    if preview {
        return Details {
            model,
            workflow: tr("Polish Dictation"),
            app: Some(TargetApp {
                id: APP_ID.to_owned(),
                name: "TypeWhisper".to_owned(),
                icon: Some(APP_ID.to_owned()),
            }),
        };
    }
    Details {
        model,
        workflow: workflow_name(app),
        app: appearance.target.clone(),
    }
}

/// The name of the workflow the dictation runs, as `/v1/dictation/status`
/// names it; none between dictations, as on macOS. The sides show only
/// while a dictation records, and the layout goes out when it begins.
fn workflow_name(app: &App) -> String {
    let state = app.state.borrow();
    if state.phase == Phase::Idle {
        return String::new();
    }
    let workflows = app.workflows.borrow();
    workflows::for_dictation(&workflows, &state.destination)
        .map(|workflow| workflow.name.clone())
        .unwrap_or_default()
}

/// Hands the layout and its details to the extension and the overlay.
fn send_layout(app: &App) {
    let layout = app.appearance.borrow().layout;
    let details = details(app);
    let state = app.state.borrow();
    let live = app.appearance.borrow().live_look;
    let title = tr("LIVE TRANSCRIPT");
    if let Some(bridge) = state.bridge.as_ref() {
        bridge.set_indicator_layout(indicator::protocol_json(&layout, &details, &live, &title));
    }
    if let Some(overlay) = state.overlay.as_ref() {
        overlay.set_live_look(&live, &title);
        overlay.set_layout(&layout, &details);
    }
}

/// The app the focused window belongs to, with its name and icon where the
/// desktop knows it.
fn target_app(app: &App) -> Option<TargetApp> {
    let layout = app.appearance.borrow().layout;
    // Only the App content needs it.
    if layout.shown_left() != Content::App && layout.right != Content::App {
        return None;
    }
    // The app the dictation is for, which a workflow palette that showed
    // when it began is not.
    let destination = app.state.borrow().destination.app_id.clone()?;
    let id = destination.trim_end_matches(".desktop").to_owned();
    if id.is_empty() {
        return None;
    }
    // The same app as last time needs no new look in the desktop files.
    let known = app.appearance.borrow().target.clone();
    if let Some(known) = known.filter(|known| known.id == id) {
        return Some(known);
    }
    // Only its own desktop file: reading all of them would hold up the
    // start of the recording.
    let mut dirs = vec![glib::user_data_dir()];
    dirs.extend(glib::system_data_dirs());
    Some(TargetApp::find(&id, &dirs))
}

/// Whether the preview should run: Appearance is open in the active window
/// and no dictation runs.
fn preview_wanted(app: &App) -> bool {
    app.ui.window.window.is_active()
        && app.ui.window.showing(window::APPEARANCE)
        && app.appearance.borrow().state.0 == "idle"
        && {
            let state = app.state.borrow();
            state.phase == Phase::Idle && !state.busy
        }
}

/// Runs the preview while Appearance is open in the active window and no
/// dictation runs, as on macOS: the indicator records with a level that
/// sounds like speech. Opening a menu on the page takes the focus from the
/// window for a moment, so the preview stops only once it stays away.
pub(super) fn refresh_preview(app: &Rc<App>) {
    let wanted = preview_wanted(app);
    let running = app.appearance.borrow().preview.is_some();
    if wanted == running {
        return;
    }
    if !wanted {
        if app.appearance.borrow().stopping.is_some() {
            return;
        }
        let source = glib::timeout_add_local_once(
            PREVIEW_GRACE,
            glib::clone!(
                #[weak]
                app,
                move || {
                    app.appearance.borrow_mut().stopping = None;
                    if preview_wanted(&app) {
                        return;
                    }
                    let preview = app.appearance.borrow_mut().preview.take();
                    if let Some(source) = preview {
                        source.remove();
                        send_layout(&app);
                        show(&app, true);
                    }
                }
            ),
        );
        app.appearance.borrow_mut().stopping = Some(source);
        return;
    }
    let began = Instant::now();
    let source = glib::timeout_add_local(
        LEVEL_INTERVAL,
        glib::clone!(
            #[weak]
            app,
            #[upgrade_or]
            glib::ControlFlow::Break,
            move || {
                app.level(preview_level(began.elapsed().as_secs_f64()));
                glib::ControlFlow::Continue
            }
        ),
    );
    {
        let mut appearance = app.appearance.borrow_mut();
        appearance.preview = Some(source);
        // The window on X11 shows the sample again, also after the user
        // closed it.
        if let Some(window) = appearance.live_window.as_ref() {
            window.reopen();
        }
    }
    send_layout(app);
    show(app, true);
}

/// A level like speech: phrases of about two seconds with short pauses, as
/// the macOS app's preview has.
fn preview_level(time: f64) -> f32 {
    let phrase = time % 2.6;
    if phrase >= 2.0 {
        return 0.02;
    }
    let syllables = 0.55 + 0.45 * (time * 9.1).sin() * (time * 3.7).sin();
    (0.3 + 0.45 * syllables).clamp(0.05, 1.0) as f32
}

/// The extension came, went or named its features: it gets the layout from
/// the bridge, and the state here.
pub(super) fn extension_changed(app: &App) {
    refresh_support(app);
    // A new extension has no text yet.
    app.appearance.borrow_mut().live_sent = None;
    show(app, false);
}

/// Tells the page whether its settings apply on this desktop.
fn refresh_support(app: &App) {
    let support = {
        let state = app.state.borrow();
        if state.overlay.is_some() {
            Support::Full
        } else {
            match state.bridge.as_ref() {
                Some(bridge) if bridge.takes_indicator_layout() => Support::Full,
                Some(bridge) if bridge.extension_shows_menu() => Support::OldExtension,
                _ => Support::None,
            }
        }
    };
    app.ui.appearance.show_support(support);
}

/// Shows `text` in the notice card while the window is not in front, where
/// its toast would go unseen. Only for what the user did, see
/// [`App::notice`].
pub(super) fn notice(app: &App, text: &str, long: bool) {
    if app.ui.window.window.is_active() {
        return;
    }
    let duration = if long { LONG_NOTICE } else { NOTICE };
    // A toast may come while the app changes its state; the card then waits
    // for the next one.
    let Ok(state) = app.state.try_borrow() else {
        return;
    };
    if let Some(bridge) = state.bridge.as_ref()
        && bridge.takes_indicator_layout()
    {
        bridge.show_notice("TypeWhisper", text, duration);
    }
    if let Some(overlay) = state.overlay.as_ref() {
        overlay.show_notice("TypeWhisper", text, duration);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn engine(id: &str, name: &str, locality: &str) -> tw_plugin_host::InstalledPlugin {
        let manifest = serde_json::json!({
            "id": id, "name": name, "version": "0.1.0", "protocolVersion": 1,
            "minHostVersion": "0.1.0", "executable": "bin/plugin",
            "categories": ["transcription"], "locality": locality,
            "architectures": ["x64", "arm64"]
        });
        tw_plugin_host::InstalledPlugin {
            manifest: serde_json::from_value(manifest).unwrap(),
            dir: id.into(),
            origin: tw_plugin_host::Origin::Catalog,
            incompatible: None,
        }
    }

    #[test]
    fn a_chosen_engine_that_cannot_preview_stays_apart_from_the_dictation_engine() {
        let (parakeet, whisper) = ("com.typewhisper.parakeet", "com.typewhisper.whisper-cpp");
        let plugins = [
            engine(parakeet, "NVIDIA Parakeet", "local"),
            engine(whisper, "Whisper", "local"),
            engine("com.example.cloud", "Cloud", "cloud"),
        ];
        let on = |_: &str| true;
        let allowed = |_: &tw_plugin_host::InstalledPlugin| true;
        let ready = |_: &tw_plugin_host::InstalledPlugin| Some(true);
        let listed = |engines: &[(String, String)]| -> Vec<String> {
            engines.iter().map(|(id, _)| id.clone()).collect()
        };
        // Only local engines are offered, and only while they are on.
        let (engines, unavailable) = live_engines(&plugins, "", on, allowed, ready);
        assert_eq!(listed(&engines), [parakeet, whisper]);
        assert_eq!(unavailable, None);
        let (engines, unavailable) = live_engines(&plugins, whisper, on, allowed, ready);
        assert_eq!(listed(&engines), [parakeet, whisper]);
        assert_eq!(unavailable, None);
        // Turned off, it is no longer offered, but stays as the choice.
        let (engines, unavailable) =
            live_engines(&plugins, whisper, |id| id != whisper, allowed, ready);
        assert_eq!(listed(&engines), [parakeet]);
        let off = |name: &str| Unavailable {
            name: name.into(),
            why: Why::Off,
        };
        assert_eq!(unavailable, Some(off("Whisper")));
        // Removed, by its ID.
        let (_, unavailable) = live_engines(&plugins, "com.example.gone", on, allowed, ready);
        assert_eq!(
            unavailable,
            Some(Unavailable {
                name: "com.example.gone".into(),
                why: Why::NotInstalled
            })
        );
        // A cloud engine, as a backup from macOS may choose.
        let (_, unavailable) = live_engines(&plugins, "com.example.cloud", on, allowed, ready);
        assert_eq!(unavailable, Some(off("Cloud")));
    }

    #[test]
    fn an_engine_without_a_downloaded_model_is_not_offered() {
        let (parakeet, whisper) = ("com.typewhisper.parakeet", "com.typewhisper.whisper-cpp");
        let plugins = [
            engine(parakeet, "NVIDIA Parakeet", "local"),
            engine(whisper, "Whisper", "local"),
        ];
        let on = |_: &str| true;
        let allowed = |_: &tw_plugin_host::InstalledPlugin| true;
        // Whisper has no downloaded model; Parakeet's models are not listed
        // yet, so it is offered until they are.
        let has_model =
            |p: &tw_plugin_host::InstalledPlugin| (p.manifest.id == whisper).then_some(false);
        let (engines, unavailable) = live_engines(&plugins, "", on, allowed, has_model);
        assert_eq!(engines.len(), 1);
        assert_eq!(engines[0].0, parakeet);
        assert_eq!(unavailable, None);
        // Chosen before, it stays as the choice, and says why it does not
        // preview.
        let (_, unavailable) = live_engines(&plugins, whisper, on, allowed, has_model);
        assert_eq!(
            unavailable,
            Some(Unavailable {
                name: "Whisper".into(),
                why: Why::NoModel
            })
        );
    }

    #[test]
    fn an_engine_the_managed_settings_refuse_is_not_offered() {
        let (parakeet, whisper) = ("com.typewhisper.parakeet", "com.typewhisper.whisper-cpp");
        let plugins = [
            engine(parakeet, "NVIDIA Parakeet", "local"),
            engine(whisper, "Whisper", "local"),
        ];
        let on = |_: &str| true;
        let ready = |_: &tw_plugin_host::InstalledPlugin| Some(true);
        let allowed = |p: &tw_plugin_host::InstalledPlugin| p.manifest.id != whisper;
        let (engines, unavailable) = live_engines(&plugins, "", on, allowed, ready);
        assert_eq!(engines.len(), 1);
        assert_eq!(engines[0].0, parakeet);
        assert_eq!(unavailable, None);
        let (_, unavailable) = live_engines(&plugins, whisper, on, allowed, ready);
        assert_eq!(
            unavailable,
            Some(Unavailable {
                name: "Whisper".into(),
                why: Why::NotAllowed
            })
        );
    }

    fn state(state: &str, text: &str) -> (String, String) {
        (state.to_owned(), text.to_owned())
    }

    /// The appearance with `style`, the app's `state` and the text so far.
    fn with_live(style: Style, state: &str, live: &str) -> Appearance {
        let mut appearance = Appearance::new();
        appearance.layout.style = style;
        appearance.state = (state.to_owned(), String::new());
        appearance.live = live.to_owned();
        appearance
    }

    #[test]
    fn shows_the_text_so_far_while_the_dictation_runs() {
        let live = "Hello there";
        for state in ["recording", "processing"] {
            let appearance = with_live(Style::Standard, state, live);
            assert_eq!(live_shown(&appearance, state, true), live);
        }
        for state in ["idle", "ready", "inserting", "error", "cancelled"] {
            let appearance = with_live(Style::Compact, state, live);
            assert_eq!(live_shown(&appearance, state, true), "");
        }
        // Off, or the small capsule, shows none.
        let mut off = with_live(Style::Standard, "recording", live);
        off.live_enabled = false;
        assert_eq!(live_shown(&off, "recording", true), "");
        let minimal = with_live(Style::Minimal, "recording", live);
        assert_eq!(live_shown(&minimal, "recording", true), "");
        // Hidden with the indicator, as with Never.
        let hidden = with_live(Style::Standard, "recording", live);
        assert_eq!(live_shown(&hidden, "idle", true), "");
    }

    #[test]
    fn the_floating_card_shows_the_text_whatever_the_indicator_does() {
        let live = "Hello there";
        for style in Style::ALL {
            let mut appearance = with_live(style, "recording", live);
            appearance.live_look.placement = Placement::Floating;
            // Even while the indicator hides the dictation, as with Never.
            assert_eq!(live_shown(&appearance, "idle", true), live);
            appearance.state.0 = "inserting".to_owned();
            assert_eq!(live_shown(&appearance, "inserting", true), "");
        }
    }

    #[test]
    fn without_a_card_of_its_own_the_text_shows_beside_the_indicator() {
        let live = "Hello there";
        let mut appearance = with_live(Style::Standard, "recording", live);
        appearance.live_look.placement = Placement::Floating;
        assert_eq!(live_shown(&appearance, "recording", false), live);
        // As beside the indicator: hidden with it, and not in Minimal.
        assert_eq!(live_shown(&appearance, "idle", false), "");
        appearance.layout.style = Style::Minimal;
        assert_eq!(live_shown(&appearance, "recording", false), "");
    }

    #[test]
    fn long_text_is_cut_to_the_room_of_its_card() {
        let words: Vec<String> = (0..200).map(|n| format!("word{n}")).collect();
        let live = words.join(" ");
        let mut appearance = with_live(Style::Standard, "recording", &live);
        let attached = live_shown(&appearance, "recording", true);
        appearance.live_look.placement = Placement::Floating;
        let floating = live_shown(&appearance, "recording", true);
        assert!(attached.starts_with('…') && floating.starts_with('…'));
        assert!(floating.len() > attached.len());
        assert!(floating.ends_with("word199"));
    }

    #[test]
    fn always_shows_the_ready_pill_between_dictations() {
        let idle = state("idle", "");
        assert_eq!(
            shown(false, &idle, Visibility::Always),
            state("ready", "Ready")
        );
        assert_eq!(shown(false, &idle, Visibility::DuringActivity), idle);
        assert_eq!(shown(false, &idle, Visibility::Never), idle);
    }

    #[test]
    fn never_hides_a_dictation_but_shows_where_the_text_went() {
        assert_eq!(
            shown(false, &state("inserting", "Inserted"), Visibility::Never),
            state("idle", "")
        );
        assert_eq!(
            shown(false, &state("recording", "Recording"), Visibility::Never),
            state("idle", "")
        );
        let copied = state("copied", "Copied to clipboard");
        assert_eq!(shown(false, &copied, Visibility::Never), copied);
        let error = state("error", "No speech detected");
        assert_eq!(shown(false, &error, Visibility::Never), error);
    }

    #[test]
    fn the_preview_records_under_its_own_name() {
        for visibility in Visibility::ALL {
            assert_eq!(
                shown(true, &state("idle", ""), visibility),
                state("recording", "Indicator preview")
            );
        }
    }

    #[test]
    fn an_older_extension_hides_instead_of_showing_ready() {
        assert_eq!(for_extension("ready", "Ready", false), ("idle", ""));
        assert_eq!(for_extension("ready", "Ready", true), ("ready", "Ready"));
        assert_eq!(
            for_extension("recording", "Recording", false),
            ("recording", "Recording")
        );
    }

    #[test]
    fn the_last_change_of_the_capture_switch_wins() {
        let mut queue = CaptureQueue::default();
        // Off, on and off again while the first change runs: one run, which
        // applies the last state after the first.
        assert!(queue.request(true, true));
        assert!(!queue.request(false, true));
        assert!(!queue.request(true, true));
        assert!(!queue.request(false, true));
        assert_eq!(queue.applied(true), Some(false));
        assert_eq!(queue.applied(false), None);
        // Back to the state the run applies: nothing more to do.
        assert!(queue.request(true, true));
        assert!(!queue.request(false, true));
        assert!(!queue.request(true, true));
        assert_eq!(queue.applied(true), None);
        assert!(queue.request(false, true));
    }

    #[test]
    fn a_failed_capture_change_ends_the_run_with_the_indicator_shown() {
        let mut queue = CaptureQueue::default();
        // The setting applied at the start, then the user turns the switch
        // on and off while it fails.
        assert!(queue.request(true, false));
        assert!(!queue.asked);
        assert!(!queue.request(false, true));
        assert!(!queue.request(true, true));
        assert!(queue.asked);
        queue.failed();
        assert!(!queue.hidden);
        // The next change starts a run of its own.
        assert!(queue.request(true, true));
        assert_eq!(queue.applied(true), None);
    }

    #[test]
    fn the_preview_level_pauses_between_phrases() {
        assert_eq!(preview_level(2.3), 0.02);
        for step in 0..200 {
            let time = f64::from(step) * 0.01;
            let level = preview_level(time);
            assert!((0.05..=1.0).contains(&level), "{time}: {level}");
        }
    }
}
