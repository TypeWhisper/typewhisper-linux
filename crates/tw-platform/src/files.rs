//! Files and folders that only the user can read. The app's settings name
//! servers and models, its state holds the desktop's grants, and its data
//! holds the plugins' files and what the user dictated, so none of it is left
//! to the umask, which usually lets every user read it.

use std::ffi::OsString;
use std::fs::{self, File, Permissions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

pub const FOLDER_MODE: u32 = 0o700;
pub const FILE_MODE: u32 = 0o600;

/// Creates `dir` and its missing parents for the user alone. A folder that
/// is there already keeps its mode.
pub fn create_private_folder(dir: &Path) -> io::Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(FOLDER_MODE)
        .create(dir)
}

/// Makes the folder the user's alone, if it was not. A link is followed,
/// to the folder the app uses.
pub fn make_folder_private(dir: &Path) -> io::Result<()> {
    let metadata = fs::metadata(dir)?;
    if !metadata.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotADirectory,
            format!("{} is not a folder", dir.display()),
        ));
    }
    set_mode(dir, &metadata, FOLDER_MODE)
}

/// Makes a file the user's alone, if it was not. Anything but a regular
/// file, a link included, is left as it is.
pub fn make_file_private(path: &Path) -> io::Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_file() {
        return Ok(());
    }
    set_mode(path, &metadata, FILE_MODE)
}

fn set_mode(path: &Path, metadata: &fs::Metadata, mode: u32) -> io::Result<()> {
    if metadata.permissions().mode() & 0o777 == mode {
        return Ok(());
    }
    fs::set_permissions(path, Permissions::from_mode(mode))
}

/// Creates a new file for the user alone, for writing. Fails if something
/// is there already, a link included. The umask can only take bits away.
pub fn create_private_file(path: &Path) -> io::Result<File> {
    File::options()
        .write(true)
        .create_new(true)
        .mode(FILE_MODE)
        .open(path)
}

/// Writes `contents` to `path` for the user alone. It goes to a temporary
/// file next to it first, which is the user's alone from the start, so a
/// crash leaves the old or the new file, and no other user ever sees the
/// contents.
pub fn write_private(path: &Path, contents: &[u8]) -> io::Result<()> {
    write_private_with(path, |file| file.write_all(contents))
}

/// Copies the file `source` to `path` as [`write_private`] writes, a piece
/// at a time, so that a large file is not read into memory at once.
pub fn copy_private(source: &Path, path: &Path) -> io::Result<()> {
    let mut from = File::open(source)?;
    write_private_with(path, |file| io::copy(&mut from, file).map(drop))
}

fn write_private_with(
    path: &Path,
    write: impl FnOnce(&mut File) -> io::Result<()>,
) -> io::Result<()> {
    let temporary = temporary_path(path)?;
    let written = (|| {
        // One that a crash left behind may be readable by others.
        match fs::remove_file(&temporary) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
        let mut file = create_private_file(&temporary)?;
        write(&mut file)?;
        file.sync_all()?;
        fs::rename(&temporary, path)
    })();
    if written.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    written
}

/// `settings.json` gives `settings.json.tmp`.
fn temporary_path(path: &Path) -> io::Result<PathBuf> {
    let mut name = OsString::from(path.file_name().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} has no file name", path.display()),
        )
    })?);
    name.push(".tmp");
    Ok(path.with_file_name(name))
}

