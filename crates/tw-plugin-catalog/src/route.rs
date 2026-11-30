//! Which way this installation of the app can install a catalog entry, or
//! why it cannot.

use crate::feed::{Download, Entry};
use crate::system::{Installation, PackageManager};
use crate::version::Version;

/// The app that asks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Host {
    /// The app's version, `CARGO_PKG_VERSION`.
    pub version: Version,
    /// The plugin protocol the app speaks.
    pub protocol_version: u32,
    /// The catalog's name for this computer's architecture, see
    /// [`crate::current_architecture`].
    pub architecture: String,
    pub installation: Installation,
}

/// How to install a plugin here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Route {
    /// Download the ZIP, check its size and SHA-256 and unpack it into the
    /// user's plugin folder.
    Download(Download),
    /// Install the Flatpak add-on through the software centre, then restart
    /// the app in a new sandbox.
    FlatpakAddon { extension: String },
    /// Install the system package through PackageKit, or show the package
    /// manager's command where PackageKit is missing.
    Package {
        name: String,
        manager: PackageManager,
    },
    /// Show the command that builds the package from the AUR.
    Aur { name: String },
}

impl Route {
    /// What the user can run in a terminal instead, for the package routes.
    pub fn command(&self) -> Option<String> {
        match self {
            Route::Package { name, manager } => Some(manager.install_command(name)),
            Route::Aur { name } => Some(format!("paru -S {name}")),
            Route::Download(_) | Route::FlatpakAddon { .. } => None,
        }
    }
}

/// Why this installation cannot install a plugin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unavailable {
    /// The plugin needs a newer app: its `minHostVersion` when that is the
    /// reason, otherwise a newer plugin protocol or Flatpak runtime.
    NeedsNewerApp { min_host_version: Option<Version> },
    /// The plugin speaks an older protocol than the app.
    NeedsNewerPlugin,
    /// There is no build for this computer's architecture.
    Architecture,
    /// There is no build for this kind of installation: no Flatpak download
    /// or add-on, or no package in this distribution's format.
    PackageForm,
    /// The plugin has only a Flatpak download, and this build of the app
    /// downloads no plugins.
    DownloadsDisabled,
    /// TypeWhisper publishes no packages for this distribution.
    UnsupportedSystem,
}

impl Entry {
    /// Picks the way to install this plugin on `host`. The checks run in a
    /// fixed order, so every entry gets the first reason that applies.
    pub fn route(&self, host: &Host) -> Result<Route, Unavailable> {
        if self.min_host_version > host.version {
            return Err(Unavailable::NeedsNewerApp {
                min_host_version: Some(self.min_host_version.clone()),
            });
        }
        if self.protocol_version > host.protocol_version {
            return Err(Unavailable::NeedsNewerApp {
                min_host_version: None,
            });
        }
        if self.protocol_version < host.protocol_version {
            return Err(Unavailable::NeedsNewerPlugin);
        }
        if !self.supported_architectures.contains(&host.architecture) {
            return Err(Unavailable::Architecture);
        }
        match &host.installation {
            Installation::FlatpakDownloads { runtime } => {
                let flatpak = self.flatpak.as_ref();
                let download = flatpak.and_then(|f| f.downloads.get(&host.architecture));
                let built_for = flatpak.and_then(|f| f.runtime.as_ref());
                let runs =
                    matches!((runtime, built_for), (Some(app), Some(built)) if app.runs(built));
                if let Some(download) = download
                    && runs
                {
                    return Ok(Route::Download(download.clone()));
                }
                // An add-on also reaches this build, through the software centre.
                if let Some(extension) = flatpak.and_then(|f| f.extension.clone()) {
                    return Ok(Route::FlatpakAddon { extension });
                }
                if download.is_some() {
                    return Err(match (runtime, built_for) {
                        // The same runtime, but a newer branch than the app's.
                        (Some(app), Some(built)) if app.id() == built.id() => {
                            Unavailable::NeedsNewerApp {
                                min_host_version: None,
                            }
                        }
                        _ => Unavailable::PackageForm,
                    });
                }
                if flatpak.is_some_and(|f| !f.downloads.is_empty()) {
                    return Err(Unavailable::Architecture);
                }
                Err(Unavailable::PackageForm)
            }
            Installation::FlatpakAddons => {
                let flatpak = self.flatpak.as_ref();
                if let Some(extension) = flatpak.and_then(|f| f.extension.clone()) {
                    Ok(Route::FlatpakAddon { extension })
                } else if flatpak.is_some_and(|f| !f.downloads.is_empty()) {
                    Err(Unavailable::DownloadsDisabled)
                } else {
                    Err(Unavailable::PackageForm)
                }
            }
            Installation::Native(manager) => match self.package_in(manager.format()) {
                Some(name) => Ok(Route::Package {
                    name,
                    manager: *manager,
                }),
                None => Err(Unavailable::PackageForm),
            },
            Installation::ArchLinux => match self.package_in("aur") {
                Some(name) => Ok(Route::Aur { name }),
                None => Err(Unavailable::PackageForm),
            },
            Installation::Unsupported => Err(Unavailable::UnsupportedSystem),
        }
    }

