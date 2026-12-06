//! "Export All Data" and "Delete All Data" on Advanced, as on macOS: a ZIP
//! of everything the app keeps, and removing it all.
//!
//! The archive holds a folder named like the file, with a README, an
//! importable settings backup and the app's `config`, `data` and `state`
//! folders. Left out, as on macOS: secrets (the keyring is not in these
//! folders, the API token is), what local tools find the API by, installed
//! plugins and their models, and the cache, which holds only what can be
//! fetched again. Links are not followed, and a file that cannot be read
//! stops the export, so that an archive is never missing something
//! silently.

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use zip::write::SimpleFileOptions;

/// The file and the folder in it, `TypeWhisper Data 2026-12-06`.
pub fn archive_name(today: &str) -> String {
    format!("TypeWhisper Data {today}")
}

/// The app's folders as the archive names them.
pub fn archived_folders() -> io::Result<Vec<(&'static str, PathBuf)>> {
    Ok(vec![
        ("config", tw_platform::config_dir()?),
        ("data", tw_platform::data_dir()?),
        ("state", tw_platform::state_dir()?),
    ])
}

/// All of the app's folders, for "Delete All Data".
pub fn all_folders() -> Vec<PathBuf> {
    [
        tw_platform::config_dir(),
        tw_platform::data_dir(),
        tw_platform::state_dir(),
        tw_platform::cache_dir(),
    ]
    .into_iter()
    .filter_map(Result::ok)
    .collect()
}

/// Whether `relative`, a path in the folder the archive names `folder`, is
/// left out.
fn left_out(folder: &str, relative: &Path) -> bool {
    let parts: Vec<&str> = relative
        .components()
        .filter_map(|c| c.as_os_str().to_str())
        .collect();
    match (folder, parts.as_slice()) {
        // Installed plugins, and the folders a plugin's update swaps
        // through.
        ("data", ["plugins" | "plugin-staging" | "plugin-backup", ..]) => true,
        // Downloaded and imported models.
        ("data", ["plugin-data", _, "models" | "custom-models", ..]) => true,
        // How local tools find the API, with its token.
        ("data", ["api-discovery.json" | "api-port"]) => true,
        ("state", ["api-token" | "remote-desktop-token"]) => true,
        _ => false,
    }
}

/// Writes the archive to `target`: under the folder `root`, the `files`
/// given, then each of `folders`. Written beside `target` first, so that a
/// failed export leaves no half archive. When `target` is in one of the
/// folders, neither the archive being written nor the file it replaces goes
/// into it.
pub fn export(
    target: &Path,
    root: &str,
    files: &[(&str, &[u8])],
    folders: &[(&str, PathBuf)],
) -> io::Result<()> {
    let name = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let partial = target.with_file_name(format!(".{name}.partial"));
    // One that an export cut short left behind. Removing it, and not
    // writing into it, also leaves alone what someone else put there in a
    // folder others can write to: their file, or a link to one.
    match fs::remove_file(&partial) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => {
            return Err(named(error, &partial));
        }
        _ => {}
    }
    // The archive holds the user's dictations: theirs alone from the start,
    // as the folders are.
    let file = tw_platform::files::create_private_file(&partial).map_err(|e| named(e, &partial))?;
    let mut skipped = vec![identity(&file.metadata()?)];
    skipped.extend(fs::symlink_metadata(target).ok().map(|m| identity(&m)));
    let written = write_archive(file, root, files, folders, &skipped);
    match written.and_then(|()| fs::rename(&partial, target)) {
        Ok(()) => Ok(()),
        Err(error) => {
            let _ = fs::remove_file(&partial);
            Err(error)
        }
    }
}

/// Which file `metadata` is, whatever path leads to it.
fn identity(metadata: &fs::Metadata) -> (u64, u64) {
    use std::os::unix::fs::MetadataExt;
    (metadata.dev(), metadata.ino())
}

fn write_archive(
    file: File,
    root: &str,
    files: &[(&str, &[u8])],
    folders: &[(&str, PathBuf)],
    skipped: &[(u64, u64)],
) -> io::Result<()> {
    let mut zip = zip::ZipWriter::new(io::BufWriter::new(file));
    let options = SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .unix_permissions(0o600);
    zip.add_directory(format!("{root}/"), options.unix_permissions(0o700))
        .map_err(io::Error::other)?;
    for (name, bytes) in files {
        zip.start_file(format!("{root}/{name}"), options)
            .map_err(io::Error::other)?;
        zip.write_all(bytes)?;
    }
    for (name, dir) in folders {
        add_folder(&mut zip, options, root, name, dir, Path::new(""), skipped)?;
    }
    let mut inner = zip.finish().map_err(io::Error::other)?;
    inner.flush()?;
    inner.get_ref().sync_all()
}

