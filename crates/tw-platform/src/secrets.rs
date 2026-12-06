//! Secrets of plugins, such as API keys, in the desktop's keyring.
//!
//! Outside Flatpak the keyring is the Secret Service on the session bus:
//! GNOME Keyring, or KWallet on KDE Plasma. Inside Flatpak, oo7 keeps the
//! secrets in a file in the app's data folder, encrypted with a key that the
//! Secret portal hands out, so the sandbox needs no access to the Secret Service.
//!
//! Each secret belongs to a plugin ID and an entry name, as on macOS, where
//! the Keychain service is `<plugin ID>.<entry>`: `com.typewhisper.groq` and
//! `api-key`, or one entry per server for a plugin with several. The app's own
//! license keys take the owner [`LICENSE_OWNER`], which plugin discovery keeps
//! from every plugin, see [`tw_plugin_protocol::reserved_id`]. Secrets never go
//! into `settings.json`.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

pub use tw_plugin_protocol::LICENSE_OWNER;
use tw_plugin_protocol::reserved_id;

/// The `xdg:schema` of every item, so the items are told apart from those of
/// other apps.
pub const SCHEMA: &str = "com.typewhisper.TypeWhisper.PluginSecret";
const PLUGIN_ATTRIBUTE: &str = "plugin";
const ENTRY_ATTRIBUTE: &str = "entry";

#[derive(Debug)]
pub struct SecretError(String);

impl std::fmt::Display for SecretError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for SecretError {}

impl From<oo7::Error> for SecretError {
    fn from(error: oo7::Error) -> Self {
        SecretError(error.to_string())
    }
}

pub struct SecretStore {
    backend: Backend,
}

enum Backend {
    Keyring(oo7::Keyring),
    /// For tests: secrets by plugin ID and entry, gone when the store is,
    /// and whether the store is locked.
    Memory(Mutex<BTreeMap<(String, String), String>>, AtomicBool),
}

impl SecretStore {
    /// Opens the desktop's keyring.
    ///
    /// This is `oo7::Keyring::new` over a connection from [`crate::bus`]:
    /// oo7 asks the Secret portal for the key through ashpd's own session bus
    /// connection, which older xdg-dbus-proxy versions turn away.
    pub async fn open() -> Result<Self, SecretError> {
        let connection = crate::bus::session().await.map_err(error)?;
        let keyring = if ashpd::is_sandboxed() {
            match portal_secret(&connection).await {
                Ok(secret) => oo7::Keyring::sandboxed_with_path(keyring_file()?, secret).await?,
                // As oo7 does: without the portal, the Secret Service.
                Err(ashpd::Error::PortalNotFound(_)) => {
                    oo7::Keyring::host_with_connection(connection).await?
                }
                Err(e) => return Err(error(e)),
            }
        } else {
            oo7::Keyring::host_with_connection(connection).await?
        };
        Ok(Self {
            backend: Backend::Keyring(keyring),
        })
    }

    /// A store that keeps its secrets in memory only, for tests.
    pub fn in_memory() -> Self {
        Self {
            backend: Backend::Memory(Mutex::default(), AtomicBool::new(false)),
        }
    }

    /// A store in memory that is locked, for tests. Reading or writing
    /// unlocks it, as if the user typed the keyring's password.
    pub fn in_memory_locked() -> Self {
        Self {
            backend: Backend::Memory(Mutex::default(), AtomicBool::new(true)),
        }
    }

    /// Whether reading a secret would ask the user to unlock the keyring.
    pub async fn is_locked(&self) -> Result<bool, SecretError> {
        match &self.backend {
            Backend::Keyring(keyring) => Ok(keyring.is_locked().await?),
            Backend::Memory(_, locked) => Ok(locked.load(Ordering::Relaxed)),
        }
    }

