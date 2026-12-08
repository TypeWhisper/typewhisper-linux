//! The microphone dictations record from, as on macOS: the input device and
//! the priority list on Dictation and in the status menu, the microphones the
//! audio server reports as they come and go, the microphone gain, the
//! microphone test, and a microphone that goes away while it records.

use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use gtk::glib;
use serde_json::Value;
use tw_platform::audio::LevelMonitor;
use tw_platform::gain::{self, GainMode, GainSetting, SharedGain};
use tw_platform::i18n::{tr, tr_with};
use tw_platform::microphones::{self, Microphones};
use tw_platform::settings::{self, Settings};

use super::{App, Phase, discard_dictation, preroll, workflows};
use crate::diagnostics::error_log::Category;
use crate::microphone_priority::{Edit, Priority};
use crate::pages::microphone::Notice;
use crate::status_menu::MicrophoneChoice;

/// How long a microphone stays missing before it counts as disconnected, as
/// on macOS, where a device can go away for a moment while it reconfigures.
const DISCONNECT_CONFIRMATION: Duration = Duration::from_millis(1500);
/// How long the notice of a disconnected microphone shows, as on macOS.
const DISCONNECT_NOTICE: Duration = Duration::from_secs(5);
/// How often the test checks that its microphone can still be read.
const TEST_CHECK: Duration = Duration::from_millis(250);

/// The app's microphone state.
#[derive(Default)]
pub(super) struct Microphone {
    priority: Priority,
    test: Option<Test>,
    /// Counts tests, so that a check only looks at its own.
    test_generation: u64,
    /// Counts notices, so that a timer only hides its own.
    notice_generation: u64,
    absences: Absences,
    /// Saving the list failed. The settings in memory already have it, so
    /// the next change saves again instead of finding it saved.
    unsaved: bool,
    /// The gain that dictations and the test apply, which they read as it
    /// changes.
    gain: SharedGain,
}

/// Microphones that went missing, each with the timer that confirms its
/// absence. A reconnect forgets the absence, so only an uninterrupted one can
/// end a recording, not one that started before the device came back.
#[derive(Default)]
struct Absences {
    timers: HashMap<String, u64>,
    generation: u64,
}

impl Absences {
    /// The generation of a new timer when `id` just went missing, or `None`
    /// while a timer for its current absence runs or has fired.
    fn went_missing(&mut self, id: &str) -> Option<u64> {
        if self.timers.contains_key(id) {
            return None;
        }
        self.generation += 1;
        self.timers.insert(id.to_owned(), self.generation);
        Some(self.generation)
    }

    /// Forgets the absences of the microphones that are back.
    fn keep_missing(&mut self, missing: impl Fn(&str) -> bool) {
        self.timers.retain(|id, _| missing(id));
    }

    /// Whether the timer `generation` still describes the absence of `id`.
    fn current(&self, id: &str, generation: u64) -> bool {
        self.timers.get(id) == Some(&generation)
    }
}

/// The running microphone test.
struct Test {
    /// Reading stops when it is dropped.
    monitor: LevelMonitor,
    /// The source it hears; `None` for the default input.
    source: Option<String>,
    /// The microphone behind `source`, the default input's too, so that the
    /// test moves along when the default changes.
    device: Option<String>,
    /// What the test row calls it.
    name: String,
}

/// Shows the saved list and gain, and follows the microphones the audio
/// server reports.
pub(super) fn start(app: &Rc<App>) {
    let gain = load_gain(&app.settings.borrow());
    {
        let mut microphone = app.microphone.borrow_mut();
        microphone.priority = Priority::load(&app.settings.borrow());
        microphone.gain.set(gain);
    }
    let group = &app.ui.dictation.microphone;
    group.show(&app.microphone.borrow().priority);
    group.show_gain(gain);
    group.connect_gain(glib::clone!(
        #[weak]
        app,
        move |setting| set_gain(&app, setting)
    ));
    group.connect_edit(glib::clone!(
        #[weak]
        app,
        move |edit| {
            // After the widget's own signal, as the change rebuilds its rows.
            glib::idle_add_local_once(glib::clone!(
                #[weak]
                app,
                move || apply(&app, edit)
            ));
        }
    ));
    group.connect_test(glib::clone!(
        #[weak]
        app,
        move || {
            if app.microphone.borrow().test.is_some() {
                stop_test(&app);
            } else {
                start_test(&app);
            }
        }
    ));
    // The test does not go on unseen, with another page or the window closed.
    group.connect_hidden(glib::clone!(
        #[weak]
        app,
        move || stop_test(&app)
    ));
    let changes = microphones::watch();
    let app = Rc::downgrade(app);
    glib::spawn_future_local(async move {
        while let Ok(connected) = changes.recv().await {
            let Some(app) = app.upgrade() else {
                return;
            };
            connected_changed(&app, connected);
        }
    });
}

