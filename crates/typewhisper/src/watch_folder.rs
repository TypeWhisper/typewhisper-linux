//! Watch Folder, as on macOS: the audio and video files that come into a
//! folder are transcribed one after the other, each into a transcript in an
//! output folder, and the source file may be deleted after.
//!
//! A file is taken once it is complete. The folder's monitor says when a
//! program closes a file it wrote, or moves one in; a file that changes
//! goes on waiting. Without the monitor, as on network folders or in the
//! Flatpak's document portal, a file counts as complete when its size and
//! time stayed the same for [`QUIET`], which the macOS app waits after a
//! change too. Files are taken in the order of their names, as on macOS.
//!
//! A transcribed file is remembered by its path, size and time, so that it
//! is not transcribed again after a restart, but it is again when it
//! changes. A file that failed is tried again once it changes, or when
//! watching starts again.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::file_queue;

/// How long a file's size and time must stay the same before it is taken.
pub const QUIET: Duration = Duration::from_secs(2);
/// A file the monitor saw written but not closed counts as finished after
/// this long without a change, in case the monitor missed its end.
const WRITING_LIMIT: Duration = Duration::from_secs(600);
/// How many transcribed files are remembered, the oldest going first.
const MOST_PROCESSED: usize = 10_000;
/// How many entries the history keeps, as on macOS.
pub const MOST_HISTORY: usize = 100;

/// One version of a file: its size and the time it was last written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Version {
    pub size: u64,
    /// Nanoseconds since 1970.
    pub modified: i128,
}

impl Version {
    pub fn of(metadata: &fs::Metadata) -> Self {
        let modified = metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |since| since.as_nanos() as i128);
        Self {
            size: metadata.len(),
            modified,
        }
    }

    /// The version of the file at `path` now, if it is a file.
    pub fn read(path: &Path) -> Option<Self> {
        let metadata = fs::metadata(path).ok()?;
        metadata.is_file().then(|| Self::of(&metadata))
    }
}

/// Remembers a file at this version.
fn fingerprint(path: &Path, version: Version) -> String {
    format!(
        "{}|{}|{}",
        path.to_string_lossy(),
        version.size,
        version.modified
    )
}

/// The files of `folder` that can be transcribed, with their versions: not
/// hidden, not in subfolders, as on macOS.
pub fn list(folder: &Path) -> io::Result<Vec<(PathBuf, Version)>> {
    let mut files = Vec::new();
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        let path = entry.path();
        let hidden = entry.file_name().to_string_lossy().starts_with('.');
        if hidden || !file_queue::is_supported(&path) {
            continue;
        }
        // Follows a link to its file; a link to a folder is left out.
        let Ok(metadata) = fs::metadata(&path) else {
            continue;
        };
        if metadata.is_file() {
            files.push((path, Version::of(&metadata)));
        }
    }
    Ok(files)
}

/// What the watcher knows of the folder between looks.
#[derive(Default)]
pub struct Watcher {
    /// Each file's version as seen last, and since when it is so.
    seen: HashMap<PathBuf, (Version, Instant)>,
    /// Files a program writes, as the monitor saw: since when.
    writing: HashMap<PathBuf, Instant>,
    /// Fingerprints of the files that failed since watching started.
    failed: HashSet<String>,
    /// Fingerprints of the transcribed files, the oldest first.
    processed: VecDeque<String>,
    processed_set: HashSet<String>,
}

/// What a look at the folder found.
#[derive(Debug, Default, PartialEq)]
pub struct Look {
    /// The files to transcribe now, in the order of their names.
    pub ready: Vec<PathBuf>,
    /// When to look again for a file that may be complete then.
    pub again: Option<Duration>,
}

impl Watcher {
    /// A watcher that knows the files transcribed before.
    pub fn new(processed: Vec<String>) -> Self {
        let mut watcher = Self::default();
        for fingerprint in processed {
            watcher.remember(fingerprint);
        }
        watcher
    }

    /// Watching starts again: files that failed are tried again, and every
    /// file waits for its quiet time anew.
    pub fn restart(&mut self) {
        self.failed.clear();
        self.seen.clear();
        self.writing.clear();
    }

