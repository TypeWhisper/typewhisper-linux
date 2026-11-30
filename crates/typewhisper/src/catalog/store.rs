//! The user's plugin folder, `$XDG_DATA_HOME/typewhisper/plugins`, which the
//! catalog fills. A plugin comes in unpacked in a folder of its own in the
//! staging folder beside it, on the same file system, and is renamed into
//! place, so the plugin folder never holds half a plugin. A plugin that goes
//! is renamed into the staging folder first and removed there.
//!
//! An update moves the installed version to the backup folder before the new
//! one takes its place, and removes it only then. If the app quits or crashes
//! in between, [`Store::recover`] puts the old version back at the next
//! search, so a plugin is always there in one version or the other.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

const PLUGINS: &str = "plugins";
const STAGING: &str = "plugin-staging";
const BACKUP: &str = "plugin-backup";

/// Tells apart the staging folders made in one run.
static NEXT: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone)]
pub struct Store {
    plugins: PathBuf,
    staging: PathBuf,
    /// The installed version of a plugin while an update puts the new one
    /// in place, by plugin ID.
    backup: PathBuf,
}

impl Store {
    /// The plugin folder in `$XDG_DATA_HOME/typewhisper`.
    pub fn open() -> io::Result<Self> {
        Ok(Self::at(&tw_platform::data_dir()?))
    }

    /// The plugin folder in the data folder `data`.
    pub fn at(data: &Path) -> Self {
        Self {
            plugins: data.join(PLUGINS),
            staging: data.join(STAGING),
            backup: data.join(BACKUP),
        }
    }

    /// Whether `dir` is a plugin's folder in this store, the only ones the
    /// app may replace or remove.
    pub fn holds(&self, dir: &Path) -> bool {
        dir.parent() == Some(self.plugins.as_path())
            && dir
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| !name.is_empty() && !name.starts_with('.'))
    }

    /// A new, empty folder in the staging folder, for one download.
    #[cfg_attr(not(feature = "plugin-downloads"), allow(dead_code))]
    pub fn stage(&self) -> io::Result<PathBuf> {
        tw_platform::files::create_private_folder(&self.staging)?;
        loop {
            let dir = self.staging.join(unique_name());
            match std::fs::create_dir(&dir) {
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
                Ok(()) => return Ok(dir),
            }
        }
    }

    /// Puts the plugin unpacked in `staged`, a folder from [`Self::stage`],
    /// in place as `plugins/<id>`. The version there waits in the backup
    /// folder until the new one is in place, and comes back if it cannot
    /// be. A copy of the plugin under another name, `replaces` if it is in
    /// this store, goes once the new one is in place. A folder `plugins/<id>`
    /// that holds another plugin stays, and the new one is refused. Returns
    /// the plugin's folder.
    pub fn put(&self, id: &str, staged: &Path, replaces: Option<&Path>) -> io::Result<PathBuf> {
        if !is_folder_name(id) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{id:?} is no plugin folder name"),
            ));
        }
        if staged.parent() != Some(self.staging.as_path()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{} is not in the staging folder", staged.display()),
            ));
        }
        tw_platform::files::create_private_folder(&self.plugins)?;
        let target = self.plugins.join(id);
        let backup = self.backup.join(id);
        let installed = std::fs::symlink_metadata(&target).is_ok();
        if installed {
            if let Some(other) = manifest_id(&target).filter(|other| other != id) {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("{} holds the plugin {other}", target.display()),
                ));
            }
            tw_platform::files::create_private_folder(&self.backup)?;
            // A backup from before is older than the version in place.
            try_remove_tree(&backup)?;
            std::fs::rename(&target, &backup)?;
        }
        if let Err(error) = std::fs::rename(staged, &target) {
            if installed && let Err(back) = std::fs::rename(&backup, &target) {
                eprintln!(
                    "typewhisper: putting {} back as {}: {back}",
                    backup.display(),
                    target.display()
                );
            }
            return Err(error);
        }
        if installed {
            remove_tree(&backup);
        }
        let copy = replaces.filter(|dir| self.holds(dir) && *dir != target);
        if let Some(copy) = copy
            && std::fs::symlink_metadata(copy).is_ok()
        {
            let away = self.staging.join(unique_name());
            match std::fs::rename(copy, &away) {
                Ok(()) => remove_tree(&away),
                Err(error) => eprintln!("typewhisper: removing {}: {error}", copy.display()),
            }
        }
        Ok(target)
    }

    /// Finishes updates that the app left half done when it quit or crashed:
    /// a version in the backup folder comes back when no new one took its
    /// place, and goes when one did. Runs before every search of the plugins.
    pub fn recover(&self) {
        let Ok(entries) = std::fs::read_dir(&self.backup) else {
            return;
        };
        for entry in entries.flatten() {
            let target = self.plugins.join(entry.file_name());
            if std::fs::symlink_metadata(&target).is_ok() {
                remove_tree(&entry.path());
            } else if let Err(error) = std::fs::rename(entry.path(), &target) {
                eprintln!("typewhisper: putting {} back: {error}", target.display());
            }
        }
    }

    /// Removes a plugin's folder, which must be in this store.
    pub fn remove(&self, dir: &Path) -> io::Result<()> {
        if !self.holds(dir) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{} is not in the plugin folder", dir.display()),
            ));
        }
        tw_platform::files::create_private_folder(&self.staging)?;
        let away = self.staging.join(unique_name());
        std::fs::rename(dir, &away)?;
        remove_tree(&away);
        Ok(())
    }

    /// Removes what a download, update or removal of an earlier run left in
    /// the staging folder, as when the app quit or crashed meanwhile. What
    /// this run staged stays.
    pub fn clean(&self) {
        clean_earlier_runs(&self.staging);
    }
}