/// The source the next recording opens; `None` for the default input.
pub(super) fn source(app: &App) -> Option<String> {
    app.microphone.borrow().priority.source()
}

/// The microphone a dictation that starts now records from.
pub(super) struct Input {
    /// The source it opens; `None` for the default input.
    pub source: Option<String>,
    /// The microphone behind it, see [`recording_device`].
    pub device: Option<String>,
    /// That microphone is a Bluetooth headset.
    pub bluetooth: bool,
}

pub(super) fn input(app: &App) -> Input {
    let microphone = app.microphone.borrow();
    let priority = &microphone.priority;
    let device = device(priority);
    let bluetooth = device
        .as_ref()
        .and_then(|id| priority.connected().get(id))
        .is_some_and(|m| m.bluetooth);
    Input {
        source: priority.source(),
        device,
        bluetooth,
    }
}

/// The gain dictations apply, which they read as it changes.
pub(super) fn gain(app: &App) -> SharedGain {
    app.microphone.borrow().gain.clone()
}

/// The gain of a dictation for `destination`, as macOS's
/// `microphoneGain(for:)`: the mode of its workflow, when the workflow sets
/// one, with the manual gain of the settings; otherwise the settings' gain.
/// The microphone test keeps the settings' gain, as on macOS.
pub(super) fn dictation_gain(app: &App, destination: &workflows::Destination) -> DictationGain {
    let mode = {
        let list = app.workflows.borrow();
        workflows::for_dictation(&list, destination).and_then(|w| workflow_gain_mode(&w.behavior))
    };
    DictationGain::new(&gain(app), mode)
}

/// The gain a dictation applies, which its recorder reads as it changes. As
/// on macOS, a change in the settings reaches it at once, apart from the
/// mode of a workflow that sets its own.
pub(super) struct DictationGain {
    shared: SharedGain,
    /// The mode of its workflow; `None` while it applies the settings' gain.
    mode: Option<GainMode>,
}

impl DictationGain {
    /// A workflow's mode gets a gain of its own, also when it is the mode
    /// the settings have now, so that changing those leaves it.
    fn new(settings: &SharedGain, mode: Option<GainMode>) -> Self {
        let shared = match mode {
            Some(mode) => {
                let own = SharedGain::default();
                own.set(GainSetting::new(mode, settings.get().manual_gain_db()));
                own
            }
            None => settings.clone(),
        };
        Self { shared, mode }
    }

    /// What the recorder reads.
    pub(super) fn shared(&self) -> SharedGain {
        self.shared.clone()
    }

    /// The settings' gain became `setting`: a workflow's mode stays, with
    /// the new manual gain, as macOS's
    /// `applyEffectiveMicrophoneGainToAudioServices()`. Without one the
    /// dictation reads the settings' gain itself.
    fn follow(&self, setting: GainSetting) {
        if let Some(mode) = self.mode {
            self.shared
                .set(GainSetting::new(mode, setting.manual_gain_db()));
        }
    }
}

/// The gain mode a workflow sets in place of the settings', as macOS's
/// `microphoneGainOverride`: `microphoneGainModeRaw`, else the older
/// `microphoneBoostOverride` as Whisper Mode or off. Both come with a
/// workflow from macOS; the Linux editor does not offer them yet.
fn workflow_gain_mode(behavior: &tw_workflows::Behavior) -> Option<GainMode> {
    behavior
        .extra
        .get("microphoneGainModeRaw")
        .and_then(Value::as_str)
        .and_then(GainMode::from_raw)
        .or_else(|| {
            behavior
                .extra
                .get("microphoneBoostOverride")
                .and_then(Value::as_bool)
                .map(|on| {
                    if on {
                        GainMode::Automatic
                    } else {
                        GainMode::Off
                    }
                })
        })
}

