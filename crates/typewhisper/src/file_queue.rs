//! The files on File Transcription, as on macOS: each waits until Transcribe
//! All, then loads, is transcribed and ends done, failed or cancelled.
//!
//! Files have an engine, a model and a spoken language of their own, as on
//! macOS; where the user chose none, those of Dictation apply.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use tw_plugin_host::InstalledPlugin;
use tw_plugin_protocol::Segment;

use crate::engine_setup::{self, ModelInfo};

/// The engine files use: the one chosen for them while it is offered, else
/// Dictation's. A chosen engine that is not offered for now, as while its
/// plugin is switched off or the managed settings refuse it, stays saved,
/// as on macOS; so does every choice while the managed settings enforce
/// Dictation's engine, which then applies to files too.
#[derive(Debug)]
pub enum EngineChoice<'a> {
    /// Dictation's engine and model. `unavailable` names the chosen engine
    /// that is not offered now.
    Dictation { unavailable: Option<&'a str> },
    /// An engine of the files' own, with a model of their own.
    Own(&'a InstalledPlugin),
}

pub fn engine_choice<'a>(
    offered: &'a [InstalledPlugin],
    saved: Option<&'a str>,
    enforced: bool,
) -> EngineChoice<'a> {
    let Some(saved) = saved.filter(|_| !enforced) else {
        return EngineChoice::Dictation { unavailable: None };
    };
    match offered.iter().find(|e| e.manifest.id == saved) {
        Some(engine) => EngineChoice::Own(engine),
        None => EngineChoice::Dictation {
            unavailable: Some(saved),
        },
    }
}

/// The model of `models` that files use with an engine of their own: the
/// one saved for them, else the engine's `default` (Dictation's model when
/// it is Dictation's engine, or a cloud engine's own), else the one
/// Dictation would pick.
pub fn model_choice(
    models: &[ModelInfo],
    saved: Option<&str>,
    default: Option<&str>,
) -> Option<usize> {
    models
        .iter()
        .position(|m| Some(m.id.as_str()) == saved)
        .or_else(|| engine_setup::pick_model(models, default))
}

/// The extensions the page takes: those of the macOS app, and the WebM,
/// Matroska audio, Ogg audio and AIFF files that Linux desktops also have.
pub const EXTENSIONS: &[&str] = &[
    "wav", "mp3", "m4a", "flac", "aac", "ogg", "opus", "wma", "mp4", "mov", "mkv", "avi", "webm",
    "mka", "oga", "aiff", "aif",
];

/// A file the page can take, going by its name.
pub fn is_supported(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| EXTENSIONS.iter().any(|x| x.eq_ignore_ascii_case(e)))
}

#[derive(Clone, Debug, PartialEq)]
pub enum State {
    Waiting,
    /// The audio is read; the fraction read when it is known.
    Loading(Option<f64>),
    Transcribing,
    Done,
    Failed(String),
    Cancelled,
}

/// What the engine heard in a file.
#[derive(Clone, Debug, PartialEq)]
pub struct Finished {
    pub text: String,
    pub segments: Vec<Segment>,
    pub language: Option<String>,
    /// The length of the audio in seconds.
    pub duration: f64,
    /// How long the engine took, in seconds.
    pub processing: f64,
    pub engine: String,
    pub date: SystemTime,
}

#[derive(Clone, Debug)]
pub struct Item {
    pub id: u64,
    pub path: PathBuf,
    pub name: String,
    pub state: State,
    pub result: Option<Finished>,
    /// Where Auto-Save put the transcript.
    pub saved_as: Option<PathBuf>,
    /// Why Auto-Save did not.
    pub save_error: Option<String>,
}

impl Item {
    /// The transcript, when the file is done and has text.
    pub fn text(&self) -> Option<&str> {
        self.result
            .as_ref()
            .map(|r| r.text.as_str())
            .filter(|t| !t.trim().is_empty())
    }
}

/// What [`Queue::add`] did with the files it was given.
#[derive(Debug, Default, PartialEq)]
pub struct Added {
    pub added: usize,
    /// Files with an extension the page does not take.
    pub unsupported: usize,
}

#[derive(Default)]
pub struct Queue {
    items: Vec<Item>,
    next_id: u64,
}

impl Queue {
    pub fn items(&self) -> &[Item] {
        &self.items
    }

