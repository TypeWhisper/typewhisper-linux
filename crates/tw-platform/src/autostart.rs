//! Starting the app when the user logs in, "Launch at Login".
//!
//! Outside Flatpak, an XDG autostart file in `$XDG_CONFIG_HOME/autostart`,
//! which GNOME, KDE Plasma and the other desktops start at login. A Flatpak
//! cannot write there; it asks the Background portal, which writes the same
//! file on the host with a `flatpak run` command line. The file is named by the
//! app ID either way.

use std::io;
use std::path::{Path, PathBuf};

use ashpd::desktop::ResponseError;
use ashpd::desktop::background::BackgroundProxy;
use ashpd::zbus;

/// The command line option that starts the app without opening its window,
/// as the autostart file does.
pub const BACKGROUND_OPTION: &str = "--background";

/// True inside a Flatpak, where only the Background portal can start the app
/// at login.
pub fn sandboxed() -> bool {
    std::env::var_os("FLATPAK_ID").is_some()
}

/// The autostart file of a host app.
pub struct AutostartFile {
    path: PathBuf,
}

impl AutostartFile {
    /// The file for `app_id` in `$XDG_CONFIG_HOME/autostart`.
    pub fn new(app_id: &str) -> io::Result<Self> {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
            .ok_or_else(|| io::Error::other("neither XDG_CONFIG_HOME nor HOME is set"))?;
        Ok(Self::at(
            base.join("autostart").join(format!("{app_id}.desktop")),
        ))
    }

    pub fn at(path: PathBuf) -> Self {
        Self { path }
    }

    /// The app starts at login: the file is there, and neither the user nor
    /// the desktop's settings turned it off. KDE Plasma's settings mark a
    /// file `Hidden`, GNOME's older tools set `X-GNOME-Autostart-enabled`.
    pub fn enabled(&self) -> bool {
        std::fs::read_to_string(&self.path).is_ok_and(|text| entry_enabled(&text))
    }

    /// Writes the file, so that the desktop starts `program` without its
    /// window at the next login. An earlier file, turned off or not, is
    /// replaced.
    pub fn enable(&self, program: &Path) -> io::Result<()> {
        if let Some(folder) = self.path.parent() {
            std::fs::create_dir_all(folder)?;
        }
        crate::files::write_private(&self.path, entry(program).as_bytes())
    }

    /// Removes the file. One that is not there is fine.
    pub fn disable(&self) -> io::Result<()> {
        match std::fs::remove_file(&self.path) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }
}

/// The autostart entry for `program`. Its name and icon are the app's, as
/// the desktops' settings list the entry.
fn entry(program: &Path) -> String {
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=TypeWhisper\n\
         Icon=com.typewhisper.TypeWhisper\n\
         Exec={} {BACKGROUND_OPTION}\n\
         Terminal=false\n\
         X-GNOME-Autostart-enabled=true\n",
        exec_argument(&program.to_string_lossy())
    )
}

/// Reads the `[Desktop Entry]` group of an autostart file.
fn entry_enabled(text: &str) -> bool {
    let mut in_entry = false;
    let mut enabled = true;
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            in_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_entry {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        match (key.trim(), value.trim()) {
            ("Hidden", "true") | ("X-GNOME-Autostart-enabled", "false") => enabled = false,
            _ => {}
        }
    }
    enabled
}

/// Quotes `argument` as one argument of an `Exec` key, as the desktop entry
/// spec asks: in double quotes, with `"`, `` ` ``, `$` and `\` escaped by a
/// backslash; the string rules of the file then double every backslash, and
/// `%` becomes `%%`.
fn exec_argument(argument: &str) -> String {
    let mut quoted = String::with_capacity(argument.len() + 2);
    quoted.push('"');
    for char in argument.chars() {
        match char {
            '"' | '`' | '$' => {
                quoted.push_str("\\\\");
                quoted.push(char);
            }
            '\\' => quoted.push_str("\\\\\\\\"),
            '%' => quoted.push_str("%%"),
            _ => quoted.push(char),
        }
    }
    quoted.push('"');
    quoted
}

/// Why the Background portal did not change the autostart. Either way the
/// autostart file on the host stays as it was.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackgroundError {
    /// The user, or the desktop's settings, did not allow the app in the
    /// background. xdg-desktop-portal then answers "cancelled".
    Declined,
    Failed(String),
}

impl std::fmt::Display for BackgroundError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BackgroundError::Declined => f.write_str("declined"),
            BackgroundError::Failed(error) => f.write_str(error),
        }
    }
}

/// Asks the Background portal to start the app at login, or no longer to.
/// The portal writes or removes the autostart file on the host, with
/// `command` run in the app's sandbox. Gives whether the app now starts at
/// login. `reason` shows in the desktop's dialog, if it asks the user.
pub async fn request_from_portal(
    connection: &zbus::Connection,
    enable: bool,
    command: &[&str],
    reason: &str,
) -> Result<bool, BackgroundError> {
    let proxy = BackgroundProxy::with_connection(connection.clone())
        .await
        .map_err(failed)?;
    let options = ashpd::desktop::background::BackgroundRequestOptions::default()
        .set_reason(reason)
        .set_auto_start(enable)
        .set_dbus_activatable(false)
        .set_command(command.iter().copied());
    let request = proxy
        .request_background(None, options)
        .await
        .map_err(failed)?;
    request
        .response()
        .map(|answer| answer.auto_start())
        .map_err(failed)
}

fn failed(error: ashpd::Error) -> BackgroundError {
    match error {
        ashpd::Error::Response(ResponseError::Cancelled) => BackgroundError::Declined,
        error => BackgroundError::Failed(error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_the_program_for_the_exec_key() {
        assert_eq!(
            exec_argument("/usr/bin/typewhisper"),
            "\"/usr/bin/typewhisper\""
        );
        // The quoting rule escapes once, the string rule doubles the backslash.
        assert_eq!(exec_argument("/a b/$x"), "\"/a b/\\\\$x\"");
        assert_eq!(exec_argument("/a\\b"), "\"/a\\\\\\\\b\"");
        assert_eq!(exec_argument("/100%"), "\"/100%%\"");
    }

    #[test]
    fn writes_reads_and_removes_the_file() {
        let dir = std::env::temp_dir().join(format!("tw-autostart-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let file = AutostartFile::at(dir.join("autostart").join("app.desktop"));
        assert!(!file.enabled());
        file.enable(Path::new("/opt/Type Whisper/typewhisper"))
            .unwrap();
        assert!(file.enabled());
        let text = std::fs::read_to_string(&file.path).unwrap();
        assert!(text.contains("Exec=\"/opt/Type Whisper/typewhisper\" --background\n"));
        file.disable().unwrap();
        assert!(!file.enabled());
        // A file that is not there is fine.
        file.disable().unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_file_the_desktop_turned_off_does_not_count() {
        let entry = "[Desktop Entry]\nType=Application\nExec=typewhisper\n";
        assert!(entry_enabled(entry));
        assert!(!entry_enabled(&format!("{entry}Hidden=true\n")));
        assert!(!entry_enabled(&format!(
            "{entry}X-GNOME-Autostart-enabled=false\n"
        )));
        // Only the Desktop Entry group counts.
        assert!(entry_enabled(&format!(
            "{entry}[Desktop Action x]\nHidden=true\n"
        )));
    }
}
