//! Global shortcuts through the GlobalShortcuts portal.
//!
//! The desktop owns the key bindings: the app suggests a trigger, the user
//! confirms or changes it in a system dialog, and later sessions bind silently.
//! GNOME stores exactly the list a session binds and refuses a second bind in
//! the same session, so a session binds its whole list once.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use ashpd::desktop::global_shortcuts::{
    BindShortcutsOptions, ConfigureShortcutsOptions, GlobalShortcuts, ListShortcutsOptions,
    NewShortcut, Shortcut,
};
use ashpd::desktop::{CreateSessionOptions, ResponseError, Session};
use ashpd::zbus::{self, MatchRule, MessageStream, OwnedObjectPath, OwnedVariant};
use futures_util::{Stream, StreamExt, future};

use crate::i18n::tr;

const PORTAL_NAME: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const INTERFACE: &str = "org.freedesktop.portal.GlobalShortcuts";

/// The dictation shortcut's ID since the first version, which kept one
/// shortcut. Keeping it keeps the key the user gave it.
pub const DICTATE: &str = "dictate";
/// XDG shortcuts format. KDE Plasma ignores GTK-style triggers such as
/// `<Control><Alt>d` and registers the shortcut without a key.
pub const DEFAULT_TRIGGER: &str = "CTRL+ALT+d";

/// A shortcut to bind: its ID, what the desktop's dialog and settings call it,
/// and the key the app suggests, if any.
#[derive(Debug, Clone)]
pub struct NewBinding {
    pub id: String,
    pub description: String,
    pub trigger: Option<&'static str>,
}

/// A shortcut the desktop has bound, with what it shows for the binding:
/// `Press <Control><Alt>d` on GNOME, `Ctrl+Alt+D` on KDE, empty without a
/// key. See [`trigger_keys`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Binding {
    pub id: String,
    pub trigger_description: String,
}

impl From<&Shortcut> for Binding {
    fn from(shortcut: &Shortcut) -> Self {
        Self {
            id: shortcut.id().to_owned(),
            trigger_description: shortcut.trigger_description().to_owned(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShortcutEvent {
    Pressed,
    Released,
}

/// What a session hears from the desktop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Signal {
    /// A shortcut of the session went down or up.
    Key(String, ShortcutEvent),
    /// The user changed keys, for example in the desktop's settings.
    Changed(Vec<Binding>),
}

#[derive(Debug)]
pub enum BindError {
    /// The user closed the desktop's dialog without adding the shortcuts.
    Cancelled,
    Portal(ashpd::Error),
}

impl std::fmt::Display for BindError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BindError::Cancelled => f.write_str(&tr("Cancelled")),
            BindError::Portal(error) => error.fmt(f),
        }
    }
}

impl From<ashpd::Error> for BindError {
    fn from(error: ashpd::Error) -> Self {
        match error {
            // GNOME answers a closed dialog with "other", KDE with "cancelled".
            ashpd::Error::Response(ResponseError::Cancelled | ResponseError::Other) => {
                BindError::Cancelled
            }
            other => BindError::Portal(other),
        }
    }
}

impl From<zbus::Error> for BindError {
    fn from(error: zbus::Error) -> Self {
        BindError::Portal(error.into())
    }
}

/// An open portal session with its shortcuts. The keys stay taken until
/// [`ShortcutSession::close`] or until the app's bus connection ends.
pub struct ShortcutSession {
    portal: GlobalShortcuts,
    session: Session<GlobalShortcuts>,
}

