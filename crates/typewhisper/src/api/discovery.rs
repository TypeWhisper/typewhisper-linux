//! How local clients find the API: `api-discovery.json` and `api-port` in
//! the app's data folder, the Linux place of the macOS app's Application
//! Support folder, with the fields of the Windows app's file. Both are the
//! user's alone and go when the server stops.
//!
//! The token stays the same across restarts, in `api-token` in the state
//! folder. It is not in the desktop's keyring: the server starts with the
//! app, also at login without its window, where a locked keyring would ask
//! for a password; the discovery file holds the token in plain text anyway,
//! as on macOS and Windows.

use std::fs::{self, File};
use std::io::{self, Read};
use std::path::PathBuf;

use serde_json::{Value, json};
use tw_platform::files;

pub const DISCOVERY_FILE: &str = "api-discovery.json";
pub const PORT_FILE: &str = "api-port";
const TOKEN_FILE: &str = "api-token";
pub const DEFAULT_PORT: u16 = 8978;
/// The version of the routes and answers, as on macOS and Windows.
pub const API_VERSION: &str = "1.2";

/// Writes both files for a server on `port`.
pub fn write(port: u16, token: &str, requires_authentication: bool) -> io::Result<()> {
    let dir = tw_platform::data_dir()?;
    let document = json!({
        "api_version": API_VERSION,
        "base_url": format!("http://127.0.0.1:{port}"),
        "host": "127.0.0.1",
        "pid": std::process::id(),
        "port": port,
        "requires_authentication": requires_authentication,
        "token": token,
        "version": 1,
    });
    let mut text = serde_json::to_string_pretty(&document).map_err(io::Error::other)?;
    text.push('\n');
    files::write_private(&dir.join(DISCOVERY_FILE), text.as_bytes())?;
    files::write_private(&dir.join(PORT_FILE), port.to_string().as_bytes())
}

/// Removes both files.
pub fn remove() {
    let Ok(dir) = tw_platform::data_dir() else {
        return;
    };
    for name in [DISCOVERY_FILE, PORT_FILE] {
        match fs::remove_file(dir.join(name)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => {
                eprintln!("typewhisper: removing {name}: {e}");
            }
            _ => {}
        }
    }
}

/// The saved token, or a new one, saved for the next start.
pub fn load_or_create_token() -> io::Result<String> {
    let path = tw_platform::state_dir()?.join(TOKEN_FILE);
    match fs::read_to_string(&path) {
        Ok(token) if !token.trim().is_empty() => return Ok(token.trim().to_owned()),
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let token = new_token()?;
    files::write_private(&path, token.as_bytes())?;
    Ok(token)
}

/// 32 random bytes in URL-safe Base64 without padding, as on macOS.
fn new_token() -> io::Result<String> {
    Ok(base64_url(&random_bytes(32)?))
}

pub fn random_bytes(count: usize) -> io::Result<Vec<u8>> {
    let mut bytes = vec![0u8; count];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes)
}

/// A random UUID in its usual upper-case form, as the macOS app writes
/// session IDs.
pub fn new_uuid() -> io::Result<String> {
    let mut b = random_bytes(16)?;
    b[6] = (b[6] & 0x0F) | 0x40;
    b[8] = (b[8] & 0x3F) | 0x80;
    let hex: String = b.iter().map(|byte| format!("{byte:02X}")).collect();
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    ))
}

/// Whether `text` is a UUID, in either case.
pub fn is_uuid(text: &str) -> bool {
    let groups: Vec<&str> = text.split('-').collect();
    groups.iter().map(|g| g.len()).eq([8, 4, 4, 4, 12])
        && groups
            .iter()
            .all(|g| g.chars().all(|c| c.is_ascii_hexdigit()))
}

fn base64_url(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, b)| n | u32::from(*b) << (16 - 8 * i));
        let digits = chunk.len() + 1;
        for i in 0..digits {
            out.push(ALPHABET[(n >> (18 - 6 * i) & 63) as usize] as char);
        }
    }
    out
}

/// What a client reads from the discovery file.
#[derive(Debug, Clone, PartialEq)]
pub struct Discovery {
    pub port: u16,
    pub token: Option<String>,
    pub requires_authentication: bool,
    pub pid: Option<u32>,
}

/// The app's data folder as a client finds it, without creating it.
pub fn data_path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .map(|home| home.join(".local/share"))
        })?;
    Some(base.join("typewhisper"))
}

/// Reads the discovery file, or the port file of an older server.
pub fn read() -> Option<Discovery> {
    let dir = data_path()?;
    if let Some(discovery) = fs::read_to_string(dir.join(DISCOVERY_FILE))
        .ok()
        .and_then(|text| parse(&text))
    {
        return Some(discovery);
    }
    let port = fs::read_to_string(dir.join(PORT_FILE))
        .ok()?
        .trim()
        .parse()
        .ok()?;
    Some(Discovery {
        port,
        token: None,
        requires_authentication: true,
        pid: None,
    })
}

pub fn parse(text: &str) -> Option<Discovery> {
    let value: Value = serde_json::from_str(text).ok()?;
    let port = value["port"].as_u64().and_then(|p| u16::try_from(p).ok())?;
    if port == 0 {
        return None;
    }
    Some(Discovery {
        port,
        token: value["token"]
            .as_str()
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .map(str::to_owned),
        requires_authentication: value["requires_authentication"].as_bool().unwrap_or(true),
        pid: value["pid"].as_u64().and_then(|p| u32::try_from(p).ok()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_tokens_as_url_safe_base64() {
        assert_eq!(base64_url(b""), "");
        assert_eq!(base64_url(b"f"), "Zg");
        assert_eq!(base64_url(b"fo"), "Zm8");
        assert_eq!(base64_url(b"foo"), "Zm9v");
        assert_eq!(base64_url(&[0xFB, 0xFF]), "-_8");
        assert_eq!(new_token().unwrap().len(), 43);
    }

    #[test]
    fn makes_version_4_uuids() {
        let id = new_uuid().unwrap();
        assert!(is_uuid(&id), "{id}");
        assert_eq!(&id[14..15], "4");
        assert!(!is_uuid("not-a-uuid"));
        assert!(is_uuid("5f0c1c8e-2b8e-4c5a-9d55-0a1b2c3d4e5f"));
    }

    #[test]
    fn reads_the_files_of_this_and_the_other_apps() {
        let windows = r#"{"version":1,"port":8979,"token":" abc ","host":"127.0.0.1",
            "base_url":"http://127.0.0.1:8979","pid":42,"api_version":"1.2",
            "requires_authentication":false}"#;
        assert_eq!(
            parse(windows),
            Some(Discovery {
                port: 8979,
                token: Some("abc".into()),
                requires_authentication: false,
                pid: Some(42),
            })
        );
        let mac = r#"{"port":8978,"token":"t","version":1}"#;
        let mac = parse(mac).unwrap();
        assert!(mac.requires_authentication);
        assert_eq!(mac.pid, None);
        assert_eq!(parse(r#"{"port":0}"#), None);
        assert_eq!(parse("nonsense"), None);
    }
}