    /// The monitor saw `path` written.
    pub fn written(&mut self, path: &Path, now: Instant) {
        self.writing.insert(path.to_owned(), now);
    }

    /// The monitor saw `path` closed after writing, moved in or gone.
    pub fn finished(&mut self, path: &Path) {
        self.writing.remove(path);
    }

    /// Looks at the folder's `files`, as [`list`] gives them, at `now`.
    pub fn look(&mut self, files: Vec<(PathBuf, Version)>, now: Instant) -> Look {
        let present: HashSet<&PathBuf> = files.iter().map(|(path, _)| path).collect();
        self.seen.retain(|path, _| present.contains(path));
        self.writing.retain(|path, since| {
            present.contains(path) && now.duration_since(*since) < WRITING_LIMIT
        });
        let mut look = Look::default();
        let mut wait = |left: Duration| {
            look.again = Some(look.again.map_or(left, |again: Duration| again.min(left)));
        };
        let mut ready = Vec::new();
        for (path, version) in files {
            let print = fingerprint(&path, version);
            if self.processed_set.contains(&print) || self.failed.contains(&print) {
                continue;
            }
            let since = match self.seen.get(&path) {
                Some((seen, since)) if *seen == version => *since,
                _ => {
                    self.seen.insert(path.clone(), (version, now));
                    now
                }
            };
            if version.size == 0 {
                continue;
            }
            if let Some(written) = self.writing.get(&path) {
                // Looked at again once the limit passes, in case the
                // monitor missed the end.
                wait(WRITING_LIMIT.saturating_sub(now.duration_since(*written)));
                continue;
            }
            let quiet = now.duration_since(since);
            if quiet < QUIET {
                wait(QUIET - quiet);
                continue;
            }
            ready.push(path);
        }
        ready.sort_by(|a, b| a.file_name().cmp(&b.file_name()));
        look.ready = ready;
        look
    }

    /// The file at `path` was transcribed at `version`.
    pub fn transcribed(&mut self, path: &Path, version: Version) {
        self.remember(fingerprint(path, version));
    }

    /// The fingerprints of the transcribed files, to save, the oldest first.
    pub fn processed(&self) -> Vec<String> {
        self.processed.iter().cloned().collect()
    }

    /// The file at `path` failed at `version`; it is tried again when it
    /// changes or watching starts again.
    pub fn failed(&mut self, path: &Path, version: Version) {
        self.failed.insert(fingerprint(path, version));
    }

    fn remember(&mut self, fingerprint: String) {
        if !self.processed_set.insert(fingerprint.clone()) {
            return;
        }
        self.processed.push_back(fingerprint);
        while self.processed.len() > MOST_PROCESSED {
            if let Some(oldest) = self.processed.pop_front() {
                self.processed_set.remove(&oldest);
            }
        }
    }
}

/// A file Watch Folder transcribed or failed, newest first, as the macOS
/// app keeps them.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    pub file_name: String,
    /// Seconds since 1970.
    pub date: f64,
    /// The transcript written; empty for a failure.
    pub output_path: String,
    pub success: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
}

impl Entry {
    pub fn new(file_name: &str, outcome: Result<&Path, &str>, date: SystemTime) -> Self {
        let date = date
            .duration_since(UNIX_EPOCH)
            .map_or(0.0, |since| since.as_secs_f64());
        match outcome {
            Ok(output) => Self {
                file_name: file_name.to_owned(),
                date,
                output_path: output.to_string_lossy().into_owned(),
                success: true,
                error_message: None,
            },
            Err(error) => Self {
                file_name: file_name.to_owned(),
                date,
                output_path: String::new(),
                success: false,
                error_message: Some(error.to_owned()),
            },
        }
    }
}

/// Adds `entry` to the front of `history`, keeping the newest
/// [`MOST_HISTORY`].
pub fn record(history: &mut Vec<Entry>, entry: Entry) {
    history.insert(0, entry);
    history.truncate(MOST_HISTORY);
}

/// The files the transcripts and the fingerprints are kept in, in the app's
/// data folder, as the macOS app names them.
pub const HISTORY_FILE: &str = "watch-folder-history.json";
pub const PROCESSED_FILE: &str = "watch-folder-processed.json";

