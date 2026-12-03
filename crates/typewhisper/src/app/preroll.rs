//! "Start speaking right away" and "Faster Bluetooth start" on Dictation, as
//! on macOS. With the first, the microphone stays open between dictations,
//! and each one begins with the last half second before the hotkey, so that
//! the first words are not cut off. A Bluetooth headset gets the second in
//! its place: its microphone stays open but keeps no audio, so that a
//! dictation does not wait for the headset to switch to its headset mode.
//!
//! Both release the microphone while the screen is locked and while the
//! system sleeps, and open it again afterwards. While the lock is not known,
//! such as without logind, the microphone stays closed, and once logind has
//! answered without it, a note below the switch says so. A stream that fails
//! opens again after a pause; after the fourth failure within a minute it
//! stays closed until a setting, the microphone, sleep or the lock changes,
//! or a dictation has recorded.

use std::rc::Rc;
use std::time::{Duration, Instant};

use gtk::glib;
use tw_platform::audio::{OpenMicrophone, PREROLL, Recorder};
use tw_platform::gain::SharedGain;
use tw_platform::i18n::tr_with;
use tw_platform::settings;

use super::{App, microphone};
use crate::login1::{self, Event};

/// How often the open stream is checked, and how long it may deliver
/// nothing before it counts as failed, as on macOS.
const WATCHDOG_INTERVAL: Duration = Duration::from_secs(2);
const STALL_LIMIT: Duration = Duration::from_secs(1);

#[derive(Default)]
pub(super) struct Preroll {
    armed: Option<Armed>,
    asleep: bool,
    /// Whether the screen is locked; `None` until logind has said. The
    /// microphone stays closed while it is not known, so that a start on a
    /// locked screen, or without logind, does not open it.
    locked: Option<bool>,
    /// logind has answered at startup, or could not be asked.
    answered: bool,
    rearm: Rearm,
    /// Counts the timers that open a failed stream again, so that only the
    /// last one does.
    retry_generation: u64,
    /// Sleep and the screen lock, while logind reports them.
    _watch: Option<login1::Watch>,
    watchdog: Option<glib::SourceId>,
}

/// The open microphone, and what it was opened for.
struct Armed {
    microphone: OpenMicrophone,
    wanted: Wanted,
}

/// The stream that the settings, the microphone and the session ask for.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Wanted {
    /// The source it opens; `None` for the default input.
    source: Option<String>,
    /// The microphone behind it, so that a new default opens a new stream.
    device: Option<String>,
    /// It keeps the last half second; a Bluetooth headset keeps nothing.
    keeps_audio: bool,
}

/// When a failed stream opens again, as on macOS: after 0.5, 2 and 5
/// seconds, and no more after a fourth failure within a minute.
#[derive(Debug, Default)]
struct Rearm {
    failures: Vec<Instant>,
    given_up: bool,
    /// No stream opens before then.
    paused_until: Option<Instant>,
    /// The microphone the failures belong to; another one starts afresh.
    device: Option<String>,
}

const FAILURE_WINDOW: Duration = Duration::from_secs(60);
const MAX_FAILURES: usize = 3;
const BACKOFF: [Duration; 3] = [
    Duration::from_millis(500),
    Duration::from_secs(2),
    Duration::from_secs(5),
];

impl Rearm {
    /// Counts a failure at `now`; the pause until the next try, or `None`
    /// once it gives up.
    fn failed(&mut self, now: Instant) -> Option<Duration> {
        self.failures
            .retain(|failure| now.duration_since(*failure) <= FAILURE_WINDOW);
        self.failures.push(now);
        if self.failures.len() > MAX_FAILURES {
            self.given_up = true;
            self.paused_until = None;
            return None;
        }
        let delay = BACKOFF[self.failures.len().min(BACKOFF.len()) - 1];
        self.paused_until = Some(now + delay);
        Some(delay)
    }

    fn allows(&self, now: Instant) -> bool {
        !self.given_up && self.paused_until.is_none_or(|until| now >= until)
    }

    /// Forgets the failures, for the same microphone.
    fn reset(&mut self) {
        *self = Self {
            device: self.device.take(),
            ..Self::default()
        };
    }
}

