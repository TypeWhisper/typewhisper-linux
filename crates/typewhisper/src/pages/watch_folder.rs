//! Watch Folder on File Transcription, as on macOS: the folder to watch, the
//! folder and format of the transcripts, whether the source files go after,
//! whether watching starts with the app, and the files processed.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use adw::prelude::*;
use gtk::glib;
use tw_platform::i18n::{tr, tr_with};

use super::file_transcription::{Request, Requests, send};
use super::{button, icon_button};
use crate::transcript_export::Format;
use crate::watch_folder::Entry;

/// What watching does now.
#[derive(Clone, Debug, PartialEq)]
pub enum Activity {
    Off,
    /// Watching, with nothing to transcribe.
    Watching,
    /// The file transcribed now.
    Transcribing(String),
    /// Files wait until Transcribe All ends.
    Waiting,
    /// Watching goes on but no file can be transcribed: why.
    Blocked(String),
    /// Watching stopped: why.
    Stopped(String),
}

pub struct WatchView<'a> {
    pub folder: Option<&'a Path>,
    /// The folder of the transcripts, when it is not the watched one.
    pub output: Option<&'a Path>,
    pub activity: &'a Activity,
    pub history: &'a [Entry],
}

pub struct WatchFolderGroup {
    pub group: adw::PreferencesGroup,
    pub history_group: adw::PreferencesGroup,
    folder: adw::ActionRow,
    output: adw::ActionRow,
    reset_output: gtk::Button,
    pub format: adw::ComboRow,
    pub delete_source: adw::SwitchRow,
    pub auto_start: adw::SwitchRow,
    status: adw::ActionRow,
    status_icon: gtk::Image,
    spinner: adw::Spinner,
    start: gtk::Button,
    stop: gtk::Button,
    clear_history: gtk::Button,
    history: gtk::ListBox,
    /// The history shown, so that its rows are made again only when it
    /// changes.
    shown: RefCell<Option<Vec<Entry>>>,
    requests: Requests,
}

impl WatchFolderGroup {
    pub fn new(requests: &Requests) -> Self {
        let folder = adw::ActionRow::builder()
            .title(tr("Watch Folder"))
            .use_markup(false)
            .subtitle_lines(2)
            .build();
        folder.add_prefix(&gtk::Image::from_icon_name("folder-symbolic"));
        let choose_folder = button(&tr("Select Folder…"));
        super::name_for_screen_readers(&choose_folder, &tr("Select Watch Folder…"));
        folder.add_suffix(&choose_folder);

        let output = adw::ActionRow::builder()
            .title(tr("Output Folder"))
            .use_markup(false)
            .subtitle_lines(2)
            .build();
        output.add_prefix(&gtk::Image::from_icon_name("folder-documents-symbolic"));
        let reset_output = icon_button(
            "edit-clear-symbolic",
            &tr("Clear Output Folder"),
            &tr("Clear Output Folder"),
        );
        let choose_output = button(&tr("Select Folder…"));
        super::name_for_screen_readers(&choose_output, &tr("Select Output Folder…"));
        output.add_suffix(&reset_output);
        output.add_suffix(&choose_output);

        let titles: Vec<String> = Format::ALL.iter().map(|f| f.title()).collect();
        let titles: Vec<&str> = titles.iter().map(String::as_str).collect();
        let format = adw::ComboRow::builder()
            .title(tr("Output Format"))
            .model(&gtk::StringList::new(&titles))
            .build();
        super::show_full_choices(&format);
        let delete_source = adw::SwitchRow::builder()
            .title(tr("Delete source files after transcription"))
            .subtitle(tr(
                "Moves them to the trash once the transcript is saved, unless they changed meanwhile. \
                 Where there is no trash, they are deleted permanently.",
            ))
            .build();
        let auto_start = adw::SwitchRow::builder()
            .title(tr("Start watching on app launch"))
            .build();

        let status = adw::ActionRow::builder().use_markup(false).build();
        let status_icon = gtk::Image::new();
        status.add_prefix(&status_icon);
        let spinner = adw::Spinner::builder()
            .valign(gtk::Align::Center)
            .visible(false)
            .build();
        status.add_prefix(&spinner);
        let start = button(&tr("Start Watching"));
        start.add_css_class("suggested-action");
        let stop = button(&tr("Stop Watching"));
        status.add_suffix(&start);
        status.add_suffix(&stop);

        let group = adw::PreferencesGroup::builder()
            .title(tr("Watch Folder"))
            .description(tr(
                "Watches the selected folder for new audio files and automatically transcribes them.",
            ))
            .build();
        group.add(&status);
        group.add(&folder);
        group.add(&output);
        group.add(&format);
        group.add(&delete_source);
        group.add(&auto_start);

        let clear_history = gtk::Button::builder()
            .label(tr("Clear History"))
            .valign(gtk::Align::Center)
            .build();
        clear_history.add_css_class("flat");
        let history = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .css_classes(["boxed-list"])
            .build();
        let history_group = adw::PreferencesGroup::builder()
            .title(tr("Processing History"))
            .header_suffix(&clear_history)
            .build();
        history_group.add(&history);

        let connect = |button: &gtk::Button, request: fn() -> Request| {
            let requests = Rc::clone(requests);
            button.connect_clicked(move |_| send(&requests, request()));
        };
        connect(&choose_folder, || Request::ChooseWatchFolder);
        connect(&choose_output, || Request::ChooseOutputFolder);
        connect(&reset_output, || Request::ResetOutputFolder);
        connect(&start, || Request::StartWatching);
        connect(&stop, || Request::StopWatching);
        connect(&clear_history, || Request::ClearHistory);

        let this = Self {
            group,
            history_group,
            folder,
            output,
            reset_output,
            format,
            delete_source,
            auto_start,
            status,
            status_icon,
            spinner,
            start,
            stop,
            clear_history,
            history,
            shown: RefCell::default(),
            requests: Rc::clone(requests),
        };
        this.show_history(&[]);
        this
    }

