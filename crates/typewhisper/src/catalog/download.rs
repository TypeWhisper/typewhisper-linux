//! Downloads a plugin's ZIP and unpacks it, as the Windows app does: over
//! HTTPS only, also after redirects, with exactly the size and SHA-256 of the
//! catalog, and into a folder of its own with plain files only. Nothing in
//! the ZIP may lead outside that folder, and only files the ZIP marks as
//! programs may run.
//!
//! Everything here blocks; the app runs it on a worker thread.

use std::fs::File;
use std::io::{self, Read, Seek, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use sha2::{Digest, Sha256};
use tw_plugin_catalog::{Download, MAX_PACKAGE_BYTES, Version, is_release_download};
use tw_plugin_protocol::{Manifest, PROTOCOL_VERSION};

use super::job::Problem;

/// As on Windows: a package has at most this many entries,
const MOST_ENTRIES: usize = 20_000;
/// and unpacks to at most four times the largest download.
const MOST_UNPACKED_BYTES: u64 = 4 * MAX_PACKAGE_BYTES;
/// Connecting, and each read, may take this long, as on Windows.
const STALL: Duration = Duration::from_secs(30);
const CHUNK: usize = 64 * 1024;

/// Why a download or unpacking failed. The text goes to the log; the page
/// shows the [`Problem`].
#[derive(Debug)]
pub struct Failure {
    pub problem: Problem,
    pub detail: String,
}

impl Failure {
    pub fn new(problem: Problem, detail: impl Into<String>) -> Self {
        Self {
            problem,
            detail: detail.into(),
        }
    }

    fn cancelled() -> Self {
        Self::new(Problem::Cancelled, "cancelled")
    }
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.detail)
    }
}

/// The plugin the catalog promises.
pub struct Expected<'a> {
    pub id: &'a str,
    pub version: &'a Version,
}

/// Where a download may come from: a release of this repository over
/// HTTPS, or, when the catalog itself is a file in `local`, as in tests, a
/// file next to it.
pub fn source(url: &str, local: Option<&Path>) -> Option<Source> {
    if is_release_download(url) {
        return Some(Source::Https(url.to_owned()));
    }
    let folder = local?;
    tw_plugin_catalog::is_local_download(url, folder)
        .then(|| url.strip_prefix("file://").map(PathBuf::from))
        .flatten()
        .map(Source::File)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    Https(String),
    File(PathBuf),
}

/// Downloads the ZIP into `zip`, checking its size as it comes and its
/// SHA-256 at the end. `progress` gets the bytes received so far. The file
/// comes back open and at its start, so that what gets unpacked is what was
/// checked, whatever is at its path by then.
pub fn fetch(
    source: &Source,
    download: &Download,
    zip: &Path,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64),
) -> Result<File, Failure> {
    let disk =
        |error: io::Error| Failure::new(Problem::Disk, format!("{}: {error}", zip.display()));
    let mut file = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(zip)
        .map_err(disk)?;
    let copied = match source {
        Source::Https(url) => {
            let reader = open_https(url, download.size)?;
            copy_checked(reader, download, &mut file, cancel, progress)
        }
        Source::File(path) => {
            let reader = File::open(path).map_err(|error| {
                Failure::new(Problem::Interrupted, format!("{}: {error}", path.display()))
            })?;
            copy_checked(reader, download, &mut file, cancel, progress)
        }
    };
    copied?;
    file.sync_all().map_err(disk)?;
    file.rewind().map_err(disk)?;
    Ok(file)
}

/// Asks GitHub for the ZIP. Every redirect must stay on HTTPS, and a size
/// the server names must be the catalog's.
fn open_https(url: &str, size: u64) -> Result<impl Read, Failure> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .https_only(true)
        .timeout_resolve(Some(STALL))
        .timeout_connect(Some(STALL))
        .timeout_per_read(Some(STALL))
        .build()
        .into();
    let response = agent
        .get(url)
        .header(
            "User-Agent",
            concat!("TypeWhisper/", env!("CARGO_PKG_VERSION"), " (Linux)"),
        )
        .call()
        .map_err(|error| Failure::new(Problem::Interrupted, format!("{url}: {error}")))?;
    let body = response.into_body();
    if let Some(length) = body.content_length()
        && length != size
    {
        return Err(Failure::new(
            Problem::Mismatch,
            format!("the server sends {length} bytes, the catalog names {size}"),
        ));
    }
    // One byte more than the catalog names, so that the copy can tell.
    Ok(body.into_with_config().limit(size + 1).reader())
}

