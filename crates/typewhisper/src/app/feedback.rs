//! What a dictation does besides recording, as on macOS: its sounds, and,
//! while it records, other apps that play more quietly and media players
//! that pause. The microphone test and Recovery's transcriptions do none of
//! it, as on macOS.

use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gtk::prelude::*;
use gtk::{gio, glib};
use tw_platform::ducking::{self, Ducker};
use tw_platform::i18n::{tr, tr_with};
use tw_platform::media;
use tw_platform::settings;
use tw_platform::sound::{self, Clip, Playback};
use tw_platform::zbus;

use super::{App, bind_setting, save_choice};
use crate::pages::sound::{ducking_level, override_command};
use crate::sounds::{self, Choice, Event, Library};

/// How long quitting waits for the other apps' volumes to be restored, and
/// again for the media players to resume.
const RESTORE_ON_QUIT: Duration = Duration::from_secs(1);

/// The sounds, and what the app changed of other apps' playback.
pub(super) struct Feedback {
    library: Library,
    /// The last preview, which a new one ends.
    preview: Option<Playback>,
    ducker: Ducker,
    /// The audio server lets the app change only its own volume, as PipeWire
    /// does for a Flatpak without access to all devices, so ducking is not
    /// tried.
    own_volume_only: bool,
    /// Pauses and resumes media players, from the first dictation that asks
    /// for it once the session bus is connected.
    media: Option<Media>,
    owner: Owner,
}

struct Media {
    commands: async_channel::Sender<media::Command>,
    /// The players it paused and has not resumed yet.
    paused: media::Paused,
    connection: zbus::Connection,
}

/// The dictation whose changes to other apps' playback are in place, by its
/// number, so that only its own end undoes them. A dictation cancelled while
/// its recording stops can end after the next one began; the changes then
/// stay for that one, whose end undoes them.
#[derive(Default)]
struct Owner(Option<u64>);

impl Owner {
    fn begin(&mut self, run: u64) {
        self.0 = Some(run);
    }

    /// Whether `run` owns the changes; it gives them up.
    fn end(&mut self, run: u64) -> bool {
        let owns = self.0 == Some(run);
        if owns {
            self.0 = None;
        }
        owns
    }
}

impl Feedback {
    /// Also restores what a run that ended while ducked left lowered.
    /// Without a state folder there is no journal, and nothing is lowered.
    pub(super) fn new() -> Self {
        let journal = tw_platform::state_dir()
            .map(|dir| dir.join(ducking::JOURNAL))
            .inspect_err(|error| eprintln!("typewhisper: the ducking journal: {error}"))
            .ok();
        Self {
            library: Library::new(),
            preview: None,
            ducker: Ducker::start(journal),
            own_volume_only: false,
            media: None,
            owner: Owner::default(),
        }
    }
}

/// Asks the audio server whether ducking may change other apps' volume.
/// Only the Flatpak asks: PipeWire lets a sandboxed app change only its own
/// streams unless it may use all devices. The note in "Audio Ducking" says
/// so, and recordings leave the volumes alone, as trying gets refused.
fn check_access(app: &Rc<App>) {
    if !crate::sandbox::in_flatpak() {
        return;
    }
    glib::spawn_future_local(glib::clone!(
        #[weak]
        app,
        async move {
            let access = gio::spawn_blocking(ducking::access)
                .await
                .unwrap_or_else(|_| Err("the check stopped".into()));
            let own_volume_only = match access {
                Ok(access) => access == ducking::Access::OwnStreamsOnly,
                Err(error) => {
                    eprintln!("typewhisper: audio ducking: {error}");
                    false
                }
            };
            app.feedback.borrow_mut().own_volume_only = own_volume_only;
            app.ui.dictation.ducking.show_unavailable(own_volume_only);
        }
    ));
}

