//! The rows of Discover Plugins: one for each plugin of the catalog that is
//! not installed, what it offers here, and the search and filters, as on
//! macOS. Installed plugins have their own pages instead.

use std::collections::{BTreeSet, HashMap};

use tw_plugin_catalog::{Catalog, Entry, Host, Locality, Route, Unavailable, Version};

/// What a row offers on its right.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Offer {
    /// The Flatpak add-on, through GNOME Software or Discover, or the
    /// command that installs it.
    AddOn { extension: String, command: String },
    /// The system package, which PackageKit installs.
    Package { name: String },
    /// The command for the package manager or the AUR helper.
    Command(String),
    /// A download into the plugin folder, which a later version brings.
    Download { size: u64 },
    /// The add-on is installed, and the app sees it once it starts again in
    /// a new sandbox.
    Restart,
    /// Why this installation cannot have the plugin.
    Unavailable(Unavailable),
    /// Why the managed settings do not let the user install it.
    Refused(String),
}

impl Offer {
    pub fn is_available(&self) -> bool {
        !matches!(self, Offer::Unavailable(_) | Offer::Refused(_))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Row {
    pub entry: Entry,
    pub offer: Offer,
}

/// What the rows depend on besides the catalog.
pub struct Context<'a> {
    pub host: &'a Host,
    /// The installed plugins' IDs and versions, whatever their origin.
    pub installed: &'a HashMap<String, Option<Version>>,
    /// Add-ons that a new sandbox has and this one does not.
    pub new_addons: &'a BTreeSet<String>,
    /// The app is a Flatpak of the user's own installation, so its add-ons
    /// belong there too.
    pub user_installation: bool,
    /// PackageKit installs packages here, so a package needs no terminal.
    pub package_kit: bool,
}

/// The rows for the plugins that are not installed, by name.
pub fn rows(catalog: &Catalog, context: &Context<'_>) -> Vec<Row> {
    let mut rows: Vec<Row> = catalog
        .plugins
        .iter()
        .filter(|entry| !context.installed.contains_key(&entry.id))
        .map(|entry| Row {
            offer: offer(entry, context),
            entry: entry.clone(),
        })
        .collect();
    rows.sort_by_cached_key(|row| (row.entry.name.to_lowercase(), row.entry.id.clone()));
    rows
}

fn offer(entry: &Entry, context: &Context<'_>) -> Offer {
    match entry.route(context.host) {
        Ok(Route::FlatpakAddon { extension }) if context.new_addons.contains(&extension) => {
            Offer::Restart
        }
        Ok(Route::FlatpakAddon { extension }) => Offer::AddOn {
            command: addon_command(&extension, context.user_installation),
            extension,
        },
        Ok(Route::Download(download)) => Offer::Download {
            size: download.size,
        },
        Ok(Route::Package { name, .. }) if context.package_kit => Offer::Package { name },
        Ok(route) => Offer::Command(route.command().unwrap_or_default()),
        Err(reason) => Offer::Unavailable(reason),
    }
}

/// The command that installs an add-on. Without a remote, Flatpak finds the
/// one that has it: Flathub, or TypeWhisper's own repository.
pub fn addon_command(extension: &str, user_installation: bool) -> String {
    if user_installation {
        format!("flatpak install --user {extension}")
    } else {
        format!("flatpak install {extension}")
    }
}

/// The installed plugins that the catalog has a newer version of, one this
/// installation can get, with that version.
pub fn updates(
    catalog: &Catalog,
    host: &Host,
    installed: &HashMap<String, Option<Version>>,
) -> Vec<(String, Version)> {
    let mut updates: Vec<(String, Version)> = installed
        .iter()
        .filter_map(|(id, version)| {
            let entry = catalog.get(id)?;
            let newer = version.as_ref().is_some_and(|v| entry.version > *v);
            (newer && entry.route(host).is_ok()).then(|| (id.clone(), entry.version.clone()))
        })
        .collect();
    updates.sort();
    updates
}

/// The numbers under the page's title, as on macOS.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Counts {
    pub installed: usize,
    pub updates: usize,
    /// Plugins this installation can get.
    pub available: usize,
}

