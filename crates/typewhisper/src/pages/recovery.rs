//! Recovery, as on macOS: how long recovery recordings stay, and the
//! recordings of failed dictations and the last successful ones, each to
//! transcribe again or to discard. The engine and the language are those of
//! Dictation; a choice of its own comes later.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{SystemTime, UNIX_EPOCH};

use adw::prelude::*;
use gtk::glib;
use tw_platform::i18n::{tr, tr_with};

use crate::recovery::{Kind, Recording, Retention};

/// What the user asks of a recording.
pub enum Request {
    Transcribe(PathBuf),
    Discard(PathBuf),
}

/// What the rows show besides the recordings.
pub struct View<'a> {
    pub retention: Retention,
    /// The recording that is being transcribed.
    pub transcribing: Option<&'a Path>,
    /// The engine can take a recording now.
    pub can_transcribe: bool,
    /// Why the last try of a recording failed.
    pub errors: &'a HashMap<PathBuf, String>,
}

/// Where the rows send what the user asks, once the app has connected it.
type Requests = Rc<RefCell<Option<Box<dyn Fn(Request)>>>>;

struct Row {
    row: adw::ActionRow,
    path: PathBuf,
    transcribe: gtk::Button,
    discard: gtk::Button,
    spinner: adw::Spinner,
    /// Date, length and reason, before any error.
    subtitle: String,
}

pub struct RecoveryPage {
    pub page: adw::PreferencesPage,
    pub retention: adw::ComboRow,
    pub discard_all: gtk::Button,
    /// Opens the History entry of the recording transcribed last.
    pub open_saved: gtk::Button,
    /// Says that the recording transcribed last is in History, as on macOS.
    saved_group: adw::PreferencesGroup,
    saved_row: adw::ActionRow,
    /// That entry's ID.
    saved: RefCell<Option<String>>,
    /// The recordings, newest first, or the empty row.
    list: gtk::ListBox,
    /// Says that there is nothing to recover, or that recovery is off.
    empty: adw::ActionRow,
    empty_icon: gtk::Image,
    rows: RefCell<Vec<Row>>,
    requests: Requests,
}

/// A wrapped caption below the rows of a group, as the macOS app explains a
/// setting below it.
fn note(text: &str) -> gtk::Label {
    gtk::Label::builder()
        .label(text)
        .wrap(true)
        .xalign(0.0)
        .margin_top(12)
        .css_classes(["dim-label", "caption"])
        .build()
}

impl RecoveryPage {
    pub fn new() -> Self {
        let titles: Vec<String> = Retention::ALL.iter().map(|r| r.title()).collect();
        let titles: Vec<&str> = titles.iter().map(String::as_str).collect();
        let retention = adw::ComboRow::builder()
            .title(tr("Auto-delete recovery recordings"))
            .model(&gtk::StringList::new(&titles))
            .build();
        retention.add_prefix(&gtk::Image::from_icon_name("user-trash-symbolic"));
        // "Immediately (disable recovery)" is longer than libadwaita shows.
        super::show_full_choices(&retention);
        let storage = adw::PreferencesGroup::builder()
            .title(tr("Storage"))
            .build();
        storage.add(&retention);
        // Widgets that are not rows go below the list.
        storage.add(&note(&tr(
            "Recovery recordings are stored only on this computer. Immediately prevents \
             TypeWhisper from creating local recovery audio files. Cloud engines may still \
             receive audio for transcription.",
        )));
        storage.add(&note(&tr(
            "The last three successful dictations are also kept for up to 24 hours so you can \
             retry an incomplete result. Immediately disables this retry buffer too.",
        )));

        // As on macOS, between the storage and the recordings.
        let open_saved = gtk::Button::builder()
            .label(tr("Open History"))
            .valign(gtk::Align::Center)
            .build();
        let saved_row = adw::ActionRow::builder()
            .title(tr("Saved to History"))
            .use_markup(false)
            .build();
        saved_row.add_prefix(
            &gtk::Image::builder()
                .icon_name("object-select-symbolic")
                .css_classes(["success"])
                .accessible_role(gtk::AccessibleRole::Presentation)
                .build(),
        );
        saved_row.add_suffix(&open_saved);
        let saved_group = adw::PreferencesGroup::builder()
            .title(tr("History"))
            .visible(false)
            .build();
        saved_group.add(&saved_row);

        let discard_all = gtk::Button::builder()
            .label(tr("Discard All"))
            .valign(gtk::Align::Center)
            .visible(false)
            .build();
        discard_all.add_css_class("flat");
        discard_all.add_css_class("destructive-action");
        let recordings = adw::PreferencesGroup::builder()
            .title(tr("Recordings"))
            .description(tr(
                "Transcribe uses the engine and the spoken language set on Dictation.",
            ))
            .header_suffix(&discard_all)
            .build();
        let empty_icon = gtk::Image::from_icon_name("audio-input-microphone-symbolic");
        let empty = adw::ActionRow::builder()
            .use_markup(false)
            .css_classes(["dim-label"])
            .build();
        empty.add_prefix(&empty_icon);
        // A list of its own, where rows can go in at their place.
        let list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .css_classes(["boxed-list"])
            .build();
        list.append(&empty);
        recordings.add(&list);

        let page = adw::PreferencesPage::new();
        page.add(&storage);
        page.add(&saved_group);
        page.add(&recordings);
        Self {
            page,
            retention,
            discard_all,
            open_saved,
            saved_group,
            saved_row,
            saved: RefCell::default(),
            list,
            empty,
            empty_icon,
            rows: RefCell::default(),
            requests: Rc::default(),
        }
    }