/// Reads a JSON list; a missing or unreadable file is an empty list.
pub fn load<T: for<'de> Deserialize<'de>>(path: &Path) -> Vec<T> {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|error| {
            eprintln!("typewhisper: {} could not be read: {error}", path.display());
            Vec::new()
        }),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(error) => {
            eprintln!("typewhisper: {} could not be read: {error}", path.display());
            Vec::new()
        }
    }
}

/// Writes a JSON list, readable only by the user, as it names their files.
pub fn save<T: Serialize>(path: &Path, list: &[T]) -> io::Result<()> {
    let json = serde_json::to_vec_pretty(list).map_err(io::Error::from)?;
    if let Some(folder) = path.parent() {
        tw_platform::files::create_private_folder(folder)?;
    }
    tw_platform::files::write_private(path, &json)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn version(size: u64, modified: i128) -> Version {
        Version { size, modified }
    }

    fn files(list: &[(&str, Version)]) -> Vec<(PathBuf, Version)> {
        list.iter()
            .map(|(name, version)| (PathBuf::from(format!("/in/{name}")), *version))
            .collect()
    }

    fn names(look: &Look) -> Vec<String> {
        look.ready
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn a_file_is_taken_once_it_stayed_the_same_for_the_quiet_time() {
        let start = Instant::now();
        let mut watcher = Watcher::default();
        let first = watcher.look(
            files(&[("b.wav", version(10, 1)), ("a.mp3", version(5, 1))]),
            start,
        );
        assert!(first.ready.is_empty());
        assert_eq!(first.again, Some(QUIET));

        // Still being copied: its size grows, so its wait starts again.
        let later = start + Duration::from_secs(1);
        let look = watcher.look(
            files(&[("b.wav", version(20, 2)), ("a.mp3", version(5, 1))]),
            later,
        );
        assert!(look.ready.is_empty());
        assert_eq!(look.again, Some(Duration::from_secs(1)));

        let look = watcher.look(
            files(&[("b.wav", version(20, 2)), ("a.mp3", version(5, 1))]),
            start + QUIET,
        );
        assert_eq!(names(&look), ["a.mp3"]);
        assert_eq!(look.again, Some(Duration::from_secs(1)));

        let look = watcher.look(
            files(&[("b.wav", version(20, 2)), ("a.mp3", version(5, 1))]),
            later + QUIET,
        );
        // In the order of their names, as on macOS.
        assert_eq!(names(&look), ["a.mp3", "b.wav"]);
        assert_eq!(look.again, None);
    }

    #[test]
    fn a_file_still_written_waits_for_its_end() {
        let start = Instant::now();
        let mut watcher = Watcher::default();
        let path = PathBuf::from("/in/talk.m4a");
        watcher.written(&path, start);
        let listing = || files(&[("talk.m4a", version(100, 7))]);
        watcher.look(listing(), start);
        // The copy pauses, but the program has not closed the file.
        let look = watcher.look(listing(), start + Duration::from_secs(30));
        assert!(look.ready.is_empty());
        assert_eq!(look.again, Some(WRITING_LIMIT - Duration::from_secs(30)));

        watcher.finished(&path);
        let look = watcher.look(listing(), start + Duration::from_secs(31));
        assert_eq!(names(&look), ["talk.m4a"]);

        // A monitor that missed the end: taken after the limit.
        let mut watcher = Watcher::default();
        watcher.written(&path, start);
        watcher.look(listing(), start);
        let look = watcher.look(listing(), start + WRITING_LIMIT);
        assert_eq!(names(&look), ["talk.m4a"]);
    }

    #[test]
    fn empty_files_wait() {
        let start = Instant::now();
        let mut watcher = Watcher::default();
        watcher.look(files(&[("new.wav", version(0, 1))]), start);
        let look = watcher.look(files(&[("new.wav", version(0, 1))]), start + QUIET);
        assert!(look.ready.is_empty());
    }

    #[test]
    fn a_transcribed_file_is_taken_again_only_when_it_changes() {
        let start = Instant::now();
        let mut watcher = Watcher::default();
        let path = PathBuf::from("/in/a.wav");
        watcher.transcribed(&path, version(5, 1));
        let saved = watcher.processed();
        assert_eq!(saved, ["/in/a.wav|5|1"]);

        // After a restart, from the saved fingerprints.
        let mut watcher = Watcher::new(saved);
        watcher.look(files(&[("a.wav", version(5, 1))]), start);
        let look = watcher.look(files(&[("a.wav", version(5, 1))]), start + QUIET);
        assert!(look.ready.is_empty());
        assert_eq!(look.again, None);

        watcher.look(files(&[("a.wav", version(9, 2))]), start + QUIET);
        let look = watcher.look(files(&[("a.wav", version(9, 2))]), start + QUIET * 2);
        assert_eq!(names(&look), ["a.wav"]);
    }

    #[test]
    fn a_failed_file_is_tried_again_when_watching_starts_again() {
        let start = Instant::now();
        let mut watcher = Watcher::default();
        let listing = || files(&[("a.wav", version(5, 1))]);
        watcher.look(listing(), start);
        assert_eq!(names(&watcher.look(listing(), start + QUIET)), ["a.wav"]);
        watcher.failed(Path::new("/in/a.wav"), version(5, 1));
        assert!(watcher.look(listing(), start + QUIET * 2).ready.is_empty());

        watcher.restart();
        watcher.look(listing(), start + QUIET * 2);
        assert_eq!(
            names(&watcher.look(listing(), start + QUIET * 3)),
            ["a.wav"]
        );
    }

    #[test]
    fn only_the_newest_fingerprints_are_kept() {
        let mut watcher = Watcher::default();
        for number in 0..=MOST_PROCESSED {
            watcher.transcribed(Path::new(&format!("/in/{number}.wav")), version(1, 1));
        }
        let saved = watcher.processed();
        assert_eq!(saved.len(), MOST_PROCESSED);
        assert_eq!(saved[0], "/in/1.wav|1|1");
        // Remembering one twice keeps it once.
        watcher.transcribed(Path::new("/in/5.wav"), version(1, 1));
        assert_eq!(watcher.processed().len(), MOST_PROCESSED);
    }

    #[test]
    fn lists_audio_and_video_files_without_hidden_ones_or_folders() {
        let folder = std::env::temp_dir().join(format!("tw-watch-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(folder.join("sub.wav")).unwrap();
        for name in ["talk.MP3", ".hidden.wav", "notes.md", "film.mkv"] {
            fs::write(folder.join(name), b"x").unwrap();
        }
        let mut listed: Vec<String> = list(&folder)
            .unwrap()
            .into_iter()
            .map(|(path, version)| {
                assert_eq!(version.size, 1);
                path.file_name().unwrap().to_string_lossy().into_owned()
            })
            .collect();
        listed.sort();
        assert_eq!(listed, ["film.mkv", "talk.MP3"]);
        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn the_history_keeps_the_newest_entries_and_reads_back() {
        let mut history = Vec::new();
        for number in 0..=MOST_HISTORY {
            record(
                &mut history,
                Entry::new(
                    &format!("{number}.wav"),
                    Ok(Path::new("/out/a.md")),
                    UNIX_EPOCH + Duration::from_secs(number as u64),
                ),
            );
        }
        record(
            &mut history,
            Entry::new("bad.wav", Err("No speech"), UNIX_EPOCH),
        );
        assert_eq!(history.len(), MOST_HISTORY);
        assert_eq!(history[0].error_message.as_deref(), Some("No speech"));
        assert!(!history[0].success);
        assert_eq!(history[1].file_name, format!("{MOST_HISTORY}.wav"));

        let folder = std::env::temp_dir().join(format!("tw-history-{}", std::process::id()));
        let path = folder.join(HISTORY_FILE);
        save(&path, &history).unwrap();
        let read: Vec<Entry> = load(&path);
        assert_eq!(read, history);
        let json: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        assert_eq!(json[1]["fileName"], format!("{MOST_HISTORY}.wav"));
        assert_eq!(json[1]["outputPath"], "/out/a.md");
        assert!(json[1].get("errorMessage").is_none());
        fs::remove_dir_all(&folder).unwrap();
        assert!(load::<Entry>(&path).is_empty());
    }
}
