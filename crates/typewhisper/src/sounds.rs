//! The sounds of a dictation, as on macOS: one when the recording starts,
//! one when its text is in, and one at an error. Each is one of the app's
//! own sounds, a sound of the desktop's sound theme, a file the user added,
//! or none, saved under the macOS keys and in their format.
//!
//! The app's own sounds are those of the macOS app. The desktop's take the
//! place of the macOS system sounds; inside Flatpak the sandbox does not see
//! the desktop's themes, so there are none to choose there.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gtk::gio;
use gtk::prelude::*;
use tw_platform::i18n::{n_, tr};
use tw_platform::settings::{self, Settings};
use tw_platform::sound::{self, Clip};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Event {
    RecordingStarted,
    TranscriptionSuccess,
    Error,
}

impl Event {
    pub const ALL: [Event; 3] = [
        Event::RecordingStarted,
        Event::TranscriptionSuccess,
        Event::Error,
    ];

    pub fn key(self) -> &'static str {
        match self {
            Event::RecordingStarted => settings::SOUND_RECORDING_STARTED,
            Event::TranscriptionSuccess => settings::SOUND_TRANSCRIPTION_SUCCESS,
            Event::Error => settings::SOUND_ERROR,
        }
    }

    pub fn title(self) -> String {
        match self {
            Event::RecordingStarted => tr("Recording started"),
            Event::TranscriptionSuccess => tr("Transcription success"),
            Event::Error => tr("Error"),
        }
    }

    /// The app's own sound for it.
    pub fn default_choice(self) -> Choice {
        let name = match self {
            Event::RecordingStarted => "recording_start",
            Event::TranscriptionSuccess => "transcription_success",
            Event::Error => "error",
        };
        Choice::Bundled(name.to_owned())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Choice {
    /// One of the app's own sounds, by name.
    Bundled(String),
    /// A sound of the desktop's theme, by its XDG name, such as `complete`.
    System(String),
    /// A file the user added, by its name in the folder of custom sounds.
    Custom(String),
    None,
}

impl Choice {
    pub fn stored(&self) -> String {
        match self {
            Choice::Bundled(name) => format!("bundled:{name}"),
            Choice::System(name) => format!("system:{name}"),
            Choice::Custom(name) => format!("custom:{name}"),
            Choice::None => "none".to_owned(),
        }
    }

    /// What `stored` gives back. Anything else means no sound, as on macOS.
    pub fn from_stored(text: &str) -> Self {
        let named = |prefix: &str| text.strip_prefix(prefix).map(str::to_owned);
        named("bundled:")
            .map(Choice::Bundled)
            .or_else(|| named("system:").map(Choice::System))
            .or_else(|| named("custom:").map(Choice::Custom))
            .unwrap_or(Choice::None)
    }

    pub fn title(&self) -> String {
        match self {
            Choice::Bundled(name) => BUNDLED
                .iter()
                .find(|b| b.name == name)
                .map_or_else(|| name.clone(), |b| tr(b.title)),
            Choice::System(name) => system_title(name),
            Choice::Custom(name) => name.clone(),
            Choice::None => tr("None"),
        }
    }

    /// The choice for `event` in `settings`, the app's own sound by default.
    pub fn load(settings: &Settings, event: Event) -> Self {
        settings
            .string(event.key())
            .map_or_else(|| event.default_choice(), |text| Choice::from_stored(&text))
    }
}

pub struct Bundled {
    pub name: &'static str,
    title: &'static str,
    wav: &'static [u8],
}

/// The app's own sounds, as the macOS app has them.
pub const BUNDLED: [Bundled; 3] = [
    Bundled {
        name: "recording_start",
        title: n_("Recording Start"),
        wav: include_bytes!("../sounds/recording_start.wav"),
    },
    Bundled {
        name: "transcription_success",
        title: n_("Transcription Success"),
        wav: include_bytes!("../sounds/transcription_success.wav"),
    },
    Bundled {
        name: "error",
        title: n_("Error"),
        wav: include_bytes!("../sounds/error.wav"),
    },
];

/// The sounds of the XDG sound theme spec that suit a short cue, the ones
/// the desktop's theme has are offered. Long ones, such as a ringing phone,
/// are left out.
const SYSTEM_SOUNDS: [&str; 30] = [
    "audio-volume-change",
    "bell",
    "button-pressed",
    "camera-shutter",
    "complete",
    "completion-fail",
    "completion-success",
    "device-added",
    "device-removed",
    "dialog-error",
    "dialog-information",
    "dialog-question",
    "dialog-warning",
    "message",
    "message-attention",
    "message-contact-in",
    "message-contact-out",
    "message-highlight",
    "message-new-email",
    "message-new-instant",
    "message-sent-instant",
    "network-connectivity-established",
    "network-connectivity-lost",
    "outcome-failure",
    "outcome-success",
    "power-plug",
    "power-unplug",
    "screen-capture",
    "suspend-error",
    "trash-empty",
];

/// A theme name as the menu shows it: `message-new-instant` as "Message new
/// instant". The names stay in English, as the macOS app shows its system
/// sounds.
fn system_title(name: &str) -> String {
    let spaced = name.replace('-', " ");
    let mut letters = spaced.chars();
    letters
        .next()
        .map(|first| first.to_uppercase().chain(letters).collect())
        .unwrap_or_default()
}

/// File types libsndfile reads, for the custom sounds.
pub const EXTENSIONS: [&str; 9] = [
    "wav", "aiff", "aif", "flac", "ogg", "oga", "opus", "mp3", "caf",
];

/// The folder of the sounds the user added, as on macOS in the app's data.
pub fn custom_folder() -> std::io::Result<PathBuf> {
    Ok(tw_platform::data_dir()?.join("sounds"))
}

fn is_sound(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| EXTENSIONS.contains(&e.to_lowercase().as_str()))
}

