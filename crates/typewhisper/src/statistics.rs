//! Usage statistics, as in the macOS app: a total for each day with a
//! transcription, kept apart from History, so that they stay when History is
//! off, cleared or trimmed by its retention.
//!
//! The days are in `usage-statistics.json` in the app's data folder, with the
//! field names of the macOS app's `UsageStatisticsDay` and its keys for apps
//! (`b:<app ID>` or `n:<name>`) and models (`<engine>||<model>`). A day is the
//! local calendar date of the transcriptions it counts. Fields this version
//! does not know are kept when the file is written.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tw_platform::files;

use crate::history::Timestamp;
use crate::recovery;

/// The file in the app's data folder.
pub const FILE: &str = "usage-statistics.json";
const SCHEMA_VERSION: u64 = 1;
/// Words a minute of typing, which "Time Saved" compares speech to, as on
/// macOS.
const TYPING_WPM: f64 = 45.0;
/// How many apps Top Apps lists, as on macOS.
const TOP_APPS: usize = 8;

/// A calendar date, as days since 1970-01-01.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Day(pub i64);

impl Day {
    pub fn from_date(year: i64, month: u32, day: u32) -> Self {
        // Howard Hinnant's days_from_civil.
        let year = if month <= 2 { year - 1 } else { year };
        let era = year.div_euclid(400);
        let yoe = year.rem_euclid(400);
        let month = i64::from(month);
        let doy =
            (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + i64::from(day) - 1;
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
        Self(era * 146_097 + doe - 719_468)
    }

    pub fn date(self) -> (i64, u32, u32) {
        recovery::civil_date(self.0)
    }

    /// `2026-12-03`.
    pub fn text(self) -> String {
        let (year, month, day) = self.date();
        format!("{year:04}-{month:02}-{day:02}")
    }

    pub fn parse(text: &str) -> Option<Self> {
        let mut parts = text.split('-');
        let year = parts.next()?.parse().ok()?;
        let month = parts.next()?.parse().ok()?;
        let day = parts.next()?.parse().ok()?;
        if parts.next().is_some() || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
            return None;
        }
        let parsed = Self::from_date(year, month, day);
        (parsed.date() == (year, month, day)).then_some(parsed)
    }

    /// 0 for Monday to 6 for Sunday. 1970-01-01 was a Thursday.
    pub fn weekday(self) -> usize {
        (self.0 + 3).rem_euclid(7) as usize
    }

    pub fn minus(self, days: i64) -> Self {
        Self(self.0 - days)
    }
}

/// The local date and hour of a moment.
pub fn local(time: Timestamp) -> (Day, u32) {
    gtk::glib::DateTime::from_unix_local(time.seconds())
        .map(|local| {
            (
                Day::from_date(
                    i64::from(local.year()),
                    local.month() as u32,
                    local.day_of_month() as u32,
                ),
                local.hour() as u32,
            )
        })
        .unwrap_or((Day(time.seconds().div_euclid(86_400)), 0))
}

/// How long from `time` until the next local day begins, and a second
/// more, so that a timer set to it runs on the new day.
pub fn until_next_day(time: Timestamp) -> Duration {
    use gtk::glib::DateTime;
    let midnight = DateTime::from_unix_local(time.seconds())
        .and_then(|now| now.add_days(1))
        .and_then(|next| {
            DateTime::from_local(next.year(), next.month(), next.day_of_month(), 0, 0, 0.0)
        });
    let seconds = match midnight {
        Ok(midnight) => midnight.to_unix() - time.seconds(),
        // Without the local time, look again within the hour.
        Err(_) => 3_600,
    };
    Duration::from_secs(seconds.clamp(1, 26 * 3_600).unsigned_abs() + 1)
}

