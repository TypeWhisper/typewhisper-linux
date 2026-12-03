//! Leaves the indicator out of screen recordings and screen shares on KDE
//! Plasma 6.6 and later, as the macOS app can, and out of screenshots from
//! Plasma 6.7 on. KWin skips windows whose `excludeFromCapture` is set, and
//! only its own scripts and window rules set it, so TypeWhisper loads a
//! script that sets it on the indicator and the notice card. GNOME has
//! nothing like it, and inside Flatpak the app may not talk to KWin.

use std::path::PathBuf;

use gtk::gio;
use gtk::glib::{self, prelude::ToVariant};

use crate::kwin_script::{self, KWIN};

/// The name KWin knows the script by.
const PLUGIN: &str = "typewhisper-capture";
/// The first KWin whose windows have `excludeFromCapture`.
const FIRST_VERSION: (u32, u32) = (6, 6);
const TIMEOUT_MS: i32 = 2000;

/// Sets `excludeFromCapture` on the layer shell surfaces of the process
/// `pid`: the indicator and the notice card. KWin gives scripts no layer
/// shell namespace, but these surfaces are the only windows of the app
/// without an app ID; its toplevel windows carry one, and popups are left
/// alone. The surfaces map anew each time they show, so the script also
/// watches for new windows.
fn source(pid: u32, hidden: bool) -> String {
    format!(
        r#"// Shows or hides TypeWhisper's indicator in screen captures, as set on Appearance.
function apply(window) {{
    if (window.pid === {pid} && window.desktopFileName === "" && !window.popupWindow)
        window.excludeFromCapture = {hidden};
}}
workspace.windowList().forEach(apply);
workspace.windowAdded.connect(apply);
"#
    )
}

fn script_path() -> PathBuf {
    glib::user_runtime_dir()
        .join("typewhisper")
        .join("kwin-capture.js")
}

/// The major and minor version in KWin's support information, which starts
/// with a line such as "KWin version: 6.8.3".
fn version(information: &str) -> Option<(u32, u32)> {
    let line = information
        .lines()
        .find_map(|line| line.trim().strip_prefix("KWin version:"))?;
    let mut parts = line.trim().split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    Some((major, minor))
}

/// KWin runs, outside Flatpak, and can leave windows out of captures.
pub async fn supported(connection: &gio::DBusConnection) -> bool {
    if kwin_script::kwin_name(connection).await.is_none() {
        return false;
    }
    let reply = connection
        .call_future(
            Some(KWIN),
            "/KWin",
            "org.kde.KWin",
            "supportInformation",
            None,
            Some(glib::VariantTy::new("(s)").expect("valid type")),
            gio::DBusCallFlags::NONE,
            TIMEOUT_MS,
        )
        .await;
    reply
        .ok()
        .and_then(|reply| reply.get::<(String,)>())
        .and_then(|(information,)| version(&information))
        .is_some_and(|version| version >= FIRST_VERSION)
}

/// Hides the indicator in captures, or shows it again, with a script that
/// replaces the one before and marks the windows that map later too. It
/// stays loaded either way: KWin reads its file and runs it only after
/// `start` has answered, so unloading the script that shows the windows
/// again, or removing its file, could come first and leave them hidden. The
/// next change, [`clear`] or [`unload`] removes it.
pub async fn apply(connection: &gio::DBusConnection, hidden: bool) -> Result<(), glib::Error> {
    let path = script_path();
    let written = path
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| std::fs::write(&path, source(std::process::id(), hidden)));
    if let Err(error) = written {
        return Err(glib::Error::new(
            gio::IOErrorEnum::Failed,
            &format!("{}: {error}", path.display()),
        ));
    }
    let _ = kwin_script::scripting(connection, "unloadScript", (PLUGIN,).to_variant()).await;
    let started = kwin_script::start(connection, &path, PLUGIN).await;
    if started.is_err() {
        let _ = kwin_script::scripting(connection, "unloadScript", (PLUGIN,).to_variant()).await;
        let _ = std::fs::remove_file(&path);
    }
    started
}

/// Unloads a script that an earlier run left behind, which ended without
/// quitting, so it could not unload it itself. The windows it marked were
/// that run's.
pub async fn clear(connection: &gio::DBusConnection) {
    let _ = kwin_script::scripting(connection, "unloadScript", (PLUGIN,).to_variant()).await;
    let _ = std::fs::remove_file(script_path());
}

/// Unloads the script while the app quits; its windows go with it.
pub fn unload(connection: &gio::DBusConnection) {
    let _ = connection.call_sync(
        Some(KWIN),
        "/Scripting",
        "org.kde.kwin.Scripting",
        "unloadScript",
        Some(&(PLUGIN,).to_variant()),
        None,
        gio::DBusCallFlags::NONE,
        500,
        None::<&gio::Cancellable>,
    );
    let _ = std::fs::remove_file(script_path());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_version_from_the_support_information() {
        let information = "KWin Support Information:\nVersion\n=======\nKWin version: 6.8.3\nQt Version: 6.10.1\n";
        assert_eq!(version(information), Some((6, 8)));
        assert_eq!(version("KWin version: 6.5.90"), Some((6, 5)));
        assert_eq!(version("Qt Version: 6.10.1"), None);
    }

    #[test]
    fn the_script_marks_only_the_indicator_of_this_process() {
        let source = source(4242, true);
        assert!(source.contains("window.pid === 4242"));
        assert!(source.contains(r#"window.desktopFileName === """#));
        assert!(source.contains("window.excludeFromCapture = true;"));
        assert!(super::source(4242, false).contains("window.excludeFromCapture = false;"));
    }
}
