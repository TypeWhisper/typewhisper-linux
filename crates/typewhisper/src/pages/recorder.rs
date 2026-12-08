//! Recorder, as on macOS: start, pause and stop with the time and the
//! levels of both sources, the sources and how they share the file, what
//! happens after a recording, the folder, and the recordings in it to play,
//! transcribe, rename or move to the Trash.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::UNIX_EPOCH;

use adw::prelude::*;
use gtk::{gio, glib};
use tw_platform::i18n::{tr, tr_with};
use tw_platform::recorder::{EchoHandling, Tracks};

use crate::announce;
use crate::recorder::{Entry, NameProblem, clock, name_taken, proposed_path};

/// What the user asks of the Recorder.
pub enum Request {
    Start,
    Pause,
    Resume,
    Stop,
    /// Plays a recording from its start, or from where it paused.
    Play(PathBuf),
    /// Plays the loaded recording on.
    ResumePlayback,
    PausePlayback,
    StopPlayback,
    /// Moves the playing recording to this second.
    Seek(f64),
    Transcribe(PathBuf),
    Rename(PathBuf, String),
    Trash(PathBuf),
    ShowInFolder(PathBuf),
    ChooseFolder,
    ResetFolder,
    OpenFolder,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Idle,
    /// The recording's file is being created.
    Starting,
    /// The sources are opening or recording.
    Recording,
    Paused,
    /// The file is being closed.
    Saving,
}

/// What the top of the page shows.
pub struct Live<'a> {
    pub phase: Phase,
    pub seconds: f64,
    /// The levels of the sources the recording has.
    pub microphone: Option<f32>,
    pub system: Option<f32>,
    /// A failure, or why a source is silent.
    pub message: Option<&'a str>,
    /// A source is on, so a recording can start.
    pub can_start: bool,
}

/// The recording that is loaded for playing.
pub struct Playing<'a> {
    pub path: &'a Path,
    pub playing: bool,
    pub position: f64,
    pub duration: Option<f64>,
}

/// What the folder and the list show.
pub struct Library<'a> {
    pub folder: &'a Path,
    /// The folder was chosen, rather than the default.
    pub chosen: bool,
    /// The folder is being read for the first time: what it holds is not
    /// known yet.
    pub loading: bool,
    /// The file being recorded, which cannot be played or changed yet.
    pub recording: Option<&'a Path>,
    /// The recording loaded for playing, and whether it plays.
    pub playing: Option<(&'a Path, bool)>,
    /// Why the folder could not be read.
    pub error: Option<&'a str>,
}

type Requests = Rc<RefCell<Option<Box<dyn Fn(Request)>>>>;

/// Gives the files File Transcription holds, whose names a recording cannot
/// take.
type Held = Rc<RefCell<Option<Box<dyn Fn() -> Vec<PathBuf>>>>>;

fn send(requests: &Requests, request: Request) {
    if let Some(requests) = requests.borrow().as_ref() {
        requests(request);
    }
}

struct Row {
    row: adw::ActionRow,
    entry: Entry,
    play: gtk::Button,
    transcribe: gtk::Button,
    more: gtk::MenuButton,
}

pub struct RecorderPage {
    pub page: adw::PreferencesPage,
    pub microphone: adw::SwitchRow,
    pub system_audio: adw::SwitchRow,
    pub tracks: adw::ComboRow,
    pub echo: adw::ComboRow,
    pub transcribe: adw::SwitchRow,
    timer: gtk::Label,
    state: gtk::Label,
    microphone_meter: (gtk::Box, gtk::LevelBar),
    system_meter: (gtk::Box, gtk::LevelBar),
    message: gtk::Label,
    start: gtk::Button,
    pause: gtk::Button,
    stop: gtk::Button,
    folder: adw::ActionRow,
    reset_folder: gtk::Button,
    player: gtk::Box,
    player_title: gtk::Label,
    player_toggle: gtk::Button,
    player_scale: gtk::Scale,
    player_time: gtk::Label,
    list: gtk::ListBox,
    empty: adw::ActionRow,
    empty_icon: gtk::Image,
    loading: adw::Spinner,
    rows: RefCell<Vec<Row>>,
    requests: Requests,
    held: Held,
}

/// A wrapped caption below the rows of a group.
fn note(text: &str) -> gtk::Label {
    gtk::Label::builder()
        .label(text)
        .wrap(true)
        .xalign(0.0)
        .margin_top(12)
        .css_classes(["dim-label", "caption"])
        .build()
}