    fn package_in(&self, format: &str) -> Option<String> {
        self.package
            .as_ref()
            .filter(|p| p.formats.iter().any(|f| f == format))
            .map(|p| p.name.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::feed::Catalog;
    use crate::system::Runtime;
    use serde_json::{Value, json};

    fn entry(change: impl FnOnce(&mut Value)) -> Entry {
        let mut value = json!({
            "id": "com.typewhisper.groq",
            "name": "Groq",
            "version": "0.1.0",
            "minHostVersion": "0.1.0",
            "protocolVersion": 1,
            "author": "TypeWhisper",
            "description": "Cloud transcription.",
            "categories": ["transcription"],
            "locality": "cloud",
            "platforms": ["linux"],
            "supportedArchitectures": ["x64", "arm64"],
            "flatpak": {
                "extension": "com.typewhisper.TypeWhisper.Plugin.Groq",
                "runtime": "org.gnome.Platform//51",
                "downloads": {
                    "x64": {
                        "url": "https://github.com/TypeWhisper/typewhisper-linux/releases/download/plugin-groq-v0.1.0/x64.zip",
                        "sha256": "1".repeat(64),
                        "size": 100
                    },
                    "arm64": {
                        "url": "https://github.com/TypeWhisper/typewhisper-linux/releases/download/plugin-groq-v0.1.0/arm64.zip",
                        "sha256": "2".repeat(64),
                        "size": 200
                    }
                }
            },
            "package": {"name": "typewhisper-plugin-groq", "formats": ["deb", "rpm", "aur"]}
        });
        change(&mut value);
        let feed = json!({"schemaVersion": 1, "plugins": [value]});
        let catalog = Catalog::parse(&serde_json::to_vec(&feed).unwrap()).unwrap();
        assert!(catalog.rejected.is_empty(), "{:?}", catalog.rejected);
        catalog.plugins.into_iter().next().unwrap()
    }

    fn host(installation: Installation) -> Host {
        Host {
            version: Version::parse("0.3.0").unwrap(),
            protocol_version: 1,
            architecture: "arm64".into(),
            installation,
        }
    }

    fn flatpak(branch: &str) -> Host {
        host(Installation::FlatpakDownloads {
            runtime: Runtime::parse(&format!("org.gnome.Platform//{branch}")),
        })
    }

    fn every_installation() -> Vec<Host> {
        vec![
            flatpak("51"),
            host(Installation::FlatpakAddons),
            host(Installation::Native(PackageManager::Apt)),
            host(Installation::Native(PackageManager::Dnf)),
            host(Installation::Native(PackageManager::Zypper)),
            host(Installation::ArchLinux),
            host(Installation::Unsupported),
        ]
    }

    #[test]
    fn each_installation_takes_its_own_route() {
        let groq = entry(|_| {});
        let routes: Vec<_> = every_installation().iter().map(|h| groq.route(h)).collect();
        let arm64 = groq.flatpak.as_ref().unwrap().downloads["arm64"].clone();
        let package = |manager| Route::Package {
            name: "typewhisper-plugin-groq".into(),
            manager,
        };
        assert_eq!(
            routes,
            [
                Ok(Route::Download(arm64)),
                Ok(Route::FlatpakAddon {
                    extension: "com.typewhisper.TypeWhisper.Plugin.Groq".into()
                }),
                Ok(package(PackageManager::Apt)),
                Ok(package(PackageManager::Dnf)),
                Ok(package(PackageManager::Zypper)),
                Ok(Route::Aur {
                    name: "typewhisper-plugin-groq".into()
                }),
                Err(Unavailable::UnsupportedSystem),
            ]
        );
        let mut x64 = flatpak("51");
        x64.architecture = "x64".into();
        assert_eq!(
            groq.route(&x64).unwrap(),
            Route::Download(groq.flatpak.as_ref().unwrap().downloads["x64"].clone())
        );
    }

    #[test]
    fn a_too_old_app_comes_first() {
        let newer = entry(|e| {
            e["minHostVersion"] = json!("0.4");
            e["supportedArchitectures"] = json!(["x64"]);
            e["flatpak"]["downloads"]
                .as_object_mut()
                .unwrap()
                .remove("arm64");
        });
        for host in every_installation() {
            assert_eq!(
                newer.route(&host),
                Err(Unavailable::NeedsNewerApp {
                    min_host_version: Version::parse("0.4.0").ok()
                })
            );
        }
        let same = entry(|e| e["minHostVersion"] = json!("0.3"));
        assert!(same.route(&flatpak("51")).is_ok());
    }

    #[test]
    fn the_plugin_protocol_must_match() {
        let newer = entry(|e| e["protocolVersion"] = json!(2));
        assert_eq!(
            newer.route(&flatpak("51")),
            Err(Unavailable::NeedsNewerApp {
                min_host_version: None
            })
        );
        let mut protocol_two = flatpak("51");
        protocol_two.protocol_version = 2;
        assert_eq!(
            entry(|_| {}).route(&protocol_two),
            Err(Unavailable::NeedsNewerPlugin)
        );
    }

    #[test]
    fn an_architecture_left_out_blocks_every_route() {
        let x64_only = entry(|e| {
            e["supportedArchitectures"] = json!(["x64"]);
            e["flatpak"]["downloads"]
                .as_object_mut()
                .unwrap()
                .remove("arm64");
        });
        for host in every_installation() {
            assert_eq!(x64_only.route(&host), Err(Unavailable::Architecture));
        }
    }

    #[test]
    fn a_flatpak_without_a_download_for_it_falls_back_to_the_addon() {
        let no_arm_zip = |extension: bool| {
            entry(|e| {
                e["flatpak"]["downloads"]
                    .as_object_mut()
                    .unwrap()
                    .remove("arm64");
                if !extension {
                    e["flatpak"].as_object_mut().unwrap().remove("extension");
                }
            })
        };
        assert!(matches!(
            no_arm_zip(true).route(&flatpak("51")),
            Ok(Route::FlatpakAddon { .. })
        ));
        assert_eq!(
            no_arm_zip(false).route(&flatpak("51")),
            Err(Unavailable::Architecture)
        );
        // Packages do not depend on the Flatpak downloads.
        assert!(
            no_arm_zip(false)
                .route(&host(Installation::Native(PackageManager::Apt)))
                .is_ok()
        );
    }

    #[test]
    fn downloads_need_the_apps_runtime_or_an_older_one() {
        let built_for = |runtime: &str, extension: bool| {
            entry(|e| {
                e["flatpak"]["runtime"] = json!(runtime);
                if !extension {
                    e["flatpak"].as_object_mut().unwrap().remove("extension");
                }
            })
        };
        let older = built_for("org.gnome.Platform//50", false);
        assert!(matches!(
            older.route(&flatpak("51")),
            Ok(Route::Download(_))
        ));
        let newer = built_for("org.gnome.Platform//52", false);
        assert_eq!(
            newer.route(&flatpak("51")),
            Err(Unavailable::NeedsNewerApp {
                min_host_version: None
            })
        );
        assert!(matches!(
            newer.route(&flatpak("52")),
            Ok(Route::Download(_))
        ));
        assert!(matches!(
            built_for("org.gnome.Platform//52", true).route(&flatpak("51")),
            Ok(Route::FlatpakAddon { .. })
        ));
        let other = built_for("org.kde.Platform//6.9", false);
        assert_eq!(other.route(&flatpak("51")), Err(Unavailable::PackageForm));
        // An app that cannot tell its runtime takes no downloads.
        let unknown = host(Installation::FlatpakDownloads { runtime: None });
        assert_eq!(older.route(&unknown), Err(Unavailable::PackageForm));
        assert!(matches!(
            built_for("org.gnome.Platform//51", true).route(&unknown),
            Ok(Route::FlatpakAddon { .. })
        ));
    }

    #[test]
    fn the_flathub_build_only_takes_addons() {
        let download_only = entry(|e| {
            e["flatpak"].as_object_mut().unwrap().remove("extension");
        });
        assert_eq!(
            download_only.route(&host(Installation::FlatpakAddons)),
            Err(Unavailable::DownloadsDisabled)
        );
        assert!(matches!(
            download_only.route(&flatpak("51")),
            Ok(Route::Download(_))
        ));
        let addon_only = entry(|e| {
            e["flatpak"] = json!({"extension": "com.typewhisper.TypeWhisper.Plugin.Groq"});
        });
        assert!(matches!(
            addon_only.route(&flatpak("51")),
            Ok(Route::FlatpakAddon { .. })
        ));
        assert!(matches!(
            addon_only.route(&host(Installation::FlatpakAddons)),
            Ok(Route::FlatpakAddon { .. })
        ));
    }

    #[test]
    fn a_missing_part_means_no_build_for_that_package_form() {
        let packages_only = entry(|e| {
            e.as_object_mut().unwrap().remove("flatpak");
        });
        assert_eq!(
            packages_only.route(&flatpak("51")),
            Err(Unavailable::PackageForm)
        );
        assert_eq!(
            packages_only.route(&host(Installation::FlatpakAddons)),
            Err(Unavailable::PackageForm)
        );
        let flatpak_only = entry(|e| {
            e.as_object_mut().unwrap().remove("package");
        });
        for installation in [
            Installation::Native(PackageManager::Apt),
            Installation::Native(PackageManager::Dnf),
            Installation::ArchLinux,
        ] {
            assert_eq!(
                flatpak_only.route(&host(installation)),
                Err(Unavailable::PackageForm)
            );
        }
        let deb_only = entry(|e| e["package"]["formats"] = json!(["deb"]));
        assert!(
            deb_only
                .route(&host(Installation::Native(PackageManager::Apt)))
                .is_ok()
        );
        for installation in [
            Installation::Native(PackageManager::Dnf),
            Installation::Native(PackageManager::Zypper),
            Installation::ArchLinux,
        ] {
            assert_eq!(
                deb_only.route(&host(installation)),
                Err(Unavailable::PackageForm)
            );
        }
    }

    #[test]
    fn package_routes_have_a_command() {
        let groq = entry(|_| {});
        let commands: Vec<_> = every_installation()
            .iter()
            .map(|h| groq.route(h).ok().and_then(|r| r.command()))
            .collect();
        assert_eq!(
            commands,
            [
                None,
                None,
                Some("sudo apt install typewhisper-plugin-groq".into()),
                Some("sudo dnf install typewhisper-plugin-groq".into()),
                Some("sudo zypper install typewhisper-plugin-groq".into()),
                Some("paru -S typewhisper-plugin-groq".into()),
                None,
            ]
        );
    }
}
