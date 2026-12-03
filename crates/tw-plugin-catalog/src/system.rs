//! What kind of installation the app is: Flatpak with or without plugin
//! downloads, a native package on a distribution family, or something else.
//!
//! [`Installation::detect`] only looks at its inputs, so tests can describe
//! any system. [`SystemFacts::read`] collects the inputs on the running one.

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::feed::is_flatpak_id_part;

/// What the app knows about where it runs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SystemFacts {
    /// Contents of `/.flatpak-info`, which exists only inside a Flatpak sandbox.
    pub flatpak_info: Option<String>,
    /// Contents of `/etc/os-release`, or of `/usr/lib/os-release` without it.
    pub os_release: Option<String>,
    /// Whether this build may download plugins (Cargo feature `plugin-downloads`).
    pub downloads_enabled: bool,
}

impl SystemFacts {
    /// Reads the files of the running system.
    pub fn read(downloads_enabled: bool) -> Self {
        let read = |path: &str| std::fs::read_to_string(path).ok();
        Self {
            flatpak_info: read("/.flatpak-info"),
            os_release: read("/etc/os-release").or_else(|| read("/usr/lib/os-release")),
            downloads_enabled,
        }
    }
}

/// How plugins reach this installation of the app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Installation {
    /// A Flatpak that downloads plugins into its data folder, the default
    /// build. `runtime` is the one it runs on, if `/.flatpak-info` names it.
    FlatpakDownloads { runtime: Option<Runtime> },
    /// A Flatpak built without plugin downloads, as for Flathub. Plugins come
    /// as Flatpak add-ons.
    FlatpakAddons,
    /// A native install on a distribution TypeWhisper publishes packages for.
    Native(PackageManager),
    /// Arch Linux or a distribution based on it: plugins come from the AUR.
    ArchLinux,
    /// A native install anywhere else.
    Unsupported,
}

impl Installation {
    /// What removes a plugin's system package in a terminal, where the
    /// installation has a package manager for it.
    pub fn remove_command(&self, package: &str) -> Option<String> {
        match self {
            Installation::Native(manager) => Some(manager.remove_command(package)),
            Installation::ArchLinux => Some(format!("sudo pacman -R {package}")),
            _ => None,
        }
    }

    pub fn detect(facts: &SystemFacts) -> Self {
        if let Some(info) = &facts.flatpak_info {
            return if facts.downloads_enabled {
                Installation::FlatpakDownloads {
                    runtime: Runtime::from_flatpak_info(info),
                }
            } else {
                Installation::FlatpakAddons
            };
        }
        let Some(os_release) = &facts.os_release else {
            return Installation::Unsupported;
        };
        // The distribution itself first, then the ones it says it is like,
        // in their order: Linux Mint is like Ubuntu, Manjaro like Arch.
        let fields = os_release_fields(os_release);
        let field = |name: &str| {
            fields
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.as_str())
        };
        let (id, like) = (field("ID"), field("ID_LIKE"));
        id.into_iter()
            .chain(like.into_iter().flat_map(|v| v.split_whitespace()))
            .find_map(|name| family(&name.to_ascii_lowercase()))
            .unwrap_or(Installation::Unsupported)
    }
}

fn family(name: &str) -> Option<Installation> {
    match name {
        "arch" => Some(Installation::ArchLinux),
        "debian" | "ubuntu" => Some(Installation::Native(PackageManager::Apt)),
        "fedora" | "rhel" | "centos" => Some(Installation::Native(PackageManager::Dnf)),
        "suse" | "opensuse" | "sles" | "sled" => Some(Installation::Native(PackageManager::Zypper)),
        _ if name.starts_with("opensuse-") => Some(Installation::Native(PackageManager::Zypper)),
        _ => None,
    }
}

/// The `KEY=value` lines of an os-release file, with shell quoting removed.
fn os_release_fields(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|line| {
            let (key, value) = line.trim().split_once('=')?;
            let key = key.trim();
            if key.is_empty() || key.starts_with('#') {
                return None;
            }
            Some((key.to_owned(), unquote(value.trim())))
        })
        .collect()
}

fn unquote(value: &str) -> String {
    if let Some(inner) = value.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')) {
        return inner.to_owned();
    }
    let Some(inner) = value.strip_prefix('"').and_then(|v| v.strip_suffix('"')) else {
        return value.to_owned();
    };
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => out.extend(chars.next()),
            c => out.push(c),
        }
    }
    out
}