pub fn counts(rows: &[Row], installed: usize, updates: usize) -> Counts {
    Counts {
        installed,
        updates,
        available: rows.iter().filter(|row| row.offer.is_available()).count(),
    }
}

/// Local & Cloud, Local or Cloud.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Hosting {
    #[default]
    All,
    Local,
    Cloud,
}

impl Hosting {
    /// A plugin with a server of the user's choice counts as both, as its
    /// badge "Local or Cloud" says.
    fn admits(self, locality: Locality) -> bool {
        match self {
            Hosting::All => true,
            Hosting::Local => locality != Locality::Cloud,
            Hosting::Cloud => locality != Locality::Local,
        }
    }
}

/// The macOS app's functions, in the order of its menu. `utility` is not
/// offered on macOS either.
pub const FUNCTIONS: &[&str] = &[
    "transcription",
    "llm",
    "tts",
    "post-processor",
    "file-automation",
    "action",
    "memory",
];

/// The search and the filters. None of it is saved, as on macOS.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Filter {
    pub query: String,
    /// Empty for all functions.
    pub functions: BTreeSet<String>,
    pub hosting: Hosting,
}

impl Filter {
    /// Whether the row shows. The search looks at the name, the
    /// description in the app's language, the author and the functions,
    /// in `title`'s words and the catalog's.
    pub fn matches(&self, row: &Row, description: &str, title: impl Fn(&str) -> String) -> bool {
        let entry = &row.entry;
        if !self.hosting.admits(entry.locality) {
            return false;
        }
        if !self.functions.is_empty()
            && !entry.categories.iter().any(|c| self.functions.contains(c))
        {
            return false;
        }
        let query = self.query.trim().to_lowercase();
        if query.is_empty() {
            return true;
        }
        let found = |text: &str| text.to_lowercase().contains(&query);
        found(&entry.name)
            || found(description)
            || found(&entry.author)
            || entry
                .categories
                .iter()
                .any(|category| found(category) || found(&title(category)))
    }

    /// Drops functions that the menu no longer offers, as on macOS.
    pub fn keep_functions(&mut self, offered: &[&str]) {
        self.functions.retain(|f| offered.contains(&f.as_str()));
    }
}

/// The functions the menu offers: those of the rows that `hosting` shows,
/// in the macOS app's order.
pub fn function_options(rows: &[Row], hosting: Hosting) -> Vec<&'static str> {
    FUNCTIONS
        .iter()
        .copied()
        .filter(|function| {
            rows.iter().any(|row| {
                hosting.admits(row.entry.locality)
                    && row.entry.categories.iter().any(|c| c == function)
            })
        })
        .collect()
}

/// A version as people read it: `1.0` for `1.0.0`, `0.4.1` as it is.
pub fn short_version(version: &Version) -> String {
    let parts = version.parts();
    let significant = parts.iter().rposition(|&n| n != 0).map_or(0, |i| i + 1);
    let shown: Vec<String> = parts
        .iter()
        .copied()
        .chain(std::iter::repeat(0))
        .take(significant.max(2))
        .map(|n| n.to_string())
        .collect();
    shown.join(".")
}

#[cfg(test)]
mod tests {
    use super::*;
    use tw_plugin_catalog::{Installation, PackageManager};

    const FIXTURE: &str = include_str!("../../../tw-plugin-catalog/tests/fixtures/plugins-v1.json");

    fn fixture() -> Catalog {
        Catalog::parse(FIXTURE.as_bytes()).unwrap()
    }

    fn host(installation: Installation) -> Host {
        Host {
            version: Version::parse("0.1.0").unwrap(),
            protocol_version: 1,
            architecture: "arm64".into(),
            installation,
        }
    }

    fn v(text: &str) -> Version {
        Version::parse(text).unwrap()
    }

    /// Four plugins of this repository, with Whisper one version behind.
    fn installed() -> HashMap<String, Option<Version>> {
        [
            ("com.typewhisper.parakeet", "0.1.0"),
            ("com.typewhisper.whisper-cpp", "0.1.0"),
            ("com.typewhisper.groq", "0.1.0"),
            ("com.typewhisper.openai-compatible", "0.1.0"),
        ]
        .into_iter()
        .map(|(id, version)| (id.to_owned(), Some(v(version))))
        .collect()
    }

