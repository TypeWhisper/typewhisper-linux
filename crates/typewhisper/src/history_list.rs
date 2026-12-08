//! What the History window lists, as in the macOS app: the entries of a
//! mailbox that the search and the filters let through, sorted, in groups by
//! date.

use std::cmp::Ordering;
use std::collections::HashMap;

use gtk::glib;
use tw_platform::i18n::tr;

use crate::history::{Record, Timestamp};
use crate::statistics::{self, Day};

/// The smart mailboxes this version has.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mailbox {
    #[default]
    All,
    /// The entries whose recording is still there.
    WithAudio,
}

impl Mailbox {
    pub const ALL: [Mailbox; 2] = [Mailbox::All, Mailbox::WithAudio];

    pub fn name(self) -> &'static str {
        match self {
            Mailbox::All => "all",
            Mailbox::WithAudio => "audio",
        }
    }

    pub fn title(self) -> String {
        match self {
            Mailbox::All => tr("All History"),
            Mailbox::WithAudio => tr("With Audio"),
        }
    }

    pub fn from_name(name: &str) -> Self {
        Self::ALL
            .into_iter()
            .find(|m| m.name() == name)
            .unwrap_or_default()
    }
}

/// How far back the date filter reaches, as on macOS.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DateRange {
    Last7Days,
    Last30Days,
    Last90Days,
    #[default]
    AllTime,
}

impl DateRange {
    /// In the order of the menu.
    pub const ALL: [DateRange; 4] = [
        DateRange::Last7Days,
        DateRange::Last30Days,
        DateRange::Last90Days,
        DateRange::AllTime,
    ];

    pub fn name(self) -> &'static str {
        match self {
            DateRange::Last7Days => "7",
            DateRange::Last30Days => "30",
            DateRange::Last90Days => "90",
            DateRange::AllTime => "all",
        }
    }

    pub fn from_name(name: &str) -> Self {
        Self::ALL
            .into_iter()
            .find(|r| r.name() == name)
            .unwrap_or_default()
    }

    pub fn title(self) -> String {
        match self {
            DateRange::Last7Days => tr("Last 7 Days"),
            DateRange::Last30Days => tr("Last 30 Days"),
            DateRange::Last90Days => tr("Last 90 Days"),
            DateRange::AllTime => tr("All Time"),
        }
    }

    fn days(self) -> Option<i32> {
        match self {
            DateRange::Last7Days => Some(7),
            DateRange::Last30Days => Some(30),
            DateRange::Last90Days => Some(90),
            DateRange::AllTime => None,
        }
    }

    /// The earliest moment the filter lets through: as on macOS, the same
    /// time of day that many calendar days ago.
    pub fn cutoff(self, now: Timestamp) -> Option<Timestamp> {
        let days = self.days()?;
        let local = glib::DateTime::from_unix_local(now.seconds())
            .and_then(|time| time.add_days(-days))
            .map(|time| Timestamp(time.to_unix() * 1000 + now.0.rem_euclid(1000)));
        Some(local.unwrap_or(Timestamp(now.0 - i64::from(days) * 86_400_000)))
    }
}

/// The order of the list, as on macOS.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SortOrder {
    #[default]
    NewestFirst,
    OldestFirst,
    /// The longest first.
    Duration,
    AppName,
}

impl SortOrder {
    pub const ALL: [SortOrder; 4] = [
        SortOrder::NewestFirst,
        SortOrder::OldestFirst,
        SortOrder::Duration,
        SortOrder::AppName,
    ];

    pub fn name(self) -> &'static str {
        match self {
            SortOrder::NewestFirst => "newest",
            SortOrder::OldestFirst => "oldest",
            SortOrder::Duration => "duration",
            SortOrder::AppName => "app",
        }
    }

    pub fn from_name(name: &str) -> Self {
        Self::ALL
            .into_iter()
            .find(|s| s.name() == name)
            .unwrap_or_default()
    }

    pub fn title(self) -> String {
        match self {
            SortOrder::NewestFirst => tr("Newest First"),
            SortOrder::OldestFirst => tr("Oldest First"),
            SortOrder::Duration => tr("Duration"),
            SortOrder::AppName => tr("App Name"),
        }
    }

    /// The macOS app's keys: newest or oldest by time; the longest first;
    /// app names A to Z, entries without an app first. Ties go newest
    /// first, then by ID.
    pub fn compare(self, a: &Record, b: &Record) -> Ordering {
        let newest = b.timestamp.cmp(&a.timestamp);
        let by_id = a.id.cmp(&b.id);
        match self {
            SortOrder::NewestFirst => newest.then(by_id),
            SortOrder::OldestFirst => a.timestamp.cmp(&b.timestamp).then(by_id),
            SortOrder::Duration => seconds(b).total_cmp(&seconds(a)).then(newest).then(by_id),
            SortOrder::AppName => app_key(a).cmp(&app_key(b)).then(newest).then(by_id),
        }
    }
}