/// A distribution's package manager, and with it the package format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PackageManager {
    /// Debian, Ubuntu and their derivatives.
    Apt,
    /// Fedora, RHEL and their derivatives.
    Dnf,
    /// openSUSE and SUSE Linux Enterprise.
    Zypper,
}

impl PackageManager {
    /// The name in the catalog's `package.formats`.
    pub fn format(self) -> &'static str {
        match self {
            PackageManager::Apt => "deb",
            PackageManager::Dnf | PackageManager::Zypper => "rpm",
        }
    }

    /// What to run in a terminal where PackageKit is missing.
    pub fn install_command(self, package: &str) -> String {
        format!("sudo {} install {package}", self.tool())
    }

    /// What removes the package in a terminal.
    pub fn remove_command(self, package: &str) -> String {
        format!("sudo {} remove {package}", self.tool())
    }

    /// What sets up TypeWhisper's package repository and its key in a
    /// terminal, the setup guide's commands in `docs/native-packages.md`
    /// without the app's own install.
    pub fn setup_commands(self) -> &'static [&'static str] {
        match self {
            PackageManager::Apt => &[
                "curl -fsSLO https://packages.typewhisper.com/typewhisper-archive-keyring.deb",
                "sudo apt install ./typewhisper-archive-keyring.deb",
                "sudo apt update",
            ],
            PackageManager::Dnf => &[
                "sudo rpm --import https://packages.typewhisper.com/typewhisper.asc",
                "sudo dnf install https://packages.typewhisper.com/typewhisper-repo.rpm",
            ],
            PackageManager::Zypper => &[
                "sudo rpm --import https://packages.typewhisper.com/typewhisper.asc",
                "sudo zypper install https://packages.typewhisper.com/typewhisper-repo.rpm",
                "sudo zypper refresh",
            ],
        }
    }

    fn tool(self) -> &'static str {
        match self {
            PackageManager::Apt => "apt",
            PackageManager::Dnf => "dnf",
            PackageManager::Zypper => "zypper",
        }
    }
}

/// The catalog's name for a CPU architecture: `x64` and `arm64` as in the
/// plugin manifests, Rust's name for any other.
pub fn architecture_name(rust_arch: &str) -> &str {
    match rust_arch {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        other => other,
    }
}

/// The catalog's name for the architecture the app was built for.
pub fn current_architecture() -> &'static str {
    architecture_name(std::env::consts::ARCH)
}

/// A Flatpak runtime and branch, written `org.gnome.Platform//51` as on the
/// `flatpak` command line.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Runtime {
    id: String,
    branch: String,
}

impl Runtime {
    pub fn new(id: &str, branch: &str) -> Option<Self> {
        let id_ok = id.split('.').count() >= 3 && id.split('.').all(is_runtime_id_part);
        let branch_ok = !branch.is_empty()
            && branch
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
        (id_ok && branch_ok).then(|| Self {
            id: id.to_owned(),
            branch: branch.to_owned(),
        })
    }

    /// Reads `org.gnome.Platform//51`.
    pub fn parse(text: &str) -> Option<Self> {
        let (id, branch) = text.split_once("//")?;
        Self::new(id, branch)
    }

    /// Reads the app's runtime from `/.flatpak-info`, where the
    /// `[Application]` group has `runtime=runtime/org.gnome.Platform/aarch64/51`.
    pub fn from_flatpak_info(text: &str) -> Option<Self> {
        let mut group = "";
        for line in text.lines().map(str::trim) {
            if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
                group = name;
            } else if group == "Application"
                && let Some(("runtime", value)) =
                    line.split_once('=').map(|(k, v)| (k.trim(), v.trim()))
            {
                let mut parts = value.split('/');
                let (Some("runtime"), Some(id), Some(_arch), Some(branch), None) = (
                    parts.next(),
                    parts.next(),
                    parts.next(),
                    parts.next(),
                    parts.next(),
                ) else {
                    return None;
                };
                return Self::new(id, branch);
            }
        }
        None
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn branch(&self) -> &str {
        &self.branch
    }

    /// Whether a plugin built against `built_for` runs on this runtime: the
    /// same runtime on the same or a newer branch. Code built against an
    /// older GNOME SDK runs on a newer runtime, not the other way round.
    pub fn runs(&self, built_for: &Runtime) -> bool {
        if self.id != built_for.id {
            return false;
        }
        match (
            branch_numbers(&self.branch),
            branch_numbers(&built_for.branch),
        ) {
            (Some(ours), Some(theirs)) => theirs <= ours,
            _ => self.branch == built_for.branch,
        }
    }
}