/// Copies the download to `out` while it checks the size, and compares the
/// SHA-256 at the end.
pub fn copy_checked(
    mut reader: impl Read,
    download: &Download,
    out: &mut impl Write,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64),
) -> Result<(), Failure> {
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; CHUNK];
    let mut received = 0u64;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(Failure::cancelled());
        }
        let count = match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(Failure::new(Problem::Interrupted, error.to_string())),
        };
        received += count as u64;
        if received > download.size {
            return Err(Failure::new(
                Problem::Mismatch,
                format!("more than the {} bytes of the catalog", download.size),
            ));
        }
        hasher.update(&buffer[..count]);
        out.write_all(&buffer[..count])
            .map_err(|error| Failure::new(Problem::Disk, error.to_string()))?;
        progress(received);
    }
    if received != download.size {
        return Err(Failure::new(
            Problem::Mismatch,
            format!(
                "{received} bytes instead of the {} of the catalog",
                download.size
            ),
        ));
    }
    let digest: String = hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    if digest != download.sha256 {
        return Err(Failure::new(
            Problem::Mismatch,
            format!("SHA-256 {digest}, the catalog names {}", download.sha256),
        ));
    }
    Ok(())
}

/// Unpacks `zip`, the file [`fetch`] left open, into the empty folder `into`
/// and checks that it holds the plugin the catalog promised, built for this
/// computer and this app.
pub fn unpack(
    zip: File,
    into: &Path,
    expected: &Expected<'_>,
    cancel: &AtomicBool,
) -> Result<Manifest, Failure> {
    let damaged = |detail: String| Failure::new(Problem::Damaged, detail);
    let mut archive = zip::ZipArchive::new(zip).map_err(|error| damaged(error.to_string()))?;
    if archive.len() > MOST_ENTRIES {
        return Err(damaged(format!(
            "{} entries, more than {MOST_ENTRIES}",
            archive.len()
        )));
    }
    let mut unpacked = 0u64;
    for index in 0..archive.len() {
        if cancel.load(Ordering::Relaxed) {
            return Err(Failure::cancelled());
        }
        let mut entry = archive
            .by_index(index)
            .map_err(|error| damaged(format!("entry {index}: {error}")))?;
        let raw = entry.name_raw().to_vec();
        let name = String::from_utf8_lossy(&raw).into_owned();
        let Some(parts) = safe_parts(&raw) else {
            return Err(damaged(format!("unsafe path {name:?}")));
        };
        let path = parts
            .iter()
            .fold(into.to_path_buf(), |p, part| p.join(part));
        let mode = entry.unix_mode().unwrap_or(0);
        let kind = mode & 0o170_000;
        if entry.is_dir() {
            if kind != 0 && kind != 0o040_000 {
                return Err(damaged(format!("{name:?} is no folder")));
            }
            std::fs::create_dir_all(&path).map_err(|error| io_failure(&name, error))?;
            continue;
        }
        // Only plain files: no links, devices or pipes.
        if entry.is_symlink() || (kind != 0 && kind != 0o100_000) {
            return Err(damaged(format!("{name:?} is not a plain file")));
        }
        if entry.encrypted() {
            return Err(damaged(format!("{name:?} is encrypted")));
        }
        unpacked = unpacked.saturating_add(entry.size());
        if unpacked > MOST_UNPACKED_BYTES {
            return Err(damaged(format!(
                "unpacks to more than {MOST_UNPACKED_BYTES} bytes"
            )));
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|error| io_failure(&name, error))?;
        }
        // Programs keep their executable bit, nothing gets more.
        let permissions = if mode & 0o111 != 0 { 0o755 } else { 0o644 };
        // A new file only: a name twice, or a folder of that name, fails.
        let mut out = File::options()
            .write(true)
            .create_new(true)
            .mode(permissions)
            .open(&path)
            .map_err(|error| io_failure(&name, error))?;
        let limit = entry.size();
        let written = copy_entry((&mut entry).take(limit + 1), &mut out, &name)?;
        if written != limit {
            return Err(damaged(format!(
                "{name:?} has {written} bytes, its entry says {limit}"
            )));
        }
        // The umask may have taken bits away; the mode is exactly this.
        out.set_permissions(std::fs::Permissions::from_mode(permissions))
            .map_err(|error| Failure::new(Problem::Disk, error.to_string()))?;
    }
    check_manifest(into, expected)
}