/// What one day counts, with the macOS app's field names.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DayTotals {
    /// The local date, `2026-12-03`.
    pub day: String,
    pub transcription_count: u64,
    pub total_words: u64,
    pub total_duration_seconds: f64,
    /// The apps with an ID, for "Apps Used".
    #[serde(default)]
    pub app_bundle_identifiers: BTreeSet<String>,
    /// Transcriptions by app key, see [`app_key`].
    #[serde(default)]
    pub app_counts: BTreeMap<String, u64>,
    /// Transcriptions by model key, see [`model_key`].
    #[serde(default)]
    pub model_counts: BTreeMap<String, u64>,
    /// Transcriptions by local hour, 0 to 23.
    #[serde(default = "no_hours")]
    pub hour_counts: Vec<u64>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

fn no_hours() -> Vec<u64> {
    vec![0; 24]
}

impl DayTotals {
    fn new(day: Day) -> Self {
        Self {
            day: day.text(),
            transcription_count: 0,
            total_words: 0,
            total_duration_seconds: 0.0,
            app_bundle_identifiers: BTreeSet::new(),
            app_counts: BTreeMap::new(),
            model_counts: BTreeMap::new(),
            hour_counts: no_hours(),
            extra: Map::new(),
        }
    }
}

/// `b:<app ID>`, else `n:<name>`, else `unknown`, as on macOS.
pub fn app_key(app_id: Option<&str>, app_name: Option<&str>) -> String {
    fn trimmed(text: Option<&str>) -> Option<&str> {
        text.map(str::trim).filter(|t| !t.is_empty())
    }
    if let Some(id) = trimmed(app_id) {
        format!("b:{id}")
    } else if let Some(name) = trimmed(app_name) {
        format!("n:{name}")
    } else {
        "unknown".into()
    }
}

/// The app ID or the name an app key was made of.
pub fn parse_app_key(key: &str) -> (Option<&str>, Option<&str>) {
    if let Some(id) = key.strip_prefix("b:") {
        (Some(id), None)
    } else if let Some(name) = key.strip_prefix("n:") {
        (None, Some(name))
    } else {
        (None, None)
    }
}

/// `<engine>||<model>`, or the engine alone without a model, as on macOS.
pub fn model_key(engine: &str, model: Option<&str>) -> String {
    match model.map(str::trim) {
        Some(model) if !model.is_empty() && model != engine => format!("{engine}||{model}"),
        _ => engine.to_owned(),
    }
}

pub fn parse_model_key(key: &str) -> (&str, Option<&str>) {
    match key.split_once("||") {
        Some((engine, model)) => (engine, Some(model).filter(|m| !m.is_empty())),
        None => (key, None),
    }
}

/// One transcription, as the statistics count it.
pub struct Use<'a> {
    pub time: Timestamp,
    pub words: u64,
    pub seconds: f64,
    pub app_id: Option<&'a str>,
    pub app_name: Option<&'a str>,
    pub engine: &'a str,
    pub model: Option<&'a str>,
}

pub struct Statistics {
    file: PathBuf,
    days: BTreeMap<Day, DayTotals>,
    extra: Map<String, Value>,
}

impl Statistics {
    /// Reads the statistics from `dir`, the app's data folder. A file that
    /// cannot be read gives none, and stays until the next transcription.
    pub fn load(dir: &Path) -> Self {
        let mut statistics = Self {
            file: dir.join(FILE),
            days: BTreeMap::new(),
            extra: Map::new(),
        };
        let text = match std::fs::read_to_string(&statistics.file) {
            Ok(text) => text,
            Err(error) => {
                if error.kind() != io::ErrorKind::NotFound {
                    eprintln!("typewhisper: reading the usage statistics: {error}");
                }
                return statistics;
            }
        };
        let Ok(mut fields) = serde_json::from_str::<Map<String, Value>>(&text) else {
            eprintln!("typewhisper: the usage statistics cannot be read");
            return statistics;
        };
        let days = match fields.remove("days") {
            Some(Value::Array(days)) => days,
            _ => Vec::new(),
        };
        fields.remove("schemaVersion");
        statistics.extra = fields;
        for value in days {
            match serde_json::from_value::<DayTotals>(value) {
                Ok(mut totals) => {
                    let Some(day) = Day::parse(&totals.day) else {
                        continue;
                    };
                    totals.hour_counts.resize(24, 0);
                    statistics.days.insert(day, totals);
                }
                Err(error) => eprintln!("typewhisper: a day of the statistics: {error}"),
            }
        }
        statistics
    }