fn pill(label: &str, classes: &[&str]) -> gtk::Button {
    let button = gtk::Button::builder().label(label).build();
    button.add_css_class("pill");
    for class in classes {
        button.add_css_class(class);
    }
    button
}

/// A level bar with its source's name, shown while a recording runs.
fn meter(name: &str) -> (gtk::Box, gtk::LevelBar) {
    let bar = gtk::LevelBar::builder()
        .min_value(0.0)
        .max_value(1.0)
        .hexpand(true)
        .valign(gtk::Align::Center)
        .build();
    // Plain levels, without the default's red for "full".
    bar.remove_offset_value(Some(gtk::LEVEL_BAR_OFFSET_LOW));
    bar.remove_offset_value(Some(gtk::LEVEL_BAR_OFFSET_HIGH));
    bar.remove_offset_value(Some(gtk::LEVEL_BAR_OFFSET_FULL));
    bar.update_property(&[gtk::accessible::Property::Label(name)]);
    let label = gtk::Label::builder()
        .label(name)
        .xalign(0.0)
        .width_chars(14)
        .css_classes(["caption"])
        .build();
    let row = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(12)
        .build();
    row.append(&label);
    row.append(&bar);
    (row, bar)
}

impl RecorderPage {
    pub fn new() -> Self {
        let requests: Requests = Rc::default();
        let connect = |button: &gtk::Button, request: fn() -> Request| {
            let requests = Rc::clone(&requests);
            button.connect_clicked(move |_| send(&requests, request()));
        };

        // The recording.
        let timer = gtk::Label::builder()
            .label("0:00")
            .css_classes(["title-1", "numeric"])
            .build();
        let state = gtk::Label::builder()
            .label(tr("Ready to record"))
            .css_classes(["dim-label"])
            .build();
        let microphone_meter = meter(&tr("Microphone"));
        let system_meter = meter(&tr("System Audio"));
        let message = gtk::Label::builder()
            .wrap(true)
            .justify(gtk::Justification::Center)
            .css_classes(["warning"])
            .visible(false)
            .build();
        let start = pill(&tr("Start Recording"), &["suggested-action"]);
        let pause = pill(&tr("Pause"), &[]);
        let stop = pill(&tr("Stop Recording"), &["destructive-action"]);
        let buttons = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(12)
            .halign(gtk::Align::Center)
            .margin_top(6)
            .build();
        buttons.append(&start);
        buttons.append(&pause);
        buttons.append(&stop);
        connect(&start, || Request::Start);
        connect(&stop, || Request::Stop);
        {
            let requests = Rc::clone(&requests);
            pause.connect_clicked(move |button| {
                // The label says what the button does now.
                let resumes = button.label().as_deref() == Some(tr("Resume").as_str());
                send(
                    &requests,
                    if resumes {
                        Request::Resume
                    } else {
                        Request::Pause
                    },
                );
            });
        }
        let meters = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(6)
            .margin_top(6)
            .build();
        meters.append(&microphone_meter.0);
        meters.append(&system_meter.0);
        let controls = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(6)
            .margin_top(12)
            .margin_bottom(12)
            .margin_start(12)
            .margin_end(12)
            .build();
        controls.append(&timer);
        controls.append(&state);
        controls.append(&meters);
        controls.append(&message);
        controls.append(&buttons);
        let card = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .css_classes(["card"])
            .build();
        card.append(&controls);
        let recording = adw::PreferencesGroup::new();
        recording.add(&card);

        // The sources.
        let microphone = super::switch_row(
            &tr("Microphone"),
            &tr("The microphone set on Dictation"),
            "audio-input-microphone-symbolic",
        );
        let system_audio = super::switch_row(
            &tr("System Audio"),
            &tr("What plays on the default output, such as the other side of a call"),
            "audio-speakers-symbolic",
        );
        let track_titles: Vec<String> = Tracks::ALL.iter().map(|t| tracks_title(*t)).collect();
        let track_titles: Vec<&str> = track_titles.iter().map(String::as_str).collect();
        let tracks = adw::ComboRow::builder()
            .title(tr("Track Mode"))
            .model(&gtk::StringList::new(&track_titles))
            .build();
        super::show_full_choices(&tracks);
        let echo_titles: Vec<String> = EchoHandling::ALL.iter().map(|e| echo_title(*e)).collect();
        let echo_titles: Vec<&str> = echo_titles.iter().map(String::as_str).collect();
        let echo = adw::ComboRow::builder()
            .title(tr("Echo Handling"))
            .subtitle(tr(
                "Turns the microphone down while the system audio is loud",
            ))
            .model(&gtk::StringList::new(&echo_titles))
            .build();
        let format = adw::ActionRow::builder().title(tr("Output Format")).build();
        format.add_suffix(
            &gtk::Label::builder()
                .label(tr("WAV · 48 kHz stereo"))
                .css_classes(["dim-label"])
                .build(),
        );
        let sources = adw::PreferencesGroup::builder()
            .title(tr("Audio Sources"))
            .build();
        sources.add(&microphone);
        sources.add(&system_audio);
        sources.add(&tracks);
        sources.add(&echo);
        sources.add(&format);
        sources.add(&note(&tr(
            "Affects only TypeWhisper recordings and transcriptions, not your live meeting \
             microphone.",
        )));

        // After a recording.
        let transcribe = super::switch_row(
            &tr("Send to File Transcription"),
            &tr("After each recording, File Transcription opens with it, ready to transcribe."),
            "text-x-generic-symbolic",
        );
        let transcription = adw::PreferencesGroup::builder()
            .title(tr("Transcription"))
            .build();
        transcription.add(&transcribe);

        // The folder.
        let folder = adw::ActionRow::builder()
            .title(tr("Save new recordings to"))
            .use_markup(false)
            .subtitle_selectable(true)
            .build();
        folder.add_prefix(&gtk::Image::from_icon_name("folder-symbolic"));
        let reset_folder = super::icon_button(
            "edit-clear-symbolic",
            &tr("Use Default"),
            &tr("Use Default"),
        );
        let choose_folder = super::button(&tr("Select Folder…"));
        choose_folder.update_property(&[gtk::accessible::Property::Label(&tr(
            "Select the folder for new recordings",
        ))]);
        let open_folder = super::icon_button(
            "folder-open-symbolic",
            &tr("Open Folder"),
            &tr("Open the recordings folder"),
        );
        folder.add_suffix(&reset_folder);
        folder.add_suffix(&choose_folder);
        folder.add_suffix(&open_folder);
        connect(&choose_folder, || Request::ChooseFolder);
        connect(&reset_folder, || Request::ResetFolder);
        connect(&open_folder, || Request::OpenFolder);
        let folders = adw::PreferencesGroup::builder()
            .title(tr("Recordings Folder"))
            .build();
        folders.add(&folder);
        folders.add(&note(&tr(
            "Recordings lists the recordings in this folder. Changing the folder leaves \
             earlier recordings where they are.",
        )));

        // The player and the recordings.
        let player_title = gtk::Label::builder()
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::Middle)
            .css_classes(["heading"])
            .build();
        let player_toggle =
            super::icon_button("media-playback-pause-symbolic", &tr("Pause"), &tr("Pause"));
        let player_scale = gtk::Scale::builder()
            .orientation(gtk::Orientation::Horizontal)
            .hexpand(true)
            .draw_value(false)
            .adjustment(&gtk::Adjustment::new(0.0, 0.0, 1.0, 1.0, 10.0, 0.0))
            .build();
        player_scale.update_property(&[gtk::accessible::Property::Label(&tr("Position"))]);
        let player_time = gtk::Label::builder()
            .css_classes(["numeric", "dim-label"])
            .build();
        let player_close = super::icon_button(
            "media-playback-stop-symbolic",
            &tr("Stop Playback"),
            &tr("Stop Playback"),
        );
        {
            let requests = Rc::clone(&requests);
            player_toggle.connect_clicked(move |button| {
                let plays = button.icon_name().as_deref() == Some("media-playback-start-symbolic");
                send(
                    &requests,
                    if plays {
                        Request::ResumePlayback
                    } else {
                        Request::PausePlayback
                    },
                );
            });
        }
        connect(&player_close, || Request::StopPlayback);
        {
            let requests = Rc::clone(&requests);
            player_scale.connect_change_value(move |_, _, value| {
                send(&requests, Request::Seek(value));
                glib::Propagation::Proceed
            });
        }
        let player_controls = gtk::Box::builder()
            .orientation(gtk::Orientation::Horizontal)
            .spacing(6)
            .build();
        player_controls.append(&player_toggle);
        player_controls.append(&player_scale);
        player_controls.append(&player_time);
        player_controls.append(&player_close);
        let player = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(6)
            .margin_bottom(12)
            .css_classes(["card"])
            .visible(false)
            .build();
        let player_inner = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(6)
            .margin_top(12)
            .margin_bottom(12)
            .margin_start(12)
            .margin_end(12)
            .build();
        player_inner.append(&player_title);
        player_inner.append(&player_controls);
        player.append(&player_inner);

