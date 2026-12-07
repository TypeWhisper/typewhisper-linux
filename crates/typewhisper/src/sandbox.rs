//! The Flatpak sandbox and its add-ons.
//!
//! Flatpak mounts the add-ons when a sandbox starts, so a running app never
//! sees one installed later; neither does a restart with exec, which stays in
//! the same sandbox. The Flatpak portal starts processes in a new sandbox of
//! the app (`org.freedesktop.portal.Flatpak.Spawn`), which needs no
//! permission: a short `ls` there tells which add-ons a new start would see,
//! and starting the app itself that way restarts it with them.

use std::collections::{BTreeSet, HashMap};
use std::io::Read;
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

use gtk::prelude::*;
use gtk::{gio, glib};
use tw_plugin_catalog::ADDON_PREFIX;
use tw_plugin_host::FLATPAK_EXTENSIONS_DIR;

const PORTAL: &str = "org.freedesktop.portal.Flatpak";
const PORTAL_PATH: &str = "/org/freedesktop/portal/Flatpak";
/// `FLATPAK_SPAWN_FLAGS_LATEST_VERSION`: the newest installed version of the
/// app, in case it was updated meanwhile, too.
const LATEST_VERSION: u32 = 2;
/// A listing of one folder takes far less.
const LIST_TIMEOUT: Duration = Duration::from_secs(10);
const MOST_OUTPUT: usize = 64 * 1024;

/// The file that exists only inside a Flatpak sandbox.
const FLATPAK_INFO: &str = "/.flatpak-info";

pub fn in_flatpak() -> bool {
    Path::new(FLATPAK_INFO).exists()
}

/// Whether the app is a Flatpak of the user's own installation, as
/// `flatpak install --user` makes it, rather than the system's.
pub fn user_installation() -> bool {
    std::fs::read_to_string(FLATPAK_INFO).is_ok_and(|info| is_user_installation(&info))
}

/// The user's installation lives in `~/.local/share/flatpak`; `app-path` in
/// `[Instance]` names the app's folder in it.
fn is_user_installation(flatpak_info: &str) -> bool {
    let mut group = "";
    for line in flatpak_info.lines().map(str::trim) {
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            group = name;
        } else if group == "Instance"
            && let Some(("app-path", path)) = line.split_once('=').map(|(k, v)| (k.trim(), v))
        {
            return path.contains("/.local/share/flatpak/");
        }
    }
    false
}

/// The software centre that installs and removes add-ons.
pub enum SoftwareCenter {
    GnomeSoftware,
    Discover,
    Either,
}

/// KDE Plasma has Discover; GNOME and most other desktops GNOME Software.
pub fn software_center() -> SoftwareCenter {
    let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    let names: Vec<String> = desktop.split(':').map(str::to_ascii_lowercase).collect();
    if names.iter().any(|n| n == "kde") {
        SoftwareCenter::Discover
    } else if names.iter().any(|n| n == "gnome") {
        SoftwareCenter::GnomeSoftware
    } else {
        SoftwareCenter::Either
    }
}

/// The add-on that mounts the plugin in `dir`, `/app/plugins/<Name>/<id>`.
pub fn addon_of(dir: &Path) -> Option<String> {
    let mount = dir.parent()?;
    if mount.parent() != Some(Path::new(FLATPAK_EXTENSIONS_DIR)) {
        return None;
    }
    let name = mount.file_name()?.to_str()?;
    addons([name.to_owned()]).into_iter().next()
}

/// The add-ons this sandbox has, by ID.
pub fn mounted_addons() -> BTreeSet<String> {
    let names = std::fs::read_dir(FLATPAK_EXTENSIONS_DIR)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| entry.file_name().into_string().ok());
    addons(names)
}

/// Flatpak mounts the add-on `com.typewhisper.TypeWhisper.Plugin.<Name>` at
/// `/app/plugins/<Name>`.
fn addons(folders: impl IntoIterator<Item = String>) -> BTreeSet<String> {
    folders
        .into_iter()
        .filter(|name| !name.is_empty() && !name.starts_with('.'))
        .map(|name| format!("{ADDON_PREFIX}{name}"))
        .collect()
}

/// The add-ons a new sandbox of the app would have.
pub async fn addons_in_new_sandbox(bus: &gio::DBusConnection) -> Result<BTreeSet<String>, String> {
    // A socket rather than a pipe, as reading it can time out.
    let (ours, theirs) = UnixStream::pair().map_err(|e| e.to_string())?;
    ours.set_read_timeout(Some(LIST_TIMEOUT))
        .map_err(|e| e.to_string())?;
    let fds = gio::UnixFDList::new();
    let out = fds.append(&theirs).map_err(|e| e.to_string())?;
    // Only the new sandbox writes to it, so it ends when `ls` does.
    drop(theirs);
    let argv = ["/usr/bin/ls", "-1", FLATPAK_EXTENSIONS_DIR];
    spawn(bus, &argv, &[(1, out)], &[], &fds).await?;
    // The list keeps a copy of the socket, which would keep it from ending.
    for fd in fds.steal_fds() {
        // SAFETY: stealing hands over the list's descriptors, and nothing
        // else closes them.
        drop(unsafe { OwnedFd::from_raw_fd(fd) });
    }
    let output = gio::spawn_blocking(move || read_all(ours))
        .await
        .map_err(|_| "reading the listing crashed".to_owned())??;
    let text = String::from_utf8_lossy(&output);
    Ok(addons(text.lines().map(str::to_owned)))
}