/// Shows the settings on Dictation and saves every change.
pub(super) fn start(app: &Rc<App>) {
    let dictation = &app.ui.dictation;
    let group = &dictation.sound;
    bind_setting(app, &group.enabled, settings::SOUND_FEEDBACK_ENABLED, true);
    show_sounds(app);
    // Decoded now, so that each plays the moment it is due.
    for event in Event::ALL {
        clip(app, event);
    }
    group.connect_choose(glib::clone!(
        #[weak]
        app,
        move |event, choice| choose(&app, event, choice)
    ));
    group.connect_preview(glib::clone!(
        #[weak]
        app,
        move |event| {
            let choice = Choice::load(&app.settings.borrow(), event);
            preview(&app, &choice);
        }
    ));
    group.connect_add(glib::clone!(
        #[weak]
        app,
        move |event| add_sound(&app, event)
    ));

    let ducking = &dictation.ducking;
    check_access(app);
    ducking.copy_command.connect_clicked(glib::clone!(
        #[weak]
        app,
        move |button| {
            button.clipboard().set_text(&override_command());
            app.notice(&tr("Copied to clipboard"));
        }
    ));
    {
        let settings = app.settings.borrow();
        ducking.show(
            settings.bool(settings::AUDIO_DUCKING_ENABLED, false),
            ducking_level(settings.number(settings::AUDIO_DUCKING_LEVEL)),
        );
    }
    bind_setting(
        app,
        &ducking.enabled,
        settings::AUDIO_DUCKING_ENABLED,
        false,
    );
    ducking.level.connect_value_changed(glib::clone!(
        #[weak]
        app,
        move |_| {
            let level = app.ui.dictation.ducking.level();
            // Dragging the slider passes the same step many times.
            if app.settings.borrow().number(settings::AUDIO_DUCKING_LEVEL) == Some(level) {
                return;
            }
            let saved = app
                .settings
                .borrow_mut()
                .set_number(settings::AUDIO_DUCKING_LEVEL, level);
            if let Err(error) = saved {
                app.notice(&tr_with(
                    "The setting could not be saved: {error}",
                    &[("error", &error.to_string())],
                ));
            }
        }
    ));
    bind_setting(
        app,
        &dictation.media_pause,
        settings::MEDIA_PAUSE_ENABLED,
        false,
    );
}

fn show_sounds(app: &App) {
    let available = app.feedback.borrow().library.available();
    let chosen: Vec<(Event, Choice)> = {
        let settings = app.settings.borrow();
        Event::ALL
            .iter()
            .map(|&e| (e, Choice::load(&settings, e)))
            .collect()
    };
    app.ui.dictation.sound.show(&available, &chosen);
}

/// The user picked a sound: it is saved and plays, as on macOS.
fn choose(app: &App, event: Event, choice: Choice) {
    save_choice(app, event.key(), &choice.stored());
    preview(app, &choice);
}

fn preview(app: &App, choice: &Choice) {
    let chosen = chosen(app);
    let mut feedback = app.feedback.borrow_mut();
    if let Some(last) = feedback.preview.take() {
        last.stop();
    }
    let clip = feedback.library.clip(choice);
    // Only the sounds the events play stay decoded.
    feedback.library.keep(&chosen);
    if let Some(clip) = clip {
        feedback.preview = Some(sound::play(clip, &choice.title()));
    }
}

/// The sounds the events play.
fn chosen(app: &App) -> Vec<Choice> {
    let settings = app.settings.borrow();
    Event::ALL
        .iter()
        .map(|&event| Choice::load(&settings, event))
        .collect()
}

/// The decoded sound for `event`, if one is chosen and can be read.
fn clip(app: &App, event: Event) -> Option<Arc<Clip>> {
    let choice = Choice::load(&app.settings.borrow(), event);
    app.feedback.borrow_mut().library.clip(&choice)
}

/// Plays the sound of `event`, unless sounds are off.
pub(super) fn play(app: &App, event: Event) {
    if !app
        .settings
        .borrow()
        .bool(settings::SOUND_FEEDBACK_ENABLED, true)
    {
        return;
    }
    if let Some(clip) = clip(app, event) {
        // It ends on its own.
        let _ = sound::play(clip, &event.title());
    }
}

/// The cue for a recording that starts, with its stream name. The recorder
/// plays it once the microphone delivers, as on macOS, so that it means the
/// user can speak. As on macOS it is not kept out of the recording: with the
/// microphone open before the hotkey, silencing its time could cut off
/// speech, which is worse than a short cue in the recording.
pub(super) fn start_cue(app: &App) -> Option<(Arc<Clip>, String)> {
    if !app
        .settings
        .borrow()
        .bool(settings::SOUND_FEEDBACK_ENABLED, true)
    {
        return None;
    }
    let clip = clip(app, Event::RecordingStarted)?;
    Some((clip, Event::RecordingStarted.title()))
}