    /// Saves `secret`, replacing the one before. A blank one removes the entry,
    /// as on macOS. Spaces around the secret are dropped.
    pub async fn store(
        &self,
        plugin_id: &str,
        entry: &str,
        secret: &str,
    ) -> Result<(), SecretError> {
        let secret = secret.trim();
        if secret.is_empty() {
            return self.delete(plugin_id, entry).await;
        }
        match &self.backend {
            Backend::Keyring(keyring) => {
                unlock(keyring).await?;
                keyring
                    .create_item(
                        &label(plugin_id, entry),
                        &attributes(plugin_id, entry),
                        oo7::Secret::text(secret),
                        true,
                    )
                    .await?;
            }
            Backend::Memory(secrets, locked) => {
                locked.store(false, Ordering::Relaxed);
                memory(secrets).insert((plugin_id.into(), entry.into()), secret.into());
            }
        }
        Ok(())
    }

    /// The secret of one entry, if there is one.
    pub async fn load(&self, plugin_id: &str, entry: &str) -> Result<Option<String>, SecretError> {
        Ok(self.load_all(plugin_id).await?.remove(entry))
    }

    /// Every secret of the plugin, by entry name.
    pub async fn load_all(&self, plugin_id: &str) -> Result<BTreeMap<String, String>, SecretError> {
        let found = self.read(plugin_id, true).await?;
        Ok(found.unwrap_or_default())
    }

    /// Every secret of the plugin, by entry name, if reading them asks no
    /// password: `None` while the keyring or one of the plugin's items is
    /// locked, which stays so.
    pub async fn load_all_if_unlocked(
        &self,
        plugin_id: &str,
    ) -> Result<Option<BTreeMap<String, String>>, SecretError> {
        self.read(plugin_id, false).await
    }

    /// The plugin's secrets; with `unlock_locked`, after unlocking what is
    /// locked, else `None` when something is.
    async fn read(
        &self,
        plugin_id: &str,
        unlock_locked: bool,
    ) -> Result<Option<BTreeMap<String, String>>, SecretError> {
        match &self.backend {
            Backend::Keyring(keyring) => {
                if unlock_locked {
                    unlock(keyring).await?;
                } else if keyring.is_locked().await? {
                    return Ok(None);
                }
                let mut found = BTreeMap::new();
                for item in keyring.search_items(&search(plugin_id)).await? {
                    if item.is_locked().await? {
                        if !unlock_locked {
                            return Ok(None);
                        }
                        item.unlock().await?;
                    }
                    let Some(entry) = item.attributes().await?.remove(ENTRY_ATTRIBUTE) else {
                        continue;
                    };
                    let secret = item.secret().await?;
                    let Ok(text) = std::str::from_utf8(&secret) else {
                        continue;
                    };
                    found.insert(entry, text.to_owned());
                }
                Ok(Some(found))
            }
            Backend::Memory(secrets, locked) => {
                if unlock_locked {
                    locked.store(false, Ordering::Relaxed);
                } else if locked.load(Ordering::Relaxed) {
                    return Ok(None);
                }
                Ok(Some(
                    memory(secrets)
                        .iter()
                        .filter(|((plugin, _), _)| plugin == plugin_id)
                        .map(|((_, entry), secret)| (entry.clone(), secret.clone()))
                        .collect(),
                ))
            }
        }
    }

    /// Removes one entry. Removing a missing entry is no error.
    pub async fn delete(&self, plugin_id: &str, entry: &str) -> Result<(), SecretError> {
        match &self.backend {
            Backend::Keyring(keyring) => {
                unlock(keyring).await?;
                keyring.delete(&attributes(plugin_id, entry)).await?;
            }
            Backend::Memory(secrets, locked) => {
                locked.store(false, Ordering::Relaxed);
                memory(secrets).remove(&(plugin_id.to_owned(), entry.to_owned()));
            }
        }
        Ok(())
    }
}

