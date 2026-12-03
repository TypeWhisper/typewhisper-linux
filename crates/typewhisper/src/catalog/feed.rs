//! Loads `plugins-v1.json`: from TypeWhisper's server over HTTPS only, with
//! a copy in the cache folder, or from a file for tests. The copy keeps the
//! server's ETag, so an unchanged feed is not sent again, and it stands in
//! while the server cannot be reached, as on macOS.
//!
//! Loading blocks; the app runs it on a worker thread.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde_json::{Value, json};
use tw_plugin_catalog::{Catalog, FEED_URL, MAX_FEED_BYTES};

/// Overrides the feed's address, for tests: another `https://` address, or a
/// `file://` path such as the fixture feed.
pub const URL_VARIABLE: &str = "TYPEWHISPER_CATALOG_URL";
const FEED_FILE: &str = "plugins-v1.json";
/// The address the copy came from and its ETag.
const META_FILE: &str = "plugins-v1.meta.json";
/// Ends the names of a new copy until it replaces the old one.
const STAGED: &str = ".new";
/// From connecting to the last byte. The feed is small.
const TIMEOUT: Duration = Duration::from_secs(30);

/// Where the app loads the catalog from.
pub fn url() -> String {
    std::env::var(URL_VARIABLE)
        .ok()
        .filter(|url| !url.is_empty())
        .unwrap_or_else(|| FEED_URL.to_owned())
}

/// What loading gave.
#[derive(Debug)]
pub enum Loaded {
    /// The server's feed, or the copy it confirmed as unchanged.
    Fresh(Catalog),
    /// The copy from `fetched`, as the server failed.
    Cached {
        catalog: Catalog,
        fetched: SystemTime,
        error: LoadError,
    },
    /// Nothing to show.
    Failed(LoadError),
}

/// Why the feed could not be loaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadError {
    /// The address is neither `https://` nor `file://`.
    Address,
    /// The server answered with this HTTP status.
    Status(u16),
    /// No answer, in ureq's words.
    Network(String),
    /// The file could not be read.
    File(String),
    /// The feed cannot be used, in the catalog crate's words.
    Feed(String),
}

/// In English, for the log; the page has its own words.
impl std::fmt::Display for LoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LoadError::Address => f.write_str("the address is neither https:// nor file://"),
            LoadError::Status(status) => write!(f, "the server answered with HTTP {status}"),
            LoadError::Network(message) | LoadError::File(message) => f.write_str(message),
            LoadError::Feed(message) => write!(f, "the feed cannot be used: {message}"),
        }
    }
}

/// The copy of the feed in the cache folder.
pub struct Cache {
    dir: PathBuf,
}

impl Cache {
    /// The copy in `$XDG_CACHE_HOME/typewhisper/catalog`.
    pub fn open() -> std::io::Result<Self> {
        Ok(Self::at(tw_platform::cache_dir()?.join("catalog")))
    }

    pub fn at(dir: PathBuf) -> Self {
        Self { dir }
    }

    /// The folder, for a worker thread that opens the cache again.
    pub fn dir(&self) -> PathBuf {
        self.dir.clone()
    }

    /// The copy of the feed from `url`, with its ETag and when it was
    /// fetched or last confirmed.
    fn read(&self, url: &str) -> Option<(Catalog, Option<String>, SystemTime)> {
        let meta: Value =
            serde_json::from_slice(&std::fs::read(self.dir.join(META_FILE)).ok()?).ok()?;
        if meta["url"].as_str() != Some(url) {
            return None;
        }
        let path = self.dir.join(FEED_FILE);
        let fetched = std::fs::metadata(&path).ok()?.modified().ok()?;
        let catalog = Catalog::parse(&std::fs::read(&path).ok()?).ok()?;
        let etag = meta["etag"].as_str().map(str::to_owned);
        Some((catalog, etag, fetched))
    }