/// The custom sounds in `folder`, by name.
pub fn custom_sounds(folder: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_file() && is_sound(path))
        .filter_map(|path| Some(path.file_name()?.to_str()?.to_owned()))
        // Hidden files, such as an import in progress, are not offered.
        .filter(|name| !name.starts_with('.'))
        .collect();
    names.sort();
    names
}

/// Copies a sound into `folder` under its own name, replacing one of the
/// same name, as on macOS. A file the app cannot play is refused. The copy
/// is checked, not the original, and replaces the sound only then, so that
/// what is checked is what is kept. It reads and writes files, so it runs
/// off the main thread.
pub fn import(source: &Path, folder: &Path) -> Result<String, String> {
    let name = source
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|_| is_sound(source))
        .ok_or_else(|| tr("This file type is not supported."))?
        .to_owned();
    tw_platform::files::create_private_folder(folder).map_err(|e| e.to_string())?;
    let staging = folder.join(format!(".import-{name}"));
    let imported = (|| {
        tw_platform::files::copy_private(source, &staging).map_err(|e| e.to_string())?;
        Clip::from_file(&staging)?;
        std::fs::rename(&staging, folder.join(&name)).map_err(|e| e.to_string())
    })();
    if imported.is_err() {
        let _ = std::fs::remove_file(&staging);
    }
    imported.map(|()| name)
}

/// The desktop's sound theme: Plasma's from its settings, otherwise
/// GNOME's, otherwise the XDG default.
pub fn desktop_theme() -> String {
    let kde = std::env::var("XDG_CURRENT_DESKTOP")
        .is_ok_and(|d| d.split(':').any(|d| d.eq_ignore_ascii_case("KDE")));
    if kde {
        let config = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")));
        let theme = config
            .and_then(|dir| std::fs::read_to_string(dir.join("kdeglobals")).ok())
            .and_then(|text| kde_theme(&text));
        return theme.unwrap_or_else(|| "ocean".to_owned());
    }
    const GNOME: &str = "org.gnome.desktop.sound";
    let known = gio::SettingsSchemaSource::default().and_then(|s| s.lookup(GNOME, true));
    if known.is_some() {
        let theme = gio::Settings::new(GNOME).string("theme-name");
        if !theme.is_empty() {
            return theme.into();
        }
    }
    "freedesktop".to_owned()
}

/// `Theme` in the `[Sounds]` group of Plasma's `kdeglobals`.
fn kde_theme(text: &str) -> Option<String> {
    let mut in_sounds = false;
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            in_sounds = line == "[Sounds]";
        } else if in_sounds && let Some(theme) = line.strip_prefix("Theme=") {
            return Some(theme.trim().to_owned()).filter(|t| !t.is_empty());
        }
    }
    None
}