/// The recording of dictation `run` runs: the other apps play more quietly
/// and media players pause, as the settings say then. Unlike on macOS,
/// ducking starts with the recording, not after the cue, as it leaves the
/// app's own sounds at their volume.
pub(super) fn recording_began(app: &App, run: u64) {
    app.feedback.borrow_mut().owner.begin(run);
    let (duck, level, pause) = {
        let settings = app.settings.borrow();
        (
            settings.bool(settings::AUDIO_DUCKING_ENABLED, false),
            ducking_level(settings.number(settings::AUDIO_DUCKING_LEVEL)),
            settings.bool(settings::MEDIA_PAUSE_ENABLED, false),
        )
    };
    if duck && !app.feedback.borrow().own_volume_only {
        app.feedback.borrow().ducker.duck(level);
    }
    if pause {
        send_media(app, media::Command::Pause);
    }
}

/// The recording of dictation `run` ended, whichever way: what it changed
/// goes back, unless a later dictation has taken it over. A setting turned
/// off meanwhile still restores, as on macOS.
pub(super) fn recording_ended(app: &App, run: u64) {
    if !app.feedback.borrow_mut().owner.end(run) {
        return;
    }
    app.feedback.borrow().ducker.restore();
    send_media(app, media::Command::Resume);
}

/// The app quits: other apps get their volume back, and the players their
/// playback, before it is gone.
pub(super) fn quit(app: &App) {
    let feedback = app.feedback.borrow();
    feedback.ducker.restore_now(RESTORE_ON_QUIT);
    if let Some(media) = feedback.media.as_ref() {
        let bus = media::SessionBus(media.connection.clone());
        media::resume_now(&bus, &media.paused, RESTORE_ON_QUIT);
    }
}

fn send_media(app: &App, command: media::Command) {
    let mut feedback = app.feedback.borrow_mut();
    if feedback.media.is_none() {
        // Nothing was paused before there was a sender to resume it.
        if command == media::Command::Resume {
            return;
        }
        let Some(connection) = app.state.borrow().connection.clone() else {
            return;
        };
        let (sender, commands) = async_channel::unbounded();
        let paused = media::Paused::default();
        glib::spawn_future_local(media::serve(
            media::SessionBus(connection.clone()),
            commands,
            paused.clone(),
            media::RESUME_DELAY,
        ));
        feedback.media = Some(Media {
            commands: sender,
            paused,
            connection,
        });
    }
    if let Some(media) = feedback.media.as_ref() {
        let _ = media.commands.try_send(command);
    }
}

/// Lets the user pick a sound file, copies it to the custom sounds and
/// chooses it for `event`, as on macOS.
fn add_sound(app: &Rc<App>, event: Event) {
    let filter = gtk::FileFilter::new();
    filter.set_name(Some(&tr("Sound files")));
    for extension in sounds::EXTENSIONS {
        filter.add_suffix(extension);
    }
    let filters = gio::ListStore::new::<gtk::FileFilter>();
    filters.append(&filter);
    let dialog = gtk::FileDialog::builder()
        .title(tr("Choose a sound file"))
        .modal(true)
        .filters(&filters)
        .default_filter(&filter)
        .build();
    let window = app.ui.window.window.clone();
    dialog.open(
        Some(&window),
        None::<&gio::Cancellable>,
        glib::clone!(
            #[weak]
            app,
            move |result| {
                // Closing the dialog is no error.
                let Some(path) = result.ok().and_then(|file| file.path()) else {
                    return;
                };
                let folder = app
                    .feedback
                    .borrow()
                    .library
                    .custom_folder()
                    .map(ToOwned::to_owned);
                glib::spawn_future_local(async move {
                    let imported = match folder {
                        Some(folder) => gio::spawn_blocking(move || sounds::import(&path, &folder))
                            .await
                            .unwrap_or_else(|_| Err(tr("The sound could not be read."))),
                        None => Err(tr("The folder of custom sounds is not available.")),
                    };
                    match imported {
                        Ok(name) => {
                            let choice = Choice::Custom(name);
                            app.feedback.borrow_mut().library.forget(&choice);
                            save_choice(&app, event.key(), &choice.stored());
                            show_sounds(&app);
                            preview(&app, &choice);
                        }
                        Err(error) => app.notice(&tr_with(
                            "The sound could not be added: {error}",
                            &[("error", &error)],
                        )),
                    }
                });
            }
        ),
    );
}

#[cfg(test)]
mod tests {
    use super::Owner;

    #[test]
    fn only_the_dictation_that_owns_the_changes_undoes_them() {
        let mut owner = Owner::default();
        owner.begin(1);
        assert!(owner.end(1));
        assert!(!owner.end(1));

        // Dictation 1 stops, is cancelled while its recorder still stops,
        // and dictation 2 begins before that stop has ended.
        owner.begin(1);
        owner.begin(2);
        assert!(!owner.end(1));
        assert!(owner.end(2));
    }
}