fn seconds(record: &Record) -> f64 {
    if record.duration_seconds.is_finite() {
        record.duration_seconds
    } else {
        0.0
    }
}

/// App names in the order of the locale, numbers by their value.
fn app_key(record: &Record) -> glib::FilenameCollationKey {
    name_key(record.app_name.as_deref().unwrap_or_default())
}

fn name_key(name: &str) -> glib::FilenameCollationKey {
    glib::FilenameCollationKey::from(name.to_lowercase())
}

/// The groups of the list, in order from the newest.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Group {
    Today,
    Yesterday,
    ThisWeek,
    ThisMonth,
    Older,
}

impl Group {
    pub const ALL: [Group; 5] = [
        Group::Today,
        Group::Yesterday,
        Group::ThisWeek,
        Group::ThisMonth,
        Group::Older,
    ];

    pub fn title(self) -> String {
        match self {
            Group::Today => tr("Today"),
            Group::Yesterday => tr("Yesterday"),
            Group::ThisWeek => tr("This Week"),
            Group::ThisMonth => tr("This Month"),
            Group::Older => tr("Older"),
        }
    }

    /// The group of a day, seen from `today`. Weeks begin on Monday.
    pub fn of(day: Day, today: Day) -> Self {
        let week = today.minus(today.weekday() as i64);
        let (year, month, _) = today.date();
        let month_start = Day::from_date(year, month, 1);
        if day >= today {
            Group::Today
        } else if day >= today.minus(1) {
            Group::Yesterday
        } else if day >= week {
            Group::ThisWeek
        } else if day >= month_start {
            Group::ThisMonth
        } else {
            Group::Older
        }
    }
}

/// What the list shows.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct View {
    pub mailbox: Mailbox,
    /// The words the search asks for, in lower case.
    pub words: Vec<String>,
    pub date: DateRange,
    /// The ID of the app the list is limited to.
    pub app: Option<String>,
    pub sort: SortOrder,
}

impl View {
    /// Whether the search or a filter leaves entries out; the mailbox does
    /// not count, as on macOS.
    pub fn is_filtered(&self) -> bool {
        !self.words.is_empty() || self.date != DateRange::AllTime || self.app.is_some()
    }

    /// Whether the entry belongs in the list. `has_audio` says whether its
    /// recording is there.
    pub fn shows(&self, record: &Record, has_audio: bool, cutoff: Option<Timestamp>) -> bool {
        (self.mailbox == Mailbox::All || has_audio)
            && cutoff.is_none_or(|cutoff| record.timestamp >= cutoff)
            && self
                .app
                .as_ref()
                .is_none_or(|app| record.app_bundle_identifier.as_ref() == Some(app))
            && crate::history::matches(record, &self.words)
    }

    /// The entries in their groups, each sorted. The groups go from the
    /// newest, or from the oldest when the oldest come first.
    pub fn grouped<T>(
        &self,
        mut entries: Vec<T>,
        record: impl Fn(&T) -> &Record,
        today: Day,
        day_of: impl Fn(Timestamp) -> Day,
    ) -> Vec<(Group, Vec<T>)> {
        entries.sort_by(|a, b| self.sort.compare(record(a), record(b)));
        let mut groups: Vec<(Group, Vec<T>)> =
            Group::ALL.iter().map(|g| (*g, Vec::new())).collect();
        for entry in entries {
            let group = Group::of(day_of(record(&entry).timestamp), today);
            if let Some((_, members)) = groups.iter_mut().find(|(g, _)| *g == group) {
                members.push(entry);
            }
        }
        groups.retain(|(_, members)| !members.is_empty());
        if self.sort == SortOrder::OldestFirst {
            groups.reverse();
        }
        groups
    }
}

/// The local day of a moment.
pub fn local_day(time: Timestamp) -> Day {
    statistics::local(time).0
}

