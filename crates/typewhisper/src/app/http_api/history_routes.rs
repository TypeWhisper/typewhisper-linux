//! The local API's History routes, as on macOS: `GET /v1/history` lists the
//! entries, newest first, a page at a time and optionally only those that
//! hold a text; `DELETE /v1/history?id=` deletes one with its recording.
//! Both work while "Save history" is off, as on macOS.

use std::rc::Rc;

use gtk::glib;
use serde_json::{Value, json};

use super::object;
use crate::api::discovery;
use crate::api::http::{Request, Response};
use crate::app::{App, usage};
use crate::history::Record;

/// The entries a page has unless the client asks for another number.
const DEFAULT_LIMIT: usize = 50;
/// The most entries a page has, as on macOS.
const MAX_LIMIT: usize = 200;

/// `GET /v1/history?q=&limit=&offset=`.
pub(super) fn list(app: &App, request: &Request) -> Response {
    let query = request.head.query("q").unwrap_or_default();
    let limit = limit(request.head.query("limit"));
    let offset = offset(request.head.query("offset"));
    let history = app.usage.history.borrow();
    Response::json(200, &page(history.records(), query, limit, offset))
}

/// `DELETE /v1/history?id=<UUID>`.
pub(super) fn delete(app: &Rc<App>, request: &Request) -> Response {
    let Some(id) = request
        .head
        .query("id")
        .map(str::trim)
        .filter(|id| discovery::is_uuid(id))
    else {
        return Response::error(400, "Missing or invalid 'id' query parameter");
    };
    let deleted = {
        let mut history = app.usage.history.borrow_mut();
        // macOS compares the UUID, so its case does not matter.
        let Some(stored) = history
            .records()
            .iter()
            .find(|r| r.id.eq_ignore_ascii_case(id))
            .map(|r| r.id.clone())
        else {
            return Response::error(404, "History entry not found");
        };
        history.delete(&[stored])
    };
    if let Err(error) = deleted {
        eprintln!("typewhisper: deleting a History entry for the API: {error}");
        return Response::error(500, "History entry could not be deleted");
    }
    usage::refresh_history(app);
    Response::json(200, &json!({"deleted": true}))
}

/// The page size a client asks for, between 0 and 200; 50 when it asks
/// for none or not for a number.
fn limit(value: Option<&str>) -> usize {
    match value.and_then(|v| v.parse::<i64>().ok()) {
        Some(limit) => usize::try_from(limit.max(0)).map_or(MAX_LIMIT, |l| l.min(MAX_LIMIT)),
        None => DEFAULT_LIMIT,
    }
}

/// The entries a client skips; 0 when it asks for none, fewer or not for a
/// number.
fn offset(value: Option<&str>) -> usize {
    value
        .and_then(|v| v.parse::<i64>().ok())
        .and_then(|offset| usize::try_from(offset).ok())
        .unwrap_or(0)
}

/// The answer for `records`, as the macOS app writes it.
fn page(records: &[Record], query: &str, limit: usize, offset: usize) -> Value {
    let query = query.trim().to_lowercase();
    let mut found: Vec<&Record> = records
        .iter()
        .filter(|r| query.is_empty() || holds(r, &query))
        .collect();
    // Newest first; entries of the same moment keep their order.
    found.sort_by_key(|r| std::cmp::Reverse(r.timestamp));
    let entries: Vec<Value> = found
        .iter()
        .skip(offset)
        .take(limit)
        .map(|r| entry(r))
        .collect();
    json!({
        "entries": entries,
        "total": found.len(),
        "limit": limit,
        "offset": offset,
    })
}

/// Whether the texts, the app or the web page's domain of `record` hold
/// `query`, which is in lower case, as the macOS app searches.
fn holds(record: &Record, query: &str) -> bool {
    let has = |text: &str| text.to_lowercase().contains(query);
    has(&record.raw_text)
        || has(&record.final_text)
        || record.app_name.as_deref().is_some_and(has)
        || app_url(record).and_then(domain).is_some_and(|d| has(&d))
}

/// The web page the text went to, which only entries from macOS have.
fn app_url(record: &Record) -> Option<&str> {
    record.extra.get("appURL").and_then(Value::as_str)
}

fn domain(url: &str) -> Option<String> {
    let uri = glib::Uri::parse(url, glib::UriFlags::NONE).ok()?;
    uri.host().map(|host| host.to_string())
}

/// An entry, without the members it has not got, as on macOS.
fn entry(record: &Record) -> Value {
    object(vec![
        ("id", json!(record.id)),
        ("text", json!(record.final_text)),
        ("raw_text", json!(record.raw_text)),
        ("timestamp", json!(record.timestamp.iso_seconds())),
        ("app_name", json!(record.app_name)),
        ("app_bundle_id", json!(record.app_bundle_identifier)),
        ("app_url", json!(app_url(record))),
        ("duration", seconds(record.duration_seconds)),
        ("language", json!(record.language)),
        ("engine", json!(record.engine_used)),
        ("model", json!(record.model_used)),
        ("words_count", json!(record.words_count)),
    ])
}