impl ShortcutSession {
    /// Opens a session and binds `shortcuts`. The desktop shows its dialog
    /// for shortcuts it does not know yet: GNOME lists all of them again,
    /// KDE only the new ones. Returns the bound keys and the session's
    /// signals.
    pub async fn bind(
        connection: &zbus::Connection,
        shortcuts: &[NewBinding],
    ) -> Result<(Self, Vec<Binding>, impl Stream<Item = Signal> + use<>), BindError> {
        let portal = GlobalShortcuts::with_connection(connection.clone()).await?;
        let session = portal
            .create_session(CreateSessionOptions::default())
            .await?;
        // Subscribed before binding, so that no signal is missed.
        let signals = match session_signals(connection, &session, shortcuts).await {
            Ok(signals) => signals,
            Err(error) => {
                let _ = session.close().await;
                return Err(error.into());
            }
        };
        let new: Vec<NewShortcut> = shortcuts
            .iter()
            .map(|s| {
                NewShortcut::new(s.id.as_str(), s.description.as_str()).preferred_trigger(s.trigger)
            })
            .collect();
        let response = match portal
            .bind_shortcuts(&session, &new, None, BindShortcutsOptions::default())
            .await
            .and_then(|request| request.response())
        {
            Ok(response) => response,
            Err(error) => {
                let _ = session.close().await;
                return Err(error.into());
            }
        };
        let bindings = response.shortcuts().iter().map(Binding::from).collect();
        Ok((Self { portal, session }, bindings, signals))
    }

    /// The session's shortcuts and their keys as the desktop has them now.
    pub async fn list(&self) -> ashpd::Result<Vec<Binding>> {
        let response = self
            .portal
            .list_shortcuts(&self.session, ListShortcutsOptions::default())
            .await?
            .response()?;
        Ok(response.shortcuts().iter().map(Binding::from).collect())
    }

    /// The desktop can show its settings for the session's shortcuts.
    pub fn can_configure(&self) -> bool {
        self.portal.version() >= 2
    }

    /// Shows the desktop's settings for the session's shortcuts: a dialog on
    /// GNOME, System Settings on KDE. `token` lets the window take the focus.
    /// Changes come as [`Signal::Changed`].
    pub async fn configure(&self, token: Option<String>) -> ashpd::Result<()> {
        let options =
            ConfigureShortcutsOptions::default().set_activation_token(token.map(Into::into));
        self.portal
            .configure_shortcuts(&self.session, None, options)
            .await
    }

    /// Frees the session's keys at once.
    pub async fn close(&self) -> ashpd::Result<()> {
        self.session.close().await
    }
}

/// The session's signals. KDE sends `Activated` and `Deactivated` to every
/// session of the app, also for shortcuts another session bound, so a signal
/// counts only with this session's handle and one of its shortcuts' IDs.
async fn session_signals(
    connection: &zbus::Connection,
    session: &Session<GlobalShortcuts>,
    shortcuts: &[NewBinding],
) -> zbus::Result<impl Stream<Item = Signal> + use<>> {
    let path = session_path(session)?;
    let ids: HashSet<String> = shortcuts.iter().map(|s| s.id.clone()).collect();
    // One stream for all signals keeps them in the order the bus delivered
    // them. Two merged streams could hand over a release before an older
    // auto-repeat, which would then count as a new press.
    let owner = zbus::fdo::DBusProxy::new(connection)
        .await?
        .get_name_owner(PORTAL_NAME.try_into()?)
        .await?;
    let rule = MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .sender(owner.as_str())
        .path(PORTAL_PATH)
        .interface(INTERFACE)
        .build()?;
    let messages = MessageStream::for_match_rule(rule, connection, None).await?;
    let mut repeats = RepeatFilter::default();
    Ok(messages.filter_map(move |message| {
        let signal = message
            .ok()
            .and_then(|m| parse_signal(&m, &path, &ids))
            .and_then(|signal| match signal {
                Signal::Key(id, event) => repeats
                    .filter(&id, event == ShortcutEvent::Pressed)
                    .map(|event| Signal::Key(id, event)),
                changed => Some(changed),
            });
        future::ready(signal)
    }))
}

/// The session's object path, which its signals carry first. ashpd keeps it
/// to itself, but writes it out as the session's D-Bus value.
fn session_path(session: &Session<GlobalShortcuts>) -> zbus::Result<OwnedObjectPath> {
    let context = zbus::wire::serialized::Context::new(zbus::wire::LE, 0);
    let data = zbus::wire::to_bytes(context, session)?;
    Ok(data.deserialize::<OwnedObjectPath>()?.0)
}