        let empty = adw::ActionRow::builder()
            .title(tr("No recordings yet"))
            .use_markup(false)
            .css_classes(["dim-label"])
            .build();
        let empty_icon = gtk::Image::from_icon_name("media-record-symbolic");
        let loading = adw::Spinner::builder().visible(false).build();
        empty.add_prefix(&empty_icon);
        empty.add_prefix(&loading);
        let list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .css_classes(["boxed-list"])
            .build();
        list.append(&empty);
        let recordings = adw::PreferencesGroup::builder()
            .title(tr("Recordings"))
            .build();
        recordings.add(&player);
        recordings.add(&list);

        let page = adw::PreferencesPage::new();
        page.add(&recording);
        page.add(&sources);
        // The macOS app's order: the folder above its recordings.
        page.add(&transcription);
        page.add(&folders);
        page.add(&recordings);
        Self {
            page,
            microphone,
            system_audio,
            tracks,
            echo,
            transcribe,
            timer,
            state,
            microphone_meter,
            system_meter,
            message,
            start,
            pause,
            stop,
            folder,
            reset_folder,
            player,
            player_title,
            player_toggle,
            player_scale,
            player_time,
            list,
            empty,
            empty_icon,
            loading,
            rows: RefCell::default(),
            requests,
            held: Held::default(),
        }
    }

    /// Calls `requests` with what the user asks.
    pub fn connect_requests(&self, requests: impl Fn(Request) + 'static) {
        *self.requests.borrow_mut() = Some(Box::new(requests));
    }

    /// Asks `held` for the files File Transcription holds when the user
    /// names a recording.
    pub fn connect_held(&self, held: impl Fn() -> Vec<PathBuf> + 'static) {
        *self.held.borrow_mut() = Some(Box::new(held));
    }

    pub fn show_tracks(&self, tracks: Tracks) {
        let index = Tracks::ALL.iter().position(|t| *t == tracks).unwrap_or(0);
        self.tracks.set_selected(index as u32);
    }

    pub fn chosen_tracks(&self) -> Tracks {
        Tracks::ALL
            .get(self.tracks.selected() as usize)
            .copied()
            .unwrap_or_default()
    }

    pub fn show_echo(&self, echo: EchoHandling) {
        let index = EchoHandling::ALL
            .iter()
            .position(|e| *e == echo)
            .unwrap_or(0);
        self.echo.set_selected(index as u32);
    }

    pub fn chosen_echo(&self) -> EchoHandling {
        EchoHandling::ALL
            .get(self.echo.selected() as usize)
            .copied()
            .unwrap_or_default()
    }

    /// Shows the recording's state, time and levels, and which settings can
    /// change now: none while a recording runs, as on macOS.
    pub fn show_live(&self, live: &Live) {
        let idle = live.phase == Phase::Idle;
        self.timer.set_label(&clock(live.seconds));
        self.state.set_label(&match live.phase {
            Phase::Idle => tr("Ready to record"),
            Phase::Starting => tr("Starting…"),
            Phase::Recording => tr("Recording"),
            Phase::Paused => tr("Paused"),
            Phase::Saving => tr("Saving…"),
        });
        let recording = live.phase == Phase::Recording;
        for ((row, bar), level) in [
            (&self.microphone_meter, live.microphone),
            (&self.system_meter, live.system),
        ] {
            row.set_visible(!idle && level.is_some());
            bar.set_value(if recording {
                f64::from(level.unwrap_or(0.0))
            } else {
                0.0
            });
        }
        self.message.set_visible(live.message.is_some());
        if let Some(message) = live.message
            && self.message.label() != message
        {
            self.message.set_label(message);
            announce::say(
                &self.message,
                message,
                gtk::AccessibleAnnouncementPriority::Medium,
            );
        }
        self.start.set_visible(matches!(
            live.phase,
            Phase::Idle | Phase::Starting | Phase::Saving
        ));
        self.start.set_sensitive(idle && live.can_start);
        self.pause
            .set_visible(matches!(live.phase, Phase::Recording | Phase::Paused));
        self.pause.set_label(&if live.phase == Phase::Paused {
            tr("Resume")
        } else {
            tr("Pause")
        });
        self.stop
            .set_visible(matches!(live.phase, Phase::Recording | Phase::Paused));
        let both = self.microphone.is_active() && self.system_audio.is_active();
        for row in [&self.microphone, &self.system_audio] {
            row.set_sensitive(idle);
        }
        self.tracks.set_visible(both);
        self.tracks.set_sensitive(idle);
        self.echo
            .set_sensitive(idle && both && self.chosen_tracks() == Tracks::Mixed);
    }

    /// Shows the folder and its recordings, newest first. The rows of
    /// recordings listed before stay, so that the keyboard focus stays on
    /// them.
    pub fn show_library(&self, entries: &[Entry], library: &Library) {
        self.folder.set_subtitle(&library.folder.to_string_lossy());
        self.reset_folder.set_visible(library.chosen);

        let mut old: Vec<Row> = self.rows.borrow_mut().drain(..).collect();
        let mut rows = Vec::with_capacity(entries.len());
        for entry in entries {
            match old.iter().position(|row| row.entry.path == entry.path) {
                Some(index) => {
                    let mut row = old.remove(index);
                    row.entry = entry.clone();
                    rows.push(row);
                }
                None => rows.push(self.row(entry)),
            }
        }
        for row in old {
            self.list.remove(&row.row);
        }
        // A row that moves is taken out and put back; the focus in it comes
        // back with it. The window still names the widget as its focus then,
        // but moves the focus to the list on the next frame unless the
        // widget takes it again.
        let focused = self
            .list
            .root()
            .and_then(|root| root.focus())
            .filter(|widget| widget.is_ancestor(&self.list));
        for (index, row) in rows.iter().enumerate() {
            let index = index as i32;
            if row.row.parent().is_some() && row.row.index() != index {
                self.list.remove(&row.row);
            }
            if row.row.parent().is_none() {
                self.list.insert(&row.row, index);
            }
        }
        if let Some(widget) = focused
            && widget.is_ancestor(&self.list)
        {
            widget.grab_focus();
        }
        for row in &rows {
            let recording = library.recording == Some(row.entry.path.as_path());
            let plays = library
                .playing
                .is_some_and(|(path, playing)| playing && path == row.entry.path);
            let name = &row.entry.name;
            let (icon, tooltip, label) = if plays {
                (
                    "media-playback-pause-symbolic",
                    tr("Pause"),
                    tr_with("Pause {name}", &[("name", name)]),
                )
            } else {
                (
                    "media-playback-start-symbolic",
                    tr("Play"),
                    tr_with("Play {name}", &[("name", name)]),
                )
            };
            row.play.set_icon_name(icon);
            row.play.set_tooltip_text(Some(&tooltip));
            row.play
                .update_property(&[gtk::accessible::Property::Label(&label)]);
            row.play.set_sensitive(!recording);
            row.transcribe.set_sensitive(!recording);
            row.more.set_sensitive(!recording);
            row.row.set_subtitle(&if recording {
                tr("Recording…")
            } else {
                subtitle(&row.entry)
            });
        }
        *self.rows.borrow_mut() = rows;
        // Until the folder was read, as on a network share that is slow to
        // answer, its recordings are not known: none would be wrong.
        self.empty.set_visible(entries.is_empty());
        self.empty_icon.set_visible(!library.loading);
        self.loading.set_visible(library.loading);
        self.empty
            .set_title(&match (library.loading, library.error) {
                (true, _) => tr("Loading recordings…"),
                (false, Some(error)) => {
                    tr_with("The folder could not be read: {error}", &[("error", error)])
                }
                (false, None) => tr("No recordings yet"),
            });
    }

    /// Shows the player for the loaded recording, or hides it.
    pub fn show_player(&self, playing: Option<&Playing>) {
        self.player.set_visible(playing.is_some());
        let Some(playing) = playing else {
            return;
        };
        let name = playing
            .path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        if self.player_title.label() != name {
            self.player_title.set_label(&name);
        }
        let (icon, label) = if playing.playing {
            ("media-playback-pause-symbolic", tr("Pause"))
        } else {
            ("media-playback-start-symbolic", tr("Play"))
        };
        if self.player_toggle.icon_name().as_deref() != Some(icon) {
            self.player_toggle.set_icon_name(icon);
            self.player_toggle.set_tooltip_text(Some(&label));
            self.player_toggle
                .update_property(&[gtk::accessible::Property::Label(&label)]);
        }
        let duration = playing.duration.unwrap_or(0.0);
        let adjustment = self.player_scale.adjustment();
        adjustment.set_upper(duration.max(0.001));
        adjustment.set_value(playing.position.min(duration));
        self.player_scale.set_sensitive(duration > 0.0);
        self.player_time.set_label(&format!(
            "{} / {}",
            clock(playing.position),
            clock(duration)
        ));
    }

    fn row(&self, entry: &Entry) -> Row {
        let row = adw::ActionRow::builder()
            .title(&entry.name)
            .use_markup(false)
            .subtitle(subtitle(entry))
            .build();
        row.add_prefix(&gtk::Image::from_icon_name("audio-x-generic-symbolic"));
        let play = super::icon_button(
            "media-playback-start-symbolic",
            &tr("Play"),
            &tr_with("Play {name}", &[("name", &entry.name)]),
        );
        let transcribe = super::button(&tr("Transcribe"));
        transcribe.add_css_class("flat");
        super::name_for_screen_readers(
            &transcribe,
            &tr_with("Transcribe {name}", &[("name", &entry.name)]),
        );
        let menu = gio::Menu::new();
        menu.append(Some(&tr("Rename…")), Some("recording.rename"));
        menu.append(Some(&tr("Show in Folder")), Some("recording.show"));
        menu.append(Some(&tr("Move to Trash")), Some("recording.trash"));
        let more = gtk::MenuButton::builder()
            .icon_name("view-more-symbolic")
            .menu_model(&menu)
            .valign(gtk::Align::Center)
            .tooltip_text(tr("More"))
            .css_classes(["flat"])
            .build();
        more.update_property(&[gtk::accessible::Property::Label(&tr_with(
            "More for {name}",
            &[("name", &entry.name)],
        ))]);
        row.add_suffix(&play);
        row.add_suffix(&transcribe);
        row.add_suffix(&more);

        let path = entry.path.clone();
        let requests = Rc::clone(&self.requests);
        play.connect_clicked(glib::clone!(
            #[strong]
            path,
            #[strong]
            requests,
            move |button| {
                let pauses = button.icon_name().as_deref() == Some("media-playback-pause-symbolic");
                send(
                    &requests,
                    if pauses {
                        Request::PausePlayback
                    } else {
                        Request::Play(path.clone())
                    },
                );
            }
        ));
        transcribe.connect_clicked(glib::clone!(
            #[strong]
            path,
            #[strong]
            requests,
            move |_| send(&requests, Request::Transcribe(path.clone()))
        ));
        let actions = gio::SimpleActionGroup::new();
        let rename = gio::SimpleAction::new("rename", None);
        rename.connect_activate(glib::clone!(
            #[strong]
            path,
            #[strong]
            requests,
            #[strong(rename_to = held)]
            self.held,
            #[weak]
            row,
            move |_, _| ask_rename(&row, &path, &requests, &held)
        ));
        let show = gio::SimpleAction::new("show", None);
        show.connect_activate(glib::clone!(
            #[strong]
            path,
            #[strong]
            requests,
            move |_, _| send(&requests, Request::ShowInFolder(path.clone()))
        ));
        let trash = gio::SimpleAction::new("trash", None);
        trash.connect_activate(glib::clone!(
            #[strong]
            path,
            #[strong]
            requests,
            #[weak]
            row,
            move |_, _| ask_trash(&row, &path, &requests)
        ));
        actions.add_action(&rename);
        actions.add_action(&show);
        actions.add_action(&trash);
        row.insert_action_group("recording", Some(&actions));
        Row {
            row,
            entry: entry.clone(),
            play,
            transcribe,
            more,
        }
    }
}