/// Seconds as the macOS app writes a `Double`: `5` when whole, `1.5`
/// otherwise.
fn seconds(value: f64) -> Value {
    if value.is_finite() && value.fract() == 0.0 && value.abs() < 1e15 {
        json!(value as i64)
    } else if value.is_finite() {
        json!(value)
    } else {
        json!(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::history::Timestamp;

    fn record(id: &str, millis: i64, raw: &str, text: &str) -> Record {
        let mut record = Record::new(Timestamp(millis), raw, text, "whisper");
        record.id = id.to_owned();
        record
    }

    #[test]
    fn reads_the_page_as_the_macos_app_does() {
        assert_eq!(limit(None), 50);
        assert_eq!(limit(Some("abc")), 50);
        assert_eq!(limit(Some("-5")), 0);
        assert_eq!(limit(Some("10")), 10);
        assert_eq!(limit(Some("500")), 200);
        assert_eq!(limit(Some("99999999999999999999")), 50);
        assert_eq!(offset(None), 0);
        assert_eq!(offset(Some("-3")), 0);
        assert_eq!(offset(Some("x")), 0);
        assert_eq!(offset(Some("7")), 7);
    }

    #[test]
    fn writes_entries_newest_first_without_what_they_have_not() {
        let mut old = record("A", 1_000, "five dollars", "$5");
        old.app_name = Some("Text Editor".into());
        old.app_bundle_identifier = Some("org.gnome.TextEditor".into());
        old.duration_seconds = 5.0;
        old.language = Some("en".into());
        old.model_used = Some("small".into());
        old.extra
            .insert("appURL".into(), json!("https://docs.example.com/page"));
        let mut new = record("B", 2_500, "hello", "Hello");
        new.duration_seconds = 1.5;
        let records = [old, new];
        let page = page(&records, "", 50, 0);
        assert_eq!(page["total"], 2);
        assert_eq!(page["limit"], 50);
        assert_eq!(page["offset"], 0);
        let entries = page["entries"].as_array().unwrap();
        assert_eq!(entries[0]["id"], "B");
        assert_eq!(entries[0]["timestamp"], "1970-01-01T00:00:02Z");
        assert_eq!(entries[0]["duration"], json!(1.5));
        assert!(entries[0].get("app_name").is_none());
        assert!(entries[0].get("language").is_none());
        assert_eq!(
            entries[1],
            json!({
                "id": "A",
                "text": "$5",
                "raw_text": "five dollars",
                "timestamp": "1970-01-01T00:00:01Z",
                "app_name": "Text Editor",
                "app_bundle_id": "org.gnome.TextEditor",
                "app_url": "https://docs.example.com/page",
                "duration": 5,
                "language": "en",
                "engine": "whisper",
                "model": "small",
                "words_count": 1,
            })
        );
        // The members keep the macOS app's order.
        let keys: Vec<&String> = entries[1].as_object().unwrap().keys().collect();
        assert_eq!(keys[..4], ["id", "text", "raw_text", "timestamp"]);
    }

    #[test]
    fn searches_one_text_in_texts_apps_and_domains() {
        let mut first = record("A", 1_000, "five dollars", "$5");
        first
            .extra
            .insert("appURL".into(), json!("https://docs.example.com/page"));
        let mut second = record("B", 2_000, "hello there", "Hello there.");
        second.app_name = Some("Text Editor".into());
        let records = [first, second];
        let ids = |query: &str, limit: usize, offset: usize| -> (Vec<String>, u64) {
            let page = page(&records, query, limit, offset);
            let ids = page["entries"]
                .as_array()
                .unwrap()
                .iter()
                .map(|e| e["id"].as_str().unwrap().to_owned())
                .collect();
            (ids, page["total"].as_u64().unwrap())
        };
        assert_eq!(ids("  FIVE ", 50, 0), (vec!["A".into()], 1));
        assert_eq!(ids("$5", 50, 0), (vec!["A".into()], 1));
        assert_eq!(ids("example.com", 50, 0), (vec!["A".into()], 1));
        assert_eq!(ids("/page", 50, 0), (vec![], 0));
        assert_eq!(ids("text edit", 50, 0), (vec!["B".into()], 1));
        // One text, not words that may stand apart.
        assert_eq!(ids("hello editor", 50, 0), (vec![], 0));
        assert_eq!(ids("", 1, 1), (vec!["A".into()], 2));
        assert_eq!(ids("", 0, 0), (vec![], 2));
        assert_eq!(ids("", 50, 9), (vec![], 2));
    }

    #[test]
    fn writes_seconds_as_swift_does() {
        assert_eq!(seconds(5.0), json!(5));
        assert_eq!(seconds(0.0), json!(0));
        assert_eq!(seconds(1.25), json!(1.25));
        assert_eq!(seconds(f64::NAN), json!(0));
    }
}