/// Removes what earlier runs left in `dir`, a folder whose entries are
/// named with [`unique_name`], such as the staging or the download folder.
pub fn clean_earlier_runs(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let own = format!("{}-", run());
    for entry in entries.flatten() {
        if !entry.file_name().to_string_lossy().starts_with(&own) {
            remove_tree(&entry.path());
        }
    }
}

/// The `id` in the plugin folder's `manifest.json`, if it has one.
fn manifest_id(dir: &Path) -> Option<String> {
    let text = std::fs::read_to_string(dir.join("manifest.json")).ok()?;
    let manifest: serde_json::Value = serde_json::from_str(&text).ok()?;
    manifest["id"].as_str().map(str::to_owned)
}

/// Removes a folder or file, without following links. Nothing there is no
/// error.
pub fn try_remove_tree(path: &Path) -> io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => std::fs::remove_dir_all(path),
        Ok(_) => std::fs::remove_file(path),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

/// Removes a folder or file; a failure only goes to the log, as the staging
/// folder is cleaned again at the next start.
pub fn remove_tree(path: &Path) {
    if let Err(error) = try_remove_tree(path) {
        eprintln!("typewhisper: removing {}: {error}", path.display());
    }
}

/// Tells this run of the app from earlier ones. Inside Flatpak the app
/// often has the same process ID every time, so the time it started counts
/// too.
fn run() -> &'static str {
    static RUN: OnceLock<String> = OnceLock::new();
    RUN.get_or_init(|| {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        format!("{}.{nanos}", std::process::id())
    })
}

/// A name no other file or folder of this or an earlier run has, such as a
/// staging folder or a download.
pub fn unique_name() -> String {
    format!("{}-{}", run(), NEXT.fetch_add(1, Ordering::Relaxed))
}