/// The microphone gain as saved, as on macOS: a saved mode, or Whisper Mode
/// from the former switch while none is saved.
fn load_gain(settings: &Settings) -> GainSetting {
    let mode = settings
        .string(settings::MICROPHONE_GAIN_MODE)
        .and_then(|mode| GainMode::from_raw(&mode))
        .unwrap_or(
            if settings.bool(settings::MICROPHONE_BOOST_ENABLED, false) {
                GainMode::Automatic
            } else {
                GainMode::Off
            },
        );
    let gain_db = settings
        .number(settings::MICROPHONE_MANUAL_GAIN_DB)
        .unwrap_or(gain::DEFAULT_MANUAL_GAIN_DB);
    GainSetting::new(mode, gain_db)
}

/// The keys and values that save `setting`. The former switch is written
/// too, as the macOS app does, so that older versions and backups keep it.
fn stored_gain(setting: GainSetting) -> Vec<(&'static str, Value)> {
    vec![
        (
            settings::MICROPHONE_GAIN_MODE,
            Value::String(setting.mode.raw().to_owned()),
        ),
        (
            settings::MICROPHONE_BOOST_ENABLED,
            Value::Bool(setting.mode == GainMode::Automatic),
        ),
        (
            settings::MICROPHONE_MANUAL_GAIN_DB,
            Value::from(setting.manual_gain_db()),
        ),
    ]
}

/// A new gain applies at once, also to a dictation and a test that run.
fn set_gain(app: &Rc<App>, setting: GainSetting) {
    {
        let state = app.state.borrow();
        let dictation = state.recorder.as_ref().map(|r| &r.gain);
        apply_gain(&app.microphone.borrow().gain, dictation, setting);
    }
    let saved = app.settings.borrow_mut().set_values(stored_gain(setting));
    if let Err(error) = saved {
        app.notice(&tr_with(
            "The setting could not be saved: {error}",
            &[("error", &error.to_string())],
        ));
    }
}

/// `setting` becomes the settings' gain, and reaches the dictation that
/// records.
fn apply_gain(settings: &SharedGain, dictation: Option<&DictationGain>, setting: GainSetting) {
    settings.set(setting);
    if let Some(dictation) = dictation {
        dictation.follow(setting);
    }
}

/// The microphone a dictation that starts now records from: the chosen one,
/// or the server's default input, so that losing either ends the recording
/// as on macOS. A default that is a monitor or unknown counts as none.
pub(super) fn recording_device(app: &App) -> Option<String> {
    device(&app.microphone.borrow().priority)
}

/// The microphone `priority` records from: the chosen one, or the server's
/// default input when that is a listed input.
fn device(priority: &Priority) -> Option<String> {
    priority.source().or_else(|| {
        let connected = priority.connected();
        connected
            .default
            .as_ref()
            .map(|default| default.id.clone())
            .filter(|id| connected.is_connected(id))
    })
}

/// The microphone chosen in the status menu, as the input device on Dictation.
pub(super) fn choose(app: &Rc<App>, id: Option<String>) {
    apply(app, Edit::Choose(id));
}

/// The name of the default input and the microphones, for the status menu.
pub(super) fn menu(app: &App) -> (Option<String>, Vec<MicrophoneChoice>) {
    let microphone = app.microphone.borrow();
    let priority = &microphone.priority;
    let active = priority.active().map(|e| e.id.as_str());
    let connected = &priority.connected().inputs;
    let mut choices: Vec<MicrophoneChoice> = connected
        .iter()
        .map(|m| MicrophoneChoice {
            id: m.id.clone(),
            label: m.name.clone(),
            selected: active == Some(m.id.as_str()),
            connected: true,
        })
        .collect();
    choices.extend(
        priority
            .entries()
            .iter()
            .filter(|e| !priority.is_connected(e))
            .map(|e| MicrophoneChoice {
                id: e.id.clone(),
                label: e.name.clone(),
                selected: false,
                connected: false,
            }),
    );
    let default = priority
        .connected()
        .default
        .as_ref()
        .map(|d| d.name.clone());
    (default, choices)
}

/// Stops the test while a dictation records, and keeps it from starting.
pub(super) fn refresh_test(app: &Rc<App>) {
    let recording = app.state.borrow().phase == Phase::Recording;
    if recording {
        stop_test(app);
    }
    app.ui.dictation.microphone.set_test_sensitive(!recording);
}

pub(super) fn stop_test(app: &Rc<App>) {
    let test = {
        let mut microphone = app.microphone.borrow_mut();
        microphone.test_generation += 1;
        microphone.test.take()
    };
    if test.is_some() {
        app.ui.dictation.microphone.show_test(None);
    }
}