/// Shows the settings and follows them, sleep and the screen lock.
pub(super) fn start(app: &Rc<App>) {
    let group = &app.ui.dictation.microphone;
    for (row, key) in [
        (&group.preroll, settings::MICROPHONE_PREROLL_ENABLED),
        (
            &group.bluetooth_start,
            settings::BLUETOOTH_INSTANT_START_ENABLED,
        ),
    ] {
        row.set_active(app.settings.borrow().bool(key, false));
        row.connect_active_notify(glib::clone!(
            #[weak]
            app,
            move |row| {
                let saved = app.settings.borrow_mut().set_bool(key, row.is_active());
                if let Err(error) = saved {
                    app.notice(&tr_with(
                        "The setting could not be saved: {error}",
                        &[("error", &error.to_string())],
                    ));
                }
                app.preroll.borrow_mut().rearm.reset();
                refresh(&app);
            }
        ));
    }
    let weak = Rc::downgrade(app);
    glib::spawn_future_local(async move {
        let events = weak.clone();
        let watched = login1::watch(move |event| {
            if let Some(app) = events.upgrade() {
                session_changed(&app, event);
            }
        })
        .await;
        let Some(app) = weak.upgrade() else {
            return;
        };
        let mut preroll = app.preroll.borrow_mut();
        let locked = match watched {
            Ok((watch, locked)) => {
                preroll._watch = Some(watch);
                locked
            }
            Err(error) => {
                eprintln!(
                    "typewhisper: sleep and the screen lock cannot be followed, so the \
                     microphone does not stay open between dictations: {error}"
                );
                None
            }
        };
        preroll.started_locked(locked);
        drop(preroll);
        refresh(&app);
    });
}

/// Sleep and the lock release the stream; waking and unlocking open a new
/// one. As on macOS, waking leaves it closed while the screen is still
/// locked, and unlocking while the system is still asleep.
fn session_changed(app: &Rc<App>, event: Event) {
    app.preroll.borrow_mut().apply(event);
    refresh(app);
}

impl Preroll {
    fn apply(&mut self, event: Event) {
        match event {
            Event::Sleeping(asleep) => {
                self.asleep = asleep;
                if !asleep {
                    // A stream from before the sleep is not trusted, also
                    // when the signal before it was missed.
                    self.armed = None;
                }
            }
            Event::Locked(locked) => self.locked = Some(locked),
        }
        if matches!(event, Event::Sleeping(false) | Event::Locked(false)) {
            self.rearm.reset();
        }
    }

    /// Takes the lock state logind reported at startup, `None` when it did
    /// not say or could not be asked, unless a change of the lock came in
    /// while it answered, which is newer.
    fn started_locked(&mut self, locked: Option<bool>) {
        self.answered = true;
        if self.locked.is_none() {
            self.locked = locked;
        }
    }

    /// logind has answered and the lock is still not known, so the switches
    /// do nothing until a change of the lock comes in, which without logind
    /// it never does. Before the answer nothing is certain yet, so that the
    /// note does not flash up at every start.
    fn lock_unknown(&self) -> bool {
        self.answered && self.locked.is_none()
    }

    /// The system is awake and the screen known to be unlocked.
    fn session_allows(&self) -> bool {
        !self.asleep && self.locked == Some(false)
    }
}