/// A plugin ID as a folder name: one path component, not hidden.
pub fn is_folder_name(id: &str) -> bool {
    !id.is_empty()
        && !id.starts_with('.')
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temporary(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tw-store-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A staged plugin with one file that names its version.
    fn staged(store: &Store, version: &str) -> PathBuf {
        let dir = store.stage().unwrap();
        std::fs::write(dir.join("manifest.json"), version).unwrap();
        dir
    }

    fn version(dir: &Path) -> String {
        std::fs::read_to_string(dir.join("manifest.json")).unwrap()
    }

    fn staging_is_empty(data: &Path) -> bool {
        std::fs::read_dir(data.join(STAGING)).unwrap().count() == 0
    }

    #[test]
    fn puts_a_plugin_in_place_and_replaces_it_on_update() {
        let data = temporary("put");
        let store = Store::at(&data);
        let first = staged(&store, "0.1.0");
        let dir = store.put("com.typewhisper.groq", &first, None).unwrap();
        assert_eq!(dir, data.join("plugins/com.typewhisper.groq"));
        assert_eq!(version(&dir), "0.1.0");
        assert!(!first.exists());
        let second = staged(&store, "0.1.1");
        let again = store
            .put("com.typewhisper.groq", &second, Some(&dir))
            .unwrap();
        assert_eq!(again, dir);
        assert_eq!(version(&dir), "0.1.1");
        assert!(staging_is_empty(&data));
        // The old version waited in the backup folder and is gone now.
        assert_eq!(std::fs::read_dir(data.join(BACKUP)).unwrap().count(), 0);
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn an_interrupted_update_leaves_one_version() {
        let data = temporary("interrupted");
        let store = Store::at(&data);
        let id = "com.typewhisper.groq";
        let dir = store.put(id, &staged(&store, "0.1.0"), None).unwrap();
        let backup = data.join(BACKUP).join(id);
        std::fs::create_dir_all(data.join(BACKUP)).unwrap();
        // The app quit after the old version moved aside: it comes back.
        std::fs::rename(&dir, &backup).unwrap();
        store.recover();
        assert_eq!(version(&dir), "0.1.0");
        assert!(!backup.exists());
        // The app quit after the new version took its place: the old one goes.
        std::fs::create_dir_all(&backup).unwrap();
        std::fs::write(backup.join("manifest.json"), "0.0.9").unwrap();
        store.recover();
        assert_eq!(version(&dir), "0.1.0");
        assert!(!backup.exists());
        // A backup left from before does not stand in the way of an update.
        std::fs::create_dir_all(&backup).unwrap();
        store.put(id, &staged(&store, "0.1.1"), Some(&dir)).unwrap();
        assert_eq!(version(&dir), "0.1.1");
        assert!(!backup.exists());
        // Nothing to recover is fine, also without a backup folder.
        store.recover();
        Store::at(&data.join("none")).recover();
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn keeps_a_folder_that_holds_another_plugin() {
        let data = temporary("foreign");
        let store = Store::at(&data);
        let target = data.join("plugins/com.typewhisper.groq");
        std::fs::create_dir_all(&target).unwrap();
        let other = r#"{"id": "com.example.other", "version": "1.0"}"#;
        std::fs::write(target.join("manifest.json"), other).unwrap();
        let new = staged(&store, "0.1.0");
        let error = store.put("com.typewhisper.groq", &new, None).unwrap_err();
        assert!(error.to_string().contains("com.example.other"), "{error}");
        assert_eq!(version(&target), other);
        // The same plugin is replaced, as is a folder without a manifest.
        let same = r#"{"id": "com.typewhisper.groq", "version": "0.0.1"}"#;
        std::fs::write(target.join("manifest.json"), same).unwrap();
        store.put("com.typewhisper.groq", &new, None).unwrap();
        assert_eq!(version(&target), "0.1.0");
        std::fs::remove_file(target.join("manifest.json")).unwrap();
        let newer = staged(&store, "0.2.0");
        store.put("com.typewhisper.groq", &newer, None).unwrap();
        assert_eq!(version(&target), "0.2.0");
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn an_update_replaces_a_copy_under_another_name() {
        let data = temporary("rename");
        let store = Store::at(&data);
        let own = data.join("plugins/groq");
        std::fs::create_dir_all(&own).unwrap();
        std::fs::write(own.join("manifest.json"), "0.1.0").unwrap();
        let new = staged(&store, "0.2.0");
        let dir = store.put("com.typewhisper.groq", &new, Some(&own)).unwrap();
        assert_eq!(version(&dir), "0.2.0");
        assert!(!own.exists());
        // A folder outside the store is never touched.
        let elsewhere = data.join("elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap();
        let newer = staged(&store, "0.3.0");
        store
            .put("com.typewhisper.groq", &newer, Some(&elsewhere))
            .unwrap();
        assert!(elsewhere.exists());
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn a_failed_update_keeps_the_old_plugin() {
        let data = temporary("fail");
        let store = Store::at(&data);
        let first = staged(&store, "0.1.0");
        let dir = store.put("com.typewhisper.groq", &first, None).unwrap();
        // A folder that is not in the staging folder is refused, and the
        // installed plugin stays.
        let outside = data.join("outside");
        std::fs::create_dir_all(&outside).unwrap();
        assert!(store.put("com.typewhisper.groq", &outside, None).is_err());
        // A staged folder that went missing: the rename fails after the old
        // copy moved away, which then comes back.
        let gone = staged(&store, "0.2.0");
        std::fs::remove_dir_all(&gone).unwrap();
        assert!(
            store
                .put("com.typewhisper.groq", &gone, Some(&dir))
                .is_err()
        );
        assert_eq!(version(&dir), "0.1.0");
        for id in ["", ".hidden", "../x", "a/b"] {
            let new = staged(&store, "0.3.0");
            assert!(store.put(id, &new, None).is_err(), "{id:?}");
        }
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn removes_only_folders_of_the_store() {
        let data = temporary("remove");
        let store = Store::at(&data);
        let new = staged(&store, "0.1.0");
        let dir = store.put("com.typewhisper.groq", &new, None).unwrap();
        for other in [
            data.join("plugins"),
            data.join("plugins/../plugin-data"),
            data.join("plugin-data/com.typewhisper.groq"),
            PathBuf::from("/usr/lib/typewhisper/plugins/com.typewhisper.groq"),
        ] {
            assert!(store.remove(&other).is_err(), "{}", other.display());
        }
        store.remove(&dir).unwrap();
        assert!(!dir.exists());
        assert!(staging_is_empty(&data));
        assert!(store.remove(&dir).is_err());
        let _ = std::fs::remove_dir_all(data);
    }

    #[test]
    fn cleans_what_an_earlier_run_left() {
        let data = temporary("clean");
        let store = Store::at(&data);
        let own = staged(&store, "0.1.0");
        let earlier = data.join(STAGING).join("2.1764000000-0");
        std::fs::create_dir_all(earlier.join("bin")).unwrap();
        std::fs::write(data.join(STAGING).join("download.zip"), b"zip").unwrap();
        store.clean();
        assert!(own.exists());
        assert!(!earlier.exists());
        std::fs::remove_dir_all(&own).unwrap();
        assert!(staging_is_empty(&data));
        // The same for the downloads, which are named alike.
        let downloads = data.join("downloads");
        std::fs::create_dir_all(&downloads).unwrap();
        let current = downloads.join(format!("{}.zip", unique_name()));
        let earlier = downloads.join("2.1764000000-3.zip");
        std::fs::write(&current, b"zip").unwrap();
        std::fs::write(&earlier, b"zip").unwrap();
        clean_earlier_runs(&downloads);
        assert!(current.exists());
        assert!(!earlier.exists());
        // Without a staging folder there is nothing to clean.
        Store::at(&data.join("none")).clean();
        let _ = std::fs::remove_dir_all(data);
    }
}