fn tracks_title(tracks: Tracks) -> String {
    match tracks {
        Tracks::Mixed => tr("Mixed"),
        Tracks::Separate => tr("Separate (Mic L / System R)"),
    }
}

fn echo_title(echo: EchoHandling) -> String {
    match echo {
        EchoHandling::Aggressive => tr("Aggressive"),
        EchoHandling::Medium => tr("Medium"),
        EchoHandling::Off => tr("Off"),
    }
}

/// When the recording was saved, its length and its size.
fn subtitle(entry: &Entry) -> String {
    let seconds = entry
        .modified
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let date = glib::DateTime::from_unix_local(seconds as i64)
        .and_then(|time| time.format("%x %X"))
        .map(|text| text.to_string())
        .unwrap_or_default();
    let size = glib::format_size(entry.bytes).to_string();
    match entry.seconds {
        Some(length) => format!("{date} · {} · {size}", clock(length)),
        None => format!("{date} · {size}"),
    }
}

/// Asks for the recording's new name, and checks it while it is typed.
fn ask_rename(parent: &adw::ActionRow, path: &Path, requests: &Requests, held: &Held) {
    let current = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let entry = gtk::Entry::builder()
        .text(&current)
        .activates_default(true)
        .build();
    entry.update_property(&[gtk::accessible::Property::Label(&tr("Name"))]);
    let problem = gtk::Label::builder()
        .wrap(true)
        .xalign(0.0)
        .css_classes(["error", "caption"])
        .visible(false)
        .build();
    let content = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(6)
        .build();
    content.append(&entry);
    content.append(&problem);
    let dialog = adw::AlertDialog::builder()
        .heading(tr("Rename Recording"))
        .extra_child(&content)
        .build();
    dialog.add_responses(&[("cancel", &tr("Cancel")), ("rename", &tr("Rename"))]);
    dialog.set_response_appearance("rename", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("rename"));
    dialog.set_close_response("cancel");
    let check = glib::clone!(
        #[weak]
        dialog,
        #[weak]
        problem,
        #[strong(rename_to = path)]
        path.to_owned(),
        #[strong]
        held,
        move |entry: &gtk::Entry| {
            let held = held
                .borrow()
                .as_ref()
                .map(|held| held())
                .unwrap_or_default();
            let text = entry.text();
            let result = proposed_path(&path, &text, &held);
            let Ok(Some(target)) = &result else {
                show_name_check(&dialog, &problem, &result);
                return;
            };
            // Whether another file has the name is asked on a worker
            // thread, as the folder may not answer; Rename waits for it.
            problem.set_visible(false);
            dialog.set_response_enabled("rename", false);
            let (from, target) = (path.clone(), target.clone());
            let to = target.clone();
            let asking = gio::spawn_blocking(move || name_taken(&from, &to));
            glib::spawn_future_local(glib::clone!(
                #[weak]
                dialog,
                #[weak]
                problem,
                #[weak]
                entry,
                async move {
                    let taken = asking.await.unwrap_or(false);
                    // A name typed since is checked by itself.
                    if entry.text() != text {
                        return;
                    }
                    let result = if taken {
                        Err(NameProblem::Taken)
                    } else {
                        Ok(Some(target))
                    };
                    show_name_check(&dialog, &problem, &result);
                }
            ));
        }
    );
    check(&entry);
    // The unchanged name is no mistake to point out.
    problem.set_visible(false);
    entry.connect_changed(check);
    let requests = Rc::clone(requests);
    let path = path.to_owned();
    dialog.connect_response(Some("rename"), move |_, _| {
        send(
            &requests,
            Request::Rename(path.clone(), entry.text().into()),
        );
    });
    dialog.present(Some(parent));
}