/// `51` or `25.08` as numbers; `master` and other names have none.
fn branch_numbers(branch: &str) -> Option<Vec<u64>> {
    branch
        .split('.')
        .map(|part| {
            if part.bytes().all(|b| b.is_ascii_digit()) {
                part.parse().ok()
            } else {
                None
            }
        })
        .collect()
}

/// `org`, `gnome`, `Platform`: letters, digits, `_` and `-`, no digit first.
fn is_runtime_id_part(part: &str) -> bool {
    is_flatpak_id_part(&part.replace('-', "_"))
}

impl fmt::Display for Runtime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}//{}", self.id, self.branch)
    }
}

impl Serialize for Runtime {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Runtime {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Self::parse(&text).ok_or_else(|| {
            serde::de::Error::custom(format!(
                "{text:?} is not a runtime such as org.gnome.Platform//51"
            ))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FEDORA: &str = "NAME=\"Fedora Linux\"\nVERSION=\"45 (Workstation Edition)\"\nID=fedora\nVERSION_ID=45\nPRETTY_NAME=\"Fedora Linux 45 (Workstation Edition)\"\n";
    const FLATPAK_INFO: &str = "[Application]\nname=com.typewhisper.TypeWhisper\nruntime=runtime/org.gnome.Platform/aarch64/51\n\n[Instance]\ninstance-id=1234\nbranch=master\narch=aarch64\nflatpak-version=1.18.4\nruntime-path=/usr\n";

    fn native(os_release: &str) -> Installation {
        Installation::detect(&SystemFacts {
            flatpak_info: None,
            os_release: Some(os_release.into()),
            downloads_enabled: true,
        })
    }

    #[test]
    fn a_flatpak_downloads_plugins_unless_the_build_says_no() {
        let mut facts = SystemFacts {
            flatpak_info: Some(FLATPAK_INFO.into()),
            // The sandbox has the runtime's os-release, which says nothing about the host.
            os_release: Some(
                "ID=\"org.gnome.Platform\"\nID_LIKE=\"org.freedesktop.platform\"\n".into(),
            ),
            downloads_enabled: true,
        };
        assert_eq!(
            Installation::detect(&facts),
            Installation::FlatpakDownloads {
                runtime: Runtime::parse("org.gnome.Platform//51")
            }
        );
        facts.downloads_enabled = false;
        assert_eq!(Installation::detect(&facts), Installation::FlatpakAddons);
        facts.flatpak_info = Some("[Application]\nname=x\n".into());
        facts.downloads_enabled = true;
        assert_eq!(
            Installation::detect(&facts),
            Installation::FlatpakDownloads { runtime: None }
        );
    }

    #[test]
    fn natively_follows_the_distribution_family() {
        use PackageManager::*;
        let cases = [
            (FEDORA, Installation::Native(Dnf)),
            ("ID=debian\nVERSION_ID=\"13\"\n", Installation::Native(Apt)),
            ("ID=ubuntu\nID_LIKE=debian\n", Installation::Native(Apt)),
            (
                "ID=linuxmint\nID_LIKE=\"ubuntu debian\"\n",
                Installation::Native(Apt),
            ),
            (
                "ID=pop\nID_LIKE=\"ubuntu debian\"\n",
                Installation::Native(Apt),
            ),
            (
                "ID=\"opensuse-leap\"\nID_LIKE=\"suse opensuse\"\n",
                Installation::Native(Zypper),
            ),
            ("ID=\"opensuse-tumbleweed\"\n", Installation::Native(Zypper)),
            ("ID=sles\n", Installation::Native(Zypper)),
            (
                "ID=\"almalinux\"\nID_LIKE=\"rhel centos fedora\"\n",
                Installation::Native(Dnf),
            ),
            ("ID=arch\n", Installation::ArchLinux),
            ("ID=manjaro\nID_LIKE=arch\n", Installation::ArchLinux),
            ("ID=endeavouros\nID_LIKE=arch\n", Installation::ArchLinux),
            ("ID=nixos\n", Installation::Unsupported),
            ("ID=gentoo\n", Installation::Unsupported),
            ("NAME=Linux\n", Installation::Unsupported),
            ("", Installation::Unsupported),
        ];
        for (os_release, expected) in cases {
            assert_eq!(native(os_release), expected, "{os_release:?}");
        }
        let unknown = SystemFacts::default();
        assert_eq!(Installation::detect(&unknown), Installation::Unsupported);
    }

    #[test]
    fn reads_os_release_quoting_and_comments() {
        assert_eq!(
            native("# ID=debian\nID='fedora'\n"),
            Installation::Native(PackageManager::Dnf)
        );
        assert_eq!(
            native("  ID = \"Ubuntu\"  \n"),
            Installation::Native(PackageManager::Apt)
        );
        assert_eq!(unquote(r#""a \"b\" \\ \$c""#), r#"a "b" \ $c"#);
        assert_eq!(unquote("plain"), "plain");
        assert_eq!(unquote("\"open"), "\"open");
    }

    #[test]
    fn package_managers_name_their_format_and_command() {
        assert_eq!(PackageManager::Apt.format(), "deb");
        assert_eq!(PackageManager::Dnf.format(), "rpm");
        assert_eq!(PackageManager::Zypper.format(), "rpm");
        assert_eq!(
            PackageManager::Zypper.install_command("typewhisper-plugin-groq"),
            "sudo zypper install typewhisper-plugin-groq"
        );
        let remove =
            |installation: Installation| installation.remove_command("typewhisper-plugin-groq");
        assert_eq!(
            remove(Installation::Native(PackageManager::Apt)).as_deref(),
            Some("sudo apt remove typewhisper-plugin-groq")
        );
        assert_eq!(
            remove(Installation::ArchLinux).as_deref(),
            Some("sudo pacman -R typewhisper-plugin-groq")
        );
        assert_eq!(remove(Installation::FlatpakAddons), None);
        assert_eq!(remove(Installation::Unsupported), None);
    }

    #[test]
    fn names_architectures_like_the_manifests() {
        assert_eq!(architecture_name("x86_64"), "x64");
        assert_eq!(architecture_name("aarch64"), "arm64");
        assert_eq!(architecture_name("riscv64"), "riscv64");
        assert!(matches!(current_architecture(), "x64" | "arm64"));
    }

    #[test]
    fn reads_runtimes() {
        let gnome = Runtime::parse("org.gnome.Platform//51").unwrap();
        assert_eq!((gnome.id(), gnome.branch()), ("org.gnome.Platform", "51"));
        assert_eq!(gnome.to_string(), "org.gnome.Platform//51");
        assert!(Runtime::parse("org.freedesktop.Platform//25.08").is_some());
        assert!(Runtime::parse("org.kde.Platform//6.9").is_some());
        for bad in [
            "org.gnome.Platform",
            "org.gnome.Platform/51",
            "org.gnome.Platform//",
            "//51",
            "gnome//51",
            "org.gnome.1Platform//51",
            "org.gnome.Platform//5 1",
            "org.gnome.Platform//51//x",
        ] {
            assert_eq!(Runtime::parse(bad), None, "{bad}");
        }
        assert_eq!(Runtime::from_flatpak_info(FLATPAK_INFO), Some(gnome));
        for bad in [
            "[Instance]\nruntime=runtime/org.gnome.Platform/aarch64/51\n",
            "[Application]\nruntime=org.gnome.Platform/aarch64/51\n",
            "[Application]\nruntime=runtime/org.gnome.Platform/aarch64/51/x\n",
            "",
        ] {
            assert_eq!(Runtime::from_flatpak_info(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn runs_plugins_built_for_the_same_or_an_older_runtime() {
        let app = Runtime::parse("org.gnome.Platform//51").unwrap();
        let runs = |built: &str| app.runs(&Runtime::parse(built).unwrap());
        assert!(runs("org.gnome.Platform//51"));
        assert!(runs("org.gnome.Platform//50"));
        assert!(!runs("org.gnome.Platform//52"));
        assert!(!runs("org.freedesktop.Platform//25.08"));
        assert!(!runs("org.gnome.Platform//master"));
        let freedesktop = Runtime::parse("org.freedesktop.Platform//25.08").unwrap();
        assert!(freedesktop.runs(&Runtime::parse("org.freedesktop.Platform//24.08").unwrap()));
        assert!(!freedesktop.runs(&Runtime::parse("org.freedesktop.Platform//26.08").unwrap()));
        let nightly = Runtime::parse("org.gnome.Platform//master").unwrap();
        assert!(nightly.runs(&nightly));
        assert!(!nightly.runs(&app));
    }

    #[test]
    fn sets_up_the_repository_as_the_guide_does() {
        let guide = include_str!("../../../docs/native-packages.md");
        for manager in [
            PackageManager::Apt,
            PackageManager::Dnf,
            PackageManager::Zypper,
        ] {
            for command in manager.setup_commands() {
                assert!(guide.contains(command), "{command} is not in the guide");
            }
        }
    }
}
