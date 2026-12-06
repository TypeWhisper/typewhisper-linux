//! The Recorder's folder and its recordings: the names of new recordings,
//! as on macOS, the list of what the folder holds, and renaming.

use std::ffi::CString;
use std::io::{self, Read};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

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
    /// The file, whatever its name: the recording that is written shows as
    /// such also after a file manager renamed it.
    pub file: Option<wav::FileId>,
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
                file: Some(wav::FileId::from_metadata(&metadata)),
                path,
            })
        })
        .collect();
    entries.sort_by(|a, b| b.modified.cmp(&a.modified).then(a.name.cmp(&b.name)));
    Ok(entries)
}

/// Where the recording at `path` that is written or saved is listed: at the
/// entry of the same file, as a file manager may have renamed it since, or
/// at `path`.
pub fn listed_at<'a>(entries: &'a [Entry], path: &'a Path, file: Option<wav::FileId>) -> &'a Path {
    file.and_then(|file| entries.iter().find(|e| e.file == Some(file)))
        .map_or(path, |entry| entry.path.as_path())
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
/// other files under its name, and while a file of `taken` in the folder
/// has it, as File Transcription's files have theirs after they are gone.
pub fn new_recording_path(folder: &Path, date: &str, taken: &[PathBuf]) -> PathBuf {
    let listed = std::fs::read_dir(folder)
        .map(|reading| {
            reading
                .filter_map(Result::ok)
                .map(|f| f.file_name())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let held = taken
        .iter()
        .filter(|path| path.parent() == Some(folder))
        .filter_map(|path| path.file_name().map(ToOwned::to_owned));
    let names: Vec<String> = listed
        .into_iter()
        .chain(held)
        .map(|name| name.to_string_lossy().to_lowercase())
        .collect();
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
/// keeps its extension. `None` when the name stays the same. The names in
/// `held` are taken even when no file has them, as File Transcription keeps
/// a file and its transcript under its name after the file went away.
pub fn renamed_path(
    path: &Path,
    name: &str,
    held: &[PathBuf],
) -> Result<Option<PathBuf>, NameProblem> {
    let target = proposed_path(path, name, held)?;
    if let Some(target) = &target
        && name_taken(path, target)
    {
        return Err(NameProblem::Taken);
    }
    Ok(target)
}

/// [`renamed_path`] without looking whether another file has the name,
/// see [`name_taken`].
pub fn proposed_path(
    path: &Path,
    name: &str,
    held: &[PathBuf],
) -> Result<Option<PathBuf>, NameProblem> {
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
    if held_elsewhere(held, path, &target) {
        return Err(NameProblem::Taken);
    }
    Ok(Some(target))
}

/// Whether another file has the name `target`, rather than the recording at
/// `path`: a file system that ignores case finds the recording itself there
/// when only the case changes. Asks the folder, which may not answer.
pub fn name_taken(path: &Path, target: &Path) -> bool {
    std::fs::symlink_metadata(target).is_ok() && !same_file(path, target)
}

/// Whether File Transcription holds the name `target` for another file than
/// the recording at `path`. Names that differ only in case count as one, as
/// on a file system that ignores case, and as for new recordings.
fn held_elsewhere(held: &[PathBuf], path: &Path, target: &Path) -> bool {
    let name = |of: &Path| of.file_name().map(|n| n.to_string_lossy().to_lowercase());
    held.iter().any(|other| {
        other != path && other.parent() == target.parent() && name(other) == name(target)
    })
}

/// Whether both names are one file: the device and inode of each, without
/// following a link.
fn same_file(path: &Path, other: &Path) -> bool {
    match (
        std::fs::symlink_metadata(path),
        std::fs::symlink_metadata(other),
    ) {
        (Ok(a), Ok(b)) => (a.dev(), a.ino()) == (b.dev(), b.ino()),
        _ => false,
    }
}

/// A rename that failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenameFailed {
    pub error: String,
    /// Where the recording went when it could neither take the new name nor
    /// get its own back.
    pub moved_to: Option<PathBuf>,
}

impl RenameFailed {
    fn new(error: String) -> Self {
        Self {
            error,
            moved_to: None,
        }
    }
}

/// Renames the recording at `path` to `name`, never over another file nor
/// to a name in `held`, see [`renamed_path`].
pub fn rename(path: &Path, name: &str, held: &[PathBuf]) -> Result<PathBuf, RenameFailed> {
    let target = match renamed_path(path, name, held) {
        Ok(Some(target)) => target,
        Ok(None) => return Ok(path.to_owned()),
        Err(problem) => return Err(RenameFailed::new(problem.text())),
    };
    if !same_file(path, &target) {
        return move_new(path, &target)
            .map(|()| target)
            .map_err(|error| RenameFailed::new(text(&error)));
    }
    recase(path, &target, held, || {})
}

/// What a failed move says.
fn text(error: &io::Error) -> String {
    match error.kind() {
        io::ErrorKind::AlreadyExists => NameProblem::Taken.text(),
        _ => error.to_string(),
    }
}

/// Renames the recording at `path` to `target`, which differs only in case,
/// on a file system that ignores it. A rename to a name that it takes for
/// the file itself leaves the file as it is, so the recording goes through
/// a name of its own first. Should another file take both names meanwhile,
/// the recording goes to a free name next to them, see [`keep_visible`].
/// `meanwhile` runs between the moves, for the tests.
fn recase(
    path: &Path,
    target: &Path,
    held: &[PathBuf],
    meanwhile: impl FnOnce(),
) -> Result<PathBuf, RenameFailed> {
    let step = path.with_file_name(format!(
        ".{}.renaming",
        path.file_name().unwrap_or_default().to_string_lossy()
    ));
    move_new(path, &step).map_err(|error| RenameFailed::new(text(&error)))?;
    meanwhile();
    let Err(error) = move_new(&step, target) else {
        return Ok(target.to_owned());
    };
    let mut failed = RenameFailed::new(text(&error));
    if move_new(&step, path).is_err() {
        failed.moved_to = Some(keep_visible(&step, path, held).unwrap_or(step));
    }
    Err(failed)
}

/// Moves the recording at `from`, whose name `path` was taken, to the first
/// free name of `path` with a number, as `Call 2.wav`, so that the list
/// shows it. Only a taken name makes it try the next number; `None` once a
/// move failed otherwise, as on a disk that takes no more.
fn keep_visible(from: &Path, path: &Path, held: &[PathBuf]) -> Option<PathBuf> {
    let stem = stem(path);
    let extension = path
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    for n in 2u64.. {
        let candidate = path.with_file_name(format!("{stem} {n}{extension}"));
        if held_elsewhere(held, path, &candidate) {
            continue;
        }
        match move_new(from, &candidate) {
            Ok(()) => return Some(candidate),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(_) => return None,
        }
    }
    None
}

/// Moves the file at `from` to `to`, unless something is there: at once
/// where the file system can, otherwise by taking the name with an empty
/// file first, which the move then replaces. `AlreadyExists` when the name
/// is taken.
fn move_new(from: &Path, to: &Path) -> io::Result<()> {
    match rename_no_replace(from, to) {
        Err(error) if unsupported(&error) => move_by_taking_the_name(from, to),
        done => done,
    }
}

fn rename_no_replace(from: &Path, to: &Path) -> io::Result<()> {
    let from = CString::new(from.as_os_str().as_bytes())?;
    let to = CString::new(to.as_os_str().as_bytes())?;
    // SAFETY: both names are C strings that live through the call.
    let result = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if result == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// A rename that cannot leave out another file here: a kernel without
/// it, or a file system without it, such as a network share.
fn unsupported(error: &io::Error) -> bool {
    matches!(
        error.raw_os_error(),
        Some(libc::EINVAL | libc::ENOSYS | libc::EOPNOTSUPP | libc::EPERM)
    )
}

/// Takes the name `to` with an empty file, which nobody else can then
/// take, and moves `from` over it.
fn move_by_taking_the_name(from: &Path, to: &Path) -> io::Result<()> {
    std::fs::File::options()
        .write(true)
        .create_new(true)
        .open(to)?;
    std::fs::rename(from, to).inspect_err(|_| {
        let _ = std::fs::remove_file(to);
    })
}

/// Marks the recording of the session `id`, whose file at `recording` is
/// about to be created, as unfinished until [`unmark`]: a file in `marks`
/// named by the session that holds the recording's path. A mark that an
/// earlier run left belongs to a recording that run could not close, as
/// when it quit while a network folder that stopped answering was still
/// creating the file, which the folder may finish once it answers.
pub fn mark_unfinished(marks: &Path, id: &str, recording: &Path) -> io::Result<()> {
    std::fs::create_dir_all(marks)?;
    // Written whole or not at all, so that a mark never names another file.
    let new = marks.join(format!(".{id}.new"));
    std::fs::write(&new, recording.as_os_str().as_bytes())?;
    std::fs::rename(&new, marks.join(id))
}

/// How long the mark of an unfinished recording whose file cannot be found
/// or looked at stays: a network folder may come back within that time.
pub const KEEP_MARK: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// Whether the mark of the session `id` was made more than [`KEEP_MARK`]
/// before `now`.
pub fn mark_expired(marks: &Path, id: &str, now: SystemTime) -> bool {
    std::fs::symlink_metadata(marks.join(id))
        .and_then(|metadata| metadata.modified())
        .ok()
        .and_then(|made| now.duration_since(made).ok())
        .is_some_and(|age| age > KEEP_MARK)
}

/// The recording of the session `id` has its file closed, or got none.
pub fn unmark(marks: &Path, id: &str) {
    let _ = std::fs::remove_file(marks.join(id));
}

/// The sessions marked in `marks` and the paths of their recordings.
pub fn unfinished(marks: &Path) -> Vec<(String, PathBuf)> {
    let Ok(reading) = std::fs::read_dir(marks) else {
        return Vec::new();
    };
    reading
        .filter_map(Result::ok)
        .filter_map(|mark| {
            let id = mark.file_name().into_string().ok()?;
            if id.starts_with('.') {
                return None;
            }
            let path = std::fs::read(mark.path()).ok()?;
            let path = PathBuf::from(std::ffi::OsString::from_vec(path));
            Some((id, path)).filter(|(_, path)| path.is_absolute())
        })
        .collect()
}

/// Removes the file of an unfinished recording at `path` when it holds no
/// samples: nothing or no more than the start of a header, as a recording's
/// file has between its creation and its first samples. One with samples
/// stays, as what it has can be played. Says whether the file was removed.
/// Fails when the file is not there: a network folder that is not mounted
/// yet, or whose mount point is left as an empty folder, may still bring
/// it, so its mark should stay.
pub fn remove_if_empty(path: &Path) -> io::Result<bool> {
    let metadata = std::fs::symlink_metadata(path)?;
    if !metadata.is_file() || metadata.len() > wav::HEADER_BYTES {
        return Ok(false);
    }
    let mut start = Vec::new();
    std::fs::File::open(path)?.take(4).read_to_end(&mut start)?;
    if !b"RIFF".starts_with(&start) {
        return Ok(false);
    }
    match std::fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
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
        let first = new_recording_path(&dir, "20261206", &[]);
        assert_eq!(first, dir.join("20261206 - Recording.wav"));
        std::fs::write(&first, b"").unwrap();
        assert_eq!(
            new_recording_path(&dir, "20261206", &[]),
            dir.join("20261206 - Recording 2.wav")
        );
        // A transcript left under a name takes it too, as on macOS.
        std::fs::write(dir.join("20261206 - recording 2.txt"), b"").unwrap();
        assert_eq!(
            new_recording_path(&dir, "20261206", &[]),
            dir.join("20261206 - Recording 3.wav")
        );
        // So does a file that File Transcription has, also when it is gone;
        // one in another folder does not.
        let queued = [
            dir.join("20261206 - Recording 3.wav"),
            dir.join("elsewhere").join("20261206 - Recording 4.wav"),
        ];
        assert_eq!(
            new_recording_path(&dir, "20261206", &queued),
            dir.join("20261206 - Recording 4.wav")
        );
        // A missing folder has every name free.
        assert_eq!(
            new_recording_path(&dir.join("missing"), "20261207", &[]),
            dir.join("missing").join("20261207 - Recording.wav")
        );
    }

    #[test]
    fn the_list_has_the_recordings_newest_first() {
        let dir = folder("list");
        let old = dir.join("a.wav");
        let mut writer = wav::WavWriter::create(&old, 48_000, 2).unwrap();
        writer.write(&vec![0; 96_000 * 3]).unwrap();
        writer.finish().1.unwrap();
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
    fn the_recording_that_is_written_is_found_under_its_new_name() {
        let dir = folder("listed");
        let path = dir.join("20261206 - Recording.wav");
        std::fs::write(&path, b"take").unwrap();
        std::fs::write(dir.join("Other.wav"), b"other").unwrap();
        let file = wav::FileId::at(&path);
        // A file manager renames it while it is written.
        let renamed = dir.join("Call.wav");
        std::fs::rename(&path, &renamed).unwrap();
        let entries = list(&dir).unwrap();
        assert_eq!(listed_at(&entries, &path, file), renamed.as_path());
        // Without its identity, only the name it was given is known.
        assert_eq!(listed_at(&entries, &path, None), path.as_path());
    }

    #[test]
    fn a_rename_keeps_the_extension_and_never_replaces_a_file() {
        let dir = folder("rename");
        let path = dir.join("20261206 - Recording.wav");
        std::fs::write(&path, b"take").unwrap();
        std::fs::write(dir.join("Taken.wav"), b"other").unwrap();
        assert_eq!(renamed_path(&path, "  ", &[]), Err(NameProblem::Empty));
        assert_eq!(renamed_path(&path, "a/b", &[]), Err(NameProblem::Slash));
        assert_eq!(renamed_path(&path, ".hidden", &[]), Err(NameProblem::Dot));
        assert_eq!(
            renamed_path(&path, &"x".repeat(252), &[]),
            Err(NameProblem::TooLong)
        );
        assert_eq!(renamed_path(&path, "Taken", &[]), Err(NameProblem::Taken));
        assert_eq!(renamed_path(&path, "20261206 - Recording", &[]), Ok(None));
        let renamed = rename(&path, " Team call ", &[]).unwrap();
        assert_eq!(renamed, dir.join("Team call.wav"));
        assert_eq!(std::fs::read(&renamed).unwrap(), b"take");
        assert!(!path.exists());
        assert_eq!(std::fs::read(dir.join("Taken.wav")).unwrap(), b"other");
        // Only the case changes.
        let recased = rename(&renamed, "team call", &[]).unwrap();
        assert_eq!(recased, dir.join("team call.wav"));
        assert!(recased.exists());
    }

    #[test]
    fn a_name_that_differs_in_case_from_another_recording_is_taken() {
        // Two recordings, as a file system that heeds case keeps them.
        let dir = folder("case");
        let call = dir.join("Call.wav");
        std::fs::write(&call, b"one").unwrap();
        std::fs::write(dir.join("call.wav"), b"two").unwrap();
        assert_eq!(renamed_path(&call, "call", &[]), Err(NameProblem::Taken));
        assert_eq!(
            rename(&call, "call", &[]),
            Err(RenameFailed::new(NameProblem::Taken.text()))
        );
        assert_eq!(std::fs::read(&call).unwrap(), b"one");
        assert_eq!(std::fs::read(dir.join("call.wav")).unwrap(), b"two");
        // A link of that name is another file too.
        std::os::unix::fs::symlink("missing.wav", dir.join("Link.wav")).unwrap();
        assert_eq!(renamed_path(&call, "Link", &[]), Err(NameProblem::Taken));
    }

    #[test]
    fn a_name_that_file_transcription_holds_is_taken() {
        // File Transcription still lists a recording that went to the Trash.
        let dir = folder("held");
        let path = dir.join("b.wav");
        std::fs::write(&path, b"b").unwrap();
        let held = [dir.join("a.wav"), path.clone()];
        assert_eq!(renamed_path(&path, "a", &held), Err(NameProblem::Taken));
        assert_eq!(
            rename(&path, "a", &held),
            Err(RenameFailed::new(NameProblem::Taken.text()))
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"b");
        // Its own name stays free.
        assert_eq!(renamed_path(&path, "b", &held), Ok(None));
        assert_eq!(renamed_path(&path, "c", &held), Ok(Some(dir.join("c.wav"))));
        // A name it holds in another case is taken too: a file system that
        // ignores case would find the held file's name there.
        let held = [dir.join("A.wav"), path.clone()];
        assert_eq!(renamed_path(&path, "a", &held), Err(NameProblem::Taken));
        assert_eq!(proposed_path(&path, "a", &held), Err(NameProblem::Taken));
        // Only the case of the recording's own name changes: that stays
        // free, also while File Transcription holds the recording.
        assert_eq!(renamed_path(&path, "B", &held), Ok(Some(dir.join("B.wav"))));
        // Another file of the name is only found by looking.
        std::fs::write(dir.join("d.wav"), b"d").unwrap();
        assert_eq!(
            proposed_path(&path, "d", &held),
            Ok(Some(dir.join("d.wav")))
        );
        assert!(name_taken(&path, &dir.join("d.wav")));
        assert_eq!(renamed_path(&path, "d", &held), Err(NameProblem::Taken));
    }

    #[test]
    fn a_recording_finds_a_free_name_however_many_are_taken() {
        let dir = folder("many");
        let path = dir.join("call.wav");
        let step = dir.join(".call.wav.renaming");
        std::fs::write(&step, b"take").unwrap();
        for n in 2..=1000 {
            std::fs::write(dir.join(format!("call {n}.wav")), b"").unwrap();
        }
        // File Transcription holds the next name, in another case.
        let held = [dir.join("CALL 1001.WAV")];
        let kept = dir.join("call 1002.wav");
        assert_eq!(keep_visible(&step, &path, &held), Some(kept.clone()));
        assert_eq!(std::fs::read(&kept).unwrap(), b"take");
        assert!(!step.exists());
        // A move that fails for another reason ends the search.
        assert_eq!(keep_visible(&dir.join("missing"), &path, &[]), None);
    }

    #[test]
    fn a_name_that_finds_the_recording_itself_is_not_taken() {
        // A second name of the same file stands in for a file system that
        // ignores case. A rename through it loses nothing, whatever the
        // file system makes of it.
        let dir = folder("same");
        let path = dir.join("take.wav");
        std::fs::write(&path, b"take").unwrap();
        std::fs::hard_link(&path, dir.join("Take.wav")).unwrap();
        assert_eq!(
            renamed_path(&path, "Take", &[]),
            Ok(Some(dir.join("Take.wav")))
        );
        let _ = rename(&path, "Take", &[]);
        assert_eq!(std::fs::read(dir.join("Take.wav")).unwrap(), b"take");
        assert!(!dir.join(".take.wav.renaming").exists());
    }

    #[test]
    fn a_recording_whose_names_were_both_taken_stays_visible() {
        // Only the case changes; between the moves another file takes the
        // new name and the old one. A second name of the same file stands
        // in for a file system that ignores case, as above.
        let dir = folder("both");
        let path = dir.join("call.wav");
        std::fs::write(&path, b"take").unwrap();
        let target = dir.join("Call.wav");
        std::fs::hard_link(&path, &target).unwrap();
        let held = [dir.join("call 2.wav")];
        let failed = recase(&path, &target, &held, || {
            std::fs::write(&path, b"other").unwrap();
        })
        .unwrap_err();
        assert_eq!(failed.error, NameProblem::Taken.text());
        // Not over the other file, nor to a name File Transcription holds.
        let kept = dir.join("call 3.wav");
        assert_eq!(failed.moved_to, Some(kept.clone()));
        assert_eq!(std::fs::read(&kept).unwrap(), b"take");
        assert_eq!(std::fs::read(&path).unwrap(), b"other");
        assert!(!dir.join(".call.wav.renaming").exists());
        assert_eq!(
            list(&dir)
                .unwrap()
                .iter()
                .filter(|e| e.name == "call 3")
                .count(),
            1
        );
        // When only the new name is taken, the recording gets its own back.
        let dir = folder("back");
        let path = dir.join("call.wav");
        std::fs::write(&path, b"take").unwrap();
        let target = dir.join("Call.wav");
        std::fs::hard_link(&path, &target).unwrap();
        let failed = recase(&path, &target, &[], || {}).unwrap_err();
        assert_eq!(failed.moved_to, None);
        assert_eq!(std::fs::read(&path).unwrap(), b"take");
    }

    #[test]
    fn a_move_never_replaces_a_file() {
        let dir = folder("move");
        let (from, to) = (dir.join("a.wav"), dir.join("b.wav"));
        std::fs::write(&from, b"a").unwrap();
        std::fs::write(&to, b"b").unwrap();
        for mover in [move_new, move_by_taking_the_name] {
            let error = mover(&from, &to).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
            assert_eq!(std::fs::read(&from).unwrap(), b"a");
            assert_eq!(std::fs::read(&to).unwrap(), b"b");
        }
        let free = dir.join("c.wav");
        move_by_taking_the_name(&from, &free).unwrap();
        assert_eq!(std::fs::read(&free).unwrap(), b"a");
        move_new(&free, &from).unwrap();
        assert_eq!(std::fs::read(&from).unwrap(), b"a");
        assert!(!free.exists());
    }

    #[test]
    fn unfinished_recordings_without_samples_go() {
        let dir = folder("unfinished");
        let marks = dir.join("marks");
        let empty = dir.join("20261206 - Recording.wav");
        let started = dir.join("20261206 - Recording 2.wav");
        let header = dir.join("20261206 - Recording 3.wav");
        let samples = dir.join("20261206 - Recording 4.wav");
        let other = dir.join("notes.wav");
        let gone = dir.join("gone.wav");
        // Not valid UTF-8, as a folder name can be.
        let odd = dir.join(std::ffi::OsStr::from_bytes(b"caf\xe9.wav"));
        let mut riff = b"RIFF".to_vec();
        riff.resize(wav::HEADER_BYTES as usize, 0);
        std::fs::write(&empty, b"").unwrap();
        std::fs::write(&started, b"RI").unwrap();
        std::fs::write(&header, &riff).unwrap();
        riff.extend_from_slice(&[1, 0, 1, 0]);
        std::fs::write(&samples, &riff).unwrap();
        std::fs::write(&other, b"abc").unwrap();
        std::fs::write(&odd, b"").unwrap();
        let all = [&empty, &started, &header, &samples, &other, &gone, &odd];
        for (n, path) in all.iter().enumerate() {
            mark_unfinished(&marks, &format!("id{n}"), path).unwrap();
        }
        let mut left = unfinished(&marks);
        left.sort();
        let expected: Vec<(String, PathBuf)> = all
            .iter()
            .enumerate()
            .map(|(n, path)| (format!("id{n}"), (*path).clone()))
            .collect();
        assert_eq!(left, expected);
        let removed: Vec<Option<bool>> = left
            .iter()
            .map(|(_, path)| remove_if_empty(path).ok())
            .collect();
        // The empty ones go; one with samples and another file stay as they
        // are. A missing one fails, as its folder may not be mounted yet.
        let (yes, no) = (Some(true), Some(false));
        assert_eq!(removed, [yes, yes, yes, no, no, None, yes]);
        assert!(samples.exists() && other.exists());
        for (id, _) in &left {
            unmark(&marks, id);
        }
        assert!(unfinished(&marks).is_empty());
        // Nothing half-written is left among the marks.
        assert_eq!(std::fs::read_dir(&marks).unwrap().count(), 0);
        // A file in a folder that is not there yet, as a network folder
        // mounted later, fails, so that its mark stays for the next run.
        let unmounted = dir.join("not-mounted").join("20261206 - Recording.wav");
        let error = remove_if_empty(&unmounted).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        // So does one whose folder is a mount point left empty.
        let mount_point = dir.join("mount-point");
        std::fs::create_dir(&mount_point).unwrap();
        let error = remove_if_empty(&mount_point.join("Recording.wav")).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn marks_of_missing_recordings_expire() {
        let marks = folder("expire").join("marks");
        mark_unfinished(&marks, "id", Path::new("/media/share/Recording.wav")).unwrap();
        let (now, minute) = (SystemTime::now(), Duration::from_secs(60));
        assert!(!mark_expired(&marks, "id", now));
        assert!(!mark_expired(&marks, "id", now + KEEP_MARK - minute));
        assert!(mark_expired(&marks, "id", now + KEEP_MARK + minute));
        // A mark that is gone is not one that expired.
        unmark(&marks, "id");
        assert!(!mark_expired(&marks, "id", now + KEEP_MARK * 2));
    }

    #[test]
    fn lengths_read_as_a_clock() {
        assert_eq!(clock(0.4), "0:00");
        assert_eq!(clock(65.9), "1:05");
        assert_eq!(clock(3725.0), "1:02:05");
    }
}