/// Copies the entry `name` of the ZIP to its file and says how many bytes
/// that were. An entry that cannot be read is damaged; a file that cannot be
/// written is the file system's refusal, as when the disk is full.
fn copy_entry(mut reader: impl Read, out: &mut impl Write, name: &str) -> Result<u64, Failure> {
    let mut buffer = vec![0u8; CHUNK];
    let mut written = 0u64;
    loop {
        let count = match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(Failure::new(Problem::Damaged, format!("{name:?}: {error}"))),
        };
        out.write_all(&buffer[..count])
            .map_err(|error| io_failure(name, error))?;
        written += count as u64;
    }
    Ok(written)
}

/// A file or folder of the ZIP that cannot be written: in the way of
/// another one of the same ZIP, which a sound package never is, or a full
/// or failing disk.
fn io_failure(name: &str, error: io::Error) -> Failure {
    let clash = matches!(
        error.kind(),
        io::ErrorKind::AlreadyExists | io::ErrorKind::NotADirectory | io::ErrorKind::IsADirectory
    );
    let problem = if clash {
        Problem::Damaged
    } else {
        Problem::Disk
    };
    Failure::new(problem, format!("{name:?}: {error}"))
}

/// The parts of a path in the ZIP, or `None` for a path that could lead
/// elsewhere: absolute, with `..`, `.` or empty parts, backslashes, or not
/// UTF-8.
fn safe_parts(raw: &[u8]) -> Option<Vec<String>> {
    let name = std::str::from_utf8(raw).ok()?;
    let trimmed = name.strip_suffix('/').unwrap_or(name);
    if trimmed.is_empty() || name.starts_with('/') || name.contains(['\\', '\0']) {
        return None;
    }
    let parts: Vec<String> = trimmed.split('/').map(str::to_owned).collect();
    let normal = parts.iter().all(|part| {
        let mut components = Path::new(part).components();
        matches!(components.next(), Some(Component::Normal(_))) && components.next().is_none()
    });
    (normal && parts.iter().all(|p| p != "." && p != "..")).then_some(parts)
}