    /// Counts a transcription on its local day, and saves.
    pub fn record(&mut self, used: &Use<'_>) -> io::Result<()> {
        let (day, hour) = local(used.time);
        self.record_on(day, hour, used);
        self.save()
    }

    /// Counts several transcriptions, such as those a settings backup adds
    /// to History, and saves once.
    pub fn record_all(&mut self, uses: &[Use<'_>]) -> io::Result<()> {
        if uses.is_empty() {
            return Ok(());
        }
        for used in uses {
            let (day, hour) = local(used.time);
            self.record_on(day, hour, used);
        }
        self.save()
    }

    fn record_on(&mut self, day: Day, hour: u32, used: &Use<'_>) {
        let totals = self.days.entry(day).or_insert_with(|| DayTotals::new(day));
        totals.transcription_count += 1;
        totals.total_words += used.words;
        if used.seconds.is_finite() && used.seconds > 0.0 {
            totals.total_duration_seconds += used.seconds;
        }
        if let Some(id) = used.app_id.map(str::trim).filter(|id| !id.is_empty()) {
            totals.app_bundle_identifiers.insert(id.to_owned());
        }
        *totals
            .app_counts
            .entry(app_key(used.app_id, used.app_name))
            .or_default() += 1;
        let engine = used.engine.trim();
        if !engine.is_empty() {
            *totals
                .model_counts
                .entry(model_key(engine, used.model))
                .or_default() += 1;
        }
        if let Some(count) = totals.hour_counts.get_mut(hour as usize) {
            *count += 1;
        }
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.days.is_empty()
    }

    /// Removes every day, as "Clear Statistics" does.
    pub fn clear(&mut self) -> io::Result<()> {
        let before = std::mem::take(&mut self.days);
        let saved = self.save();
        if saved.is_err() {
            self.days = before;
        }
        saved
    }

    fn save(&self) -> io::Result<()> {
        let mut file = Map::new();
        file.insert("schemaVersion".into(), json!(SCHEMA_VERSION));
        let days: Vec<Value> = self
            .days
            .values()
            .map(|d| serde_json::to_value(d).map_err(io::Error::other))
            .collect::<io::Result<_>>()?;
        file.insert("days".into(), Value::Array(days));
        for (key, value) in &self.extra {
            file.insert(key.clone(), value.clone());
        }
        let text = serde_json::to_vec_pretty(&Value::Object(file)).map_err(io::Error::other)?;
        if let Some(dir) = self.file.parent() {
            files::create_private_folder(dir)?;
        }
        files::write_private(&self.file, &text)
    }

    /// The days from `first` to `last`, both included.
    fn between(&self, first: Day, last: Day) -> impl Iterator<Item = (&Day, &DayTotals)> {
        self.days.range(first..=last)
    }

    fn summary(&self, first: Day, last: Day) -> Summary {
        let mut summary = Summary::default();
        for (_, totals) in self.between(first, last) {
            summary.transcriptions += totals.transcription_count;
            summary.words += totals.total_words;
            summary.seconds += totals.total_duration_seconds;
            summary
                .apps
                .extend(totals.app_bundle_identifiers.iter().cloned());
        }
        summary
    }

    /// What the Statistics page shows for `period`, up to `today`. `app`
    /// names an app by its ID or the name it had; `model` names an engine
    /// and model, and models with the same name count together.
    pub fn report(
        &self,
        period: Period,
        today: Day,
        app: impl Fn(Option<&str>, Option<&str>) -> String,
        model: impl Fn(&str, Option<&str>) -> String,
    ) -> Report {
        let first = match period.days() {
            Some(days) => today.minus(days - 1),
            None => self.days.keys().next().copied().unwrap_or(today).min(today),
        };
        let summary = self.summary(first, today);
        let trend = period.days().map(|days| {
            let before = self.summary(first.minus(days), first.minus(1));
            Trend::between(&summary, &before)
        });
        let active: Vec<Day> = self.between(first, today).map(|(day, _)| *day).collect();
        let (current_streak, longest_streak) = streaks(&active, today);

        // As on macOS, All Time shows 30 days while there is no data.
        let chart_first = match period.days() {
            None if self.days.is_empty() => today.minus(29),
            _ => first,
        };
        let chart = (chart_first.0..=today.0)
            .map(|day| {
                let totals = self.days.get(&Day(day));
                ChartDay {
                    day: Day(day),
                    words: totals.map_or(0, |t| t.total_words),
                    seconds: totals.map_or(0.0, |t| t.total_duration_seconds),
                }
            })
            .collect();

        let mut apps: BTreeMap<String, u64> = BTreeMap::new();
        let mut models: BTreeMap<String, u64> = BTreeMap::new();
        let mut hours = [[0u64; 24]; 7];
        for (day, totals) in self.between(first, today) {
            for (key, count) in &totals.app_counts {
                *apps.entry(key.clone()).or_default() += count;
            }
            for (key, count) in &totals.model_counts {
                let (engine, name) = parse_model_key(key);
                *models.entry(model(engine, name)).or_default() += count;
            }
            for (hour, count) in totals.hour_counts.iter().take(24).enumerate() {
                hours[day.weekday()][hour] += count;
            }
        }
        let shares = |counts: BTreeMap<String, u64>| {
            let total: u64 = counts.values().sum();
            let mut shares: Vec<Share> = counts
                .into_iter()
                .map(|(label, count)| Share {
                    label,
                    count,
                    percent: count as f64 / total.max(1) as f64 * 100.0,
                })
                .collect();
            // Most first; the same count by name.
            shares.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.label.cmp(&b.label)));
            shares
        };
        let mut top_apps = shares(apps.into_iter().fold(
            BTreeMap::new(),
            |mut named, (key, count)| {
                let (id, name) = parse_app_key(&key);
                *named.entry(app(id, name)).or_default() += count;
                named
            },
        ));
        top_apps.truncate(TOP_APPS);