    /// Replaces the copy. Both new files are written next to the old ones
    /// first, so a failure, such as a full disk, leaves the old copy whole.
    fn write(&self, url: &str, body: &[u8], etag: Option<&str>) -> std::io::Result<()> {
        use std::io::ErrorKind::NotFound;
        tw_platform::files::create_private_folder(&self.dir)?;
        let staged = |name: &str| self.dir.join(format!("{name}{STAGED}"));
        let meta = json!({ "url": url, "etag": etag }).to_string();
        let written = tw_platform::files::write_private(&staged(FEED_FILE), body)
            .and_then(|()| tw_platform::files::write_private(&staged(META_FILE), meta.as_bytes()));
        if let Err(error) = written {
            for name in [FEED_FILE, META_FILE] {
                let _ = std::fs::remove_file(staged(name));
            }
            return Err(error);
        }
        // Without its address the old feed is never taken for the new one.
        match std::fs::remove_file(self.dir.join(META_FILE)) {
            Err(error) if error.kind() != NotFound => return Err(error),
            _ => {}
        }
        std::fs::rename(staged(FEED_FILE), self.dir.join(FEED_FILE))?;
        std::fs::rename(staged(META_FILE), self.dir.join(META_FILE))
    }

    /// Notes that the server confirmed the copy.
    fn confirm(&self) -> std::io::Result<()> {
        File::options()
            .write(true)
            .open(self.dir.join(FEED_FILE))?
            .set_modified(SystemTime::now())
    }
}

/// An answer of the server.
#[derive(Debug)]
pub struct Response {
    pub status: u16,
    pub etag: Option<String>,
    /// Only for 200.
    pub body: Vec<u8>,
}

/// Loads the feed from `url`, with the copy in `cache` for an `https://`
/// address.
pub fn load(url: &str, cache: Option<&Cache>) -> Loaded {
    load_with(url, cache, get)
}

/// The copy of the feed without asking the server, for the sidebar's count
/// of updates at startup. A `file://` feed is read as it is.
pub fn load_cached(url: &str, cache: Option<&Cache>) -> Option<Catalog> {
    if let Some(path) = file_path(url) {
        return read_file(&path).ok();
    }
    cache?.read(url).map(|(catalog, _, _)| catalog)
}

fn load_with(
    url: &str,
    cache: Option<&Cache>,
    get: impl FnOnce(&str, Option<&str>) -> Result<Response, LoadError>,
) -> Loaded {
    if let Some(path) = file_path(url) {
        return match read_file(&path) {
            Ok(catalog) => Loaded::Fresh(catalog),
            Err(error) => Loaded::Failed(error),
        };
    }
    if !url.starts_with("https://") {
        return Loaded::Failed(LoadError::Address);
    }
    let cached = cache.and_then(|cache| cache.read(url));
    let etag = cached.as_ref().and_then(|(_, etag, _)| etag.as_deref());
    let error = match get(url, etag) {
        Ok(response) if response.status == 304 && cached.is_some() => {
            if let Some(cache) = cache
                && let Err(error) = cache.confirm()
            {
                eprintln!("typewhisper: catalog cache: {error}");
            }
            let (catalog, _, _) = cached.expect("checked above");
            return Loaded::Fresh(catalog);
        }
        Ok(response) if response.status == 200 => match parse(&response.body) {
            Ok(catalog) => {
                if let Some(cache) = cache
                    && let Err(error) = cache.write(url, &response.body, response.etag.as_deref())
                {
                    eprintln!("typewhisper: catalog cache: {error}");
                }
                return Loaded::Fresh(catalog);
            }
            Err(error) => error,
        },
        Ok(response) => LoadError::Status(response.status),
        Err(error) => error,
    };
    match cached {
        Some((catalog, _, fetched)) => Loaded::Cached {
            catalog,
            fetched,
            error,
        },
        None => Loaded::Failed(error),
    }
}

fn parse(body: &[u8]) -> Result<Catalog, LoadError> {
    Catalog::parse(body).map_err(|error| LoadError::Feed(error.to_string()))
}

/// The path of a `file://` address. Percent signs are taken literally.
pub fn file_path(url: &str) -> Option<PathBuf> {
    url.strip_prefix("file://").map(PathBuf::from)
}