/// What there is to choose from, besides the app's own sounds and none.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Available {
    pub custom: Vec<String>,
    /// The sounds the theme has, by XDG name.
    pub system: Vec<String>,
}

/// The choices of the menu of `event`, in the macOS app's order: the
/// default, the app's own sounds, the custom ones, the desktop's and none.
/// A saved choice that is not there, such as a sound of the macOS app,
/// comes before none, so that the menu still shows it.
pub fn menu(event: Event, available: &Available, chosen: &Choice) -> Vec<(Choice, String)> {
    let mut items = vec![(event.default_choice(), tr("Default"))];
    for choice in BUNDLED
        .iter()
        .map(|b| Choice::Bundled(b.name.to_owned()))
        .chain(available.custom.iter().cloned().map(Choice::Custom))
        .chain(available.system.iter().cloned().map(Choice::System))
    {
        let title = choice.title();
        items.push((choice, title));
    }
    if *chosen != Choice::None && !items.iter().any(|(c, _)| c == chosen) {
        items.push((chosen.clone(), chosen.title()));
    }
    items.push((Choice::None, tr("None")));
    items
}

/// Finds the files of the choices and keeps them decoded, so that a cue
/// plays the moment it is due.
pub struct Library {
    custom: Option<PathBuf>,
    theme: String,
    folders: Vec<PathBuf>,
    clips: HashMap<Choice, Option<Arc<Clip>>>,
}

impl Library {
    pub fn new() -> Self {
        let custom = custom_folder()
            .inspect_err(|e| eprintln!("typewhisper: the folder of custom sounds: {e}"))
            .ok();
        Self {
            custom,
            theme: desktop_theme(),
            folders: sound::theme_folders(),
            clips: HashMap::new(),
        }
    }

    pub fn custom_folder(&self) -> Option<&Path> {
        self.custom.as_deref()
    }

    pub fn available(&self) -> Available {
        Available {
            custom: self
                .custom
                .as_deref()
                .map(custom_sounds)
                .unwrap_or_default(),
            system: SYSTEM_SOUNDS
                .iter()
                .filter(|name| sound::theme_has(&self.folders, &self.theme, name))
                .map(|name| (*name).to_owned())
                .collect(),
        }
    }

    /// The decoded sound of `choice`; `None` for no sound or one that cannot
    /// be read, which is reported once.
    pub fn clip(&mut self, choice: &Choice) -> Option<Arc<Clip>> {
        if let Some(clip) = self.clips.get(choice) {
            return clip.clone();
        }
        let decoded = match choice {
            Choice::Bundled(name) => BUNDLED
                .iter()
                .find(|b| b.name == name)
                .map(|b| Clip::from_wav(b.wav)),
            Choice::System(name) => sound::theme_sound(&self.folders, &self.theme, name)
                .map(|path| Clip::from_file(&path)),
            Choice::Custom(name) => self
                .custom
                .as_ref()
                .map(|folder| folder.join(name))
                .filter(|path| path.is_file())
                .map(|path| Clip::from_file(&path)),
            Choice::None => None,
        };
        let clip = match decoded {
            Some(Ok(clip)) => Some(Arc::new(clip)),
            Some(Err(error)) => {
                eprintln!("typewhisper: the sound {}: {error}", choice.stored());
                None
            }
            None => None,
        };
        self.clips.insert(choice.clone(), clip.clone());
        clip
    }

    /// Forgets a custom sound that was replaced.
    pub fn forget(&mut self, choice: &Choice) {
        self.clips.remove(choice);
    }

