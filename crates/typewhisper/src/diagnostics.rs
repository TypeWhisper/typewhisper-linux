//! Diagnostics for support, as on macOS and Windows: the error log that the
//! Error Log window lists, as on macOS; the local diagnostic log of
//! content-free events, as on Windows; and the parts of the support report
//! that "Export Diagnostics" writes, which need no GTK.

pub mod error_log;
pub mod log;
pub mod report;

/// The current time as ISO 8601 in UTC, as the files store it.
pub fn now_iso8601() -> String {
    gtk::glib::DateTime::now_utc()
        .ok()
        .and_then(|now| now.format_iso8601().ok())
        .map(|text| text.to_string())
        .unwrap_or_default()
}

/// The seconds since 1970 of an ISO 8601 time, if it is one.
pub fn unix_seconds(iso8601: &str) -> Option<i64> {
    gtk::glib::DateTime::from_iso8601(iso8601, None)
        .ok()
        .map(|time| time.to_unix())
}

/// The seconds since 1970 now.
pub fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_times_it_writes() {
        let now = now_iso8601();
        assert!(now.ends_with('Z'), "{now}");
        let seconds = unix_seconds(&now).expect("a time");
        assert!((seconds - now_unix()).abs() < 5);
        assert_eq!(unix_seconds("2026-12-03T14:00:00Z"), Some(1_796_306_400));
        assert_eq!(unix_seconds("yesterday"), None);
    }
}