impl SecretStore {
    /// Removes every secret of the plugin, as when it is uninstalled with
    /// its data. An ID the app keeps for itself is refused, so that a plugin
    /// with it cannot take the license keys along.
    pub async fn delete_all(&self, plugin_id: &str) -> Result<(), SecretError> {
        if reserved_id(plugin_id) {
            return Err(SecretError(format!(
                "{plugin_id} belongs to TypeWhisper, not to a plugin"
            )));
        }
        match &self.backend {
            Backend::Keyring(keyring) => {
                unlock(keyring).await?;
                keyring.delete(&search(plugin_id)).await?;
            }
            Backend::Memory(secrets, locked) => {
                locked.store(false, Ordering::Relaxed);
                memory(secrets).retain(|(plugin, _), _| plugin != plugin_id);
            }
        }
        Ok(())
    }

    /// Removes every secret of the app, the license keys too, for "Delete
    /// All Data", except those of the owners in `kept`, such as
    /// [`LICENSE_OWNER`] while an activation is still to be ended. Items of
    /// other apps have another schema and stay.
    pub async fn delete_everything(&self, kept: &[&str]) -> Result<(), SecretError> {
        match &self.backend {
            Backend::Keyring(keyring) => {
                unlock(keyring).await?;
                let everything = [(oo7::XDG_SCHEMA_ATTRIBUTE, SCHEMA)];
                if kept.is_empty() {
                    keyring.delete(&everything).await?;
                    return Ok(());
                }
                for item in keyring.search_items(&everything).await? {
                    if item.is_locked().await? {
                        item.unlock().await?;
                    }
                    let owner = item.attributes().await?.remove(PLUGIN_ATTRIBUTE);
                    if owner.is_some_and(|owner| kept.contains(&owner.as_str())) {
                        continue;
                    }
                    item.delete().await?;
                }
            }
            Backend::Memory(secrets, locked) => {
                locked.store(false, Ordering::Relaxed);
                memory(secrets).retain(|(plugin, _), _| kept.contains(&plugin.as_str()));
            }
        }
        Ok(())
    }
}

/// The file that `oo7::Keyring::new` keeps the keyring in inside Flatpak,
/// `keyrings/default.keyring` in the data folder (oo7's `default_path`, which
/// it does not export).
fn keyring_file() -> Result<std::path::PathBuf, SecretError> {
    let data = std::env::var_os("XDG_DATA_HOME")
        .filter(|h| !h.is_empty())
        .map(std::path::PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|h| !h.is_empty())
                .map(|h| std::path::PathBuf::from(h).join(".local/share"))
        })
        .ok_or_else(|| SecretError("no data folder".into()))?;
    Ok(data.join("keyrings").join("default.keyring"))
}

fn error(error: impl std::fmt::Display) -> SecretError {
    SecretError(error.to_string())
}

/// The key of the app's keyring file from the Secret portal, as
/// `oo7::Secret::sandboxed` gets it, over `connection`.
async fn portal_secret(connection: &ashpd::zbus::Connection) -> Result<oo7::Secret, ashpd::Error> {
    use std::io::Read;

    let portal = ashpd::desktop::secret::Secret::with_connection(connection.clone()).await?;
    let (mut ours, theirs) = std::os::unix::net::UnixStream::pair()?;
    let request = portal.retrieve(&theirs, Default::default()).await?;
    drop(theirs);
    // A refused request sends no secret, and the portal may keep its end
    // open, so reading would wait for an end that never comes.
    request.response()?;
    let mut secret = Vec::with_capacity(64);
    ours.read_to_end(&mut secret)?;
    Ok(oo7::Secret::blob(secret))
}

/// A locked keyring asks the user for its password; the login keyring is
/// usually unlocked already.
async fn unlock(keyring: &oo7::Keyring) -> Result<(), SecretError> {
    if keyring.is_locked().await? {
        keyring.unlock().await?;
    }
    Ok(())
}

