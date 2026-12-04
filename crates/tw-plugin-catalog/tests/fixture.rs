//! The fixture feed holds an entry for every state a row of "Discover
//! Plugins" can show. These tests pin which state each entry gets on each
//! kind of installation, so the fixture keeps covering them all.

use std::path::Path;

use serde_json::Value;
use tw_plugin_catalog::{
    Catalog, Host, Installation, PackageManager, Route, Runtime, Unavailable, Version,
};

const FIXTURE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/plugins-v1.json"
);

fn fixture() -> Catalog {
    let catalog = Catalog::parse(&std::fs::read(FIXTURE).unwrap()).unwrap();
    assert!(catalog.rejected.is_empty(), "{:?}", catalog.rejected);
    catalog
}

fn host(installation: Installation, architecture: &str) -> Host {
    Host {
        version: Version::parse("0.1.0").unwrap(),
        protocol_version: 1,
        architecture: architecture.into(),
        installation,
    }
}

fn describe(route: Result<Route, Unavailable>) -> String {
    match route {
        Ok(Route::Download(_)) => "download".into(),
        Ok(Route::FlatpakAddon { .. }) => "add-on".into(),
        Ok(Route::Package { manager, .. }) => format!("{manager:?}").to_lowercase(),
        Ok(Route::Aur { .. }) => "aur".into(),
        Err(Unavailable::NeedsNewerApp {
            min_host_version: Some(version),
        }) => format!("needs {version}"),
        Err(Unavailable::NeedsNewerApp {
            min_host_version: None,
        }) => "needs newer app".into(),
        Err(Unavailable::NeedsNewerPlugin) => "needs newer plugin".into(),
        Err(Unavailable::Architecture) => "not for arch".into(),
        Err(Unavailable::PackageForm) => "not for form".into(),
        Err(Unavailable::DownloadsDisabled) => "downloads off".into(),
        Err(Unavailable::UnsupportedSystem) => "no system".into(),
    }
}

#[test]
fn every_state_of_discover_plugins_has_an_entry() {
    let gnome51 = || Installation::FlatpakDownloads {
        runtime: Runtime::parse("org.gnome.Platform//51"),
    };
    let hosts = [
        host(gnome51(), "arm64"),
        host(gnome51(), "x64"),
        host(Installation::FlatpakAddons, "arm64"),
        host(Installation::Native(PackageManager::Apt), "arm64"),
        host(Installation::Native(PackageManager::Dnf), "arm64"),
        host(Installation::Native(PackageManager::Zypper), "arm64"),
        host(Installation::ArchLinux, "arm64"),
        host(Installation::Unsupported, "arm64"),
    ];
    let table: Vec<String> = fixture()
        .plugins
        .iter()
        .map(|entry| {
            let routes: Vec<String> = hosts.iter().map(|h| describe(entry.route(h))).collect();
            format!("{}: {}", entry.id, routes.join(" | "))
        })
        .collect();
    // Flatpak arm64 | Flatpak x64 | Flathub | apt | dnf | zypper | Arch | other
    let expected = [
        "com.typewhisper.parakeet: download | download | add-on | apt | dnf | zypper | aur | no system",
        "com.typewhisper.whisper-cpp: download | download | add-on | apt | dnf | zypper | aur | no system",
        "com.typewhisper.groq: download | download | add-on | apt | dnf | zypper | aur | no system",
        "com.typewhisper.openai-compatible: download | download | add-on | apt | dnf | zypper | aur | no system",
        "com.typewhisper.openai: download | download | add-on | apt | dnf | zypper | aur | no system",
        "com.typewhisper.openrouter: download | download | add-on | apt | dnf | zypper | aur | no system",
        "com.typewhisper.deepgram: download | download | downloads off | apt | dnf | zypper | aur | no system",
        "com.typewhisper.assemblyai: download | download | add-on | apt | dnf | zypper | aur | no system",
        "com.typewhisper.gladia: download | download | add-on | apt | dnf | zypper | aur | no system",
        "com.typewhisper.speechmatics: download | download | add-on | apt | dnf | zypper | aur | no system",
        "com.typewhisper.elevenlabs: download | download | add-on | apt | dnf | zypper | aur | no system",
        "com.typewhisper.voxtral: download | download | add-on | apt | dnf | zypper | aur | no system",
        "com.typewhisper.xai: download | download | add-on | apt | dnf | zypper | aur | no system",
        "com.typewhisper.claude: download | download | add-on | apt | dnf | zypper | aur | no system",
        "com.typewhisper.cerebras: download | download | add-on | apt | dnf | zypper | aur | no system",
        "com.typewhisper.cohere: download | download | add-on | apt | dnf | zypper | aur | no system",
        "com.typewhisper.gemini: download | download | add-on | apt | dnf | zypper | aur | no system",
        "com.typewhisper.filler-words: download | download | add-on | apt | dnf | zypper | aur | no system",
        "com.typewhisper.memory.file: download | download | add-on | not for form | not for form | not for form | not for form | no system",
        "com.typewhisper.webhook: download | download | add-on | apt | dnf | zypper | not for form | no system",
        "com.typewhisper.tts.supertonic: not for form | not for form | not for form | apt | dnf | zypper | aur | no system",
        "com.typewhisper.qwen3: not for arch | download | not for arch | not for arch | not for arch | not for arch | not for arch | not for arch",
        "com.typewhisper.canary: needs 1.0.0 | needs 1.0.0 | needs 1.0.0 | needs 1.0.0 | needs 1.0.0 | needs 1.0.0 | needs 1.0.0 | needs 1.0.0",
    ];
    assert_eq!(table, expected);
}

#[test]
fn whisper_has_an_update_for_the_plugin_in_this_repository() {
    let catalog = fixture();
    let whisper = catalog.get("com.typewhisper.whisper-cpp").unwrap();
    assert!(whisper.version > Version::parse("0.1.0").unwrap());
    let parakeet = catalog.get("com.typewhisper.parakeet").unwrap();
    assert_eq!(parakeet.version, Version::parse("0.1.0").unwrap());
}

#[test]
fn the_plugins_of_this_repository_match_their_manifests() {
    let catalog = fixture();
    let plugins = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins");
    let mut checked = 0;
    for folder in std::fs::read_dir(plugins).unwrap() {
        let text = std::fs::read_to_string(folder.unwrap().path().join("manifest.json")).unwrap();
        let manifest: Value = serde_json::from_str(&text).unwrap();
        let id = manifest["id"].as_str().unwrap();
        let entry = catalog.get(id).unwrap_or_else(|| panic!("{id} is missing"));
        assert_eq!(manifest["name"], entry.name.as_str(), "{id}");
        assert_eq!(
            serde_json::to_value(&entry.categories).unwrap(),
            manifest["categories"],
            "{id}"
        );
        assert_eq!(
            serde_json::to_value(entry.locality).unwrap(),
            manifest["locality"],
            "{id}"
        );
        assert_eq!(
            serde_json::to_value(&entry.supported_architectures).unwrap(),
            manifest["architectures"],
            "{id}"
        );
        assert_eq!(manifest["protocolVersion"], entry.protocol_version, "{id}");
        checked += 1;
    }
    assert_eq!(checked, 17);
}

#[test]
fn every_entry_speaks_german_too() {
    for entry in fixture().plugins {
        assert_ne!(
            entry.description_for("de_DE.UTF-8"),
            entry.description,
            "{}",
            entry.id
        );
        assert_eq!(entry.description_for("ja_JP.UTF-8"), entry.description);
    }
}