    pub fn item(&self, id: u64) -> Option<&Item> {
        self.items.iter().find(|i| i.id == id)
    }

    pub fn item_mut(&mut self, id: u64) -> Option<&mut Item> {
        self.items.iter_mut().find(|i| i.id == id)
    }

    /// Adds the files the page takes, each once, in their order.
    pub fn add(&mut self, paths: impl IntoIterator<Item = PathBuf>) -> Added {
        let mut added = Added::default();
        for path in paths {
            if !is_supported(&path) {
                added.unsupported += 1;
                continue;
            }
            if self.items.iter().any(|i| i.path == path) {
                continue;
            }
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.to_string_lossy().into_owned());
            self.next_id += 1;
            self.items.push(Item {
                id: self.next_id,
                path,
                name,
                state: State::Waiting,
                result: None,
                saved_as: None,
                save_error: None,
            });
            added.added += 1;
        }
        added
    }

    pub fn remove(&mut self, id: u64) {
        self.items.retain(|i| i.id != id);
    }

    pub fn clear(&mut self) {
        self.items.clear();
    }

    /// Transcribe All: every file that is not done waits again, as on macOS,
    /// so failed and cancelled ones are tried once more.
    pub fn retry_all(&mut self) {
        for item in &mut self.items {
            if item.state != State::Done {
                item.state = State::Waiting;
                item.result = None;
                item.saved_as = None;
                item.save_error = None;
            }
        }
    }

    /// The next file to transcribe.
    pub fn next_waiting(&self) -> Option<u64> {
        self.items
            .iter()
            .find(|i| i.state == State::Waiting)
            .map(|i| i.id)
    }

    pub fn set_state(&mut self, id: u64, state: State) {
        if let Some(item) = self.item_mut(id) {
            item.state = state;
        }
    }

    /// Every file that waits fails with `error`, as when the engine does not
    /// start. Returns their IDs.
    pub fn fail_waiting(&mut self, error: &str) -> Vec<u64> {
        let mut failed = Vec::new();
        for item in &mut self.items {
            if item.state == State::Waiting {
                item.state = State::Failed(error.to_owned());
                failed.push(item.id);
            }
        }
        failed
    }

    pub fn total(&self) -> usize {
        self.items.len()
    }

    /// Files that are done, failed or cancelled, as macOS counts them.
    pub fn processed(&self) -> usize {
        self.items
            .iter()
            .filter(|i| matches!(i.state, State::Done | State::Failed(_) | State::Cancelled))
            .count()
    }

    /// How many files are done and how many failed, for what a batch says
    /// when it ends.
    pub fn outcome(&self) -> (usize, usize) {
        let count =
            |state: fn(&State) -> bool| self.items.iter().filter(|i| state(&i.state)).count();
        (
            count(|s| *s == State::Done),
            count(|s| matches!(s, State::Failed(_))),
        )
    }

    /// Files that are done with text, for Copy All Text and Export All.
    pub fn with_text(&self) -> impl Iterator<Item = &Item> {
        self.items
            .iter()
            .filter(|i| i.state == State::Done && i.text().is_some())
    }

    pub fn can_transcribe(&self) -> bool {
        self.items.iter().any(|i| i.state != State::Done)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use tw_plugin_host::Origin;
    use tw_plugin_protocol::SpokenLanguages;

    use super::*;

    fn engine(id: &str) -> InstalledPlugin {
        let manifest = json!({
            "id": id, "name": id, "version": "0.1.0", "protocolVersion": 1,
            "minHostVersion": "0.1.0", "executable": "bin/plugin",
            "categories": ["transcription"], "locality": "local",
            "architectures": ["x64", "arm64"]
        });
        InstalledPlugin {
            manifest: serde_json::from_value(manifest).unwrap(),
            dir: id.into(),
            origin: Origin::Catalog,
            incompatible: None,
        }
    }

    fn model(id: &str, recommended: bool, installed: bool) -> ModelInfo {
        ModelInfo {
            id: id.into(),
            name: id.into(),
            english_only: false,
            recommended,
            size_bytes: 1,
            installed,
            languages: SpokenLanguages::default(),
            streams: false,
        }
    }

    #[test]
    fn files_use_their_own_engine_only_while_it_is_offered_and_not_enforced() {
        let offered = [engine("parakeet"), engine("whisper")];
        assert!(matches!(
            engine_choice(&offered, None, false),
            EngineChoice::Dictation { unavailable: None }
        ));
        match engine_choice(&offered, Some("whisper"), false) {
            EngineChoice::Own(chosen) => assert_eq!(chosen.manifest.id, "whisper"),
            other => panic!("not the own engine: {other:?}"),
        }
        // Switched off or refused: Dictation's, and the choice is named.
        assert!(matches!(
            engine_choice(&offered, Some("groq"), false),
            EngineChoice::Dictation {
                unavailable: Some("groq")
            }
        ));
        // The managed settings set Dictation's engine for files too.
        assert!(matches!(
            engine_choice(&offered, Some("whisper"), true),
            EngineChoice::Dictation { unavailable: None }
        ));
    }

    #[test]
    fn files_use_the_saved_model_else_the_engines_default() {
        let models = [
            model("tiny", false, true),
            model("small", true, false),
            model("base", false, true),
        ];
        assert_eq!(model_choice(&models, Some("base"), Some("tiny")), Some(2));
        // A saved model the engine does not list: its default.
        assert_eq!(model_choice(&models, Some("gone"), Some("tiny")), Some(0));
        // Without either, the one Dictation would pick: an installed one
        // before a recommended one to download.
        assert_eq!(model_choice(&models, None, None), Some(0));
        assert_eq!(model_choice(&[], Some("base"), None), None);
    }

    fn paths(names: &[&str]) -> Vec<PathBuf> {
        names
            .iter()
            .map(|n| PathBuf::from(format!("/media/{n}")))
            .collect()
    }

    #[test]
    fn takes_audio_and_video_files_once() {
        let mut queue = Queue::default();
        let added = queue.add(paths(&[
            "a.MP3",
            "b.opus",
            "notes.txt",
            "c.webm",
            "a.MP3",
            "noext",
        ]));
        assert_eq!(
            added,
            Added {
                added: 3,
                unsupported: 2
            }
        );
        assert_eq!(queue.add(paths(&["b.opus"])).added, 0);
        let names: Vec<&str> = queue.items().iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, ["a.MP3", "b.opus", "c.webm"]);
    }

    #[test]
    fn transcribe_all_tries_failed_and_cancelled_files_again() {
        let mut queue = Queue::default();
        queue.add(paths(&["a.wav", "b.wav", "c.wav"]));
        let ids: Vec<u64> = queue.items().iter().map(|i| i.id).collect();
        queue.set_state(ids[0], State::Done);
        queue.set_state(ids[1], State::Failed("no".into()));
        queue.set_state(ids[2], State::Cancelled);
        assert_eq!(queue.processed(), 3);
        assert_eq!(queue.outcome(), (1, 1));
        assert_eq!(queue.next_waiting(), None);
        queue.retry_all();
        assert_eq!(queue.item(ids[0]).unwrap().state, State::Done);
        assert_eq!(queue.next_waiting(), Some(ids[1]));
        assert_eq!(queue.processed(), 1);
    }

    #[test]
    fn a_failed_start_fails_only_the_files_that_wait() {
        let mut queue = Queue::default();
        queue.add(paths(&["a.wav", "b.wav"]));
        let (first, second) = (queue.items()[0].id, queue.items()[1].id);
        queue.set_state(first, State::Done);
        assert_eq!(queue.fail_waiting("No engine"), [second]);
        assert_eq!(queue.items()[0].state, State::Done);
        assert_eq!(queue.items()[1].state, State::Failed("No engine".into()));
        assert!(queue.can_transcribe());
    }

    #[test]
    fn only_done_files_with_text_count_for_export() {
        let mut queue = Queue::default();
        queue.add(paths(&["a.wav", "b.wav"]));
        let finished = |text: &str| Finished {
            text: text.into(),
            segments: Vec::new(),
            language: None,
            duration: 1.0,
            processing: 0.1,
            engine: "Engine".into(),
            date: SystemTime::UNIX_EPOCH,
        };
        for (index, text) in ["Hello", " "].into_iter().enumerate() {
            let id = queue.items()[index].id;
            let item = queue.item_mut(id).unwrap();
            item.state = State::Done;
            item.result = Some(finished(text));
        }
        let names: Vec<&str> = queue.with_text().map(|i| i.name.as_str()).collect();
        assert_eq!(names, ["a.wav"]);
    }
}
