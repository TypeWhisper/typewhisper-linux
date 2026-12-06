//! The Recorder's folder and its recordings: the names of new recordings,
//! as on macOS, the list of what the folder holds, and renaming.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use tw_platform::i18n::tr;
use tw_platform::recorder::wav;

/// The folder in Documents, as on macOS.
pub const FOLDER_NAME: &str = "TypeWhisper Recordings";
/// The files the list shows: the Recorder's, and the macOS app's M4A files
/// in a folder both use.
const EXTENSIONS: &[&str] = &["wav", "m4a"];
/// The longest file name most Linux file systems take, in bytes.
const MAX_NAME_BYTES: usize = 255;

/// A recording in the folder.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub path: PathBuf,
    /// The file name without its extension.
    pub name: String,
    pub modified: SystemTime,
    pub bytes: u64,
    /// The length, for WAV files whose header could be read.
    pub seconds: Option<f64>,
}

/// The recordings in `folder`, newest first. A missing folder has none.
pub fn list(folder: &Path) -> std::io::Result<Vec<Entry>> {
    let reading = match std::fs::read_dir(folder) {
        Ok(reading) => reading,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut entries: Vec<Entry> = reading
        .filter_map(Result::ok)
        .filter_map(|file| {
            let path = file.path();
            let name = file.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') || !is_recording(&path) {
                return None;
            }
            let metadata = file.metadata().ok().filter(|m| m.is_file())?;
            let wav = path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("wav"));
            Some(Entry {
                name: stem(&path),
                modified: metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH),
                bytes: metadata.len(),
                seconds: wav
                    .then(|| wav::read_info(&path).ok())
                    .flatten()
                    .map(|info| info.seconds()),
                path,
            })
        })
        .collect();
    entries.sort_by(|a, b| b.modified.cmp(&a.modified).then(a.name.cmp(&b.name)));
    Ok(entries)
}

fn is_recording(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| EXTENSIONS.iter().any(|x| x.eq_ignore_ascii_case(e)))
}

fn stem(path: &Path) -> String {
    path.file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// The file for a new recording in `folder`, named as on macOS:
/// `20261206 - Recording.wav`, then `20261206 - Recording 2.wav` and so on.
/// `date` is today's date as `yyyyMMdd`. A name counts as taken while any
/// file starts with it, as the macOS app keeps a recording's transcript and
/// other files under its name.
pub fn new_recording_path(folder: &Path, date: &str) -> PathBuf {
    let names: Vec<String> = std::fs::read_dir(folder)
        .map(|reading| {
            reading
                .filter_map(Result::ok)
                .map(|f| f.file_name().to_string_lossy().to_lowercase())
                .collect()
        })
        .unwrap_or_default();
    let base = format!("{date} - Recording");
    (1..)
        .map(|n| match n {
            1 => base.clone(),
            n => format!("{base} {n}"),
        })
        .find(|candidate| {
            let candidate = candidate.to_lowercase();
            !names
                .iter()
                .any(|name| *name == candidate || name.starts_with(&format!("{candidate}.")))
        })
        .map(|name| folder.join(format!("{name}.wav")))
        .unwrap_or_else(|| folder.join(format!("{base}.wav")))
}

/// Why a recording cannot take a name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NameProblem {
    Empty,
    Slash,
    Dot,
    TooLong,
    Taken,
}

impl NameProblem {
    pub fn text(&self) -> String {
        match self {
            NameProblem::Empty => tr("Enter a name."),
            NameProblem::Slash => tr("A name cannot contain “/”."),
            NameProblem::Dot => tr("A name cannot start with a dot."),
            NameProblem::TooLong => tr("This name is too long."),
            NameProblem::Taken => tr("A recording with this name already exists."),
        }
    }
}

/// Where the recording at `path` goes when it is renamed to `name`, which
/// keeps its extension. `None` when the name stays the same.
pub fn renamed_path(path: &Path, name: &str) -> Result<Option<PathBuf>, NameProblem> {
    let name = name.trim();
    if name.is_empty() {
        return Err(NameProblem::Empty);
    }
    if name.contains('/') || name.contains('\0') {
        return Err(NameProblem::Slash);
    }
    if name.starts_with('.') {
        return Err(NameProblem::Dot);
    }
    let extension = path
        .extension()
        .map(|e| e.to_string_lossy().into_owned())
        .unwrap_or_else(|| "wav".to_owned());
    let file_name = format!("{name}.{extension}");
    if file_name.len() > MAX_NAME_BYTES {
        return Err(NameProblem::TooLong);
    }
    let target = path.with_file_name(&file_name);
    if target == path {
        return Ok(None);
    }
    // Another file of that name, unless only the case changes, which a file
    // system that ignores case takes for the same file.
    if target.exists() && !same_but_case(path, &target) {
        return Err(NameProblem::Taken);
    }
    Ok(Some(target))
}

fn same_but_case(path: &Path, other: &Path) -> bool {
    path.to_string_lossy().to_lowercase() == other.to_string_lossy().to_lowercase()
}