        Report {
            has_any_data: !self.days.is_empty(),
            days_active: active.len() as u64,
            current_streak,
            longest_streak,
            summary,
            trend,
            chart,
            top_apps,
            hours,
            models: shares(models),
        }
    }
}

/// The streak that reaches today or yesterday, and the longest, in days.
fn streaks(active: &[Day], today: Day) -> (u64, u64) {
    let mut longest = 0;
    let mut run = 0;
    let mut previous: Option<Day> = None;
    for day in active {
        run = match previous {
            Some(previous) if day.0 == previous.0 + 1 => run + 1,
            _ => 1,
        };
        longest = longest.max(run);
        previous = Some(*day);
    }
    let contains = |day: Day| active.binary_search(&day).is_ok();
    let mut cursor = if contains(today) {
        today
    } else {
        today.minus(1)
    };
    let mut current = 0;
    while contains(cursor) {
        current += 1;
        cursor = cursor.minus(1);
    }
    (current, longest)
}

/// The Statistics page's periods.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Period {
    Week,
    Month,
    AllTime,
}

impl Period {
    pub fn days(self) -> Option<i64> {
        match self {
            Period::Week => Some(7),
            Period::Month => Some(30),
            Period::AllTime => None,
        }
    }
}

/// The totals of a period.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Summary {
    pub transcriptions: u64,
    pub words: u64,
    pub seconds: f64,
    /// The apps with an ID.
    pub apps: BTreeSet<String>,
}