    fn table(rows: &[Row]) -> Vec<String> {
        rows.iter()
            .map(|row| {
                let offer = match &row.offer {
                    Offer::AddOn { command, .. } => format!("add-on: {command}"),
                    Offer::Package { name } => format!("package: {name}"),
                    Offer::Command(command) => command.clone(),
                    Offer::Download { size } => format!("download {size}"),
                    Offer::Restart => "restart".into(),
                    Offer::Unavailable(reason) => format!("{reason:?}"),
                    Offer::Refused(reason) => reason.clone(),
                };
                format!("{}: {offer}", row.entry.name)
            })
            .collect()
    }

    #[test]
    fn a_flatpak_offers_addons_and_restarts_for_new_ones() {
        let catalog = fixture();
        let host = host(Installation::FlatpakAddons);
        let installed = installed();
        let new_addons = BTreeSet::from(["com.typewhisper.TypeWhisper.Plugin.Claude".to_owned()]);
        let context = Context {
            host: &host,
            installed: &installed,
            new_addons: &new_addons,
            user_installation: true,
            package_kit: false,
        };
        let rows = rows(&catalog, &context);
        assert_eq!(
            table(&rows),
            [
                "AssemblyAI: add-on: flatpak install --user com.typewhisper.TypeWhisper.Plugin.AssemblyAI",
                "Cerebras: add-on: flatpak install --user com.typewhisper.TypeWhisper.Plugin.Cerebras",
                "Claude: restart",
                "Cohere: add-on: flatpak install --user com.typewhisper.TypeWhisper.Plugin.Cohere",
                "Deepgram: DownloadsDisabled",
                "ElevenLabs: add-on: flatpak install --user com.typewhisper.TypeWhisper.Plugin.ElevenLabs",
                "File Memory: add-on: flatpak install --user com.typewhisper.TypeWhisper.Plugin.FileMemory",
                "Filler Words: add-on: flatpak install --user com.typewhisper.TypeWhisper.Plugin.FillerWords",
                "Gemini: add-on: flatpak install --user com.typewhisper.TypeWhisper.Plugin.Gemini",
                "Gladia: add-on: flatpak install --user com.typewhisper.TypeWhisper.Plugin.Gladia",
                "Mistral: add-on: flatpak install --user com.typewhisper.TypeWhisper.Plugin.Mistral",
                "NVIDIA Canary: NeedsNewerApp { min_host_version: Some(Version([1, 0, 0])) }",
                "OpenAI: add-on: flatpak install --user com.typewhisper.TypeWhisper.Plugin.OpenAI",
                "OpenRouter: add-on: flatpak install --user com.typewhisper.TypeWhisper.Plugin.OpenRouter",
                "Qwen3 ASR: Architecture",
                "Speechmatics: add-on: flatpak install --user com.typewhisper.TypeWhisper.Plugin.Speechmatics",
                "Supertonic: PackageForm",
                "Webhook: add-on: flatpak install --user com.typewhisper.TypeWhisper.Plugin.Webhook",
                "xAI / Grok: add-on: flatpak install --user com.typewhisper.TypeWhisper.Plugin.XAI",
            ]
        );
        assert_eq!(
            counts(&rows, installed.len(), 1),
            Counts {
                installed: 4,
                updates: 1,
                available: 15
            }
        );
    }

