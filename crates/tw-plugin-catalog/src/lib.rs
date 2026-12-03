//! TypeWhisper's plugin catalog for Linux, `plugins-v1.json`.
//!
//! [`Catalog::parse`] reads the feed and checks every entry against the
//! rules in `docs/plugin-catalog.md`. [`Installation::detect`] tells what kind
//! of install the app is (Flatpak with or without plugin downloads, a
//! distribution package, Arch Linux, anything else), and [`Entry::route`]
//! picks how that install gets a plugin, or says why it cannot.
//!
//! The crate does no networking and has no interface.

mod feed;
mod route;
mod system;
mod version;

pub use feed::{
    Catalog, Download, Entry, EntryError, FeedError, Flatpak, Locality, Package, Source,
    is_local_download, is_release_download,
};
pub use route::{Host, Route, Unavailable};
pub use system::{
    Installation, PackageManager, Runtime, SystemFacts, architecture_name, current_architecture,
};
pub use version::{ParseVersionError, Version};

/// Where the app reads the catalog.
pub const FEED_URL: &str = "https://typewhisper.github.io/typewhisper-linux/plugins-v1.json";

/// The only `schemaVersion` this crate reads. A change that older apps
/// cannot read gets a new file, `plugins-v2.json`.
pub const SCHEMA_VERSION: u64 = 1;

/// The longest feed the app accepts, 4 MiB.
pub const MAX_FEED_BYTES: usize = 4 * 1024 * 1024;

/// The largest plugin download, 1 GiB.
pub const MAX_PACKAGE_BYTES: u64 = 1024 * 1024 * 1024;

/// Every Flatpak download is an asset of a release of this repository.
pub const RELEASE_DOWNLOAD_PREFIX: &str =
    "https://github.com/TypeWhisper/typewhisper-linux/releases/download/";

/// Every add-on extends the app's extension point. A feed cannot send the
/// user to an unrelated Flatpak.
pub const ADDON_PREFIX: &str = "com.typewhisper.TypeWhisper.Plugin.";

/// The OpenPGP key that signs TypeWhisper's package repositories: the
/// primary key, then its signing subkey. A package manager that asks to
/// trust a repository key gets a yes only for these.
pub const REPOSITORY_KEYS: [&str; 2] = [
    "0C5CDC55B4549053CDF952442BBD56B19A31ED05",
    "9C82972F21B6E2ACE6D53A3DB2FC73865BAEE879",
];

/// Every plugin package carries this prefix. A feed cannot make the app
/// install an unrelated system package.
pub const PACKAGE_PREFIX: &str = "typewhisper-plugin-";
