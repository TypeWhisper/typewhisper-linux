//! What a row of Discover Plugins or a plugin's page shows while the app
//! downloads and installs a plugin, or PackageKit installs its package, and
//! why that failed.

use tw_platform::i18n::tr;

/// Why a download or installation failed, in the few kinds the page names.
/// The details go to the log.
/// Without plugin downloads, only the file system fails.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(feature = "plugin-downloads"), allow(dead_code))]
pub enum Problem {
    /// The user cancelled it; nothing to show.
    Cancelled,
    /// The connection or the server failed.
    Interrupted,
    /// Size or SHA-256 differ from the catalog's.
    Mismatch,
    /// The ZIP cannot be unpacked safely, or holds another plugin than the
    /// catalog names.
    Damaged,
    /// The file system refused, as when the disk is full.
    Disk,
    /// The password dialog was dismissed, or the system refused.
    NotAuthorized,
    /// Another program holds the package manager.
    Busy,
    /// No repository has the plugin's package.
    NotFound,
    /// The package repository could not be reached.
    Unreachable,
    /// The package manager failed otherwise.
    PackageManager,
}

impl Problem {
    /// A short sentence for the row, as on the macOS and Windows apps.
    pub fn text(self) -> String {
        match self {
            Problem::Cancelled => tr("Cancelled"),
            Problem::Interrupted => tr("The download was interrupted."),
            Problem::Mismatch => tr("The download did not match the catalog."),
            Problem::Damaged => tr("The plugin package is damaged."),
            Problem::Disk => tr("The plugin could not be saved."),
            Problem::NotAuthorized => tr("Authentication was cancelled."),
            Problem::Busy => tr("The package manager is busy. Try again in a moment."),
            Problem::NotFound => {
                tr("The package could not be found. Refresh your package lists and try again.")
            }
            Problem::Unreachable => tr("The package repository could not be reached."),
            Problem::PackageManager => tr("The package manager could not install the plugin."),
        }
    }
}

/// Where a download or a package installation is.
#[derive(Debug, Clone, Copy, PartialEq)]
#[cfg_attr(not(feature = "plugin-downloads"), allow(dead_code))]
pub enum JobState {
    /// The fraction received, from 0 to 1.
    Downloading(f64),
    /// The desktop asks for the password to install the package.
    Authorizing,
    /// Downloaded and checked; the plugin is unpacked and waits to be put in
    /// place once no dictation runs. Or PackageKit installs its package.
    Installing,
    Failed(Problem),
}

/// "42%", rounded down, so that 100% means done.
pub fn percent(fraction: f64) -> u32 {
    (fraction.clamp(0.0, 1.0) * 100.0).floor() as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shows_whole_percents_rounded_down() {
        assert_eq!(percent(0.0), 0);
        assert_eq!(percent(0.4299), 42);
        assert_eq!(percent(0.999), 99);
        assert_eq!(percent(1.0), 100);
        assert_eq!(percent(7.0), 100);
        assert_eq!(percent(f64::NAN), 0);
    }
}