    #[test]
    fn natively_every_row_has_a_command() {
        let catalog = fixture();
        let installed = installed();
        let none = BTreeSet::new();
        let dnf = host(Installation::Native(PackageManager::Dnf));
        let context = Context {
            host: &dnf,
            installed: &installed,
            new_addons: &none,
            user_installation: false,
            package_kit: false,
        };
        let rows = rows(&catalog, &context);
        let offers: Vec<_> = rows.iter().map(|r| r.offer.clone()).collect();
        assert_eq!(
            offers[..7],
            [
                Offer::Command("sudo dnf install typewhisper-plugin-assemblyai".into()),
                Offer::Command("sudo dnf install typewhisper-plugin-cerebras".into()),
                Offer::Command("sudo dnf install typewhisper-plugin-claude".into()),
                Offer::Command("sudo dnf install typewhisper-plugin-cohere".into()),
                Offer::Command("sudo dnf install typewhisper-plugin-deepgram".into()),
                Offer::Command("sudo dnf install typewhisper-plugin-elevenlabs".into()),
                Offer::Unavailable(Unavailable::PackageForm),
            ]
        );
        assert_eq!(rows[6].entry.name, "File Memory");
        let arch = host(Installation::ArchLinux);
        let context = Context {
            host: &arch,
            ..context
        };
        let webhook = rows_named(&catalog, &context, "Webhook");
        assert_eq!(webhook.offer, Offer::Unavailable(Unavailable::PackageForm));
        let gemini = rows_named(&catalog, &context, "Gemini");
        assert_eq!(
            gemini.offer,
            Offer::Command("paru -S typewhisper-plugin-gemini".into())
        );
    }

    #[test]
    fn with_packagekit_packages_install_from_the_row() {
        let catalog = fixture();
        let installed = installed();
        let none = BTreeSet::new();
        let apt = host(Installation::Native(PackageManager::Apt));
        let context = Context {
            host: &apt,
            installed: &installed,
            new_addons: &none,
            user_installation: false,
            package_kit: true,
        };
        let claude = rows_named(&catalog, &context, "Claude");
        assert_eq!(
            claude.offer,
            Offer::Package {
                name: "typewhisper-plugin-claude".into()
            }
        );
        // The AUR has no PackageKit way.
        let arch = host(Installation::ArchLinux);
        let context = Context {
            host: &arch,
            ..context
        };
        let gemini = rows_named(&catalog, &context, "Gemini");
        assert_eq!(
            gemini.offer,
            Offer::Command("paru -S typewhisper-plugin-gemini".into())
        );
    }

    fn rows_named(catalog: &Catalog, context: &Context<'_>, name: &str) -> Row {
        rows(catalog, context)
            .into_iter()
            .find(|row| row.entry.name == name)
            .unwrap()
    }

    #[test]
    fn counts_updates_only_where_this_installation_gets_them() {
        let catalog = fixture();
        let installed = installed();
        let flathub = host(Installation::FlatpakAddons);
        assert_eq!(
            updates(&catalog, &flathub, &installed),
            [("com.typewhisper.whisper-cpp".to_owned(), v("0.2.0"))]
        );
        // The same version, an unknown version, and a plugin the catalog lacks.
        let mut same = installed.clone();
        same.insert("com.typewhisper.whisper-cpp".into(), Some(v("0.2")));
        same.insert("com.typewhisper.groq".into(), None);
        same.insert("org.example.own".into(), Some(v("0.0.1")));
        assert!(updates(&catalog, &flathub, &same).is_empty());
        // No system packages for this system: no update either.
        let other = host(Installation::Unsupported);
        assert!(updates(&catalog, &other, &installed).is_empty());
    }