/// Renames the recording at `path` to `name`, never over another file.
pub fn rename(path: &Path, name: &str) -> Result<PathBuf, String> {
    let target = match renamed_path(path, name) {
        Ok(Some(target)) => target,
        Ok(None) => return Ok(path.to_owned()),
        Err(problem) => return Err(problem.text()),
    };
    if same_but_case(path, &target) {
        return std::fs::rename(path, &target)
            .map(|()| target)
            .map_err(|e| e.to_string());
    }
    // A hard link fails when the name was taken meanwhile; a rename would
    // replace that file.
    match std::fs::hard_link(path, &target) {
        Ok(()) => {
            std::fs::remove_file(path).map_err(|e| e.to_string())?;
            Ok(target)
        }
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            Err(NameProblem::Taken.text())
        }
        // File systems without hard links, such as some network shares.
        Err(_) if !target.exists() => std::fs::rename(path, &target)
            .map(|()| target)
            .map_err(|e| e.to_string()),
        Err(error) => Err(error.to_string()),
    }
}

/// A length as `1:05` or `1:02:05`.
pub fn clock(seconds: f64) -> String {
    let total = seconds.max(0.0).floor() as u64;
    let (hours, minutes, seconds) = (total / 3600, total / 60 % 60, total % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tw-recorder-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn new_recordings_are_named_as_on_macos() {
        let dir = folder("names");
        let first = new_recording_path(&dir, "20261206");
        assert_eq!(first, dir.join("20261206 - Recording.wav"));
        std::fs::write(&first, b"").unwrap();
        assert_eq!(
            new_recording_path(&dir, "20261206"),
            dir.join("20261206 - Recording 2.wav")
        );
        // A transcript left under a name takes it too, as on macOS.
        std::fs::write(dir.join("20261206 - recording 2.txt"), b"").unwrap();
        assert_eq!(
            new_recording_path(&dir, "20261206"),
            dir.join("20261206 - Recording 3.wav")
        );
        // A missing folder has every name free.
        assert_eq!(
            new_recording_path(&dir.join("missing"), "20261207"),
            dir.join("missing").join("20261207 - Recording.wav")
        );
    }

    #[test]
    fn the_list_has_the_recordings_newest_first() {
        let dir = folder("list");
        let old = dir.join("a.wav");
        let mut writer = wav::WavWriter::create(&old, 48_000, 2).unwrap();
        writer.write(&vec![0; 96_000 * 3]).unwrap();
        writer.finish().unwrap();
        let earlier = SystemTime::now() - std::time::Duration::from_secs(60);
        std::fs::File::options()
            .write(true)
            .open(&old)
            .unwrap()
            .set_modified(earlier)
            .unwrap();
        std::fs::write(dir.join("b.m4a"), b"not checked").unwrap();
        std::fs::write(dir.join("notes.txt"), b"left out").unwrap();
        std::fs::write(dir.join(".hidden.wav"), b"left out").unwrap();
        std::fs::create_dir(dir.join("folder.wav")).unwrap();
        let entries = list(&dir).unwrap();
        let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["b", "a"]);
        assert_eq!(entries[0].seconds, None);
        assert_eq!(entries[1].seconds, Some(3.0));
        assert_eq!(entries[1].bytes, 44 + 96_000 * 3 * 2);
        assert!(list(&dir.join("missing")).unwrap().is_empty());
    }

    #[test]
    fn a_rename_keeps_the_extension_and_never_replaces_a_file() {
        let dir = folder("rename");
        let path = dir.join("20261206 - Recording.wav");
        std::fs::write(&path, b"take").unwrap();
        std::fs::write(dir.join("Taken.wav"), b"other").unwrap();
        assert_eq!(renamed_path(&path, "  "), Err(NameProblem::Empty));
        assert_eq!(renamed_path(&path, "a/b"), Err(NameProblem::Slash));
        assert_eq!(renamed_path(&path, ".hidden"), Err(NameProblem::Dot));
        assert_eq!(
            renamed_path(&path, &"x".repeat(252)),
            Err(NameProblem::TooLong)
        );
        assert_eq!(renamed_path(&path, "Taken"), Err(NameProblem::Taken));
        assert_eq!(renamed_path(&path, "20261206 - Recording"), Ok(None));
        let renamed = rename(&path, " Team call ").unwrap();
        assert_eq!(renamed, dir.join("Team call.wav"));
        assert_eq!(std::fs::read(&renamed).unwrap(), b"take");
        assert!(!path.exists());
        assert_eq!(std::fs::read(dir.join("Taken.wav")).unwrap(), b"other");
        // Only the case changes.
        let recased = rename(&renamed, "team call").unwrap();
        assert_eq!(recased, dir.join("team call.wav"));
        assert!(recased.exists());
    }

    #[test]
    fn lengths_read_as_a_clock() {
        assert_eq!(clock(0.4), "0:00");
        assert_eq!(clock(65.9), "1:05");
        assert_eq!(clock(3725.0), "1:02:05");
    }
}