/// Makes `dir` and the files right in it the user's alone. Folders in it
/// keep their modes; the folder makes them private.
pub(crate) fn make_tree_private(dir: &Path) -> Vec<(PathBuf, io::Error)> {
    let mut failures = Vec::new();
    if let Err(error) = make_folder_private(dir) {
        failures.push((dir.to_owned(), error));
        return failures;
    }
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) => {
            failures.push((dir.to_owned(), error));
            return failures;
        }
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if let Err(error) = make_file_private(&path) {
            failures.push((path, error));
        }
    }
    failures
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!("tw-files-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            fs::set_permissions(&path, Permissions::from_mode(0o755)).unwrap();
            Self(path)
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn mode(path: &Path) -> u32 {
        fs::symlink_metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn creates_folders_for_the_user_alone() {
        let folder = Folder::new("create");
        let dir = folder.0.join("a").join("b");
        create_private_folder(&dir).unwrap();
        assert_eq!(mode(&folder.0.join("a")), 0o700);
        assert_eq!(mode(&dir), 0o700);
        // The folder around them is not the app's to change.
        assert_eq!(mode(&folder.0), 0o755);

        fs::set_permissions(&dir, Permissions::from_mode(0o755)).unwrap();
        create_private_folder(&dir).unwrap();
        assert_eq!(mode(&dir), 0o755);
        make_folder_private(&dir).unwrap();
        assert_eq!(mode(&dir), 0o700);
    }

    #[test]
    fn writes_files_for_the_user_alone() {
        let folder = Folder::new("write");
        let path = folder.0.join("settings.json");
        fs::write(&path, "old").unwrap();
        fs::set_permissions(&path, Permissions::from_mode(0o644)).unwrap();

        write_private(&path, b"new").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "new");
        assert_eq!(mode(&path), 0o600);
        assert!(!folder.0.join("settings.json.tmp").exists());
    }

    #[test]
    fn copies_files_for_the_user_alone() {
        let folder = Folder::new("copy");
        let source = folder.0.join("chime.ogg");
        fs::write(&source, vec![7u8; 200_000]).unwrap();
        fs::set_permissions(&source, Permissions::from_mode(0o644)).unwrap();
        let path = folder.0.join("copy.ogg");

        copy_private(&source, &path).unwrap();
        assert_eq!(fs::read(&path).unwrap(), vec![7u8; 200_000]);
        assert_eq!(mode(&path), 0o600);
        assert!(!folder.0.join("copy.ogg.tmp").exists());
        assert!(copy_private(&folder.0.join("missing"), &path).is_err());
    }

    #[test]
    fn the_temporary_file_is_private_from_the_start() {
        let folder = Folder::new("temporary");
        let path = folder.0.join("hotkeys.json");
        let temporary = temporary_path(&path).unwrap();
        assert_eq!(temporary, folder.0.join("hotkeys.json.tmp"));
        let file = create_private_file(&temporary).unwrap();
        assert_eq!(file.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        drop(file);

        // One left by a crash, readable by others, is not reused.
        fs::set_permissions(&temporary, Permissions::from_mode(0o644)).unwrap();
        write_private(&path, b"{}").unwrap();
        assert_eq!(mode(&path), 0o600);
        assert!(!temporary.exists());
    }

    #[test]
    fn a_link_in_place_of_the_temporary_file_is_not_followed() {
        let folder = Folder::new("link");
        let outside = folder.0.join("outside");
        fs::write(&outside, "keep").unwrap();
        fs::set_permissions(&outside, Permissions::from_mode(0o644)).unwrap();
        let path = folder.0.join("token");
        std::os::unix::fs::symlink(&outside, temporary_path(&path).unwrap()).unwrap();

        write_private(&path, b"secret").unwrap();
        assert_eq!(fs::read_to_string(&outside).unwrap(), "keep");
        assert_eq!(mode(&outside), 0o644);
        assert_eq!(fs::read_to_string(&path).unwrap(), "secret");
        assert_eq!(mode(&path), 0o600);
    }

    #[test]
    fn makes_an_existing_folder_and_its_files_private() {
        let folder = Folder::new("existing");
        let dir = folder.0.join("typewhisper");
        fs::create_dir(&dir).unwrap();
        fs::set_permissions(&dir, Permissions::from_mode(0o755)).unwrap();
        let file = dir.join("settings.json");
        fs::write(&file, "{}").unwrap();
        fs::set_permissions(&file, Permissions::from_mode(0o644)).unwrap();
        let inner = dir.join("plugins");
        fs::create_dir(&inner).unwrap();
        fs::set_permissions(&inner, Permissions::from_mode(0o755)).unwrap();
        let outside = folder.0.join("outside");
        fs::write(&outside, "").unwrap();
        fs::set_permissions(&outside, Permissions::from_mode(0o644)).unwrap();
        std::os::unix::fs::symlink(&outside, dir.join("link")).unwrap();

        assert!(make_tree_private(&dir).is_empty());
        assert_eq!(mode(&dir), 0o700);
        assert_eq!(mode(&file), 0o600);
        assert_eq!(mode(&inner), 0o755);
        assert_eq!(mode(&outside), 0o644);
        assert_eq!(mode(&folder.0), 0o755);
    }

    #[test]
    fn a_missing_folder_is_reported() {
        let folder = Folder::new("missing");
        let failures = make_tree_private(&folder.0.join("nothing"));
        assert_eq!(failures.len(), 1);
        assert_eq!(failures[0].1.kind(), io::ErrorKind::NotFound);
    }
}