fn read_all(mut stream: UnixStream) -> Result<Vec<u8>, String> {
    let mut output = Vec::new();
    let mut buffer = [0; 4096];
    loop {
        match stream.read(&mut buffer) {
            Ok(0) => return Ok(output),
            Ok(n) if output.len() + n <= MOST_OUTPUT => output.extend_from_slice(&buffer[..n]),
            Ok(_) => return Err("the listing is too long".into()),
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                return Err("the new sandbox did not answer".into());
            }
            Err(error) => return Err(error.to_string()),
        }
    }
}

/// Starts `program`, the app, in a new sandbox with `env` added to its
/// environment. The app quits after, so it outlives this one.
pub async fn start_in_new_sandbox(
    bus: &gio::DBusConnection,
    program: &Path,
    env: &[(&str, &str)],
) -> Result<(), String> {
    let Some(program) = program.to_str() else {
        return Err(format!("{} is not UTF-8", program.display()));
    };
    let fds = gio::UnixFDList::new();
    spawn(bus, &[program], &[], env, &fds).await
}

/// Starts `argv` in a new sandbox of the app with `input` as its standard
/// input. It outlives this sandbox, and its input ends with this sandbox's
/// processes.
pub async fn start_with_input(
    bus: &gio::DBusConnection,
    argv: &[&str],
    input: UnixStream,
) -> Result<(), String> {
    let fds = gio::UnixFDList::new();
    let index = fds.append(&input).map_err(|e| e.to_string())?;
    drop(input);
    let started = spawn(bus, argv, &[(0, index)], &[], &fds).await;
    // The list keeps a copy, which would keep the input open.
    for fd in fds.steal_fds() {
        // SAFETY: stealing hands over the list's descriptors, and nothing
        // else closes them.
        drop(unsafe { OwnedFd::from_raw_fd(fd) });
    }
    started
}

/// `Spawn` with `argv` run in the app's newest version; `fds` maps the new
/// process's descriptors to entries of `fd_list`.
async fn spawn(
    bus: &gio::DBusConnection,
    argv: &[&str],
    fds: &[(u32, i32)],
    env: &[(&str, &str)],
    fd_list: &gio::UnixFDList,
) -> Result<(), String> {
    // The portal reads byte strings up to their NUL; without one it sees ""
    // and starts the app's own command.
    let bytes = |text: &str| -> Vec<u8> { text.bytes().chain([0]).collect() };
    let cwd = std::env::current_dir()
        .ok()
        .and_then(|dir| dir.to_str().map(bytes))
        .unwrap_or_else(|| bytes("/"));
    let argv: Vec<Vec<u8>> = argv.iter().map(|arg| bytes(arg)).collect();
    let fds: HashMap<u32, glib::variant::Handle> = fds
        .iter()
        .map(|&(target, index)| (target, glib::variant::Handle(index)))
        .collect();
    let env: HashMap<String, String> = env
        .iter()
        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
        .collect();
    let options: HashMap<String, glib::Variant> = HashMap::new();
    let parameters = (cwd, argv, fds, env, LATEST_VERSION, options).to_variant();
    bus.call_with_unix_fd_list_future(
        Some(PORTAL),
        PORTAL_PATH,
        PORTAL,
        "Spawn",
        Some(&parameters),
        Some(glib::VariantTy::new("(u)").expect("valid type")),
        gio::DBusCallFlags::NONE,
        -1,
        Some(fd_list),
    )
    .await
    .map(drop)
    .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tells_the_users_installation_from_the_systems() {
        let info = |path: &str| {
            format!(
                "[Application]\nname=com.typewhisper.TypeWhisper\n\n[Instance]\ninstance-id=1\napp-path={path}\nbranch=master\n"
            )
        };
        assert!(is_user_installation(&info(
            "/home/ada/.local/share/flatpak/app/com.typewhisper.TypeWhisper/aarch64/master/ed41/files"
        )));
        assert!(!is_user_installation(&info(
            "/var/lib/flatpak/app/com.typewhisper.TypeWhisper/x86_64/stable/ed41/files"
        )));
        assert!(!is_user_installation(
            "[Application]\napp-path=/home/ada/.local/share/flatpak/x\n"
        ));
        assert!(!is_user_installation(""));
    }

    #[test]
    fn names_addons_by_their_folders() {
        let found = addons(["Groq", "Parakeet", ".hidden", ""].map(str::to_owned));
        assert_eq!(
            found,
            BTreeSet::from([
                "com.typewhisper.TypeWhisper.Plugin.Groq".to_owned(),
                "com.typewhisper.TypeWhisper.Plugin.Parakeet".to_owned(),
            ])
        );
        assert_eq!(
            addon_of(Path::new("/app/plugins/Groq/com.typewhisper.groq")).as_deref(),
            Some("com.typewhisper.TypeWhisper.Plugin.Groq")
        );
        for dir in [
            "/app/plugins/Groq",
            "/usr/lib/typewhisper/plugins/com.typewhisper.groq",
            "/app/plugins/.hidden/com.typewhisper.groq",
        ] {
            assert_eq!(addon_of(Path::new(dir)), None, "{dir}");
        }
    }
}