    #[test]
    fn filters_by_hosting_function_and_search() {
        let catalog = fixture();
        let empty = HashMap::new();
        let none = BTreeSet::new();
        let flathub = host(Installation::FlatpakAddons);
        let context = Context {
            host: &flathub,
            installed: &empty,
            new_addons: &none,
            user_installation: false,
            package_kit: false,
        };
        let rows = rows(&catalog, &context);
        let title = |category: &str| match category {
            "post-processor" => "Nachbearbeitung".to_owned(),
            other => other.to_owned(),
        };
        let shown = |filter: &Filter, language: &str| -> Vec<String> {
            rows.iter()
                .filter(|row| filter.matches(row, row.entry.description_for(language), title))
                .map(|row| row.entry.name.clone())
                .collect()
        };
        let local = Filter {
            hosting: Hosting::Local,
            ..Filter::default()
        };
        // OpenAI Compatible and Webhook have a server of the user's choice.
        assert_eq!(
            shown(&local, "en"),
            [
                "File Memory",
                "Filler Words",
                "NVIDIA Canary",
                "NVIDIA Parakeet",
                "OpenAI Compatible",
                "Qwen3 ASR",
                "Supertonic",
                "Webhook",
                "Whisper"
            ]
        );
        let cloud_llm = Filter {
            hosting: Hosting::Cloud,
            functions: BTreeSet::from(["llm".to_owned(), "tts".to_owned()]),
            ..Filter::default()
        };
        assert_eq!(
            shown(&cloud_llm, "en"),
            [
                "Cerebras",
                "Claude",
                "Gemini",
                "Groq",
                "Mistral",
                "OpenAI",
                "OpenAI Compatible",
                "OpenRouter",
                "xAI / Grok"
            ]
        );
        let search = |query: &str| Filter {
            query: query.into(),
            ..Filter::default()
        };
        // The description in the app's language, not the English one.
        assert_eq!(shown(&search("  52 SPRACHEN "), "de"), ["Qwen3 ASR"]);
        assert!(shown(&search("52 sprachen"), "en").is_empty());
        assert_eq!(shown(&search("52 languages"), "en"), ["Qwen3 ASR"]);
        // Functions in the app's words and the catalog's; the author.
        assert_eq!(shown(&search("nachbearb"), "de"), ["Filler Words"]);
        assert_eq!(shown(&search("post-proc"), "de"), ["Filler Words"]);
        assert_eq!(shown(&search("typewhisper"), "en").len(), 23);
        assert_eq!(shown(&search("anthropic"), "en"), ["Claude"]);
    }

    #[test]
    fn offers_the_functions_the_rows_have() {
        let catalog = fixture();
        let empty = HashMap::new();
        let none = BTreeSet::new();
        let flathub = host(Installation::FlatpakAddons);
        let context = Context {
            host: &flathub,
            installed: &empty,
            new_addons: &none,
            user_installation: false,
            package_kit: false,
        };
        let rows = rows(&catalog, &context);
        assert_eq!(
            function_options(&rows, Hosting::All),
            [
                "transcription",
                "llm",
                "tts",
                "post-processor",
                "action",
                "memory"
            ]
        );
        assert_eq!(
            function_options(&rows, Hosting::Cloud),
            ["transcription", "llm", "action"]
        );
        let mut filter = Filter {
            functions: BTreeSet::from(["memory".to_owned(), "llm".to_owned()]),
            ..Filter::default()
        };
        filter.keep_functions(&function_options(&rows, Hosting::Cloud));
        assert_eq!(filter.functions, BTreeSet::from(["llm".to_owned()]));
    }

    #[test]
    fn sorts_by_name_without_case() {
        let mut catalog = fixture();
        catalog.plugins[0].name = "aardvark".into();
        let empty = HashMap::new();
        let none = BTreeSet::new();
        let flathub = host(Installation::FlatpakAddons);
        let context = Context {
            host: &flathub,
            installed: &empty,
            new_addons: &none,
            user_installation: false,
            package_kit: false,
        };
        let names: Vec<String> = rows(&catalog, &context)
            .into_iter()
            .map(|row| row.entry.name)
            .collect();
        assert_eq!(names[..3], ["aardvark", "AssemblyAI", "Cerebras"]);
    }

    #[test]
    fn shortens_versions_as_people_write_them() {
        assert_eq!(short_version(&v("1.0.0")), "1.0");
        assert_eq!(short_version(&v("0.4.0")), "0.4");
        assert_eq!(short_version(&v("0.4.1")), "0.4.1");
        assert_eq!(short_version(&v("2")), "2.0");
        assert_eq!(short_version(&v("0.0.0.3")), "0.0.0.3");
        assert_eq!(short_version(&v("0")), "0.0");
    }

    #[test]
    fn installs_addons_where_the_app_is() {
        assert_eq!(
            addon_command("com.typewhisper.TypeWhisper.Plugin.Groq", true),
            "flatpak install --user com.typewhisper.TypeWhisper.Plugin.Groq"
        );
        assert_eq!(
            addon_command("com.typewhisper.TypeWhisper.Plugin.Groq", false),
            "flatpak install com.typewhisper.TypeWhisper.Plugin.Groq"
        );
    }
}