fn parse_signal(
    message: &zbus::Message,
    path: &OwnedObjectPath,
    ids: &HashSet<String>,
) -> Option<Signal> {
    let header = message.header();
    let member = header.member()?.as_str();
    let body = message.body();
    match member {
        "Activated" | "Deactivated" => {
            let (session, id, _timestamp, _options): (
                OwnedObjectPath,
                String,
                u64,
                HashMap<String, OwnedVariant>,
            ) = body.deserialize().ok()?;
            if session != *path || !ids.contains(&id) {
                return None;
            }
            let event = if member == "Activated" {
                ShortcutEvent::Pressed
            } else {
                ShortcutEvent::Released
            };
            Some(Signal::Key(id, event))
        }
        "ShortcutsChanged" => {
            let (session, shortcuts): (OwnedObjectPath, Vec<Shortcut>) = body.deserialize().ok()?;
            (session == *path)
                .then(|| Signal::Changed(shortcuts.iter().map(Binding::from).collect()))
        }
        _ => None,
    }
}

/// GNOME repeats `Activated` while a key is held, every 30 ms after half a
/// second; KDE sends one. Only the first of a run counts as a press.
#[derive(Debug, Default)]
pub struct RepeatFilter {
    held: HashSet<String>,
}

impl RepeatFilter {
    /// `down` is true for `Activated`, false for `Deactivated`.
    pub fn filter(&mut self, id: &str, down: bool) -> Option<ShortcutEvent> {
        if down {
            self.held
                .insert(id.to_owned())
                .then_some(ShortcutEvent::Pressed)
        } else {
            self.held.remove(id);
            Some(ShortcutEvent::Released)
        }
    }
}

/// The keys of a binding, readable and one by one. GNOME describes a
/// binding as `Press <Control><Alt>d or Pause`, KDE as `Ctrl+Alt+D, Pause`;
/// both give `["Ctrl+Alt+D", "Pause"]`. A description in another form, such
/// as one GNOME translated, comes back whole. Empty means no key.
pub fn trigger_keys(description: &str) -> Vec<String> {
    let description = description.trim();
    if description.is_empty() {
        return Vec::new();
    }
    let keys: Vec<&str> = match description.strip_prefix("Press ") {
        Some(keys) => keys.split(" or ").collect(),
        None => description.split(", ").collect(),
    };
    keys.into_iter()
        .map(str::trim)
        .filter(|key| !key.is_empty())
        .map(readable_trigger)
        .collect()
}