impl Summary {
    /// Words a minute of speech, 0 without either.
    pub fn wpm(&self) -> f64 {
        let minutes = self.seconds / 60.0;
        if minutes > 0.0 && self.words > 0 {
            self.words as f64 / minutes
        } else {
            0.0
        }
    }

    /// Minutes saved over typing at 45 words a minute; less than 0 when
    /// speaking took longer.
    pub fn saved_minutes(&self) -> f64 {
        self.words as f64 / TYPING_WPM - self.seconds / 60.0
    }
}

/// How each card's value changed from the period before, in percent;
/// `None` where the period before had none.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Trend {
    pub transcriptions: Option<f64>,
    pub words: Option<f64>,
    pub seconds: Option<f64>,
    pub wpm: Option<f64>,
    pub apps: Option<f64>,
    pub saved_minutes: Option<f64>,
}

impl Trend {
    fn between(now: &Summary, before: &Summary) -> Self {
        let percent =
            |now: f64, before: f64| (before > 0.0).then(|| (now - before) / before * 100.0);
        let saved = |summary: &Summary| summary.saved_minutes().max(0.0);
        Self {
            transcriptions: percent(now.transcriptions as f64, before.transcriptions as f64),
            words: percent(now.words as f64, before.words as f64),
            seconds: percent(now.seconds, before.seconds),
            wpm: percent(now.wpm(), before.wpm()),
            apps: percent(now.apps.len() as f64, before.apps.len() as f64),
            saved_minutes: percent(saved(now), saved(before)),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ChartDay {
    pub day: Day,
    pub words: u64,
    pub seconds: f64,
}

/// An app's or a model's part of the transcriptions.
#[derive(Clone, Debug, PartialEq)]
pub struct Share {
    pub label: String,
    pub count: u64,
    pub percent: f64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Report {
    pub has_any_data: bool,
    pub days_active: u64,
    pub current_streak: u64,
    pub longest_streak: u64,
    pub summary: Summary,
    /// For Week and Month.
    pub trend: Option<Trend>,
    /// Every day of the period, oldest first.
    pub chart: Vec<ChartDay>,
    pub top_apps: Vec<Share>,
    /// Transcriptions by weekday, Monday first, and hour.
    pub hours: [[u64; 24]; 7],
    pub models: Vec<Share>,
}

/// "45s", "12m 34s" or "3h 26m", as the macOS app shows recording time;
/// `None` without any.
pub fn recording_time(seconds: f64) -> Option<String> {
    if !seconds.is_finite() || seconds <= 0.0 {
        return None;
    }
    let whole = (seconds.round() as u64).max(1);
    let (hours, minutes, rest) = (whole / 3600, whole / 60 % 60, whole % 60);
    Some(if hours > 0 {
        format!("{hours}h {minutes}m")
    } else if minutes > 0 {
        format!("{minutes}m {rest}s")
    } else {
        format!("{rest}s")
    })
}

/// "1h 5m" or "12m", as the macOS app shows the time saved; `None` while
/// nothing was saved.
pub fn time_saved(minutes: f64) -> Option<String> {
    if !minutes.is_finite() || minutes < 1.0 {
        return None;
    }
    let whole = minutes as u64;
    Some(if whole >= 60 {
        format!("{}h {}m", whole / 60, whole % 60)
    } else {
        format!("{whole}m")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(text: &str) -> Day {
        Day::parse(text).unwrap()
    }

    fn used<'a>(words: u64, seconds: f64, app: Option<&'a str>, model: Option<&'a str>) -> Use<'a> {
        Use {
            time: Timestamp(0),
            words,
            seconds,
            app_id: app,
            app_name: Some("Some App"),
            engine: "com.typewhisper.parakeet",
            model,
        }
    }

    fn statistics() -> Statistics {
        Statistics {
            file: std::env::temp_dir().join(format!("tw-stats-unused-{}", std::process::id())),
            days: BTreeMap::new(),
            extra: Map::new(),
        }
    }

    #[test]
    fn days_are_calendar_dates() {
        assert_eq!(Day::from_date(1970, 1, 1), Day(0));
        assert_eq!(day("2026-12-03").text(), "2026-12-03");
        assert_eq!(day("2024-03-01").0 - day("2024-02-28").0, 2);
        assert_eq!(Day::parse("2026-02-30"), None);
        assert_eq!(Day::parse("2026-12"), None);
        // 3 December 2026 is a Thursday.
        assert_eq!(day("2026-12-03").weekday(), 3);
        assert_eq!(day("2026-11-30").weekday(), 0);
    }

    #[test]
    fn keys_are_the_macos_ones() {
        assert_eq!(
            app_key(Some(" org.gnome.TextEditor "), Some("x")),
            "b:org.gnome.TextEditor"
        );
        assert_eq!(app_key(None, Some("Firefox")), "n:Firefox");
        assert_eq!(app_key(Some(""), None), "unknown");
        assert_eq!(
            parse_app_key("b:org.gnome.TextEditor"),
            (Some("org.gnome.TextEditor"), None)
        );
        assert_eq!(parse_app_key("unknown"), (None, None));
        assert_eq!(model_key("whisper", Some("base")), "whisper||base");
        assert_eq!(model_key("groq", Some("groq")), "groq");
        assert_eq!(model_key("groq", None), "groq");
        assert_eq!(parse_model_key("whisper||base"), ("whisper", Some("base")));
        assert_eq!(parse_model_key("groq"), ("groq", None));
    }

    #[test]
    fn days_use_the_macos_field_names() {
        let mut stats = statistics();
        stats.record_on(
            day("2026-12-03"),
            9,
            &used(10, 6.0, Some("org.gnome.TextEditor"), Some("V3")),
        );
        let value = serde_json::to_value(&stats.days[&day("2026-12-03")]).unwrap();
        let mut hours = vec![0; 24];
        hours[9] = 1;
        assert_eq!(
            value,
            json!({
                "day": "2026-12-03",
                "transcriptionCount": 1,
                "totalWords": 10,
                "totalDurationSeconds": 6.0,
                "appBundleIdentifiers": ["org.gnome.TextEditor"],
                "appCounts": {"b:org.gnome.TextEditor": 1},
                "modelCounts": {"com.typewhisper.parakeet||V3": 1},
                "hourCounts": hours,
            })
        );
    }

    #[test]
    fn saves_and_reads_back() {
        let dir = std::env::temp_dir().join(format!("tw-stats-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut stats = Statistics::load(&dir);
        stats.record(&used(3, 1.5, None, None)).unwrap();
        let again = Statistics::load(&dir);
        assert_eq!(again.days, stats.days);
        assert!(!again.is_empty());
        let mut again = again;
        again.clear().unwrap();
        assert!(Statistics::load(&dir).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn computes_the_macos_metrics() {
        let summary = Summary {
            transcriptions: 4,
            words: 450,
            seconds: 180.0,
            apps: BTreeSet::new(),
        };
        assert_eq!(summary.wpm(), 150.0);
        assert_eq!(summary.saved_minutes(), 7.0);
        assert_eq!(Summary::default().wpm(), 0.0);
        assert_eq!(recording_time(0.0), None);
        assert_eq!(recording_time(0.3).as_deref(), Some("1s"));
        assert_eq!(recording_time(754.0).as_deref(), Some("12m 34s"));
        assert_eq!(recording_time(12_360.0).as_deref(), Some("3h 26m"));
        assert_eq!(time_saved(0.5), None);
        assert_eq!(time_saved(-3.0), None);
        assert_eq!(time_saved(12.7).as_deref(), Some("12m"));
        assert_eq!(time_saved(65.0).as_deref(), Some("1h 5m"));
    }

    #[test]
    fn waits_until_the_next_day() {
        for iso in [
            "2026-12-03T00:00:00Z",
            "2026-12-03T13:05:09Z",
            "2026-12-31T23:59:30Z",
            "2026-03-29T00:30:00Z",
        ] {
            let now = Timestamp::parse(iso).unwrap();
            let wait = until_next_day(now).as_secs();
            let after = |seconds: u64| local(Timestamp(now.0 + seconds as i64 * 1000)).0;
            let (today, _) = local(now);
            assert_eq!(after(wait), Day(today.0 + 1), "{iso}");
            assert_eq!(after(wait - 2), today, "{iso}");
        }
    }

    #[test]
    fn counts_streaks() {
        let days = |list: &[&str]| list.iter().map(|d| day(d)).collect::<Vec<_>>();
        let today = day("2026-12-03");
        assert_eq!(streaks(&[], today), (0, 0));
        assert_eq!(
            streaks(
                &days(&["2026-11-20", "2026-11-21", "2026-11-22", "2026-12-02"]),
                today
            ),
            (1, 3)
        );
        assert_eq!(
            streaks(&days(&["2026-12-01", "2026-12-02", "2026-12-03"]), today),
            (3, 3)
        );
        assert_eq!(streaks(&days(&["2026-12-01"]), today), (0, 1));
    }

    #[test]
    fn reports_a_period() {
        let mut stats = statistics();
        let today = day("2026-12-03");
        // Thursday, 10:00 twice, in two apps; Wednesday once.
        stats.record_on(
            today,
            10,
            &used(90, 30.0, Some("org.gnome.TextEditor"), Some("V3")),
        );
        stats.record_on(today, 10, &used(30, 30.0, None, Some("V3")));
        stats.record_on(today.minus(1), 22, &used(60, 60.0, Some("firefox"), None));
        // Outside the week, in the one before.
        stats.record_on(today.minus(8), 8, &used(100, 60.0, Some("firefox"), None));
        let app =
            |id: Option<&str>, name: Option<&str>| id.or(name).unwrap_or("Unknown").to_owned();
        let model = |engine: &str, model: Option<&str>| match model {
            Some(model) => format!("Parakeet – {model}"),
            None => engine.to_owned(),
        };
        let week = stats.report(Period::Week, today, app, model);
        assert!(week.has_any_data);
        assert_eq!(week.days_active, 2);
        assert_eq!((week.current_streak, week.longest_streak), (2, 2));
        assert_eq!(week.summary.transcriptions, 3);
        assert_eq!(week.summary.words, 180);
        assert_eq!(week.summary.seconds, 120.0);
        assert_eq!(week.summary.wpm(), 90.0);
        assert_eq!(week.summary.apps.len(), 2);
        let trend = week.trend.unwrap();
        assert_eq!(trend.words, Some(80.0));
        assert_eq!(trend.transcriptions, Some(200.0));
        assert_eq!(week.chart.len(), 7);
        assert_eq!(week.chart.last().unwrap().words, 120);
        assert_eq!(week.chart.first().unwrap().day, today.minus(6));
        // The same count, by name.
        let labels: Vec<&str> = week.top_apps.iter().map(|s| s.label.as_str()).collect();
        assert_eq!(labels, ["Some App", "firefox", "org.gnome.TextEditor"]);
        assert!((week.top_apps.iter().map(|s| s.percent).sum::<f64>() - 100.0).abs() < 1e-9);
        assert_eq!(week.hours[3][10], 2);
        assert_eq!(week.hours[2][22], 1);
        assert_eq!(week.models[0].label, "Parakeet – V3");
        assert_eq!(week.models[0].count, 2);

        let all = stats.report(Period::AllTime, today, app, model);
        assert_eq!(all.summary.transcriptions, 4);
        assert_eq!(all.trend, None);
        assert_eq!(all.chart.len(), 9);
        assert_eq!((all.current_streak, all.longest_streak), (2, 2));

        let empty = statistics().report(Period::AllTime, today, app, model);
        assert!(!empty.has_any_data);
        assert_eq!(empty.chart.len(), 30);
        assert_eq!(empty.summary, Summary::default());
    }
}