fn apply(app: &Rc<App>, edit: Edit) {
    let edited = app.microphone.borrow_mut().priority.apply(edit);
    if edited {
        show_notice(app, None);
    }
    changed(app, true);
}

/// Takes in what the audio server reports. A microphone in use that is gone
/// counts as disconnected once it stays away, as on macOS.
fn connected_changed(app: &Rc<App>, connected: Microphones) {
    let selected = {
        let mut microphone = app.microphone.borrow_mut();
        let selected = microphone.priority.source();
        microphone.priority.set_connected(connected);
        let Microphone {
            priority, absences, ..
        } = &mut *microphone;
        absences.keep_missing(|id| !priority.connected().is_connected(id));
        selected
    };
    let recording = app
        .state
        .borrow()
        .recorder
        .as_ref()
        .and_then(|r| r.microphone.clone());
    let gone = |id: &Option<String>| {
        id.as_ref()
            .filter(|id| {
                !app.microphone
                    .borrow()
                    .priority
                    .connected()
                    .is_connected(id)
            })
            .cloned()
    };
    if let Some(id) = gone(&selected) {
        confirm_disconnect(app, id, true);
    }
    if let Some(id) = gone(&recording).filter(|id| Some(id) != selected.as_ref()) {
        confirm_disconnect(app, id, false);
    }
    changed(app, false);
}

/// Saves and shows the list after a change, and moves the test to the
/// microphone a dictation would use now. `asked` when the user changed it,
/// not a microphone that came or went.
fn changed(app: &Rc<App>, asked: bool) {
    let failed = {
        let mut microphone = app.microphone.borrow_mut();
        let mut settings = app.settings.borrow_mut();
        if microphone.unsaved || !microphone.priority.is_saved_in(&settings) {
            let saved = settings.set_values(microphone.priority.stored());
            microphone.unsaved = saved.is_err();
            saved.err()
        } else {
            None
        }
    };
    if let Some(error) = failed {
        let text = tr_with(
            "The setting could not be saved: {error}",
            &[("error", &error.to_string())],
        );
        if asked {
            app.notice(&text);
        } else {
            app.toast(&text);
        }
    }
    app.ui
        .dictation
        .microphone
        .show(&app.microphone.borrow().priority);
    follow_test(app);
    preroll::refresh(app);
    app.refresh_status_menu();
}

/// After `DISCONNECT_CONFIRMATION`, a microphone `id` that is still gone ends
/// the recording that uses it with "Microphone disconnected", and, if it was
/// the `selected` one, Dictation says which microphone is used instead.
fn confirm_disconnect(app: &Rc<App>, id: String, selected: bool) {
    let Some(generation) = app.microphone.borrow_mut().absences.went_missing(&id) else {
        return;
    };
    let app = Rc::downgrade(app);
    glib::timeout_add_local_once(DISCONNECT_CONFIRMATION, move || {
        let Some(app) = app.upgrade() else {
            return;
        };
        // The microphone came back since, possibly to go away again later:
        // that later absence has its own timer.
        if !app.microphone.borrow().absences.current(&id, generation) {
            return;
        }
        let records = {
            let state = app.state.borrow();
            state.phase == Phase::Recording
                && state
                    .recorder
                    .as_ref()
                    .is_some_and(|r| r.microphone.as_ref() == Some(&id))
        };
        // As on macOS, the recording is dropped rather than transcribed with
        // a gap.
        if records && discard_dictation(&app) {
            app.dictation_failed(&tr("Microphone disconnected"), Category::Recording);
        }
        if selected {
            let text = match app.microphone.borrow().priority.active() {
                Some(entry) => tr_with(
                    "Microphone disconnected. Using {microphone} instead.",
                    &[("microphone", &entry.name)],
                ),
                None => tr("Microphone disconnected. Falling back to system default."),
            };
            show_notice(&app, Some((&text, Notice::Warning)));
            let generation = app.microphone.borrow().notice_generation;
            let app = Rc::downgrade(&app);
            glib::timeout_add_local_once(DISCONNECT_NOTICE, move || {
                if let Some(app) = app.upgrade()
                    && app.microphone.borrow().notice_generation == generation
                {
                    show_notice(&app, None);
                }
            });
        }
    });
}

fn show_notice(app: &App, notice: Option<(&str, Notice)>) {
    app.microphone.borrow_mut().notice_generation += 1;
    app.ui.dictation.microphone.show_notice(notice);
}