/// Adds the folder `relative` in `base` and what it holds, but none of the
/// files `skipped`: the archive itself, and the file it replaces.
fn add_folder<W: Write + io::Seek>(
    zip: &mut zip::ZipWriter<W>,
    options: SimpleFileOptions,
    root: &str,
    folder: &str,
    base: &Path,
    relative: &Path,
    skipped: &[(u64, u64)],
) -> io::Result<()> {
    let dir = base.join(relative);
    let mut entries: Vec<fs::DirEntry> = match fs::read_dir(&dir) {
        Ok(entries) => entries.collect::<io::Result<_>>()?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(named(error, &dir)),
    };
    entries.sort_by_key(fs::DirEntry::file_name);
    let archived = |path: &Path| format!("{root}/{folder}/{}", path.to_string_lossy());
    if !relative.as_os_str().is_empty() {
        zip.add_directory(
            format!("{}/", archived(relative)),
            options.unix_permissions(0o700),
        )
        .map_err(io::Error::other)?;
    }
    for entry in entries {
        let inner = relative.join(entry.file_name());
        if left_out(folder, &inner) {
            continue;
        }
        let kind = entry.file_type().map_err(|e| named(e, &entry.path()))?;
        if kind.is_dir() {
            add_folder(zip, options, root, folder, base, &inner, skipped)?;
        } else if kind.is_file() {
            let metadata = entry.metadata().map_err(|e| named(e, &entry.path()))?;
            if skipped.contains(&identity(&metadata)) {
                continue;
            }
            let path = entry.path();
            let mut source = File::open(&path).map_err(|e| named(e, &path))?;
            let size = source.metadata().map(|m| m.len()).unwrap_or_default();
            zip.start_file(
                archived(&inner),
                options.large_file(size >= u64::from(u32::MAX)),
            )
            .map_err(io::Error::other)?;
            io::copy(&mut source, zip).map_err(|e| named(e, &path))?;
        }
        // Links, sockets and the like are not followed.
    }
    Ok(())
}

fn named(error: io::Error, path: &Path) -> io::Error {
    io::Error::new(error.kind(), format!("{}: {error}", path.display()))
}