    /// Calls `requests` with each Transcribe and Discard the user presses.
    pub fn connect_requests(&self, requests: impl Fn(Request) + 'static) {
        *self.requests.borrow_mut() = Some(Box::new(requests));
    }

    pub fn show_retention(&self, retention: Retention) {
        let index = Retention::ALL
            .iter()
            .position(|r| *r == retention)
            .unwrap_or_default();
        self.retention.set_selected(index as u32);
    }

    /// The retention the user picked.
    pub fn chosen_retention(&self) -> Retention {
        Retention::ALL
            .get(self.retention.selected() as usize)
            .copied()
            .unwrap_or(Retention::DEFAULT)
    }

    /// Lists `recordings`, newest first. Rows of recordings that were listed
    /// before stay, so that the keyboard focus stays on them; only rows of
    /// recordings that went are removed, and new ones go in at their place.
    pub fn show(&self, recordings: &[Recording], view: &View) {
        let mut old: Vec<Row> = self.rows.borrow_mut().drain(..).collect();
        let mut rows = Vec::with_capacity(recordings.len());
        for recording in recordings {
            match old.iter().position(|row| row.path == recording.path) {
                Some(index) => rows.push(old.remove(index)),
                None => rows.push(self.row(recording)),
            }
        }
        for row in old {
            self.list.remove(&row.row);
        }
        // The recordings keep their order, so the rows that stay are in
        // order already, and each new one goes in at its index.
        for (index, row) in rows.iter().enumerate() {
            if row.row.parent().is_none() {
                self.list.insert(&row.row, index as i32);
            }
        }
        *self.rows.borrow_mut() = rows;

        let busy = view.transcribing.is_some();
        for row in self.rows.borrow().iter() {
            let this = view.transcribing == Some(row.path.as_path());
            let subtitle = match view.errors.get(&row.path) {
                Some(error) if !this => format!("{}\n{error}", row.subtitle),
                _ => row.subtitle.clone(),
            };
            row.row.set_subtitle(&subtitle);
            row.spinner.set_visible(this);
            row.transcribe.set_visible(!this);
            row.transcribe.set_sensitive(view.can_transcribe && !busy);
            row.discard.set_sensitive(!busy);
        }
        self.discard_all.set_visible(recordings.len() > 1);
        self.discard_all.set_sensitive(!busy);
        self.open_saved.set_sensitive(!busy);
        self.retention.set_sensitive(!busy);

        self.empty.set_visible(recordings.is_empty());
        if view.retention.keeps_files() {
            self.empty.set_title(&tr("No Recording to Recover"));
            self.empty_icon
                .set_icon_name(Some("audio-input-microphone-symbolic"));
        } else {
            self.empty.set_title(&tr("Recovery recording is disabled"));
            self.empty_icon
                .set_icon_name(Some("changes-prevent-symbolic"));
        }
    }

