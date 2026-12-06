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
//!
//! Complete files wait in a [`Queue`] while another one is transcribed. One
//! that a program writes again meanwhile leaves it until it is complete
//! again.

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
/// How many transcribed files are remembered, the oldest going first, see
/// [`Watcher::look`].
const MOST_PROCESSED: usize = 10_000;
/// How many entries the history keeps, as on macOS.
pub const MOST_HISTORY: usize = 100;

/// One version of a file: its size and the time it was last written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Version {
    pub size: u64,
    /// Nanoseconds since 1970, below zero before.
    pub modified: i128,
}

impl Version {
    pub fn of(metadata: &fs::Metadata) -> Self {
        let modified =
            metadata
                .modified()
                .map_or(0, |time| match time.duration_since(UNIX_EPOCH) {
                    Ok(since) => since.as_nanos() as i128,
                    Err(before) => -(before.duration().as_nanos() as i128),
                });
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

/// Remembers a file at this version. A path that is not UTF-8 is written
/// by its bytes, after a NUL, which no path holds, so that it does not
/// match another path.
fn fingerprint(path: &Path, version: Version) -> String {
    let path = match path.to_str() {
        Some(path) => path.to_owned(),
        None => {
            use std::os::unix::ffi::OsStrExt;
            let bytes = path.as_os_str().as_bytes();
            let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
            format!("\0{hex}")
        }
    };
    format!("{path}|{}|{}", version.size, version.modified)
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
        // Follows a link to its file. A link to a folder or to nothing is
        // left out, as is a file that went meanwhile; any other failure
        // fails the listing, so that a folder that cannot be read is not
        // taken for an empty one.
        let metadata = match fs::metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(_) if entry.file_type().is_ok_and(|kind| kind.is_symlink()) => continue,
            Err(error) => return Err(error),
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
    /// The files to transcribe now, in the order of their names, with the
    /// versions found complete.
    pub ready: Vec<(PathBuf, Version)>,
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

    /// Looks at the folder's `files`, as [`list`] gives them from a listing
    /// that began at `listed`, at `now`. Forgets the oldest fingerprints
    /// beyond [`MOST_PROCESSED`], but not those of transcribed files still
    /// in the folder, which would be transcribed again and again otherwise.
    pub fn look(&mut self, files: Vec<(PathBuf, Version)>, listed: Instant, now: Instant) -> Look {
        let present: HashSet<&PathBuf> = files.iter().map(|(path, _)| path).collect();
        self.seen.retain(|path, _| present.contains(path));
        // A file the monitor saw written once the listing began may be
        // missing from it; it goes on waiting for its end.
        self.writing.retain(|path, since| {
            (present.contains(path) || *since >= listed)
                && now.duration_since(*since) < WRITING_LIMIT
        });
        let mut look = Look::default();
        let mut wait = |left: Duration| {
            look.again = Some(look.again.map_or(left, |again: Duration| again.min(left)));
        };
        let mut ready = Vec::new();
        let mut kept = HashSet::new();
        for (path, version) in files {
            let print = fingerprint(&path, version);
            if self.processed_set.contains(&print) {
                kept.insert(print);
                continue;
            }
            if self.failed.contains(&print) {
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
            ready.push((path, version));
        }
        self.forget(&kept);
        ready.sort_by(|(a, _), (b, _)| a.file_name().cmp(&b.file_name()));
        look.ready = ready;
        look
    }

    /// Whether the file at `path`, which a look found complete at `found`,
    /// still is, so that it can be transcribed now: it is at that version
    /// `now`, and the monitor did not see it written since.
    pub fn still_complete(&self, path: &Path, found: Version, now: Option<Version>) -> bool {
        now == Some(found) && !self.writing.contains_key(path)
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
        if self.processed_set.insert(fingerprint.clone()) {
            self.processed.push_back(fingerprint);
        }
    }

    /// Forgets the oldest fingerprints beyond [`MOST_PROCESSED`], except
    /// those in `kept`.
    fn forget(&mut self, kept: &HashSet<String>) {
        let mut over = self.processed.len().saturating_sub(MOST_PROCESSED);
        if over == 0 {
            return;
        }
        let set = &mut self.processed_set;
        self.processed.retain(|print| {
            if over == 0 || kept.contains(print) {
                return true;
            }
            over -= 1;
            set.remove(print);
            false
        });
    }
}

/// The complete files that wait to be transcribed, in order, each with the
/// version a look found complete.
#[derive(Debug, Default)]
pub struct Queue(VecDeque<(PathBuf, Version)>);

impl Queue {
    /// Takes what a look found complete, `ready`, except `current`, the file
    /// transcribed now. A file that waits keeps its place while it is
    /// complete, at the version found now; one that is no longer complete,
    /// as a program writes it again, leaves until a look finds it complete
    /// again. New files queue at the end.
    pub fn update(&mut self, ready: Vec<(PathBuf, Version)>, current: Option<&Path>) {
        let mut found: HashMap<PathBuf, Version> = ready.iter().cloned().collect();
        self.0
            .retain_mut(|(path, version)| match found.remove(path) {
                Some(now) => {
                    *version = now;
                    true
                }
                None => false,
            });
        for (path, version) in ready {
            if found.remove(&path).is_some() && current != Some(path.as_path()) {
                self.0.push_back((path, version));
            }
        }
    }

    /// The file to transcribe next.
    pub fn pop(&mut self) -> Option<(PathBuf, Version)> {
        self.0.pop_front()
    }

    /// A file waits again, first.
    pub fn push_front(&mut self, path: PathBuf, version: Version) {
        self.0.push_front((path, version));
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// Saves the history and the fingerprints one at a time, so that an older
/// save cannot end after a newer one, or write the same temporary file at
/// once.
#[derive(Debug, Default)]
pub struct Saves {
    running: bool,
    again: bool,
}

impl Saves {
    /// A save is asked for. True when it starts now; while one runs, that
    /// one saves once more when it is done, with what is new by then.
    pub fn start(&mut self) -> bool {
        if self.running {
            self.again = true;
            false
        } else {
            self.running = true;
            true
        }
    }

    /// The running save is done. True when it saves once more.
    pub fn next(&mut self) -> bool {
        if std::mem::take(&mut self.again) {
            true
        } else {
            self.running = false;
            false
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

    /// A look with a listing that began `at`.
    fn look_at(watcher: &mut Watcher, files: Vec<(PathBuf, Version)>, at: Instant) -> Look {
        watcher.look(files, at, at)
    }

    fn names(look: &Look) -> Vec<String> {
        look.ready
            .iter()
            .map(|(p, _)| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn a_file_is_taken_once_it_stayed_the_same_for_the_quiet_time() {
        let start = Instant::now();
        let mut watcher = Watcher::default();
        let first = look_at(
            &mut watcher,
            files(&[("b.wav", version(10, 1)), ("a.mp3", version(5, 1))]),
            start,
        );
        assert!(first.ready.is_empty());
        assert_eq!(first.again, Some(QUIET));

        // Still being copied: its size grows, so its wait starts again.
        let later = start + Duration::from_secs(1);
        let look = look_at(
            &mut watcher,
            files(&[("b.wav", version(20, 2)), ("a.mp3", version(5, 1))]),
            later,
        );
        assert!(look.ready.is_empty());
        assert_eq!(look.again, Some(Duration::from_secs(1)));

        let look = look_at(
            &mut watcher,
            files(&[("b.wav", version(20, 2)), ("a.mp3", version(5, 1))]),
            start + QUIET,
        );
        assert_eq!(names(&look), ["a.mp3"]);
        assert_eq!(look.again, Some(Duration::from_secs(1)));

        let look = look_at(
            &mut watcher,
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
        look_at(&mut watcher, listing(), start);
        // The copy pauses, but the program has not closed the file.
        let look = look_at(&mut watcher, listing(), start + Duration::from_secs(30));
        assert!(look.ready.is_empty());
        assert_eq!(look.again, Some(WRITING_LIMIT - Duration::from_secs(30)));

        watcher.finished(&path);
        let look = look_at(&mut watcher, listing(), start + Duration::from_secs(31));
        assert_eq!(names(&look), ["talk.m4a"]);

        // A monitor that missed the end: taken after the limit.
        let mut watcher = Watcher::default();
        watcher.written(&path, start);
        look_at(&mut watcher, listing(), start);
        let look = look_at(&mut watcher, listing(), start + WRITING_LIMIT);
        assert_eq!(names(&look), ["talk.m4a"]);
    }

    #[test]
    fn a_file_written_while_the_folder_is_listed_waits_for_its_end() {
        let start = Instant::now();
        let mut watcher = Watcher::default();
        let path = PathBuf::from("/in/talk.m4a");
        // The listing begins, then a program creates the file, so the
        // listing does not have it.
        let written = start + Duration::from_millis(100);
        watcher.written(&path, written);
        watcher.look(Vec::new(), start, written + Duration::from_millis(50));
        // The program pauses; later listings find the file complete in
        // size and time, but it is not closed.
        let listing = || files(&[("talk.m4a", version(100, 7))]);
        let later = written + Duration::from_secs(1);
        watcher.look(listing(), later, later);
        let look = look_at(&mut watcher, listing(), later + QUIET * 3);
        assert!(look.ready.is_empty());
        assert!(!watcher.still_complete(&path, version(100, 7), Some(version(100, 7))));

        watcher.finished(&path);
        let look = look_at(&mut watcher, listing(), later + QUIET * 4);
        assert_eq!(names(&look), ["talk.m4a"]);

        // A file written before the listing began that it does not have is
        // gone.
        let mut watcher = Watcher::default();
        watcher.written(&path, start);
        watcher.look(Vec::new(), start + Duration::from_millis(1), later);
        assert!(watcher.still_complete(&path, version(100, 7), Some(version(100, 7))));
    }

    #[test]
    fn times_before_1970_tell_versions_apart() {
        let folder = std::env::temp_dir().join(format!("tw-watch-1969-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        let path = folder.join("old.wav");
        let file = fs::File::create(&path).unwrap();
        let mut versions = Vec::new();
        for seconds in [2, 1] {
            file.set_modified(UNIX_EPOCH - Duration::from_secs(seconds))
                .unwrap();
            versions.push(Version::read(&path).unwrap());
        }
        assert_eq!(versions[0].modified, -2_000_000_000);
        assert_eq!(versions[1].modified, -1_000_000_000);

        // Transcribed at the older time, the file is taken again at the
        // newer one.
        let start = Instant::now();
        let mut watcher = Watcher::default();
        let at = |version| vec![(path.clone(), Version { size: 1, ..version })];
        watcher.transcribed(
            &path,
            Version {
                size: 1,
                ..versions[0]
            },
        );
        look_at(&mut watcher, at(versions[0]), start);
        assert!(
            look_at(&mut watcher, at(versions[0]), start + QUIET)
                .ready
                .is_empty()
        );
        look_at(&mut watcher, at(versions[1]), start + QUIET);
        assert_eq!(
            look_at(&mut watcher, at(versions[1]), start + QUIET * 2)
                .ready
                .len(),
            1
        );
        fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn names_that_are_not_utf8_keep_their_own_fingerprints() {
        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;
        let raw = Path::new("/in").join(OsStr::from_bytes(b"\xff.wav"));
        let replaced = PathBuf::from("/in/\u{fffd}.wav");
        assert_eq!(raw.to_string_lossy(), replaced.to_string_lossy());
        assert_ne!(
            fingerprint(&raw, version(5, 1)),
            fingerprint(&replaced, version(5, 1))
        );
        assert_eq!(
            fingerprint(&replaced, version(5, 1)),
            "/in/\u{fffd}.wav|5|1"
        );

        // The file transcribed is not taken again, also after a restart; the
        // other one is.
        let start = Instant::now();
        let mut watcher = Watcher::default();
        watcher.transcribed(&raw, version(5, 1));
        let saved: Vec<String> =
            serde_json::from_slice(&serde_json::to_vec(&watcher.processed()).unwrap()).unwrap();
        let mut watcher = Watcher::new(saved);
        let listing = || {
            vec![
                (raw.clone(), version(5, 1)),
                (replaced.clone(), version(5, 1)),
            ]
        };
        look_at(&mut watcher, listing(), start);
        let look = look_at(&mut watcher, listing(), start + QUIET);
        assert_eq!(look.ready, [(replaced.clone(), version(5, 1))]);
    }

    #[test]
    fn empty_files_wait() {
        let start = Instant::now();
        let mut watcher = Watcher::default();
        look_at(&mut watcher, files(&[("new.wav", version(0, 1))]), start);
        let look = look_at(
            &mut watcher,
            files(&[("new.wav", version(0, 1))]),
            start + QUIET,
        );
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
        look_at(&mut watcher, files(&[("a.wav", version(5, 1))]), start);
        let look = look_at(
            &mut watcher,
            files(&[("a.wav", version(5, 1))]),
            start + QUIET,
        );
        assert!(look.ready.is_empty());
        assert_eq!(look.again, None);

        look_at(
            &mut watcher,
            files(&[("a.wav", version(9, 2))]),
            start + QUIET,
        );
        let look = look_at(
            &mut watcher,
            files(&[("a.wav", version(9, 2))]),
            start + QUIET * 2,
        );
        assert_eq!(names(&look), ["a.wav"]);
    }

    #[test]
    fn a_failed_file_is_tried_again_when_watching_starts_again() {
        let start = Instant::now();
        let mut watcher = Watcher::default();
        let listing = || files(&[("a.wav", version(5, 1))]);
        look_at(&mut watcher, listing(), start);
        assert_eq!(
            names(&look_at(&mut watcher, listing(), start + QUIET)),
            ["a.wav"]
        );
        watcher.failed(Path::new("/in/a.wav"), version(5, 1));
        assert!(
            look_at(&mut watcher, listing(), start + QUIET * 2)
                .ready
                .is_empty()
        );

        watcher.restart();
        look_at(&mut watcher, listing(), start + QUIET * 2);
        assert_eq!(
            names(&look_at(&mut watcher, listing(), start + QUIET * 3)),
            ["a.wav"]
        );
    }

    #[test]
    fn only_the_newest_fingerprints_are_kept() {
        let mut watcher = Watcher::default();
        for number in 0..=MOST_PROCESSED {
            watcher.transcribed(Path::new(&format!("/in/{number}.wav")), version(1, 1));
        }
        // The files went, as their sources were deleted.
        look_at(&mut watcher, Vec::new(), Instant::now());
        let saved = watcher.processed();
        assert_eq!(saved.len(), MOST_PROCESSED);
        assert_eq!(saved[0], "/in/1.wav|1|1");
        // Remembering one twice keeps it once.
        watcher.transcribed(Path::new("/in/5.wav"), version(1, 1));
        assert_eq!(watcher.processed().len(), MOST_PROCESSED);
    }

    #[test]
    fn transcribed_files_still_in_the_folder_are_not_forgotten() {
        let start = Instant::now();
        let mut watcher = Watcher::default();
        let listing: Vec<(PathBuf, Version)> = (0..=MOST_PROCESSED + 1)
            .map(|number| (PathBuf::from(format!("/in/{number}.wav")), version(1, 1)))
            .collect();
        for (path, version) in &listing {
            watcher.transcribed(path, *version);
        }
        // They all stay, as sources are not deleted: none is taken again.
        for at in [start, start + QUIET, start + QUIET * 2] {
            assert_eq!(look_at(&mut watcher, listing.clone(), at), Look::default());
        }
        assert_eq!(watcher.processed().len(), MOST_PROCESSED + 2);

        // The oldest one changed: its old fingerprint goes, and it is
        // transcribed again.
        let mut changed = listing.clone();
        changed[0].1 = version(2, 2);
        look_at(&mut watcher, changed.clone(), start + QUIET * 3);
        let saved = watcher.processed();
        assert_eq!(saved.len(), MOST_PROCESSED + 1);
        assert_eq!(saved[0], "/in/1.wav|1|1");
        let look = look_at(&mut watcher, changed.clone(), start + QUIET * 4);
        assert_eq!(names(&look), ["0.wav"]);
        watcher.transcribed(&changed[0].0, changed[0].1);

        // Once others are gone, only the newest are kept.
        look_at(&mut watcher, changed[3..].to_vec(), start + QUIET * 5);
        let saved = watcher.processed();
        assert_eq!(saved.len(), MOST_PROCESSED);
        assert_eq!(saved[0], "/in/3.wav|1|1");
        assert_eq!(saved.last().unwrap(), "/in/0.wav|2|2");
    }

    #[test]
    fn a_waiting_file_written_again_leaves_the_queue_until_it_is_complete() {
        let start = Instant::now();
        let mut watcher = Watcher::default();
        let mut queue = Queue::default();
        let a = PathBuf::from("/in/a.wav");
        let b = PathBuf::from("/in/b.wav");
        let listing = |b_version| files(&[("a.wav", version(5, 1)), ("b.wav", b_version)]);
        look_at(&mut watcher, listing(version(5, 1)), start);
        let look = look_at(&mut watcher, listing(version(5, 1)), start + QUIET);
        queue.update(look.ready, None);
        // a is transcribed now; b waits.
        assert_eq!(queue.pop(), Some((a.clone(), version(5, 1))));

        // A program writes b again: the monitor sees it, and its version
        // changes.
        let later = start + QUIET + Duration::from_secs(1);
        watcher.written(&b, later);
        assert!(!watcher.still_complete(&b, version(5, 1), Some(version(5, 1))));
        watcher.finished(&b);
        assert!(!watcher.still_complete(&b, version(5, 1), Some(version(8, 3))));
        assert!(!watcher.still_complete(&b, version(5, 1), None));
        assert!(watcher.still_complete(&b, version(5, 1), Some(version(5, 1))));

        // The next look finds it not complete: it leaves the queue.
        let look = look_at(&mut watcher, listing(version(8, 3)), later);
        queue.update(look.ready, Some(&a));
        assert!(queue.is_empty());
        // Complete again after its quiet time, at the new version.
        let look = look_at(&mut watcher, listing(version(8, 3)), later + QUIET);
        queue.update(look.ready, Some(&a));
        assert_eq!(queue.pop(), Some((b, version(8, 3))));
        assert!(queue.is_empty());
    }

    #[test]
    fn the_queue_keeps_its_order_and_takes_each_file_once() {
        let at = |name: &str, size| (PathBuf::from(format!("/in/{name}")), version(size, 1));
        let mut queue = Queue::default();
        queue.update(vec![at("b.wav", 1), at("c.wav", 1)], None);
        // Later looks find them again, with a new file before them by name,
        // and the file transcribed now.
        queue.update(vec![at("a.wav", 1), at("b.wav", 1), at("c.wav", 1)], None);
        queue.update(
            vec![
                at("a.wav", 1),
                at("b.wav", 1),
                at("c.wav", 1),
                at("d.wav", 1),
            ],
            Some(Path::new("/in/d.wav")),
        );
        let (first, version) = queue.pop().unwrap();
        assert_eq!(first, PathBuf::from("/in/b.wav"));
        // Refused for now, it waits first again.
        queue.push_front(first, version);
        let mut order = Vec::new();
        while let Some((path, _)) = queue.pop() {
            order.push(path.file_name().unwrap().to_string_lossy().into_owned());
        }
        assert_eq!(order, ["b.wav", "c.wav", "a.wav"]);
    }

    #[test]
    fn saves_run_one_at_a_time_and_the_last_one_saves_what_is_new() {
        let mut saves = Saves::default();
        assert!(saves.start());
        // Two more are asked for while it runs: it saves once more.
        assert!(!saves.start());
        assert!(!saves.start());
        assert!(saves.next());
        assert!(!saves.next());
        // Done: the next one starts at once.
        assert!(saves.start());
        assert!(!saves.next());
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
    fn a_folder_whose_files_cannot_be_looked_at_fails_the_listing() {
        use std::os::unix::fs::PermissionsExt;
        let folder = std::env::temp_dir().join(format!("tw-watch-closed-{}", std::process::id()));
        let _ = fs::remove_dir_all(&folder);
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("talk.wav"), b"x").unwrap();
        // A link to nothing is left out.
        std::os::unix::fs::symlink(folder.join("gone.wav"), folder.join("link.wav")).unwrap();
        let listed = list(&folder).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].0, folder.join("talk.wav"));

        // Its names can be read, but not the files behind them.
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o600)).unwrap();
        let closed = fs::metadata(folder.join("talk.wav")).is_err();
        let listed = list(&folder);
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o700)).unwrap();
        // Root looks at them anyway.
        if closed {
            assert_eq!(listed.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        }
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