    pub fn show_format(&self, format: Format) {
        let index = Format::ALL.iter().position(|f| *f == format).unwrap_or(1);
        self.format.set_selected(index as u32);
    }

    pub fn chosen_format(&self) -> Format {
        Format::ALL
            .get(self.format.selected() as usize)
            .copied()
            .unwrap_or(Format::Markdown)
    }

    pub fn show(&self, view: &WatchView) {
        match view.folder {
            Some(folder) => self.folder.set_subtitle(&folder.to_string_lossy()),
            None => self.folder.set_subtitle(&tr("No folder selected")),
        }
        match view.output {
            Some(output) => self.output.set_subtitle(&output.to_string_lossy()),
            None => self.output.set_subtitle(&tr("Same as watch folder")),
        }
        self.reset_output.set_visible(view.output.is_some());

        let watching = !matches!(view.activity, Activity::Off | Activity::Stopped(_));
        let (title, icon, css) = match view.activity {
            Activity::Off => (tr("Not watching"), "media-playback-stop-symbolic", None),
            Activity::Watching => (
                tr("Watching for new files"),
                "folder-saved-search-symbolic",
                None,
            ),
            Activity::Transcribing(name) => {
                (tr_with("Transcribing {file}", &[("file", name)]), "", None)
            }
            Activity::Waiting => (
                tr("New files wait until Transcribe All ends."),
                "document-open-recent-symbolic",
                None,
            ),
            Activity::Blocked(why) | Activity::Stopped(why) => {
                (why.clone(), "dialog-warning-symbolic", Some("warning"))
            }
        };
        self.status.set_title(&title);
        let busy = matches!(view.activity, Activity::Transcribing(_));
        self.spinner.set_visible(busy);
        self.status_icon.set_visible(!busy);
        self.status_icon.set_icon_name(Some(icon));
        self.status_icon.remove_css_class("warning");
        if let Some(css) = css {
            self.status_icon.add_css_class(css);
        }
        self.start.set_visible(!watching);
        self.start.set_sensitive(view.folder.is_some());
        self.stop.set_visible(watching);
        self.show_history(view.history);
    }

    fn show_history(&self, history: &[Entry]) {
        if self.shown.borrow().as_deref() == Some(history) {
            return;
        }
        self.history.remove_all();
        self.clear_history.set_visible(!history.is_empty());
        if history.is_empty() {
            let empty = adw::ActionRow::builder()
                .title(tr("No files processed yet."))
                .css_classes(["dim-label"])
                .build();
            self.history.append(&empty);
        }
        for entry in history {
            self.history.append(&self.history_row(entry));
        }
        *self.shown.borrow_mut() = Some(history.to_vec());
    }

    fn history_row(&self, entry: &Entry) -> adw::ActionRow {
        let when = glib::DateTime::from_unix_local(entry.date as i64)
            .ok()
            .and_then(|time| time.format("%x %X").ok())
            .map(|time| time.to_string())
            .unwrap_or_default();
        let detail = if entry.success {
            let output = Path::new(&entry.output_path)
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            tr_with("Saved as {file}", &[("file", &output)])
        } else {
            entry.error_message.clone().unwrap_or_default()
        };
        let row = adw::ActionRow::builder()
            .title(&entry.file_name)
            .subtitle_lines(4)
            .use_markup(false)
            .build();
        // Plain text once built, see `super::row`.
        row.set_subtitle(&format!("{when}\n{detail}"));
        let (icon, label, css) = if entry.success {
            ("object-select-symbolic", tr("Done"), "success")
        } else {
            ("dialog-error-symbolic", tr("Failed"), "error")
        };
        let image = gtk::Image::builder()
            .icon_name(icon)
            .tooltip_text(&label)
            .css_classes([css])
            .build();
        image.update_property(&[gtk::accessible::Property::Label(&label)]);
        row.add_prefix(&image);
        if entry.success {
            let open = icon_button(
                "document-open-symbolic",
                &tr("Open Transcript"),
                &tr_with(
                    "Open the transcript of {file}",
                    &[("file", &entry.file_name)],
                ),
            );
            let path = PathBuf::from(&entry.output_path);
            let requests = Rc::clone(&self.requests);
            open.connect_clicked(move |_| send(&requests, Request::OpenTranscript(path.clone())));
            row.add_suffix(&open);
        }
        row
    }
}