    /// Shows that the recording that ended at `recorded` is now the History
    /// entry `id`.
    pub fn show_saved(&self, id: &str, recorded: SystemTime) {
        *self.saved.borrow_mut() = Some(id.to_owned());
        self.saved_row.set_subtitle(&tr_with(
            "Recording from {date}",
            &[("date", &time_text(recorded))],
        ));
        self.saved_group.set_visible(true);
    }

    /// The History entry of the recording transcribed last.
    pub fn saved_entry(&self) -> Option<String> {
        self.saved.borrow().clone()
    }

    /// Hides that note, once History no longer has the entry.
    pub fn forget_saved(&self) {
        *self.saved.borrow_mut() = None;
        self.saved_group.set_visible(false);
    }

    fn row(&self, recording: &Recording) -> Row {
        let date = date_text(recording);
        let why = match recording.kind {
            Kind::Recent => tr("Recent successful dictation"),
            Kind::Failed => recording.reason.clone().unwrap_or_default(),
        };
        let length = length_text(recording.seconds);
        let subtitle = if why.is_empty() {
            length
        } else {
            format!("{length} · {why}")
        };
        let row = adw::ActionRow::builder()
            .title(&date)
            .use_markup(false)
            .subtitle_lines(4)
            .build();
        // A failed dictation stands out from the recent successes.
        row.add_prefix(&gtk::Image::from_icon_name(match recording.kind {
            Kind::Failed => "dialog-warning-symbolic",
            Kind::Recent => "audio-input-microphone-symbolic",
        }));
        let spinner = adw::Spinner::builder()
            .valign(gtk::Align::Center)
            .tooltip_text(tr("Transcribing…"))
            .visible(false)
            .build();
        let transcribe = gtk::Button::builder()
            .label(tr("Transcribe"))
            .valign(gtk::Align::Center)
            .build();
        // The button is labelled by its text, which would win over a name
        // that says which recording it transcribes.
        transcribe.reset_relation(gtk::AccessibleRelation::LabelledBy);
        transcribe.update_property(&[gtk::accessible::Property::Label(&tr_with(
            "Transcribe the recording from {date}",
            &[("date", &date)],
        ))]);
        let discard = gtk::Button::builder()
            .icon_name("user-trash-symbolic")
            .tooltip_text(tr("Discard"))
            .valign(gtk::Align::Center)
            .build();
        discard.add_css_class("flat");
        discard.update_property(&[gtk::accessible::Property::Label(&tr_with(
            "Discard the recording from {date}",
            &[("date", &date)],
        ))]);
        row.add_suffix(&spinner);
        row.add_suffix(&transcribe);
        row.add_suffix(&discard);
        for (button, transcribes) in [(&transcribe, true), (&discard, false)] {
            let requests = Rc::clone(&self.requests);
            let path = recording.path.clone();
            button.connect_clicked(move |_| {
                if let Some(requests) = requests.borrow().as_ref() {
                    requests(if transcribes {
                        Request::Transcribe(path.clone())
                    } else {
                        Request::Discard(path.clone())
                    });
                }
            });
        }
        Row {
            row,
            path: recording.path.clone(),
            transcribe,
            discard,
            spinner,
            subtitle,
        }
    }
}

/// When the recording ended, in the date and time format of the locale.
fn date_text(recording: &Recording) -> String {
    time_text(recording.time)
}

fn time_text(time: SystemTime) -> String {
    let seconds = time.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    glib::DateTime::from_unix_local(seconds as i64)
        .and_then(|time| time.format("%x %X"))
        .map(|text| text.to_string())
        .unwrap_or_default()
}

/// Minutes and seconds, as the indicator counts them.
fn length_text(seconds: f64) -> String {
    let whole = if seconds > 0.0 {
        seconds.round().max(1.0) as u64
    } else {
        0
    };
    format!("{}:{:02}", whole / 60, whole % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lengths_read_like_the_indicator() {
        assert_eq!(length_text(0.0), "0:00");
        assert_eq!(length_text(0.3), "0:01");
        assert_eq!(length_text(12.4), "0:12");
        assert_eq!(length_text(75.6), "1:16");
    }
}
