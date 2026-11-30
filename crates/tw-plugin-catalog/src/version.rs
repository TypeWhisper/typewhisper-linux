//! Plugin and app versions in the catalog.

use std::cmp::Ordering;
use std::fmt;
use std::hash::{Hash, Hasher};
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// A version such as `0.2.0`: one to four whole numbers separated by dots,
/// without leading zeros, signs or suffixes. Missing parts count as zero, so
/// `1.0` and `1.0.0` are the same version.
#[derive(Debug, Clone)]
pub struct Version(Vec<u64>);

/// The text is not a version in the catalog's sense.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseVersionError(String);

impl fmt::Display for ParseVersionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:?} is not a version of one to four numbers separated by dots",
            self.0
        )
    }
}

impl std::error::Error for ParseVersionError {}

impl Version {
    pub const MAX_PARTS: usize = 4;

    pub fn parse(text: &str) -> Result<Self, ParseVersionError> {
        let error = || ParseVersionError(text.to_owned());
        let mut parts = Vec::new();
        for part in text.split('.') {
            let digits_only = !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
            if !digits_only || (part.len() > 1 && part.starts_with('0')) {
                return Err(error());
            }
            parts.push(part.parse().map_err(|_| error())?);
        }
        if parts.len() > Self::MAX_PARTS {
            return Err(error());
        }
        Ok(Self(parts))
    }

    /// The numbers as written, trailing zeros included.
    pub fn parts(&self) -> &[u64] {
        &self.0
    }

    /// The numbers without trailing zeros. Two versions are equal when these are.
    fn significant(&self) -> &[u64] {
        let len = self.0.iter().rposition(|&n| n != 0).map_or(0, |i| i + 1);
        &self.0[..len]
    }
}

impl PartialEq for Version {
    fn eq(&self, other: &Self) -> bool {
        self.significant() == other.significant()
    }
}

impl Eq for Version {}

impl Hash for Version {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.significant().hash(state);
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        // Without trailing zeros, comparing part by part with a shorter list
        // first is the same as padding the shorter one with zeros.
        self.significant().cmp(other.significant())
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, part) in self.0.iter().enumerate() {
            if i > 0 {
                f.write_str(".")?;
            }
            write!(f, "{part}")?;
        }
        Ok(())
    }
}

impl FromStr for Version {
    type Err = ParseVersionError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Self::parse(text)
    }
}

impl Serialize for Version {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for Version {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Self::parse(&text).map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(text: &str) -> Version {
        Version::parse(text).unwrap()
    }

    #[test]
    fn compares_part_by_part() {
        assert!(v("0.10.0") > v("0.9.0"));
        assert!(v("1.2.3") < v("1.10"));
        assert!(v("0.2.0") > v("0.1.9"));
        assert!(v("1") < v("1.0.0.1"));
        assert!(v("2") > v("1.99.99.99"));
        assert_eq!(v("1.0").cmp(&v("1.0.0")), Ordering::Equal);
    }

    #[test]
    fn trailing_zeros_do_not_count() {
        assert_eq!(v("1.0"), v("1.0.0"));
        assert_eq!(v("0"), v("0.0.0.0"));
        let mut seen = std::collections::HashSet::new();
        seen.insert(v("1.0"));
        assert!(seen.contains(&v("1.0.0")));
        // The text keeps its parts.
        assert_eq!(v("1.0.0").to_string(), "1.0.0");
        assert_eq!(v("1.0.0").parts(), &[1, 0, 0]);
    }

    #[test]
    fn rejects_anything_but_plain_numbers() {
        for text in [
            "",
            ".",
            "1.",
            ".1",
            "1..2",
            "v1",
            "1.0-beta",
            "1.0+build",
            "1.2.3.4.5",
            "01",
            "1.01",
            " 1",
            "1 ",
            "-1",
            "+1",
            "1.a",
            "1,2",
            "١",
            "99999999999999999999",
        ] {
            assert!(Version::parse(text).is_err(), "{text:?} was accepted");
        }
        assert_eq!(v("0.0.1").parts(), &[0, 0, 1]);
        assert_eq!(v("10.20.30.40").parts(), &[10, 20, 30, 40]);
    }

    #[test]
    fn the_apps_own_version_is_a_catalog_version() {
        // The app passes its Cargo version as the host version.
        Version::parse(env!("CARGO_PKG_VERSION")).unwrap();
    }

    #[test]
    fn reads_and_writes_json_strings() {
        let version: Version = serde_json::from_str("\"0.2.0\"").unwrap();
        assert_eq!(version, v("0.2"));
        assert_eq!(serde_json::to_string(&version).unwrap(), "\"0.2.0\"");
        assert!(serde_json::from_str::<Version>("\"0.2.0-rc1\"").is_err());
        assert!(serde_json::from_str::<Version>("2").is_err());
    }
}