fn memory(
    secrets: &Mutex<BTreeMap<(String, String), String>>,
) -> std::sync::MutexGuard<'_, BTreeMap<(String, String), String>> {
    secrets
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// What a keyring app such as Seahorse shows, the macOS Keychain service name
/// after the app's name.
fn label(plugin_id: &str, entry: &str) -> String {
    format!("TypeWhisper {plugin_id}.{entry}")
}

fn attributes<'a>(plugin_id: &'a str, entry: &'a str) -> [(&'static str, &'a str); 3] {
    [
        (oo7::XDG_SCHEMA_ATTRIBUTE, SCHEMA),
        (PLUGIN_ATTRIBUTE, plugin_id),
        (ENTRY_ATTRIBUTE, entry),
    ]
}

fn search(plugin_id: &str) -> [(&'static str, &str); 2] {
    [
        (oo7::XDG_SCHEMA_ATTRIBUTE, SCHEMA),
        (PLUGIN_ATTRIBUTE, plugin_id),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    const GROQ: &str = "com.typewhisper.groq";
    /// Not a real plugin, so the test on the desktop keyring leaves real keys alone.
    const TEST_PLUGIN: &str = "com.typewhisper.secret-store-test";
    const OTHER_PLUGIN: &str = "com.typewhisper.secret-store-test-other";

    fn round_trip(store: &SecretStore) {
        async_io::block_on(async {
            store
                .store(TEST_PLUGIN, "api-key", "  gsk_one \n")
                .await
                .unwrap();
            store.store(TEST_PLUGIN, "server-2", "two").await.unwrap();
            store.store(OTHER_PLUGIN, "api-key", "other").await.unwrap();
            assert_eq!(
                store.load(TEST_PLUGIN, "api-key").await.unwrap().as_deref(),
                Some("gsk_one")
            );
            let all = store.load_all(TEST_PLUGIN).await.unwrap();
            assert_eq!(all.keys().collect::<Vec<_>>(), ["api-key", "server-2"]);

            store
                .store(TEST_PLUGIN, "api-key", "gsk_new")
                .await
                .unwrap();
            assert_eq!(
                store.load(TEST_PLUGIN, "api-key").await.unwrap().as_deref(),
                Some("gsk_new")
            );
            // A blank secret removes the entry, and removing it twice is fine.
            store.store(TEST_PLUGIN, "api-key", "   ").await.unwrap();
            assert_eq!(store.load(TEST_PLUGIN, "api-key").await.unwrap(), None);
            store.delete(TEST_PLUGIN, "api-key").await.unwrap();
            store.delete(TEST_PLUGIN, "server-2").await.unwrap();
            store.delete(OTHER_PLUGIN, "api-key").await.unwrap();
            assert!(store.load_all(TEST_PLUGIN).await.unwrap().is_empty());
        });
    }

    #[test]
    fn keeps_secrets_per_plugin_and_entry() {
        round_trip(&SecretStore::in_memory());
    }

    #[test]
    fn removes_every_secret_of_one_plugin() {
        let store = SecretStore::in_memory();
        async_io::block_on(async {
            store.store(TEST_PLUGIN, "api-key", "one").await.unwrap();
            store.store(TEST_PLUGIN, "server-2", "two").await.unwrap();
            store.store(OTHER_PLUGIN, "api-key", "other").await.unwrap();
            store.delete_all(TEST_PLUGIN).await.unwrap();
            assert!(store.load_all(TEST_PLUGIN).await.unwrap().is_empty());
            assert_eq!(store.load_all(OTHER_PLUGIN).await.unwrap().len(), 1);
            // Nothing left to remove is fine.
            store.delete_all(TEST_PLUGIN).await.unwrap();
        });
    }

    #[test]
    fn reads_without_asking_only_from_an_unlocked_store() {
        let store = SecretStore::in_memory_locked();
        async_io::block_on(async {
            assert!(store.is_locked().await.unwrap());
            // Showing a page reads nothing from a locked keyring and leaves
            // it locked, so the user is not asked for its password.
            assert_eq!(store.load_all_if_unlocked(TEST_PLUGIN).await.unwrap(), None);
            assert!(store.is_locked().await.unwrap());
            // Saving a key unlocks it, as the user types the password.
            store.store(TEST_PLUGIN, "api-key", "one").await.unwrap();
            assert!(!store.is_locked().await.unwrap());
            let all = store.load_all_if_unlocked(TEST_PLUGIN).await.unwrap();
            assert_eq!(
                all.as_ref()
                    .and_then(|all| all.get("api-key"))
                    .map(String::as_str),
                Some("one")
            );
            assert_eq!(
                store.load_all_if_unlocked(OTHER_PLUGIN).await.unwrap(),
                Some(BTreeMap::new())
            );
        });
        // A request may ask for the password.
        let store = SecretStore::in_memory_locked();
        async_io::block_on(async {
            assert!(store.load_all(TEST_PLUGIN).await.unwrap().is_empty());
            assert!(!store.is_locked().await.unwrap());
        });
    }

    #[test]
    fn never_removes_the_license_keys_with_a_plugin() {
        let store = SecretStore::in_memory();
        async_io::block_on(async {
            store
                .store(LICENSE_OWNER, "polar-license", "{}")
                .await
                .unwrap();
            assert!(store.delete_all(LICENSE_OWNER).await.is_err());
            assert!(store.delete_all(" com.typewhisper.license").await.is_err());
            assert_eq!(store.load_all(LICENSE_OWNER).await.unwrap().len(), 1);
        });
    }

    #[test]
    fn deleting_everything_takes_the_license_keys_too() {
        let store = SecretStore::in_memory();
        async_io::block_on(async {
            store.store(TEST_PLUGIN, "api-key", "one").await.unwrap();
            store
                .store(LICENSE_OWNER, "polar-license", "{}")
                .await
                .unwrap();
            store.delete_everything(&[]).await.unwrap();
            assert!(store.load_all(TEST_PLUGIN).await.unwrap().is_empty());
            assert!(store.load_all(LICENSE_OWNER).await.unwrap().is_empty());
        });
    }

    #[test]
    fn deleting_everything_can_keep_the_license_keys() {
        let store = SecretStore::in_memory();
        async_io::block_on(async {
            store.store(TEST_PLUGIN, "api-key", "one").await.unwrap();
            store
                .store(LICENSE_OWNER, "polar-license", "{}")
                .await
                .unwrap();
            store
                .store(LICENSE_OWNER, "polar-license-retirements", "[]")
                .await
                .unwrap();
            store.delete_everything(&[LICENSE_OWNER]).await.unwrap();
            assert!(store.load_all(TEST_PLUGIN).await.unwrap().is_empty());
            assert_eq!(
                store
                    .load_all(LICENSE_OWNER)
                    .await
                    .unwrap()
                    .into_keys()
                    .collect::<Vec<_>>(),
                ["polar-license", "polar-license-retirements"]
            );
        });
    }

    #[test]
    fn names_items_by_plugin_and_entry() {
        assert_eq!(
            attributes(GROQ, "api-key"),
            [
                ("xdg:schema", SCHEMA),
                ("plugin", GROQ),
                ("entry", "api-key")
            ]
        );
        // The search for a plugin's secrets is the item's attributes without the entry.
        assert_eq!(search(GROQ), attributes(GROQ, "api-key")[..2]);
        assert_eq!(
            label(GROQ, "api-key"),
            "TypeWhisper com.typewhisper.groq.api-key"
        );
    }

    /// Writes to the real keyring, so it runs only on request, in a desktop
    /// session with an unlocked keyring:
    /// `cargo test -p tw-platform -- --ignored desktop_keyring`.
    #[test]
    #[ignore = "needs the desktop's keyring"]
    fn desktop_keyring() {
        let store = async_io::block_on(SecretStore::open()).unwrap();
        round_trip(&store);
    }
}