/// What the test row calls the microphone it hears.
fn test_name(priority: &Priority) -> String {
    if let Some(entry) = priority.active() {
        return entry.name.clone();
    }
    match &priority.connected().default {
        Some(default) => tr_with(
            "System Default ({microphone})",
            &[("microphone", &default.name)],
        ),
        None => tr("System Default"),
    }
}

/// Opens the microphone a dictation would use now and shows its level, as
/// "Test Microphone" does on macOS, until it is stopped.
fn start_test(app: &Rc<App>) {
    if app.state.borrow().phase == Phase::Recording {
        return;
    }
    stop_test(app);
    show_notice(app, None);
    let (source, device, name, gain) = {
        let microphone = app.microphone.borrow();
        (
            microphone.priority.source(),
            device(&microphone.priority),
            test_name(&microphone.priority),
            microphone.gain.clone(),
        )
    };
    // As on macOS, the test shows the level with the gain, so that the
    // boost can be set while one speaks.
    let monitor = match LevelMonitor::start(source.as_deref(), gain) {
        Ok(monitor) => monitor,
        Err(error) => {
            show_notice(app, Some((&error, Notice::Error)));
            return;
        }
    };
    let meter = monitor.level_meter();
    let generation = {
        let mut microphone = app.microphone.borrow_mut();
        microphone.test = Some(Test {
            monitor,
            source,
            device,
            name: name.clone(),
        });
        microphone.test_generation
    };
    app.ui.dictation.microphone.show_test(Some((&name, meter)));
    let app = Rc::downgrade(app);
    glib::timeout_add_local(TEST_CHECK, move || {
        let Some(app) = app.upgrade() else {
            return glib::ControlFlow::Break;
        };
        let failure = {
            let microphone = app.microphone.borrow();
            if microphone.test_generation != generation {
                return glib::ControlFlow::Break;
            }
            microphone.test.as_ref().and_then(|t| t.monitor.failure())
        };
        match failure {
            Some(error) => {
                stop_test(&app);
                show_notice(&app, Some((&error, Notice::Error)));
                glib::ControlFlow::Break
            }
            None => glib::ControlFlow::Continue,
        }
    });
}