/// The unpacked folder holds the plugin and version the catalog named, it
/// runs here, and its program is there and may run.
fn check_manifest(dir: &Path, expected: &Expected<'_>) -> Result<Manifest, Failure> {
    let damaged = |detail: String| Failure::new(Problem::Damaged, detail);
    let text = std::fs::read_to_string(dir.join("manifest.json"))
        .map_err(|error| damaged(format!("manifest.json: {error}")))?;
    let manifest: Manifest =
        serde_json::from_str(&text).map_err(|error| damaged(format!("manifest.json: {error}")))?;
    if manifest.id != expected.id {
        return Err(damaged(format!(
            "the package holds {}, the catalog names {}",
            manifest.id, expected.id
        )));
    }
    if Version::parse(&manifest.version).ok().as_ref() != Some(expected.version) {
        return Err(damaged(format!(
            "the package holds version {}, the catalog names {}",
            manifest.version, expected.version
        )));
    }
    if manifest.protocol_version != PROTOCOL_VERSION {
        return Err(damaged(format!(
            "the plugin speaks protocol {}",
            manifest.protocol_version
        )));
    }
    if let Some(reason) =
        tw_plugin_host::Host::this(env!("CARGO_PKG_VERSION")).incompatibility(&manifest)
    {
        return Err(damaged(format!("the plugin does not run here: {reason:?}")));
    }
    let program = Path::new(&manifest.executable);
    let inside = program
        .components()
        .all(|part| matches!(part, Component::Normal(_)));
    let runs = inside
        && std::fs::symlink_metadata(dir.join(program))
            .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0);
    if !runs {
        return Err(damaged(format!(
            "its program {} is missing or may not run",
            manifest.executable
        )));
    }
    Ok(manifest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use zip::write::SimpleFileOptions;

    const GROQ: &str = "com.typewhisper.groq";

    fn temporary(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tw-download-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn manifest(id: &str, version: &str) -> String {
        serde_json::json!({
            "id": id, "name": "Groq", "version": version, "protocolVersion": 1,
            "minHostVersion": "0.1.0", "executable": "bin/tw-plugin-groq",
            "categories": ["transcription"], "locality": "cloud",
            "architectures": ["x64", "arm64"]
        })
        .to_string()
    }

    /// A ZIP as the release workflow packs it, with `extra` entries added.
    fn package(extra: impl FnOnce(&mut zip::ZipWriter<Cursor<Vec<u8>>>)) -> Vec<u8> {
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let plain = SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .unix_permissions(0o644);
        zip.start_file("manifest.json", plain).unwrap();
        zip.write_all(manifest(GROQ, "0.1.1").as_bytes()).unwrap();
        zip.start_file("bin/tw-plugin-groq", plain.unix_permissions(0o755))
            .unwrap();
        zip.write_all(b"#!/bin/sh\n").unwrap();
        zip.start_file("licenses/LICENSE", plain).unwrap();
        zip.write_all(b"MIT").unwrap();
        extra(&mut zip);
        zip.finish().unwrap().into_inner()
    }

    fn expected_version() -> Version {
        Version::parse("0.1.1").unwrap()
    }

    fn download_of(bytes: &[u8]) -> Download {
        let digest: String = Sha256::digest(bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        Download {
            url: "https://github.com/TypeWhisper/typewhisper-linux/releases/download/t/f.zip"
                .into(),
            sha256: digest,
            size: bytes.len() as u64,
        }
    }

    /// Unpacks `bytes` as the app does and says why it failed, if it did.
    fn try_unpack(name: &str, bytes: &[u8]) -> (PathBuf, Result<Manifest, Failure>) {
        let dir = temporary(name);
        let zip = dir.join("package.zip");
        std::fs::write(&zip, bytes).unwrap();
        let into = dir.join("plugin");
        std::fs::create_dir(&into).unwrap();
        let version = expected_version();
        let expected = Expected {
            id: GROQ,
            version: &version,
        };
        let zip = File::open(&zip).unwrap();
        let result = unpack(zip, &into, &expected, &AtomicBool::new(false));
        (into, result)
    }

    fn problem(name: &str, bytes: &[u8]) -> (Problem, String) {
        let (dir, result) = try_unpack(name, bytes);
        let failure = result.expect_err("the package was unpacked");
        let _ = std::fs::remove_dir_all(dir.parent().unwrap());
        (failure.problem, failure.detail)
    }

    #[test]
    fn copies_a_download_that_matches_the_catalog() {
        let bytes = package(|_| {});
        let download = download_of(&bytes);
        let mut out = Vec::new();
        let mut seen = Vec::new();
        copy_checked(
            bytes.as_slice(),
            &download,
            &mut out,
            &AtomicBool::new(false),
            &mut |n| seen.push(n),
        )
        .unwrap();
        assert_eq!(out, bytes);
        assert_eq!(seen.last(), Some(&(bytes.len() as u64)));
    }

    #[test]
    fn refuses_a_download_of_another_size_or_checksum() {
        let bytes = package(|_| {});
        let check = |reader: &[u8], download: &Download| {
            let failure = copy_checked(
                reader,
                download,
                &mut Vec::new(),
                &AtomicBool::new(false),
                &mut |_| {},
            )
            .unwrap_err();
            failure.problem
        };
        let download = download_of(&bytes);
        assert_eq!(check(&bytes[1..], &download), Problem::Mismatch);
        let mut longer = bytes.clone();
        longer.push(0);
        assert_eq!(check(&longer, &download), Problem::Mismatch);
        let mut changed = bytes.clone();
        changed[10] ^= 1;
        assert_eq!(check(&changed, &download), Problem::Mismatch);
        let wrong_sum = Download {
            sha256: "0".repeat(64),
            ..download
        };
        assert_eq!(check(&bytes, &wrong_sum), Problem::Mismatch);
    }

    #[test]
    fn stops_when_cancelled_or_broken_off() {
        let bytes = package(|_| {});
        let download = download_of(&bytes);
        let cancel = AtomicBool::new(true);
        let failure = copy_checked(
            bytes.as_slice(),
            &download,
            &mut Vec::new(),
            &cancel,
            &mut |_| {},
        )
        .unwrap_err();
        assert_eq!(failure.problem, Problem::Cancelled);

        struct Broken;
        impl Read for Broken {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::Error::new(io::ErrorKind::ConnectionReset, "reset"))
            }
        }
        let failure = copy_checked(
            Broken,
            &download,
            &mut Vec::new(),
            &AtomicBool::new(false),
            &mut |_| {},
        )
        .unwrap_err();
        assert_eq!(failure.problem, Problem::Interrupted);
    }

    #[test]
    fn fetches_a_local_file_only_for_a_local_catalog() {
        let dir = temporary("local");
        let bytes = package(|_| {});
        let file = dir.join("groq.zip");
        std::fs::write(&file, &bytes).unwrap();
        let url = format!("file://{}", file.display());
        assert_eq!(source(&url, None), None);
        assert_eq!(source(&url, Some(Path::new("/elsewhere"))), None);
        let local = source(&url, Some(&dir)).unwrap();
        assert_eq!(local, Source::File(file.clone()));
        let release = "https://github.com/TypeWhisper/typewhisper-linux/releases/download/t/f.zip";
        assert_eq!(
            source(release, Some(&dir)),
            Some(Source::Https(release.into()))
        );
        assert_eq!(source("https://example.org/f.zip", None), None);
        let zip = dir.join("download.zip");
        let mut fetched = fetch(
            &local,
            &download_of(&bytes),
            &zip,
            &AtomicBool::new(false),
            &mut |_| {},
        )
        .unwrap();
        assert_eq!(std::fs::read(&zip).unwrap(), bytes);
        // The open file is at its start and holds the same bytes.
        let mut read = Vec::new();
        fetched.read_to_end(&mut read).unwrap();
        assert_eq!(read, bytes);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn unpacks_plain_files_with_the_programs_executable() {
        let (dir, result) = try_unpack("good", &package(|_| {}));
        let manifest = result.unwrap();
        assert_eq!(manifest.id, GROQ);
        let mode = |path: &str| {
            std::fs::metadata(dir.join(path))
                .unwrap()
                .permissions()
                .mode()
                & 0o7777
        };
        assert_eq!(mode("bin/tw-plugin-groq"), 0o755);
        assert_eq!(mode("manifest.json"), 0o644);
        assert_eq!(mode("licenses/LICENSE"), 0o644);
        let _ = std::fs::remove_dir_all(dir.parent().unwrap());
    }

    #[test]
    fn strips_special_bits() {
        let bytes = package(|zip| {
            let options = SimpleFileOptions::default().unix_permissions(0o4777);
            zip.start_file("bin/helper", options).unwrap();
            zip.write_all(b"x").unwrap();
        });
        let (dir, result) = try_unpack("bits", &bytes);
        result.unwrap();
        let mode = std::fs::metadata(dir.join("bin/helper"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o7777, 0o755);
        let _ = std::fs::remove_dir_all(dir.parent().unwrap());
    }

    #[test]
    fn refuses_paths_that_lead_elsewhere() {
        for name in [
            "../evil",
            "bin/../../evil",
            "/etc/evil",
            "./manifest2.json",
            "bin//x",
            "bin\\..\\evil",
            "",
        ] {
            let bytes = package(|zip| {
                zip.start_file(name, SimpleFileOptions::default()).unwrap();
                zip.write_all(b"x").unwrap();
            });
            let (problem, detail) = problem("paths", &bytes);
            assert_eq!(problem, Problem::Damaged, "{name:?}: {detail}");
        }
        assert!(!std::env::temp_dir().join("evil").exists());
        assert_eq!(safe_parts(b"bin/x"), Some(vec!["bin".into(), "x".into()]));
        assert_eq!(safe_parts(b"licenses/"), Some(vec!["licenses".into()]));
        assert_eq!(safe_parts(b"bin/\xff"), None);
    }

    #[test]
    fn refuses_links_and_duplicates() {
        let link = package(|zip| {
            zip.add_symlink("bin/link", "/etc/passwd", SimpleFileOptions::default())
                .unwrap();
        });
        assert_eq!(problem("link", &link).0, Problem::Damaged);
        // A plain entry whose mode in the central directory says link, as
        // other packers write links; the writer itself cannot.
        let mut disguised = package(|zip| {
            let options = SimpleFileOptions::default().unix_permissions(0o644);
            zip.start_file("bin/disguised", options).unwrap();
            zip.write_all(b"/etc/passwd").unwrap();
        });
        let name = b"bin/disguised";
        let central = (0..disguised.len() - name.len())
            .rev()
            .find(|&i| &disguised[i..i + name.len()] == name)
            .unwrap();
        // The external attributes sit 8 bytes before the name, followed by
        // the offset of the local header.
        let attributes = central - 8;
        let link = (0o120_777u32 << 16).to_le_bytes();
        disguised[attributes..attributes + 4].copy_from_slice(&link);
        assert_eq!(problem("disguised", &disguised).0, Problem::Damaged);
        // The writer refuses a name twice, so the second one gets another
        // case of the same path through a folder of the file's name.
        let shadow = package(|zip| {
            zip.add_directory("manifest.json/", SimpleFileOptions::default())
                .unwrap();
        });
        assert_eq!(problem("shadow", &shadow).0, Problem::Damaged);
    }

    #[test]
    fn refuses_a_package_that_is_not_the_catalogs_plugin() {
        let other = |id: &str, version: &str| {
            let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
            let options = SimpleFileOptions::default();
            zip.start_file("manifest.json", options).unwrap();
            zip.write_all(manifest(id, version).as_bytes()).unwrap();
            zip.start_file("bin/tw-plugin-groq", options.unix_permissions(0o755))
                .unwrap();
            zip.write_all(b"#!/bin/sh\n").unwrap();
            zip.finish().unwrap().into_inner()
        };
        assert!(try_unpack("other-ok", &other(GROQ, "0.1.1")).1.is_ok());
        for (id, version) in [("com.typewhisper.parakeet", "0.1.1"), (GROQ, "0.1.0")] {
            let (problem, detail) = problem("other", &other(id, version));
            assert_eq!(problem, Problem::Damaged, "{detail}");
        }
        // No manifest, or a program that may not run.
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        zip.start_file("README", SimpleFileOptions::default())
            .unwrap();
        let empty = zip.finish().unwrap().into_inner();
        assert_eq!(problem("empty", &empty).0, Problem::Damaged);
        let mut zip = zip::ZipWriter::new(Cursor::new(Vec::new()));
        let options = SimpleFileOptions::default().unix_permissions(0o644);
        zip.start_file("manifest.json", options).unwrap();
        zip.write_all(manifest(GROQ, "0.1.1").as_bytes()).unwrap();
        zip.start_file("bin/tw-plugin-groq", options).unwrap();
        let not_executable = zip.finish().unwrap().into_inner();
        assert_eq!(problem("noexec", &not_executable).0, Problem::Damaged);
        assert_eq!(problem("garbage", b"not a zip").0, Problem::Damaged);
    }

    #[test]
    fn refuses_too_many_entries() {
        let bytes = package(|zip| {
            for index in 0..MOST_ENTRIES {
                zip.start_file(format!("data/{index}"), SimpleFileOptions::default())
                    .unwrap();
            }
        });
        let (problem, detail) = problem("many", &bytes);
        assert_eq!(problem, Problem::Damaged);
        assert!(detail.contains("entries"), "{detail}");
    }

    #[test]
    fn refuses_entries_that_unpack_to_more_than_they_say() {
        // An entry whose header claims fewer bytes than its data holds:
        // stored, so that the size in the headers is all that limits it.
        let mut bytes = package(|zip| {
            let options =
                SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
            zip.start_file("data/blob", options).unwrap();
            zip.write_all(&[7u8; 64]).unwrap();
        });
        // Patch both size fields of the entry, in the local header and in
        // the central directory, from 64 to 8.
        let name = b"data/blob";
        let mut patched = 0;
        for start in 0..bytes.len() - name.len() {
            if &bytes[start..start + name.len()] != name {
                continue;
            }
            // The uncompressed size sits 8 bytes before the name in the
            // local header and 22 bytes before it in the central directory.
            for offset in [start.checked_sub(8), start.checked_sub(22)]
                .into_iter()
                .flatten()
            {
                if bytes[offset..offset + 4] == 64u32.to_le_bytes() {
                    bytes[offset..offset + 4].copy_from_slice(&8u32.to_le_bytes());
                    patched += 1;
                }
            }
        }
        assert!(patched >= 1);
        let (problem, _) = problem("lying", &bytes);
        assert_eq!(problem, Problem::Damaged);
    }

    #[test]
    fn tells_a_full_disk_from_a_damaged_entry() {
        let mut out = Vec::new();
        let written = copy_entry(b"plain".as_slice(), &mut out, "data/blob").unwrap();
        assert_eq!(written, 5);
        assert_eq!(out, b"plain");

        struct Full;
        impl Write for Full {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(io::Error::new(io::ErrorKind::StorageFull, "no space left"))
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let failure = copy_entry(b"plain".as_slice(), &mut Full, "data/blob").unwrap_err();
        assert_eq!(failure.problem, Problem::Disk);
        assert!(failure.detail.contains("data/blob"), "{}", failure.detail);

        struct Broken;
        impl Read for Broken {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::Error::new(io::ErrorKind::InvalidData, "bad checksum"))
            }
        }
        let failure = copy_entry(Broken, &mut Vec::new(), "data/blob").unwrap_err();
        assert_eq!(failure.problem, Problem::Damaged);
    }
}