/// Shows what is wrong with a name, and lets Rename go ahead with a new one
/// that is right.
fn show_name_check(
    dialog: &adw::AlertDialog,
    problem: &gtk::Label,
    result: &Result<Option<PathBuf>, NameProblem>,
) {
    let error = result.as_ref().err().map(NameProblem::text);
    problem.set_visible(error.is_some());
    problem.set_label(error.as_deref().unwrap_or_default());
    dialog.set_response_enabled("rename", matches!(result, Ok(Some(_))));
}

/// Asks before the recording goes to the Trash.
fn ask_trash(parent: &adw::ActionRow, path: &Path, requests: &Requests) {
    let name = path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let dialog = adw::AlertDialog::new(
        Some(&tr_with("Move “{name}” to the Trash?", &[("name", &name)])),
        Some(&tr(
            "You can restore it from the Trash in your file manager.",
        )),
    );
    dialog.add_responses(&[("cancel", &tr("Cancel")), ("trash", &tr("Move to Trash"))]);
    dialog.set_response_appearance("trash", adw::ResponseAppearance::Destructive);
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");
    let requests = Rc::clone(requests);
    let path = path.to_owned();
    dialog.connect_response(Some("trash"), move |_, _| {
        send(&requests, Request::Trash(path.clone()));
    });
    dialog.present(Some(parent));
}
