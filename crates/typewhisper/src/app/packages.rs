//! Plugins as system packages, for an app that a distribution package
//! installed: PackageKit installs a plugin's package from TypeWhisper's
//! repository and removes it again, and the desktop asks for the password.
//!
//! The installer keeps track of each operation, so a package and a download
//! of the same plugin never run at once. Once PackageKit is done, the next
//! search of the engines finds the plugin in `/usr/lib/typewhisper/plugins`,
//! or no longer finds it, as after a download.

use std::rc::Rc;

use gtk::glib;
use tw_platform::i18n::tr_with;
use tw_platform::packagekit::{Failure, Filter, PackageKit, Progress};
use tw_plugin_catalog::REPOSITORY_KEYS;

use super::App;
use super::installer::{self, PackagePhase};
use crate::catalog::job::Problem;

/// Installs the package `package` of the catalog's plugin `id`, named
/// `name`, from its row.
pub(super) fn install(app: &Rc<App>, id: &str, name: &str, package: &str) {
    let Some(generation) = installer::begin_package(app, id, name) else {
        return;
    };
    let (id, name, package) = (id.to_owned(), name.to_owned(), package.to_owned());
    glib::spawn_future_local(glib::clone!(
        #[strong]
        app,
        async move {
            let phase = |progress: Progress| {
                let phase = match progress {
                    Progress::Authorizing => PackagePhase::Authorizing,
                    Progress::Waiting | Progress::Working(_) => PackagePhase::Working,
                };
                installer::package_phase(&app, &id, generation, phase);
            };
            match install_package(&package, phase).await {
                Ok(()) => installer::package_installed(&app, &id, &name, generation),
                Err(failure) => {
                    eprintln!("typewhisper: installing {package}: {failure}");
                    installer::package_failed(&app, &id, generation, problem(&failure));
                }
            }
        }
    ));
}

/// Finds the package and installs it. A package that is not there yet may
/// be in a repository set up since PackageKit last read the package lists,
/// so they are read once more. A repository key PackageKit asks about is
/// trusted only if it is TypeWhisper's.
async fn install_package(package: &str, mut progress: impl FnMut(Progress)) -> Result<(), Failure> {
    let kit = PackageKit::connect().await?;
    let names = [package];
    let mut found = kit.resolve(&names, Filter::Available).await?;
    if found.is_empty() {
        // Installed meanwhile, as from a terminal.
        if !kit.resolve(&names, Filter::Installed).await?.is_empty() {
            return Ok(());
        }
        kit.refresh(true, &mut progress).await?;
        found = kit.resolve(&names, Filter::Available).await?;
        if found.is_empty() {
            return Err(Failure::NotFound);
        }
    }
    match kit.install(&found, &mut progress).await {
        Err(Failure::KeyRequired(key)) if REPOSITORY_KEYS.iter().any(|k| key.is_key(k)) => {
            kit.trust_key(&key).await?;
            kit.install(&found, &mut progress).await
        }
        result => result,
    }
}

/// Removes the package `package` of the installed plugin `id`, named
/// `name`, from its page; with `data` also its models, settings and API key.
pub(super) fn uninstall(app: &Rc<App>, id: &str, name: &str, package: &str, data: bool) {
    if !installer::begin_package_removal(app, id, name) {
        return;
    }
    let (id, name, package) = (id.to_owned(), name.to_owned(), package.to_owned());
    glib::spawn_future_local(glib::clone!(
        #[strong]
        app,
        async move {
            match remove_package(&package).await {
                Ok(()) => installer::package_removed(&app, &id, &name, data),
                Err(failure) => {
                    eprintln!("typewhisper: removing {package}: {failure}");
                    installer::package_removal_failed(&app, &id);
                    if let Some(text) = removal_failure(&failure, &name) {
                        app.toast_long(&text);
                    }
                }
            }
        }
    ));
}

async fn remove_package(package: &str) -> Result<(), Failure> {
    let kit = PackageKit::connect().await?;
    let found = kit.resolve(&[package], Filter::Installed).await?;
    // Removed meanwhile, as from a terminal.
    if found.is_empty() {
        return Ok(());
    }
    kit.remove(&found, |_| {}).await
}

/// What a row says about a failed installation.
fn problem(failure: &Failure) -> Problem {
    match failure {
        Failure::NotAuthorized => Problem::NotAuthorized,
        Failure::Cancelled => Problem::Cancelled,
        Failure::Busy => Problem::Busy,
        Failure::NotFound => Problem::NotFound,
        Failure::Network(_) => Problem::Unreachable,
        Failure::Unavailable(_)
        | Failure::KeyRequired(_)
        | Failure::WouldRemove(_)
        | Failure::Failed(_) => Problem::PackageManager,
    }
}

/// What the toast says about a failed removal, if anything: a dismissed
/// password dialog needs no word.
fn removal_failure(failure: &Failure, plugin: &str) -> Option<String> {
    Some(match failure {
        Failure::NotAuthorized | Failure::Cancelled => return None,
        Failure::WouldRemove(others) => tr_with(
            "Uninstalling {plugin} would also remove {packages}. Remove it with your package manager.",
            &[("plugin", plugin), ("packages", &others.join(", "))],
        ),
        other => tr_with(
            "{plugin} could not be uninstalled: {error}",
            &[("plugin", plugin), ("error", &other.to_string())],
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_the_problem_a_row_shows() {
        assert_eq!(problem(&Failure::NotAuthorized), Problem::NotAuthorized);
        assert_eq!(problem(&Failure::Busy), Problem::Busy);
        assert_eq!(problem(&Failure::NotFound), Problem::NotFound);
        assert_eq!(
            problem(&Failure::Network("offline".into())),
            Problem::Unreachable
        );
        assert_eq!(
            problem(&Failure::Failed("conflict".into())),
            Problem::PackageManager
        );
    }

    #[test]
    fn says_nothing_when_the_password_was_not_given() {
        assert!(removal_failure(&Failure::NotAuthorized, "Groq").is_none());
        assert!(removal_failure(&Failure::Cancelled, "Groq").is_none());
        let text = removal_failure(&Failure::WouldRemove(vec!["typewhisper".into()]), "Groq");
        assert!(text.is_some_and(|t| t.contains("typewhisper")));
    }
}