/// Opens, keeps or closes the stream for the settings, the microphone and
/// the session as they are now. Nothing new opens while a recording runs;
/// a recording that took the stream over gives it back when it stops.
pub(super) fn refresh(app: &Rc<App>) {
    let input = microphone::input(app);
    let group = &app.ui.dictation.microphone;
    group.show_bluetooth(input.bluetooth);
    let lock_unknown = app.preroll.borrow().lock_unknown();
    group.show_preroll_unavailable(lock_unknown);
    let key = if input.bluetooth {
        settings::BLUETOOTH_INSTANT_START_ENABLED
    } else {
        settings::MICROPHONE_PREROLL_ENABLED
    };
    let enabled = app.settings.borrow().bool(key, false);
    let recording = app.state.borrow().recorder.is_some();
    let mut preroll = app.preroll.borrow_mut();
    if preroll.rearm.device != input.device {
        preroll.rearm = Rearm {
            device: input.device.clone(),
            ..Rearm::default()
        };
    }
    let allowed = enabled
        && input.device.is_some()
        && preroll.session_allows()
        && preroll.rearm.allows(Instant::now());
    let wanted = allowed.then_some(Wanted {
        source: input.source,
        device: input.device,
        keeps_audio: !input.bluetooth,
    });
    if preroll.armed.as_ref().map(|armed| &armed.wanted) != wanted.as_ref() {
        preroll.armed = None;
    }
    if let Some(wanted) = wanted
        && preroll.armed.is_none()
        && !recording
    {
        let keep = if wanted.keeps_audio {
            PREROLL
        } else {
            Duration::ZERO
        };
        match OpenMicrophone::open(wanted.source.as_deref(), keep) {
            Ok(microphone) => preroll.armed = Some(Armed { microphone, wanted }),
            Err(error) => eprintln!("typewhisper: the microphone cannot stay open: {error}"),
        }
    }
    let open = preroll.armed.is_some();
    match (open, preroll.watchdog.is_some()) {
        (true, false) => {
            let weak = Rc::downgrade(app);
            preroll.watchdog = Some(glib::timeout_add_local(WATCHDOG_INTERVAL, move || {
                let Some(app) = weak.upgrade() else {
                    return glib::ControlFlow::Break;
                };
                check(&app);
                glib::ControlFlow::Continue
            }));
        }
        (false, true) => {
            if let Some(watchdog) = preroll.watchdog.take() {
                watchdog.remove();
            }
        }
        _ => {}
    }
}

/// Closes a stream that failed or delivers nothing, and opens it again
/// after a pause.
fn check(app: &Rc<App>) {
    let recording = app.state.borrow().recorder.is_some();
    let mut preroll = app.preroll.borrow_mut();
    let Some(armed) = preroll.armed.as_ref() else {
        return;
    };
    // A recording that has the stream ends with its failure by itself.
    let failure = armed.microphone.failure().or_else(|| {
        (!recording && armed.microphone.stalled(STALL_LIMIT))
            .then(|| "no audio for a second".to_owned())
    });
    let Some(failure) = failure else {
        return;
    };
    eprintln!("typewhisper: the microphone kept open between dictations stopped: {failure}");
    preroll.armed = None;
    let Some(delay) = preroll.rearm.failed(Instant::now()) else {
        eprintln!(
            "typewhisper: the microphone stays closed between dictations after repeated \
             failures, until a setting, the microphone, sleep or the screen lock changes"
        );
        return;
    };
    preroll.retry_generation += 1;
    let generation = preroll.retry_generation;
    let weak = Rc::downgrade(app);
    glib::timeout_add_local_once(delay, move || {
        if let Some(app) = weak.upgrade()
            && app.preroll.borrow().retry_generation == generation
        {
            refresh(&app);
        }
    });
}

/// A recording from the open microphone, with `gain` and `tap` as for
/// `Recorder::start_with`, when the stream is open for `source`. Otherwise
/// the tap comes back, and a stream that cannot be taken over closes, so
/// that the dictation opens one of its own, as on macOS.
pub(super) fn record<T: FnMut(&[f32]) + Send + 'static>(
    app: &App,
    source: &Option<String>,
    gain: SharedGain,
    tap: T,
) -> Result<Recorder, T> {
    let device = microphone::input(app).device;
    let mut preroll = app.preroll.borrow_mut();
    let Some(armed) = preroll
        .armed
        .as_ref()
        .filter(|armed| armed.wanted.source == *source && armed.wanted.device == device)
    else {
        return Err(tap);
    };
    let recorder = armed.microphone.record(gain, tap);
    if recorder.is_err() {
        preroll.armed = None;
    }
    recorder
}