    /// Keeps only the decoded sounds of `chosen`, the sounds the events
    /// play, so that previews of other files do not pile up in memory.
    pub fn keep(&mut self, chosen: &[Choice]) {
        self.clips.retain(|choice, _| chosen.contains(choice));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stores_choices_in_the_macos_format() {
        for choice in [
            Choice::Bundled("recording_start".into()),
            Choice::System("complete".into()),
            Choice::Custom("my sound.ogg".into()),
            Choice::None,
        ] {
            assert_eq!(Choice::from_stored(&choice.stored()), choice);
        }
        assert_eq!(
            Choice::from_stored("custom:a:b.wav"),
            Choice::Custom("a:b.wav".into())
        );
        assert_eq!(Choice::from_stored("something else"), Choice::None);
        assert_eq!(
            Event::RecordingStarted.default_choice().stored(),
            "bundled:recording_start"
        );
        assert_eq!(Event::Error.key(), "soundError");
    }

    #[test]
    fn loads_the_default_until_one_is_chosen() {
        let dir = std::env::temp_dir().join(format!("tw-sounds-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        std::fs::write(
            &path,
            r#"{"soundError": "none", "soundTranscriptionSuccess": "system:Glass"}"#,
        )
        .unwrap();
        let settings = Settings::load_from(path);
        assert_eq!(
            Choice::load(&settings, Event::RecordingStarted),
            Choice::Bundled("recording_start".into())
        );
        assert_eq!(Choice::load(&settings, Event::Error), Choice::None);
        assert_eq!(
            Choice::load(&settings, Event::TranscriptionSuccess),
            Choice::System("Glass".into())
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn menus_follow_the_macos_order() {
        let available = Available {
            custom: vec!["mine.ogg".into()],
            system: vec!["complete".into()],
        };
        let default = Event::Error.default_choice();
        let stored: Vec<String> = menu(Event::Error, &available, &default)
            .iter()
            .map(|(c, _)| c.stored())
            .collect();
        assert_eq!(
            stored,
            [
                "bundled:error",
                "bundled:recording_start",
                "bundled:transcription_success",
                "bundled:error",
                "custom:mine.ogg",
                "system:complete",
                "none"
            ]
        );
        // A sound chosen on the Mac stays in the menu.
        let mac = Choice::System("Glass".into());
        let items = menu(Event::Error, &available, &mac);
        assert_eq!(items[items.len() - 2], (mac, "Glass".to_owned()));
    }

    #[test]
    fn names_theme_sounds_readably() {
        assert_eq!(system_title("message-new-instant"), "Message new instant");
        assert_eq!(system_title("bell"), "Bell");
    }

    #[test]
    fn reads_the_plasma_sound_theme() {
        let text = "[General]\nTheme=x\n[Sounds]\nEnable=true\nTheme=freedesktop\n";
        assert_eq!(kde_theme(text).as_deref(), Some("freedesktop"));
        assert_eq!(kde_theme("[General]\nTheme=x\n"), None);
    }

    #[test]
    fn the_app_sounds_are_short_and_readable() {
        for bundled in &BUNDLED {
            let clip = Clip::from_wav(bundled.wav).unwrap();
            assert_eq!((clip.rate, clip.channels), (44_100, 1));
            assert!(clip.duration().as_millis() < 150, "{}", bundled.name);
        }
    }

    #[test]
    fn keeps_only_the_decoded_sounds_the_events_play() {
        let mut library = Library {
            custom: None,
            theme: "freedesktop".into(),
            folders: Vec::new(),
            clips: HashMap::new(),
        };
        let start = Event::RecordingStarted.default_choice();
        let error = Event::Error.default_choice();
        assert!(library.clip(&start).is_some());
        assert!(library.clip(&error).is_some());
        library.keep(std::slice::from_ref(&start));
        assert_eq!(library.clips.len(), 1);
        assert!(library.clips.contains_key(&start));
    }

    #[test]
    fn a_failed_import_keeps_the_sound_of_the_same_name() {
        let dir = std::env::temp_dir().join(format!("tw-import-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let folder = dir.join("sounds");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("chime.wav"), "the sound in use").unwrap();
        let source = dir.join("chime.wav");
        std::fs::write(&source, "not a sound").unwrap();
        assert!(import(&source, &folder).is_err());
        assert_eq!(
            std::fs::read_to_string(folder.join("chime.wav")).unwrap(),
            "the sound in use"
        );
        assert!(!folder.join(".import-chime.wav").exists());
        assert_eq!(custom_sounds(&folder), ["chime.wav"]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn lists_and_imports_custom_sounds() {
        let dir = std::env::temp_dir().join(format!("tw-custom-sounds-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let folder = dir.join("sounds");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("b.WAV"), "").unwrap();
        std::fs::write(folder.join("a.ogg"), "").unwrap();
        std::fs::write(folder.join(".import-c.ogg"), "").unwrap();
        std::fs::write(folder.join("notes.txt"), "").unwrap();
        assert_eq!(custom_sounds(&folder), ["a.ogg", "b.WAV"]);
        assert!(custom_sounds(&dir.join("missing")).is_empty());

        let text = dir.join("song.txt");
        std::fs::write(&text, "").unwrap();
        assert!(import(&text, &folder).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }
}