/// A feed in a file may name downloads next to it, for tests; see
/// [`Catalog::parse_local`].
fn read_file(path: &Path) -> Result<Catalog, LoadError> {
    let body = std::fs::read(path)
        .map_err(|error| LoadError::File(format!("{}: {error}", path.display())))?;
    let folder = path.parent().unwrap_or(Path::new("/"));
    Catalog::parse_local(&body, folder).map_err(|error| LoadError::Feed(error.to_string()))
}

/// Asks the server, over HTTPS also after redirects, for the feed unless it
/// still has `etag`.
fn get(url: &str, etag: Option<&str>) -> Result<Response, LoadError> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .https_only(true)
        .timeout_global(Some(TIMEOUT))
        .http_status_as_error(false)
        .build()
        .into();
    let mut request = agent.get(url).header(
        "User-Agent",
        concat!("TypeWhisper/", env!("CARGO_PKG_VERSION"), " (Linux)"),
    );
    if let Some(etag) = etag {
        request = request.header("If-None-Match", etag);
    }
    let network = |error: ureq::Error| LoadError::Network(error.to_string());
    let mut response = request.call().map_err(network)?;
    let status = response.status().as_u16();
    let etag = response
        .headers()
        .get("etag")
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let body = if status == 200 {
        // One byte more than allowed, so that the catalog crate can tell.
        response
            .body_mut()
            .with_config()
            .limit(MAX_FEED_BYTES as u64 + 1)
            .read_to_vec()
            .map_err(network)?
    } else {
        Vec::new()
    };
    Ok(Response { status, etag, body })
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXTURE: &str = include_str!("../../../tw-plugin-catalog/tests/fixtures/plugins-v1.json");
    const URL: &str = "https://example.org/plugins-v1.json";

    fn temporary(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tw-catalog-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn ok(status: u16, etag: Option<&str>, body: &str) -> Result<Response, LoadError> {
        Ok(Response {
            status,
            etag: etag.map(str::to_owned),
            body: body.as_bytes().to_vec(),
        })
    }

    fn plugins(loaded: &Loaded) -> usize {
        match loaded {
            Loaded::Fresh(catalog) | Loaded::Cached { catalog, .. } => catalog.plugins.len(),
            Loaded::Failed(_) => 0,
        }
    }

    #[test]
    fn keeps_the_feed_and_asks_again_with_its_etag() {
        let dir = temporary("etag");
        let cache = Cache::at(dir.clone());
        let first = load_with(URL, Some(&cache), |_, etag| {
            assert_eq!(etag, None);
            ok(200, Some("\"v1\""), FIXTURE)
        });
        assert!(matches!(first, Loaded::Fresh(_)));
        assert_eq!(plugins(&first), 15);
        // Pretend the copy is old; the server confirms it.
        let old = SystemTime::now() - Duration::from_secs(86_400);
        File::options()
            .write(true)
            .open(dir.join(FEED_FILE))
            .unwrap()
            .set_modified(old)
            .unwrap();
        let second = load_with(URL, Some(&cache), |_, etag| {
            assert_eq!(etag, Some("\"v1\""));
            ok(304, None, "")
        });
        assert!(matches!(second, Loaded::Fresh(_)));
        assert_eq!(plugins(&second), 15);
        let confirmed = std::fs::metadata(dir.join(FEED_FILE))
            .unwrap()
            .modified()
            .unwrap();
        assert!(confirmed > old + Duration::from_secs(3600));
        assert_eq!(load_cached(URL, Some(&cache)).unwrap().plugins.len(), 15);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn shows_the_copy_while_the_server_fails() {
        let dir = temporary("fail");
        let cache = Cache::at(dir.clone());
        // Nothing to fall back on yet: a missing feed is just an error.
        let missing = load_with(URL, Some(&cache), |_, _| ok(404, None, ""));
        assert!(matches!(missing, Loaded::Failed(LoadError::Status(404))));
        load_with(URL, Some(&cache), |_, _| ok(200, None, FIXTURE));
        for answer in [
            ok(404, None, ""),
            ok(500, None, ""),
            Err(LoadError::Network("offline".into())),
            ok(200, None, "{\"schemaVersion\": 2, \"plugins\": []}"),
        ] {
            let expected = match &answer {
                Ok(response) if response.status == 200 => None,
                Ok(response) => Some(LoadError::Status(response.status)),
                Err(error) => Some(error.clone()),
            };
            let loaded = load_with(URL, Some(&cache), |_, _| answer);
            let Loaded::Cached { catalog, error, .. } = loaded else {
                panic!("{loaded:?}");
            };
            assert_eq!(catalog.plugins.len(), 15);
            match expected {
                Some(expected) => assert_eq!(error, expected),
                None => assert!(matches!(error, LoadError::Feed(_))),
            }
        }
        // The broken feed did not replace the copy.
        assert_eq!(load_cached(URL, Some(&cache)).unwrap().plugins.len(), 15);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_failed_replacement_keeps_the_old_copy() {
        let dir = temporary("replace");
        let cache = Cache::at(dir.clone());
        load_with(URL, Some(&cache), |_, _| ok(200, Some("\"v1\""), FIXTURE));
        // Something in the way of the new feed, as a full disk would be.
        std::fs::create_dir_all(dir.join(format!("{FEED_FILE}{STAGED}/x"))).unwrap();
        let empty = "{\"schemaVersion\": 1, \"plugins\": []}";
        let loaded = load_with(URL, Some(&cache), |_, _| ok(200, Some("\"v2\""), empty));
        // The server's feed shows; the copy stays the old one, with its ETag.
        assert_eq!(plugins(&loaded), 0);
        assert_eq!(load_cached(URL, Some(&cache)).unwrap().plugins.len(), 15);
        load_with(URL, Some(&cache), |_, etag| {
            assert_eq!(etag, Some("\"v1\""));
            ok(304, None, "")
        });
        assert!(!dir.join(format!("{META_FILE}{STAGED}")).exists());
        // Once the way is clear, the new feed replaces the copy.
        std::fs::remove_dir_all(dir.join(format!("{FEED_FILE}{STAGED}"))).unwrap();
        load_with(URL, Some(&cache), |_, _| ok(200, Some("\"v2\""), empty));
        assert_eq!(load_cached(URL, Some(&cache)).unwrap().plugins.len(), 0);
        assert!(!dir.join(format!("{FEED_FILE}{STAGED}")).exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_copy_counts_only_for_its_address() {
        let dir = temporary("address");
        let cache = Cache::at(dir.clone());
        load_with(URL, Some(&cache), |_, _| ok(200, Some("x"), FIXTURE));
        let other = "https://example.org/other.json";
        let loaded = load_with(other, Some(&cache), |_, etag| {
            assert_eq!(etag, None);
            ok(404, None, "")
        });
        assert!(matches!(loaded, Loaded::Failed(LoadError::Status(404))));
        assert!(load_cached(other, Some(&cache)).is_none());
        // A damaged copy is no copy.
        std::fs::write(dir.join(FEED_FILE), "{").unwrap();
        assert!(load_cached(URL, Some(&cache)).is_none());
        let loaded = load_with(URL, Some(&cache), |_, etag| {
            assert_eq!(etag, None);
            Err(LoadError::Network("offline".into()))
        });
        assert!(matches!(loaded, Loaded::Failed(LoadError::Network(_))));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn reads_files_and_refuses_other_addresses() {
        let dir = temporary("file");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("feed.json");
        std::fs::write(&path, FIXTURE).unwrap();
        let url = format!("file://{}", path.display());
        let never =
            |_: &str, _: Option<&str>| -> Result<Response, LoadError> { panic!("asked a server") };
        assert_eq!(plugins(&load_with(&url, None, never)), 15);
        assert_eq!(load_cached(&url, None).unwrap().plugins.len(), 15);
        let gone = format!("file://{}", dir.join("gone.json").display());
        assert!(matches!(
            load_with(&gone, None, never),
            Loaded::Failed(LoadError::File(_))
        ));
        for address in [
            "http://example.org/plugins-v1.json",
            "ftp://x",
            "plugins-v1.json",
        ] {
            assert!(matches!(
                load_with(address, None, never),
                Loaded::Failed(LoadError::Address)
            ));
        }
        let _ = std::fs::remove_dir_all(dir);
    }
}
