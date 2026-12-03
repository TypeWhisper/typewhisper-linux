//! Checks a plugin feed before it is published.
//!
//! ```text
//! cargo run -p tw-plugin-catalog --example check_feed -- <feed.json> [<published.json>]
//! ```
//!
//! Fails when the app would refuse the feed or drop any of its entries. Given
//! the feed that is online now, it also fails when the new feed leaves out a
//! published plugin, lowers a plugin's version, or changes a published version
//! in place: the app only offers a higher version as an update, and a release
//! whose files change under the same version no longer matches the checksums
//! that some users already downloaded against. Only the ways to install a
//! published version may change, as its system package or Flathub add-on can
//! come after the release.

use std::collections::HashSet;
use std::process::ExitCode;

use tw_plugin_catalog::{Catalog, Entry};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (path, published_path) = match args.as_slice() {
        [path] => (path, None),
        [path, published] => (path, Some(published)),
        _ => {
            eprintln!("usage: check_feed <feed.json> [<published-feed.json>]");
            return ExitCode::from(2);
        }
    };
    let feed = match read(path) {
        Ok(feed) => feed,
        Err(error) => {
            eprintln!("{path}: {error}");
            return ExitCode::FAILURE;
        }
    };
    let mut problems: Vec<String> = feed.rejected.iter().map(ToString::to_string).collect();
    if let Some(published_path) = published_path {
        match read(published_path) {
            Ok(published) => problems.extend(compare(&feed, &published)),
            Err(error) => {
                eprintln!("{published_path}: {error}");
                return ExitCode::FAILURE;
            }
        }
    }
    if problems.is_empty() {
        println!("{path}: {} plugins, none rejected", feed.plugins.len());
        ExitCode::SUCCESS
    } else {
        for problem in &problems {
            eprintln!("{path}: {problem}");
        }
        ExitCode::FAILURE
    }
}

fn read(path: &str) -> Result<Catalog, String> {
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    Catalog::parse(&bytes).map_err(|e| e.to_string())
}

/// What a new feed must not do to the published one.
fn compare(feed: &Catalog, published: &Catalog) -> Vec<String> {
    let mut problems = Vec::new();
    let ids: HashSet<&str> = feed
        .plugins
        .iter()
        .map(|entry| entry.id.as_str())
        .chain(feed.rejected.iter().filter_map(|e| e.id.as_deref()))
        .collect();
    let published_ids = published
        .plugins
        .iter()
        .map(|entry| entry.id.as_str())
        .chain(published.rejected.iter().filter_map(|e| e.id.as_deref()));
    for id in published_ids {
        if !ids.contains(id) {
            problems.push(format!("{id} is published but missing from the new feed"));
        }
    }
    for old in &published.plugins {
        let Some(new) = feed.get(&old.id) else {
            continue;
        };
        if new.version < old.version {
            problems.push(format!(
                "{} would go down from version {} to {}",
                old.id, old.version, new.version
            ));
        } else if new.version == old.version && files_and_needs(new) != files_and_needs(old) {
            problems.push(format!(
                "{} {} is published with other contents; raise the version in its manifest.json",
                old.id, old.version
            ));
        }
    }
    problems
}

/// The entry without its system package and Flathub add-on, which may
/// follow a release.
fn files_and_needs(entry: &Entry) -> Entry {
    let mut entry = entry.clone();
    entry.package = None;
    if let Some(flatpak) = &mut entry.flatpak {
        flatpak.extension = None;
    }
    entry
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn entry(version: &str, size: u64) -> Value {
        json!({
            "id": "com.typewhisper.groq",
            "name": "Groq",
            "version": version,
            "minHostVersion": "0.1.0",
            "protocolVersion": 1,
            "author": "TypeWhisper",
            "description": "Cloud speech recognition with Whisper on Groq",
            "categories": ["transcription"],
            "locality": "cloud",
            "platforms": ["linux"],
            "supportedArchitectures": ["x64"],
            "flatpak": {
                "runtime": "org.gnome.Platform//51",
                "downloads": {"x64": {
                    "url": format!("https://github.com/TypeWhisper/typewhisper-linux/releases/download/plugin-groq-v{version}/com.typewhisper.groq-{version}-flatpak-gnome51-x64.zip"),
                    "sha256": "a".repeat(64),
                    "size": size
                }}
            }
        })
    }

    fn catalog(plugins: Vec<Value>) -> Catalog {
        let json = json!({"schemaVersion": 1, "plugins": plugins});
        Catalog::parse(&serde_json::to_vec(&json).unwrap()).unwrap()
    }

    #[test]
    fn a_higher_version_or_an_unchanged_entry_passes() {
        let published = catalog(vec![entry("0.1.0", 10)]);
        assert!(compare(&catalog(vec![entry("0.2.0", 20)]), &published).is_empty());
        assert!(compare(&catalog(vec![entry("0.1.0", 10)]), &published).is_empty());
        assert!(compare(&catalog(vec![entry("0.1.0", 10)]), &catalog(vec![])).is_empty());
    }

    #[test]
    fn a_lower_version_fails() {
        let problems = compare(
            &catalog(vec![entry("0.1.0", 10)]),
            &catalog(vec![entry("0.1.1", 10)]),
        );
        assert_eq!(
            problems,
            ["com.typewhisper.groq would go down from version 0.1.1 to 0.1.0"]
        );
    }

    #[test]
    fn the_same_version_with_other_files_fails() {
        let problems = compare(
            &catalog(vec![entry("0.1.0", 11)]),
            &catalog(vec![entry("0.1.0", 10)]),
        );
        assert_eq!(
            problems,
            [
                "com.typewhisper.groq 0.1.0 is published with other contents; raise the version in its manifest.json"
            ]
        );
    }

    #[test]
    fn a_package_or_an_addon_may_follow_the_release() {
        let mut later = entry("0.1.0", 10);
        later["package"] = json!({"name": "typewhisper-plugin-groq", "formats": ["deb", "rpm"]});
        later["flatpak"]["extension"] = json!("com.typewhisper.TypeWhisper.Plugin.Groq");
        let published = catalog(vec![entry("0.1.0", 10)]);
        assert!(compare(&catalog(vec![later.clone()]), &published).is_empty());
        // The files still may not change.
        later["flatpak"]["downloads"]["x64"]["size"] = json!(11);
        assert_eq!(compare(&catalog(vec![later]), &published).len(), 1);
    }

    #[test]
    fn a_published_plugin_must_stay() {
        let problems = compare(&catalog(vec![]), &catalog(vec![entry("0.1.0", 10)]));
        assert_eq!(
            problems,
            ["com.typewhisper.groq is published but missing from the new feed"]
        );
    }
}