/// Removes `folders` with all they hold. Gives those that could not be
/// removed, with why.
pub fn erase(folders: &[PathBuf]) -> Vec<String> {
    folders
        .iter()
        .filter_map(|folder| match fs::remove_dir_all(folder) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => {
                Some(format!("{}: {error}", folder.display()))
            }
            _ => None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    fn temporary(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tw-user-data-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write(path: &Path, text: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    #[test]
    fn archives_the_folders_without_secrets_plugins_and_models() {
        let root = temporary("export");
        let data = root.join("data");
        let state = root.join("state");
        write(&data.join("history.json"), "{}");
        write(&data.join("audio/A.wav"), "RIFF");
        write(&data.join("api-discovery.json"), "{\"token\":\"x\"}");
        write(
            &data.join("plugins/com.typewhisper.groq/manifest.json"),
            "{}",
        );
        write(&data.join("plugin-backup/old/manifest.json"), "{}");
        write(
            &data.join("plugin-data/com.typewhisper.parakeet/models/m.onnx"),
            "model",
        );
        write(
            &data.join("plugin-data/com.typewhisper.parakeet/settings.json"),
            "{}",
        );
        write(&state.join("api-token"), "secret");
        write(&state.join("hotkeys.json"), "{}");
        std::os::unix::fs::symlink("/etc/hostname", data.join("link")).unwrap();
        let target = root.join("TypeWhisper Data 2026-12-06.zip");
        export(
            &target,
            "TypeWhisper Data 2026-12-06",
            &[("README.txt", b"read me"), ("settings-backup.json", b"{}")],
            &[("data", data.clone()), ("state", state.clone())],
        )
        .unwrap();
        let mut archive = zip::ZipArchive::new(File::open(&target).unwrap()).unwrap();
        let mut names: Vec<String> = archive
            .file_names()
            .map(|name| name.unwrap().into_owned())
            .collect();
        names.sort();
        assert_eq!(
            names,
            [
                "TypeWhisper Data 2026-12-06/",
                "TypeWhisper Data 2026-12-06/README.txt",
                "TypeWhisper Data 2026-12-06/data/audio/",
                "TypeWhisper Data 2026-12-06/data/audio/A.wav",
                "TypeWhisper Data 2026-12-06/data/history.json",
                "TypeWhisper Data 2026-12-06/data/plugin-data/",
                "TypeWhisper Data 2026-12-06/data/plugin-data/com.typewhisper.parakeet/",
                "TypeWhisper Data 2026-12-06/data/plugin-data/com.typewhisper.parakeet/settings.json",
                "TypeWhisper Data 2026-12-06/settings-backup.json",
                "TypeWhisper Data 2026-12-06/state/hotkeys.json",
            ]
        );
        let mut text = String::new();
        archive
            .by_name("TypeWhisper Data 2026-12-06/data/audio/A.wav")
            .unwrap()
            .read_to_string(&mut text)
            .unwrap();
        assert_eq!(text, "RIFF");
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(
            !root
                .join(".TypeWhisper Data 2026-12-06.zip.partial")
                .exists()
        );
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn an_unreadable_file_stops_the_export() {
        use std::os::unix::fs::PermissionsExt;
        let root = temporary("unreadable");
        let data = root.join("data");
        write(&data.join("history.json"), "{}");
        fs::set_permissions(data.join("history.json"), fs::Permissions::from_mode(0o000)).unwrap();
        if File::open(data.join("history.json")).is_ok() {
            // Running as root, which reads anything.
            let _ = fs::remove_dir_all(root);
            return;
        }
        let target = root.join("out.zip");
        let error = export(&target, "x", &[], &[("data", data)]).unwrap_err();
        assert!(error.to_string().contains("history.json"), "{error}");
        assert!(!target.exists());
        assert!(!root.join(".out.zip.partial").exists());
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn erases_the_folders() {
        let root = temporary("erase");
        write(&root.join("config/settings.json"), "{}");
        write(&root.join("data/audio/A.wav"), "RIFF");
        let failures = erase(&[root.join("config"), root.join("data"), root.join("missing")]);
        assert!(failures.is_empty(), "{failures:?}");
        assert!(!root.join("config").exists());
        assert!(!root.join("data").exists());
        let _ = fs::remove_dir_all(root);
    }

    fn names(target: &Path) -> Vec<String> {
        let archive = zip::ZipArchive::new(File::open(target).unwrap()).unwrap();
        let mut names: Vec<String> = archive
            .file_names()
            .map(|name| name.unwrap().into_owned())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn an_archive_saved_in_an_exported_folder_leaves_itself_out() {
        let root = temporary("inside");
        let data = root.join("data");
        write(&data.join("history.json"), "{}");
        // The archive of an earlier export, which this one replaces.
        let target = data.join("exports/all.zip");
        write(&target, "an earlier archive");
        // One of another name stays a file of the folder.
        write(&data.join("exports/other.zip"), "kept");
        export(&target, "x", &[], &[("data", data.clone())]).unwrap();
        assert_eq!(
            names(&target),
            [
                "x/",
                "x/data/exports/",
                "x/data/exports/other.zip",
                "x/data/history.json",
            ]
        );
        export(&target, "x", &[], &[("data", data.clone())]).unwrap();
        assert!(!names(&target).contains(&"x/data/exports/all.zip".to_owned()));
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn a_left_over_partial_file_is_not_written_into() {
        use std::os::unix::fs::PermissionsExt;
        let root = temporary("partial");
        let data = root.join("data");
        write(&data.join("history.json"), "{}");
        // Readable by others, as one someone else left could be.
        let partial = root.join(".out.zip.partial");
        write(&partial, "left over");
        fs::set_permissions(&partial, fs::Permissions::from_mode(0o644)).unwrap();
        let target = root.join("out.zip");
        export(&target, "x", &[], &[("data", data.clone())]).unwrap();
        assert_eq!(names(&target), ["x/", "x/data/history.json"]);
        assert_eq!(
            fs::metadata(&target).unwrap().permissions().mode() & 0o777,
            0o600
        );
        // A link there does not lead the archive into its target.
        let other = root.join("someone-elses");
        write(&other, "theirs");
        std::os::unix::fs::symlink(&other, &partial).unwrap();
        export(&target, "x", &[], &[("data", data)]).unwrap();
        assert_eq!(fs::read_to_string(&other).unwrap(), "theirs");
        assert!(!partial.exists());
        assert_eq!(names(&target), ["x/", "x/data/history.json"]);
        let _ = fs::remove_dir_all(root);
    }
}