/// A dictation recorded audio, which shows that the microphone works:
/// earlier failures no longer count, as on macOS.
pub(super) fn recorded(app: &App) {
    app.preroll.borrow_mut().rearm.reset();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opens_again_after_a_pause_and_gives_up_like_the_mac() {
        let mut rearm = Rearm::default();
        let start = Instant::now();
        assert!(rearm.allows(start));
        assert_eq!(rearm.failed(start), Some(Duration::from_millis(500)));
        assert!(!rearm.allows(start + Duration::from_millis(400)));
        assert!(rearm.allows(start + Duration::from_millis(500)));
        let second = start + Duration::from_secs(1);
        assert_eq!(rearm.failed(second), Some(Duration::from_secs(2)));
        let third = start + Duration::from_secs(4);
        assert_eq!(rearm.failed(third), Some(Duration::from_secs(5)));
        // The fourth failure within a minute.
        let fourth = start + Duration::from_secs(10);
        assert_eq!(rearm.failed(fourth), None);
        assert!(!rearm.allows(fourth + Duration::from_secs(600)));
        rearm.reset();
        assert!(rearm.allows(fourth));
    }

    #[test]
    fn only_failures_of_the_last_minute_count() {
        let mut rearm = Rearm::default();
        let start = Instant::now();
        for seconds in [0, 30, 50] {
            assert!(rearm.failed(start + Duration::from_secs(seconds)).is_some());
        }
        // The first is more than a minute old by then.
        let later = start + Duration::from_secs(70);
        assert_eq!(rearm.failed(later), Some(Duration::from_secs(5)));
    }

    #[test]
    fn stays_closed_until_the_screen_is_known_to_be_unlocked() {
        let mut preroll = Preroll::default();
        assert!(!preroll.session_allows());
        // logind could not say at startup.
        preroll.started_locked(None);
        assert!(!preroll.session_allows());
        // A later change says it.
        preroll.apply(Event::Locked(false));
        assert!(preroll.session_allows());

        let mut preroll = Preroll::default();
        preroll.started_locked(Some(false));
        assert!(preroll.session_allows());
    }

    #[test]
    fn a_lock_during_startup_beats_the_first_answer() {
        let mut preroll = Preroll::default();
        // The screen locked while logind answered with its older state.
        preroll.apply(Event::Locked(true));
        preroll.started_locked(Some(false));
        assert!(!preroll.session_allows());
    }

    #[test]
    fn says_it_does_nothing_only_once_logind_has_answered_without_the_lock() {
        // logind has not answered yet.
        let mut preroll = Preroll::default();
        assert!(!preroll.lock_unknown());
        preroll.apply(Event::Sleeping(true));
        assert!(!preroll.lock_unknown());
        // It answered without the lock, or could not be asked.
        preroll.started_locked(None);
        assert!(preroll.lock_unknown());
        preroll.apply(Event::Sleeping(false));
        assert!(preroll.lock_unknown());
        // A later change of the lock tells it after all.
        preroll.apply(Event::Locked(true));
        assert!(!preroll.lock_unknown());

        for locked in [false, true] {
            let mut preroll = Preroll::default();
            preroll.started_locked(Some(locked));
            assert!(!preroll.lock_unknown());
        }

        // A change of the lock while logind answered without it.
        let mut preroll = Preroll::default();
        preroll.apply(Event::Locked(false));
        preroll.started_locked(None);
        assert!(!preroll.lock_unknown());
    }

    #[test]
    fn waking_on_a_locked_screen_stays_closed_until_the_unlock() {
        let mut preroll = Preroll::default();
        preroll.started_locked(Some(false));
        for event in [
            Event::Sleeping(true),
            Event::Locked(true),
            Event::Sleeping(false),
        ] {
            preroll.apply(event);
            assert!(!preroll.session_allows());
        }
        preroll.apply(Event::Locked(false));
        assert!(preroll.session_allows());
    }

    #[test]
    fn a_reset_keeps_the_microphone() {
        let mut rearm = Rearm {
            device: Some("usb".into()),
            ..Rearm::default()
        };
        rearm.failed(Instant::now());
        rearm.reset();
        assert_eq!(rearm.device.as_deref(), Some("usb"));
        assert!(rearm.failures.is_empty());
    }
}