/// Keeps a running test on the microphone a dictation would use. A chosen
/// microphone that went away ends the test, as on macOS; with the default
/// input, the test moves to the new default, which some audio servers do
/// not do for a stream that is open.
fn follow_test(app: &Rc<App>) {
    let (tested, now, gone, renamed) = {
        let mut microphone = app.microphone.borrow_mut();
        let name = test_name(&microphone.priority);
        let now = device(&microphone.priority);
        let connected = microphone.priority.connected().clone();
        let Some(test) = microphone.test.as_mut() else {
            return;
        };
        let gone = test
            .source
            .as_ref()
            .is_some_and(|id| !connected.is_connected(id));
        let renamed = (test.name != name).then(|| name.clone());
        test.name = name;
        (test.device.clone(), now, gone, renamed)
    };
    if gone {
        stop_test(app);
    } else if tested != now {
        start_test(app);
    } else if let Some(name) = renamed {
        app.ui.dictation.microphone.rename_test(&name);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_workflow_sets_the_gain_mode_as_on_macos() {
        let behavior = |extra: serde_json::Value| tw_workflows::Behavior {
            extra: extra.as_object().cloned().unwrap_or_default(),
            ..tw_workflows::Behavior::default()
        };
        assert_eq!(workflow_gain_mode(&behavior(serde_json::json!({}))), None);
        assert_eq!(
            workflow_gain_mode(&behavior(
                serde_json::json!({"microphoneGainModeRaw": "manual"})
            )),
            Some(GainMode::Manual)
        );
        // The older switch, also beside a mode this version does not know.
        assert_eq!(
            workflow_gain_mode(&behavior(
                serde_json::json!({"microphoneBoostOverride": true})
            )),
            Some(GainMode::Automatic)
        );
        assert_eq!(
            workflow_gain_mode(&behavior(serde_json::json!({
                "microphoneGainModeRaw": "studio", "microphoneBoostOverride": false
            }))),
            Some(GainMode::Off)
        );
        // The mode wins over the switch, as macOS reads it.
        assert_eq!(
            workflow_gain_mode(&behavior(serde_json::json!({
                "microphoneGainModeRaw": "off", "microphoneBoostOverride": true
            }))),
            Some(GainMode::Off)
        );
    }

    #[test]
    fn a_workflow_keeps_its_mode_and_takes_the_manual_gain_of_the_settings() {
        let settings = SharedGain::default();
        settings.set(GainSetting::new(GainMode::Manual, 6.0));
        // A workflow that sets the mode the settings have when it begins.
        let same = DictationGain::new(&settings, Some(GainMode::Manual));
        let plain = DictationGain::new(&settings, None);
        // The mode changes in the settings while it records.
        let off = GainSetting::new(GainMode::Off, 6.0);
        apply_gain(&settings, Some(&same), off);
        assert_eq!(same.shared().get(), GainSetting::new(GainMode::Manual, 6.0));
        apply_gain(&settings, Some(&plain), off);
        assert_eq!(plain.shared().get(), off);
        // A workflow whose mode differs from the settings' takes a new
        // manual gain.
        let other = DictationGain::new(&settings, Some(GainMode::Manual));
        assert_eq!(
            other.shared().get(),
            GainSetting::new(GainMode::Manual, 6.0)
        );
        let louder = GainSetting::new(GainMode::Off, 12.0);
        apply_gain(&settings, Some(&other), louder);
        assert_eq!(
            other.shared().get(),
            GainSetting::new(GainMode::Manual, 12.0)
        );
        assert_eq!(settings.get(), louder);
        // Without a workflow mode the dictation reads the settings' gain.
        assert_eq!(plain.shared().get(), louder);
        // The microphone test, with no dictation, takes the settings' gain.
        apply_gain(&settings, None, off);
        assert_eq!(settings.get(), off);
        assert_eq!(
            other.shared().get(),
            GainSetting::new(GainMode::Manual, 12.0)
        );
    }

    #[test]
    fn only_an_uninterrupted_absence_counts() {
        let mut absences = Absences::default();
        // Gone at 0 ms: a timer starts. More reports while it is gone start none.
        let first = absences.went_missing("usb").unwrap();
        assert_eq!(absences.went_missing("usb"), None);
        // Back at 1000 ms, gone again at 1400 ms.
        absences.keep_missing(|_| false);
        let second = absences.went_missing("usb").unwrap();
        // At 1500 ms the first timer no longer counts; the second does at 2900 ms.
        assert!(!absences.current("usb", first));
        assert!(absences.current("usb", second));
    }

    #[test]
    fn the_device_is_the_chosen_one_or_a_listed_default() {
        let input = |id: &str| microphones::Microphone {
            id: id.into(),
            name: id.into(),
            bluetooth: false,
        };
        let mut priority = Priority::default();
        priority.set_connected(Microphones {
            inputs: vec![input("usb")],
            default: Some(input("usb")),
        });
        assert_eq!(device(&priority).as_deref(), Some("usb"));
        // A monitor as the default is no microphone.
        priority.set_connected(Microphones {
            inputs: vec![input("usb")],
            default: Some(input("monitor")),
        });
        assert_eq!(device(&priority), None);
    }

    #[test]
    fn reads_and_writes_the_gain_with_the_macos_keys() {
        let dir = std::env::temp_dir().join(format!("tw-gain-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        let _ = std::fs::remove_file(&path);
        let mut settings = Settings::load_from(path.clone());
        assert_eq!(load_gain(&settings), GainSetting::new(GainMode::Off, 6.0));
        // The former Whisper Mode switch, while no mode is saved.
        settings
            .set_bool(settings::MICROPHONE_BOOST_ENABLED, true)
            .unwrap();
        assert_eq!(load_gain(&settings).mode, GainMode::Automatic);
        settings
            .set_values(stored_gain(GainSetting::new(GainMode::Manual, 12.0)))
            .unwrap();
        let again = Settings::load_from(path.clone());
        assert_eq!(load_gain(&again), GainSetting::new(GainMode::Manual, 12.0));
        assert!(!again.bool(settings::MICROPHONE_BOOST_ENABLED, true));
        assert_eq!(
            again.string(settings::MICROPHONE_GAIN_MODE).as_deref(),
            Some("manual")
        );
        // A gain out of range is clamped as on macOS.
        settings
            .set_number(settings::MICROPHONE_MANUAL_GAIN_DB, 35.0)
            .unwrap();
        assert_eq!(load_gain(&settings).manual_gain_db(), 20.0);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_fired_timer_is_not_repeated_while_the_microphone_stays_away() {
        let mut absences = Absences::default();
        let generation = absences.went_missing("usb").unwrap();
        absences.keep_missing(|id| id == "usb");
        assert!(absences.current("usb", generation));
        assert_eq!(absences.went_missing("usb"), None);
        assert!(absences.went_missing("bluetooth").is_some());
    }
}