/// Makes the desktop's trigger description readable.
///
/// GNOME describes the binding in GTK accelerator syntax, for example
/// `Press <Control><Alt>d`; this turns it into `Press Ctrl+Alt+D`, and a key
/// name such as `Control_R` into `Ctrl R`, as GNOME's dialog writes it.
/// Descriptions without accelerators, such as KDE's, pass through unchanged.
pub fn readable_trigger(description: &str) -> String {
    description
        .split(' ')
        .map(|word| {
            readable_accelerator(word)
                .or_else(|| readable_key_name(word))
                .unwrap_or_else(|| word.to_owned())
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn modifier_name(name: &str) -> Option<String> {
    Some(match name.to_ascii_lowercase().as_str() {
        "control" | "ctrl" | "primary" => tr("Ctrl"),
        "alt" | "mod1" => "Alt".to_owned(),
        "shift" => tr("Shift"),
        "super" | "mod4" => "Super".to_owned(),
        "meta" => "Meta".to_owned(),
        "hyper" => "Hyper".to_owned(),
        _ => return None,
    })
}

fn readable_accelerator(word: &str) -> Option<String> {
    let mut rest = word.strip_prefix('<')?;
    let mut parts = Vec::new();
    loop {
        let (modifier, after) = rest.split_once('>')?;
        parts.push(modifier_name(modifier)?);
        match after.strip_prefix('<') {
            Some(next) => rest = next,
            None => {
                rest = after;
                break;
            }
        }
    }
    if rest.is_empty() {
        return None;
    }
    let mut chars = rest.chars();
    let key = match (chars.next(), chars.next()) {
        (Some(c), None) => c.to_uppercase().collect(),
        _ => rest.to_owned(),
    };
    parts.push(key);
    Some(parts.join("+"))
}

/// A modifier key on its own, such as `Control_R`.
fn readable_key_name(word: &str) -> Option<String> {
    let (modifier, side) = word.split_once('_')?;
    if !matches!(side, "L" | "R") {
        return None;
    }
    Some(format!("{} {side}", modifier_name(modifier)?))
}

/// How a dictation shortcut's presses start and stop a recording.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trigger {
    /// A short press toggles, holding records until release.
    Hybrid,
    /// Records while held.
    PushToTalk,
    /// A press starts, the next press stops.
    Toggle,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    Start,
    Stop,
}

/// A press shorter than this keeps recording after release.
pub const TAP_THRESHOLD: Duration = Duration::from_millis(400);

/// Turns the presses and releases of the dictation shortcuts into start and
/// stop commands.
///
/// Any of them ends a recording that runs, however it started. A release
/// ends it only for the shortcut whose press started it: always for
/// push-to-talk, after a hold for hybrid, never for toggle. The app passes
/// whether a recording runs, so a recording that started or ended elsewhere,
/// such as from the menu, needs no bookkeeping here.
#[derive(Debug, Default)]
pub struct PressInterpreter {
    /// The shortcut whose press started the recording, and when, until its
    /// release.
    holder: Option<(Trigger, Instant)>,
}

impl PressInterpreter {
    /// Forgets the shortcut that started a recording. Call when a recording
    /// ends or starts without a dictation shortcut, such as from the menu or
    /// by a cancel, so that a key still held does not end the next one.
    pub fn reset(&mut self) {
        self.holder = None;
    }

    /// A push-to-talk or hybrid shortcut is held for the recording, which
    /// then ends with its release. A recording that runs without one is in
    /// toggle mode: started by the toggle shortcut, a short hybrid press or
    /// the menu.
    pub fn holds_recording(&self) -> bool {
        self.holder.is_some()
    }

    pub fn on_event(
        &mut self,
        trigger: Trigger,
        event: ShortcutEvent,
        recording: bool,
        now: Instant,
    ) -> Option<Command> {
        match event {
            ShortcutEvent::Pressed if recording => {
                self.holder = None;
                Some(Command::Stop)
            }
            ShortcutEvent::Pressed => {
                self.holder = (trigger != Trigger::Toggle).then_some((trigger, now));
                Some(Command::Start)
            }
            ShortcutEvent::Released => {
                let (holder, at) = self.holder.take_if(|(holder, _)| *holder == trigger)?;
                let ends = match holder {
                    Trigger::PushToTalk => true,
                    Trigger::Hybrid => now.duration_since(at) >= TAP_THRESHOLD,
                    Trigger::Toggle => false,
                };
                (recording && ends).then_some(Command::Stop)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use Command::{Start, Stop};
    use ShortcutEvent::{Pressed, Released};
    use Trigger::{Hybrid, PushToTalk, Toggle};

    /// Plays key signals as GNOME or KDE send them through the repeat filter
    /// and the interpreter, with the app's recording state in between.
    struct Desk {
        filter: RepeatFilter,
        interpreter: PressInterpreter,
        recording: bool,
        start: Instant,
        commands: Vec<(u64, Command)>,
    }

    impl Desk {
        fn new() -> Self {
            Self {
                filter: RepeatFilter::default(),
                interpreter: PressInterpreter::default(),
                recording: false,
                start: Instant::now(),
                commands: Vec::new(),
            }
        }

        fn signal(&mut self, ms: u64, trigger: Trigger, down: bool) {
            let id = format!("{trigger:?}");
            let Some(event) = self.filter.filter(&id, down) else {
                return;
            };
            let now = self.start + Duration::from_millis(ms);
            if let Some(command) = self
                .interpreter
                .on_event(trigger, event, self.recording, now)
            {
                self.recording = command == Start;
                self.commands.push((ms, command));
            }
        }

        /// GNOME: Activated on the press, again every 30 ms after half a
        /// second, Deactivated on the release.
        fn gnome_hold(&mut self, from: u64, to: u64, trigger: Trigger) {
            self.signal(from, trigger, true);
            let mut at = from + 500;
            while at < to {
                self.signal(at, trigger, true);
                at += 30;
            }
            self.signal(to, trigger, false);
        }

        /// KDE: one Activated and one Deactivated.
        fn kde_hold(&mut self, from: u64, to: u64, trigger: Trigger) {
            self.signal(from, trigger, true);
            self.signal(to, trigger, false);
        }
    }

    #[test]
    fn hybrid_hold_records_until_release_on_both_desktops() {
        let mut gnome = Desk::new();
        gnome.gnome_hold(0, 2000, Hybrid);
        let mut kde = Desk::new();
        kde.kde_hold(0, 2000, Hybrid);
        for desk in [gnome, kde] {
            assert_eq!(desk.commands, [(0, Start), (2000, Stop)]);
        }
    }

    #[test]
    fn hybrid_tap_toggles_on_both_desktops() {
        let mut gnome = Desk::new();
        gnome.gnome_hold(0, 150, Hybrid);
        gnome.gnome_hold(3000, 3100, Hybrid);
        gnome.gnome_hold(5000, 5100, Hybrid);
        let mut kde = Desk::new();
        kde.kde_hold(0, 150, Hybrid);
        kde.kde_hold(3000, 3100, Hybrid);
        kde.kde_hold(5000, 5100, Hybrid);
        for desk in [gnome, kde] {
            assert_eq!(desk.commands, [(0, Start), (3000, Stop), (5000, Start)]);
        }
    }

    #[test]
    fn push_to_talk_records_while_held_also_for_a_short_press() {
        let mut gnome = Desk::new();
        gnome.gnome_hold(0, 1500, PushToTalk);
        gnome.gnome_hold(2000, 2100, PushToTalk);
        let mut kde = Desk::new();
        kde.kde_hold(0, 1500, PushToTalk);
        kde.kde_hold(2000, 2100, PushToTalk);
        for desk in [gnome, kde] {
            assert_eq!(
                desk.commands,
                [(0, Start), (1500, Stop), (2000, Start), (2100, Stop)]
            );
        }
    }

    #[test]
    fn toggle_ignores_releases_and_holds() {
        let mut gnome = Desk::new();
        gnome.gnome_hold(0, 1500, Toggle);
        gnome.gnome_hold(4000, 4100, Toggle);
        let mut kde = Desk::new();
        kde.kde_hold(0, 1500, Toggle);
        kde.kde_hold(4000, 4100, Toggle);
        for desk in [gnome, kde] {
            assert_eq!(desk.commands, [(0, Start), (4000, Stop)]);
        }
    }

    #[test]
    fn any_dictation_shortcut_ends_a_recording_another_started() {
        let mut desk = Desk::new();
        desk.kde_hold(0, 100, Toggle);
        desk.kde_hold(2000, 2100, PushToTalk);
        assert_eq!(desk.commands, [(0, Start), (2000, Stop)]);

        // Holding hybrid while push-to-talk ends it: hybrid's release does
        // not start or stop anything.
        let mut desk = Desk::new();
        desk.signal(0, PushToTalk, true);
        desk.signal(500, Hybrid, true);
        desk.signal(1200, Hybrid, false);
        desk.signal(1300, PushToTalk, false);
        assert_eq!(desk.commands, [(0, Start), (500, Stop)]);
    }

    #[test]
    fn a_press_ends_a_recording_started_elsewhere() {
        let mut desk = Desk::new();
        // The menu started it.
        desk.recording = true;
        desk.kde_hold(0, 2000, Hybrid);
        desk.kde_hold(3000, 3100, Hybrid);
        assert_eq!(desk.commands, [(0, Stop), (3000, Start)]);
    }

    #[test]
    fn a_release_after_the_recording_ended_elsewhere_does_nothing() {
        let t = Instant::now();
        let mut p = PressInterpreter::default();
        assert_eq!(p.on_event(PushToTalk, Pressed, false, t), Some(Start));
        // The menu or a cancel ended it while the key was held.
        assert_eq!(
            p.on_event(PushToTalk, Released, false, t + Duration::from_secs(2)),
            None
        );
        // A refused start leaves no holder behind either.
        assert_eq!(p.on_event(Hybrid, Pressed, false, t), Some(Start));
        assert_eq!(
            p.on_event(Hybrid, Released, false, t + Duration::from_secs(2)),
            None
        );
        assert_eq!(p.on_event(Toggle, Pressed, false, t), Some(Start));
    }

    #[test]
    fn a_key_held_past_a_cancel_does_not_end_the_next_recording() {
        let t = Instant::now();
        let mut p = PressInterpreter::default();
        assert_eq!(p.on_event(PushToTalk, Pressed, false, t), Some(Start));
        // The recording is cancelled while the key stays down, and the menu
        // starts the next one.
        p.reset();
        assert_eq!(
            p.on_event(PushToTalk, Released, true, t + Duration::from_secs(3)),
            None
        );
        // Without the cancel, the release ends the recording it started.
        assert_eq!(p.on_event(PushToTalk, Pressed, false, t), Some(Start));
        assert_eq!(
            p.on_event(PushToTalk, Released, true, t + Duration::from_secs(1)),
            Some(Stop)
        );
    }

    #[test]
    fn only_a_recording_without_a_held_shortcut_is_in_toggle_mode() {
        let t = Instant::now();
        let ms = |ms| t + Duration::from_millis(ms);
        let mut p = PressInterpreter::default();
        p.on_event(Toggle, Pressed, false, t);
        assert!(!p.holds_recording());
        p.on_event(Toggle, Pressed, true, ms(500));

        // A short hybrid press turns into toggle mode at its release.
        p.on_event(Hybrid, Pressed, false, t);
        assert!(p.holds_recording());
        assert_eq!(p.on_event(Hybrid, Released, true, ms(200)), None);
        assert!(!p.holds_recording());
        p.on_event(Hybrid, Pressed, true, ms(900));

        // Push-to-talk and a held hybrid press hold it until the release.
        p.on_event(PushToTalk, Pressed, false, t);
        assert!(p.holds_recording());
        p.on_event(PushToTalk, Released, true, ms(5000));
        p.on_event(Hybrid, Pressed, false, t);
        assert!(p.on_event(Hybrid, Released, true, ms(800)).is_some());
        assert!(!p.holds_recording());
    }

    #[test]
    fn the_repeat_filter_keeps_shortcuts_apart() {
        let mut filter = RepeatFilter::default();
        assert_eq!(filter.filter("a", true), Some(Pressed));
        assert_eq!(filter.filter("b", true), Some(Pressed));
        assert_eq!(filter.filter("a", true), None);
        assert_eq!(filter.filter("a", false), Some(Released));
        assert_eq!(filter.filter("b", true), None);
        assert_eq!(filter.filter("a", true), Some(Pressed));
    }

    #[test]
    fn readable_trigger_rewrites_gtk_accelerators() {
        assert_eq!(
            readable_trigger("Press <Control><Alt>d"),
            "Press Ctrl+Alt+D"
        );
        assert_eq!(readable_trigger("<Shift><Super>space"), "Shift+Super+space");
        assert_eq!(readable_trigger("Ctrl+Alt+D"), "Ctrl+Alt+D");
        assert_eq!(readable_trigger("Press <Unknown>d"), "Press <Unknown>d");
        assert_eq!(readable_trigger("Press Control_R"), "Press Ctrl R");
        assert_eq!(readable_trigger("Print_Screen"), "Print_Screen");
        assert_eq!(readable_trigger(""), "");
    }

    #[test]
    fn trigger_keys_lists_each_key() {
        assert_eq!(trigger_keys("Press <Control><Alt>d"), ["Ctrl+Alt+D"]);
        assert_eq!(
            trigger_keys("Press <Control><Alt>d or Pause"),
            ["Ctrl+Alt+D", "Pause"]
        );
        assert_eq!(trigger_keys("Ctrl+Alt+D, Pause"), ["Ctrl+Alt+D", "Pause"]);
        assert_eq!(trigger_keys("Ctrl+Alt+D"), ["Ctrl+Alt+D"]);
        assert_eq!(trigger_keys("Press Control_R"), ["Ctrl R"]);
        assert_eq!(
            trigger_keys("Drücken Sie <Control>d"),
            ["Drücken Sie Ctrl+D"]
        );
        assert!(trigger_keys("").is_empty());
        assert!(trigger_keys("  ").is_empty());
    }
}