/// The apps the filter offers, as on macOS: each app with an ID and a name,
/// by its ID, under its newest name, those with the most entries first.
pub fn apps(records: &[Record]) -> Vec<(String, String)> {
    let mut found: HashMap<&str, (&str, usize)> = HashMap::new();
    // Newest first, so the first name of an app is its newest.
    let mut sorted: Vec<&Record> = records.iter().collect();
    sorted.sort_by_key(|r| std::cmp::Reverse(r.timestamp));
    for record in sorted {
        let (Some(id), Some(name)) = (
            record
                .app_bundle_identifier
                .as_deref()
                .filter(|i| !i.trim().is_empty()),
            record.app_name.as_deref().filter(|n| !n.trim().is_empty()),
        ) else {
            continue;
        };
        found.entry(id).or_insert((name, 0)).1 += 1;
    }
    let mut apps: Vec<(&str, &str, usize)> = found
        .into_iter()
        .map(|(id, (name, count))| (id, name, count))
        .collect();
    apps.sort_by(|a, b| {
        b.2.cmp(&a.2)
            .then_with(|| name_key(a.1).cmp(&name_key(b.1)))
            .then_with(|| a.0.cmp(b.0))
    });
    apps.into_iter()
        .map(|(id, name, _)| (id.to_owned(), name.to_owned()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(id: &str, iso: &str, seconds: f64, app: Option<(&str, &str)>) -> Record {
        let mut record = Record::new(Timestamp::parse(iso).unwrap(), id, id, "engine");
        record.id = id.into();
        record.duration_seconds = seconds;
        if let Some((app_id, name)) = app {
            record.app_bundle_identifier = Some(app_id.into());
            record.app_name = Some(name.into());
        }
        record
    }

    fn ids(records: &[&Record]) -> Vec<String> {
        records.iter().map(|r| r.id.clone()).collect()
    }

    #[test]
    fn sorts_with_the_keys_of_macos() {
        let records = [
            record(
                "B",
                "2026-12-02T10:00:00Z",
                5.0,
                Some(("org.gnome.TextEditor", "Text Editor")),
            ),
            record("A", "2026-12-02T10:00:00Z", 5.0, None),
            record(
                "C",
                "2026-12-03T10:00:00Z",
                1.0,
                Some(("firefox", "Firefox")),
            ),
            record(
                "D",
                "2026-12-01T10:00:00Z",
                f64::NAN,
                Some(("firefox", "Firefox")),
            ),
        ];
        let sorted = |order: SortOrder| {
            let mut all: Vec<&Record> = records.iter().collect();
            all.sort_by(|a, b| order.compare(a, b));
            ids(&all)
        };
        assert_eq!(sorted(SortOrder::NewestFirst), ["C", "A", "B", "D"]);
        assert_eq!(sorted(SortOrder::OldestFirst), ["D", "A", "B", "C"]);
        assert_eq!(sorted(SortOrder::Duration), ["A", "B", "C", "D"]);
        // No app first, then A to Z, the newest first within an app.
        assert_eq!(sorted(SortOrder::AppName), ["A", "C", "D", "B"]);
        assert_eq!(SortOrder::from_name("duration"), SortOrder::Duration);
        assert_eq!(SortOrder::from_name("?"), SortOrder::NewestFirst);
    }

    #[test]
    fn groups_by_day_with_weeks_from_monday() {
        // Thursday, 2026-12-10.
        let today = Day::from_date(2026, 12, 10);
        let group = |y, m, d| Group::of(Day::from_date(y, m, d), today);
        assert_eq!(group(2026, 12, 11), Group::Today);
        assert_eq!(group(2026, 12, 10), Group::Today);
        assert_eq!(group(2026, 12, 9), Group::Yesterday);
        assert_eq!(group(2026, 12, 7), Group::ThisWeek);
        assert_eq!(group(2026, 12, 6), Group::ThisMonth);
        assert_eq!(group(2026, 12, 1), Group::ThisMonth);
        assert_eq!(group(2026, 11, 30), Group::Older);
        // On a Monday, yesterday was last week and stays Yesterday.
        let monday = Day::from_date(2026, 12, 7);
        assert_eq!(
            Group::of(Day::from_date(2026, 12, 6), monday),
            Group::Yesterday
        );
        assert_eq!(
            Group::of(Day::from_date(2026, 12, 5), monday),
            Group::ThisMonth
        );
        // Early in a month, the week reaches back into the month before.
        let second = Day::from_date(2026, 12, 2);
        assert_eq!(
            Group::of(Day::from_date(2026, 11, 30), second),
            Group::ThisWeek
        );
    }

    #[test]
    fn lists_groups_in_the_order_of_the_sort() {
        let records = [
            record("old", "2026-10-01T10:00:00Z", 9.0, None),
            record("today-early", "2026-12-10T08:00:00Z", 1.0, None),
            record("today-late", "2026-12-10T18:00:00Z", 2.0, None),
            record("yesterday", "2026-12-09T10:00:00Z", 30.0, None),
        ];
        let today = Day::from_date(2026, 12, 10);
        // UTC days, so the test does not depend on the time zone.
        let day_of = |time: Timestamp| Day(time.seconds().div_euclid(86_400));
        let grouped = |sort| {
            let view = View {
                sort,
                ..View::default()
            };
            view.grouped(records.iter().collect(), |r| *r, today, day_of)
                .into_iter()
                .map(|(group, members)| (group, ids(&members)))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            grouped(SortOrder::NewestFirst),
            [
                (
                    Group::Today,
                    vec!["today-late".to_owned(), "today-early".into()]
                ),
                (Group::Yesterday, vec!["yesterday".into()]),
                (Group::Older, vec!["old".into()]),
            ]
        );
        assert_eq!(
            grouped(SortOrder::OldestFirst),
            [
                (Group::Older, vec!["old".to_owned()]),
                (Group::Yesterday, vec!["yesterday".into()]),
                (
                    Group::Today,
                    vec!["today-early".into(), "today-late".into()]
                ),
            ]
        );
        // Other orders keep the groups from the newest, as on macOS.
        assert_eq!(
            grouped(SortOrder::Duration)[0].1,
            ["today-late", "today-early"]
        );
    }

    #[test]
    fn filters_by_mailbox_date_app_and_words() {
        let mail = record(
            "A",
            "2026-12-01T10:00:00Z",
            1.0,
            Some(("thunderbird", "Thunderbird")),
        );
        let view = View::default();
        assert!(!view.is_filtered());
        assert!(view.shows(&mail, false, None));
        let audio = View {
            mailbox: Mailbox::WithAudio,
            ..View::default()
        };
        assert!(!audio.shows(&mail, false, None));
        assert!(audio.shows(&mail, true, None));
        assert!(!audio.is_filtered());
        let recent = View {
            date: DateRange::Last7Days,
            ..View::default()
        };
        assert!(recent.is_filtered());
        let cutoff = Timestamp::parse("2026-12-02T00:00:00Z");
        assert!(!recent.shows(&mail, false, cutoff));
        assert!(recent.shows(&mail, false, Timestamp::parse("2026-12-01T10:00:00Z")));
        let app = View {
            app: Some("firefox".into()),
            ..View::default()
        };
        assert!(!app.shows(&mail, false, None));
        let none = record("B", "2026-12-01T10:00:00Z", 1.0, None);
        assert!(!app.shows(&none, false, None));
        let words = View {
            words: vec!["thunder".into()],
            ..View::default()
        };
        assert!(words.shows(&mail, false, None));
        assert!(!words.shows(&none, false, None));
    }

    #[test]
    fn the_date_filter_reaches_back_whole_days() {
        let now = Timestamp::parse("2026-12-10T12:30:00.250Z").unwrap();
        assert_eq!(DateRange::AllTime.cutoff(now), None);
        let week = DateRange::Last7Days.cutoff(now).unwrap();
        // Seven calendar days in local time, which DST may move by an hour.
        assert!((week.0 - (now.0 - 7 * 86_400_000)).abs() <= 3_600_000);
        assert_eq!(week.0.rem_euclid(1000), 250);
        assert_eq!(DateRange::from_name("30"), DateRange::Last30Days);
    }

    #[test]
    fn offers_apps_by_count_under_their_newest_name() {
        let records = [
            record(
                "1",
                "2026-12-01T10:00:00Z",
                1.0,
                Some(("firefox", "Firefox Old")),
            ),
            record(
                "2",
                "2026-12-02T10:00:00Z",
                1.0,
                Some(("firefox", "Firefox")),
            ),
            record(
                "3",
                "2026-12-03T10:00:00Z",
                1.0,
                Some(("org.gnome.TextEditor", "Text Editor")),
            ),
            record("4", "2026-12-03T10:00:00Z", 1.0, Some(("alpha", "Alpha"))),
            record("5", "2026-12-03T10:00:00Z", 1.0, None),
            record("6", "2026-12-03T10:00:00Z", 1.0, Some(("blank", " "))),
        ];
        assert_eq!(
            apps(&records),
            [
                ("firefox".to_owned(), "Firefox".to_owned()),
                ("alpha".into(), "Alpha".into()),
                ("org.gnome.TextEditor".into(), "Text Editor".into()),
            ]
        );
    }
}
