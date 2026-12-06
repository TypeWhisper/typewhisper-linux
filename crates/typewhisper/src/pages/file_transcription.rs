//! File Transcription, as on macOS: audio and video files to transcribe,
//! each to copy or export, Auto-Save, the engine and the spoken language
//! for files, and Watch Folder. Files come from the file dialog, from
//! dropping them on the page, or from the file manager's Open With.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use adw::prelude::*;
use gtk::{gdk, gio, glib};
use tw_platform::i18n::{tr, tr_with};

use super::file_engine::FileEngineGroup;
use super::watch_folder::WatchFolderGroup;
use crate::file_queue::{Item, Queue, State};
use crate::languages::{LanguageSelection, Task};
use crate::transcript_export::Format;

/// What the user asks of the page.
pub enum Request {
    ChooseFiles,
    Add(Vec<PathBuf>),
    TranscribeAll,
    Stop,
    ClearAll,
    Remove(u64),
    Copy(u64),
    Export(u64, Format),
    CopyAll,
    ExportAll(Format),
    ChooseFolder,
    ResetFolder,
    OpenDictation,
    /// Opens the page of the files' own engine, where its API key is set up.
    SetUpEngine,
    /// The engine for files, by ID; `None` for Dictation's.
    ChooseEngine(Option<String>),
    /// The model for files, by ID.
    ChooseModel(String),
    DownloadModel,
    CancelDownload,
    /// Lists the models of the files' engine again.
    ListModels,
    /// Files get a spoken language of their own, or follow Dictation's.
    OwnLanguage(bool),
    Language(LanguageSelection),
    Task(Task),
    ChooseWatchFolder,
    ChooseOutputFolder,
    ResetOutputFolder,
    StartWatching,
    StopWatching,
    ClearHistory,
    OpenTranscript(PathBuf),
}

/// Why Transcribe All cannot start.
#[derive(Clone, Debug, PartialEq)]
pub enum Blocked {
    /// Dictation's engine is not set up.
    Dictation,
    /// The files' own engine or model is not ready, for this reason.
    Own(String),
    /// The files' own engine is not set up, as a cloud engine without its
    /// API key, for this reason. Its page sets it up.
    SetUp(String),
}

/// What the page shows besides the files.
pub struct View<'a> {
    /// Why a batch cannot start now; `None` when it can.
    pub blocked: Option<Blocked>,
    /// A batch runs.
    pub running: bool,
    /// The folder Auto-Save writes to, when one is chosen.
    pub folder: Option<&'a Path>,
    /// In the Flatpak, Auto-Save cannot write next to the original file.
    pub flatpak: bool,
}

pub(super) type Requests = Rc<RefCell<Option<Box<dyn Fn(Request)>>>>;

pub(super) fn send(requests: &Requests, request: Request) {
    if let Some(requests) = requests.borrow().as_ref() {
        requests(request);
    }
}

struct Row {
    id: u64,
    row: adw::ExpanderRow,
    icon: gtk::Image,
    spinner: adw::Spinner,
    copy: gtk::Button,
    export: gtk::MenuButton,
    remove: gtk::Button,
    text: gtk::Label,
}

pub struct FileTranscriptionPage {
    pub page: adw::PreferencesPage,
    pub auto_save: adw::SwitchRow,
    pub format: adw::ComboRow,
    folder: adw::ActionRow,
    reset_folder: gtk::Button,
    pub engine: FileEngineGroup,
    pub watch: WatchFolderGroup,
    not_ready: gtk::ListBox,
    not_ready_row: adw::ActionRow,
    open_dictation: gtk::Button,
    set_up: gtk::Button,
    drop_zone: gtk::Box,
    list: gtk::ListBox,
    controls: gtk::Box,
    summary: gtk::Label,
    export_all: gtk::MenuButton,
    transcribe: gtk::Button,
    stop: gtk::Button,
    clear: gtk::Button,
    rows: RefCell<Vec<Row>>,
    requests: Requests,
}

/// The formats in the order of the export menus.
fn format_menu(action: &str) -> gio::Menu {
    let menu = gio::Menu::new();
    for format in Format::ALL {
        menu.append(
            Some(&format.title()),
            Some(&format!("{action}::{}", format.extension())),
        );
    }
    menu
}

fn icon_button(icon: &str, tooltip: &str) -> gtk::Button {
    let button = gtk::Button::builder()
        .icon_name(icon)
        .tooltip_text(tooltip)
        .valign(gtk::Align::Center)
        .build();
    button.add_css_class("flat");
    button
}

impl FileTranscriptionPage {
    pub fn new() -> Self {
        let requests: Requests = Rc::default();

        let not_ready_row = adw::ActionRow::builder()
            .title(tr("Set up an engine on Dictation to transcribe files."))
            .use_markup(false)
            .build();
        not_ready_row.add_prefix(&gtk::Image::from_icon_name("dialog-information-symbolic"));
        let open_dictation = super::button(&tr("Open Dictation"));
        not_ready_row.add_suffix(&open_dictation);
        let set_up = super::button(&tr("Set Up"));
        set_up.set_visible(false);
        not_ready_row.add_suffix(&set_up);
        let not_ready = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .css_classes(["boxed-list"])
            .margin_bottom(12)
            .visible(false)
            .build();
        not_ready.append(&not_ready_row);

        // The place to drop files while there are none, as on macOS.
        let choose = gtk::Button::builder()
            .label(tr("Choose Files…"))
            .halign(gtk::Align::Center)
            .build();
        choose.add_css_class("pill");
        choose.add_css_class("suggested-action");
        let drop_zone = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(8)
            .build();
        drop_zone.add_css_class("card");
        let inner = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(8)
            .margin_top(28)
            .margin_bottom(28)
            .margin_start(12)
            .margin_end(12)
            .build();
        inner.append(
            &gtk::Image::builder()
                .icon_name("folder-music-symbolic")
                .pixel_size(48)
                .css_classes(["dim-label"])
                .build(),
        );
        inner.append(
            &gtk::Label::builder()
                .label(tr("Drop audio or video files here"))
                .wrap(true)
                .justify(gtk::Justification::Center)
                .css_classes(["title-4"])
                .build(),
        );
        inner.append(
            &gtk::Label::builder()
                .label(tr("or"))
                .css_classes(["dim-label"])
                .build(),
        );
        inner.append(&choose);
        inner.append(
            &gtk::Label::builder()
                .label("WAV, MP3, M4A, FLAC, OGG, OPUS, MP4, MOV, MKV, WEBM")
                .wrap(true)
                .justify(gtk::Justification::Center)
                .css_classes(["dim-label", "caption"])
                .build(),
        );
        drop_zone.append(&inner);

        let list = gtk::ListBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .css_classes(["boxed-list"])
            .visible(false)
            .build();

        let add = gtk::Button::builder()
            .label(tr("Add Files…"))
            .valign(gtk::Align::Center)
            .build();
        let summary = gtk::Label::builder()
            .hexpand(true)
            .xalign(1.0)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .css_classes(["dim-label", "caption", "numeric"])
            .build();
        let all_menu = gio::Menu::new();
        all_menu.append(Some(&tr("Copy All Text")), Some("files.copy-all"));
        let as_text = gio::Menu::new();
        as_text.append(
            Some(&tr("Export All as Text")),
            Some("files.export-all::txt"),
        );
        as_text.append(
            Some(&tr("Export All as Markdown")),
            Some("files.export-all::md"),
        );
        all_menu.append_section(None, &as_text);
        let as_subtitles = gio::Menu::new();
        as_subtitles.append(
            Some(&tr("Export All as SRT")),
            Some("files.export-all::srt"),
        );
        as_subtitles.append(
            Some(&tr("Export All as VTT")),
            Some("files.export-all::vtt"),
        );
        all_menu.append_section(None, &as_subtitles);
        let export_all = gtk::MenuButton::builder()
            .label(tr("Export All"))
            .menu_model(&all_menu)
            .valign(gtk::Align::Center)
            .build();
        let transcribe = gtk::Button::builder()
            .label(tr("Transcribe All"))
            .valign(gtk::Align::Center)
            .build();
        transcribe.add_css_class("suggested-action");
        let stop = gtk::Button::builder()
            .label(tr("Stop"))
            .valign(gtk::Align::Center)
            .visible(false)
            .build();
        stop.add_css_class("destructive-action");
        let clear = icon_button("user-trash-symbolic", &tr("Clear All"));
        clear.update_property(&[gtk::accessible::Property::Label(&tr("Clear All"))]);
        let controls = gtk::Box::builder()
            .spacing(8)
            .margin_top(12)
            .visible(false)
            .build();
        controls.append(&add);
        controls.append(&summary);
        controls.append(&export_all);
        controls.append(&transcribe);
        controls.append(&stop);
        controls.append(&clear);

        let files = adw::PreferencesGroup::new();
        files.add(&not_ready);
        files.add(&drop_zone);
        files.add(&list);
        files.add(&controls);

        let auto_save = adw::SwitchRow::builder()
            .title(tr("Auto-save transcripts"))
            .subtitle(tr(
                "Saves each file transcribed at the top of this page when it finishes.",
            ))
            .build();
        let titles: Vec<String> = Format::ALL.iter().map(|f| f.title()).collect();
        let titles: Vec<&str> = titles.iter().map(String::as_str).collect();
        let format = adw::ComboRow::builder()
            .title(tr("Auto-save format"))
            .model(&gtk::StringList::new(&titles))
            .build();
        super::show_full_choices(&format);
        let folder = adw::ActionRow::builder()
            .title(tr("Auto-save folder"))
            .use_markup(false)
            .subtitle_lines(2)
            .build();
        let reset_folder = icon_button("edit-clear-symbolic", "");
        let choose_folder = super::button(&tr("Select Folder…"));
        choose_folder.update_property(&[gtk::accessible::Property::Label(&tr(
            "Select Auto-Save Folder…",
        ))]);
        folder.add_suffix(&reset_folder);
        folder.add_suffix(&choose_folder);
        let saving = adw::PreferencesGroup::builder()
            .title(tr("Auto-Save"))
            .build();
        saving.add(&auto_save);
        saving.add(&format);
        saving.add(&folder);

        let engine = FileEngineGroup::new(&requests);
        let watch = WatchFolderGroup::new(&requests);
        let page = adw::PreferencesPage::new();
        page.add(&files);
        page.add(&engine.group);
        page.add(&engine.spoken_language.group);
        page.add(&saving);
        page.add(&watch.group);
        page.add(&watch.history_group);

        // The whole page takes dropped files.
        let drop = gtk::DropTarget::new(gdk::FileList::static_type(), gdk::DragAction::COPY);
        drop.connect_drop(glib::clone!(
            #[strong]
            requests,
            move |_, value, _, _| {
                let Ok(files) = value.get::<gdk::FileList>() else {
                    return false;
                };
                let paths: Vec<PathBuf> = files.files().iter().filter_map(|f| f.path()).collect();
                if paths.is_empty() {
                    return false;
                }
                send(&requests, Request::Add(paths));
                true
            }
        ));
        page.add_controller(drop);

        let actions = gio::SimpleActionGroup::new();
        let copy_all = gio::SimpleAction::new("copy-all", None);
        copy_all.connect_activate(glib::clone!(
            #[strong]
            requests,
            move |_, _| send(&requests, Request::CopyAll)
        ));
        actions.add_action(&copy_all);
        let export = gio::SimpleAction::new("export-all", Some(glib::VariantTy::STRING));
        export.connect_activate(glib::clone!(
            #[strong]
            requests,
            move |_, format| {
                let format = format.and_then(|f| f.str().map(|f| Format::from_stored(Some(f))));
                if let Some(format) = format {
                    send(&requests, Request::ExportAll(format));
                }
            }
        ));
        actions.add_action(&export);
        page.insert_action_group("files", Some(&actions));

        let connect = |button: &gtk::Button, request: fn() -> Request| {
            let requests = Rc::clone(&requests);
            button.connect_clicked(move |_| send(&requests, request()));
        };
        connect(&choose, || Request::ChooseFiles);
        connect(&add, || Request::ChooseFiles);
        connect(&transcribe, || Request::TranscribeAll);
        connect(&stop, || Request::Stop);
        connect(&clear, || Request::ClearAll);
        connect(&choose_folder, || Request::ChooseFolder);
        connect(&reset_folder, || Request::ResetFolder);
        connect(&open_dictation, || Request::OpenDictation);
        connect(&set_up, || Request::SetUpEngine);

        Self {
            page,
            auto_save,
            format,
            folder,
            reset_folder,
            engine,
            watch,
            not_ready,
            not_ready_row,
            open_dictation,
            set_up,
            drop_zone,
            list,
            controls,
            summary,
            export_all,
            transcribe,
            stop,
            clear,
            rows: RefCell::default(),
            requests,
        }
    }

    /// Calls `requests` with what the user asks of the page.
    pub fn connect_requests(&self, requests: impl Fn(Request) + 'static) {
        *self.requests.borrow_mut() = Some(Box::new(requests));
    }

    pub fn show_format(&self, format: Format) {
        let index = Format::ALL.iter().position(|f| *f == format).unwrap_or(1);
        self.format.set_selected(index as u32);
    }

    /// The format the user picked.
    pub fn chosen_format(&self) -> Format {
        Format::ALL
            .get(self.format.selected() as usize)
            .copied()
            .unwrap_or(Format::Markdown)
    }

    /// Shows the files. Rows of files that were listed before stay, so that
    /// the keyboard focus and an open transcript stay.
    pub fn show(&self, queue: &Queue, view: &View) {
        let items = queue.items();
        let mut old: Vec<Row> = self.rows.borrow_mut().drain(..).collect();
        let mut rows = Vec::with_capacity(items.len());
        for item in items {
            match old.iter().position(|row| row.id == item.id) {
                Some(index) => rows.push(old.remove(index)),
                None => rows.push(self.row(item)),
            }
        }
        for row in old {
            self.list.remove(&row.row);
        }
        for (index, row) in rows.iter().enumerate() {
            if row.row.parent().is_none() {
                self.list.insert(&row.row, index as i32);
            }
        }
        for (row, item) in rows.iter().zip(items) {
            show_row(row, item, view.running);
        }
        *self.rows.borrow_mut() = rows;

        let has_files = !items.is_empty();
        self.not_ready
            .set_visible(view.blocked.is_some() && !view.running);
        match &view.blocked {
            Some(Blocked::Own(why)) => {
                self.not_ready_row.set_title(why);
                self.open_dictation.set_visible(false);
                self.set_up.set_visible(false);
            }
            Some(Blocked::SetUp(why)) => {
                self.not_ready_row.set_title(why);
                self.open_dictation.set_visible(false);
                self.set_up.set_visible(true);
            }
            _ => {
                self.not_ready_row
                    .set_title(&tr("Set up an engine on Dictation to transcribe files."));
                self.open_dictation.set_visible(true);
                self.set_up.set_visible(false);
            }
        }
        self.drop_zone.set_visible(!has_files);
        self.list.set_visible(has_files);
        self.controls.set_visible(has_files);
        self.summary.set_visible(view.running);
        self.summary.set_label(&tr_with(
            "{processed} of {total} files",
            &[
                ("processed", &queue.processed().to_string()),
                ("total", &queue.total().to_string()),
            ],
        ));
        self.export_all
            .set_visible(queue.with_text().next().is_some());
        self.transcribe.set_visible(!view.running);
        self.transcribe
            .set_sensitive(view.blocked.is_none() && queue.can_transcribe());
        self.stop.set_visible(view.running);
        self.clear.set_sensitive(!view.running);

        match view.folder {
            Some(folder) => self.folder.set_subtitle(&folder.to_string_lossy()),
            None if view.flatpak => self.folder.set_subtitle(&tr("No folder selected")),
            None => self.folder.set_subtitle(&tr("Next to the original file")),
        }
        self.reset_folder.set_visible(view.folder.is_some());
        let reset = if view.flatpak {
            tr("Forget the Auto-Save Folder")
        } else {
            tr("Save Next to the Original File")
        };
        self.reset_folder.set_tooltip_text(Some(&reset));
        self.reset_folder
            .update_property(&[gtk::accessible::Property::Label(&reset)]);
    }

    fn row(&self, item: &Item) -> Row {
        let row = adw::ExpanderRow::builder()
            .title(&item.name)
            .use_markup(false)
            .subtitle_lines(4)
            .enable_expansion(false)
            .build();
        let icon = gtk::Image::new();
        let spinner = adw::Spinner::builder().visible(false).build();
        row.add_prefix(&icon);
        row.add_prefix(&spinner);

        let copy = icon_button("edit-copy-symbolic", &tr("Copy"));
        let export = gtk::MenuButton::builder()
            .icon_name("document-save-symbolic")
            .tooltip_text(tr("Export Transcript"))
            .menu_model(&format_menu("file.export"))
            .valign(gtk::Align::Center)
            .build();
        export.add_css_class("flat");
        let remove = icon_button("window-close-symbolic", &tr("Remove"));
        // An expander row shows its suffixes in the reverse order.
        row.add_suffix(&remove);
        row.add_suffix(&export);
        row.add_suffix(&copy);

        let text = gtk::Label::builder()
            .wrap(true)
            .wrap_mode(gtk::pango::WrapMode::WordChar)
            .selectable(true)
            .xalign(0.0)
            .margin_top(12)
            .margin_bottom(12)
            .margin_start(12)
            .margin_end(12)
            .build();
        row.add_row(&text);

        let id = item.id;
        let actions = gio::SimpleActionGroup::new();
        let export_action = gio::SimpleAction::new("export", Some(glib::VariantTy::STRING));
        let requests = Rc::clone(&self.requests);
        export_action.connect_activate(move |_, format| {
            let format = format.and_then(|f| f.str().map(|f| Format::from_stored(Some(f))));
            if let Some(format) = format {
                send(&requests, Request::Export(id, format));
            }
        });
        actions.add_action(&export_action);
        row.insert_action_group("file", Some(&actions));
        let connect = |button: &gtk::Button, request: fn(u64) -> Request| {
            let requests = Rc::clone(&self.requests);
            button.connect_clicked(move |_| send(&requests, request(id)));
        };
        connect(&copy, Request::Copy);
        connect(&remove, Request::Remove);
        let row = Row {
            id,
            row,
            icon,
            spinner,
            copy,
            export,
            remove,
            text,
        };
        name_row(&row, &item.name);
        row
    }
}

/// Names the row and its controls after the file, also after the file was
/// renamed, as in Recorder's library.
fn name_row(row: &Row, name: &str) {
    row.row.set_title(name);
    let file = [("file", name)];
    let label = |widget: &gtk::Widget, label: String| {
        widget.update_property(&[gtk::accessible::Property::Label(&label)]);
    };
    label(
        row.copy.upcast_ref(),
        tr_with("Copy the transcript of {file}", &file),
    );
    label(
        row.export.upcast_ref(),
        tr_with("Export the transcript of {file}", &file),
    );
    label(row.remove.upcast_ref(), tr_with("Remove {file}", &file));
    label(
        row.text.upcast_ref(),
        tr_with("Transcript of {file}", &file),
    );
}

fn show_row(row: &Row, item: &Item, running: bool) {
    if row.row.title().as_str() != item.name {
        name_row(row, &item.name);
    }
    let (icon, label, css) = match &item.state {
        State::Waiting => ("document-open-recent-symbolic", tr("Waiting"), None),
        State::Loading(_) | State::Transcribing => ("", String::new(), None),
        State::Done => ("object-select-symbolic", tr("Done"), Some("success")),
        State::Failed(_) => ("dialog-error-symbolic", tr("Error"), Some("error")),
        State::Cancelled => ("process-stop-symbolic", tr("Cancelled"), None),
    };
    let busy = matches!(item.state, State::Loading(_) | State::Transcribing);
    row.spinner.set_visible(busy);
    row.icon.set_visible(!busy);
    if !busy {
        row.icon.set_icon_name(Some(icon));
        row.icon.set_tooltip_text(Some(&label));
        row.icon
            .update_property(&[gtk::accessible::Property::Label(&label)]);
        for class in ["success", "error"] {
            row.icon.remove_css_class(class);
        }
        if let Some(css) = css {
            row.icon.add_css_class(css);
        }
    }
    row.row.set_subtitle(&status_text(item));
    let text = item.text();
    row.text.set_label(text.unwrap_or_default());
    // Enabling the expansion also expands the row; a transcript opens only
    // when the user asks, as on macOS.
    if row.row.enables_expansion() != text.is_some() {
        row.row.set_enable_expansion(text.is_some());
        row.row.set_expanded(false);
    }
    row.copy.set_visible(text.is_some());
    row.export.set_visible(text.is_some());
    // As on macOS, files stay while a batch runs.
    row.remove.set_visible(!running);
}

/// What the row says about its file.
fn status_text(item: &Item) -> String {
    let mut lines = vec![match &item.state {
        State::Waiting => tr("Waiting"),
        State::Loading(None) => tr("Loading audio"),
        State::Loading(Some(fraction)) => tr_with(
            "Loading audio {percent}%",
            &[(
                "percent",
                &((fraction.clamp(0.0, 1.0) * 100.0).floor() as u32).to_string(),
            )],
        ),
        State::Transcribing => tr("Transcribing…"),
        State::Done => match &item.result {
            Some(result) if item.text().is_some() => tr_with(
                "Audio {audio} s · processed in {seconds} s",
                &[
                    ("audio", &format!("{:.1}", result.duration)),
                    ("seconds", &format!("{:.1}", result.processing)),
                ],
            ),
            _ => tr("No text found"),
        },
        State::Failed(error) => error.clone(),
        State::Cancelled => tr("Cancelled"),
    }];
    if let Some(saved) = &item.saved_as {
        let name = saved
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        lines.push(tr_with("Saved as {file}", &[("file", &name)]));
    } else if let Some(error) = &item.save_error {
        lines.push(error.clone());
    }
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::file_queue::Finished;

    fn item(state: State) -> Item {
        Item {
            id: 1,
            path: PathBuf::from("/media/talk.mp3"),
            name: "talk.mp3".into(),
            state,
            result: None,
            saved_as: None,
            save_error: None,
        }
    }

    #[test]
    fn rows_say_where_their_file_is() {
        assert_eq!(
            status_text(&item(State::Loading(Some(0.427)))),
            "Loading audio 42%"
        );
        assert_eq!(status_text(&item(State::Done)), "No text found");
        let mut done = item(State::Done);
        done.result = Some(Finished {
            text: "Hello".into(),
            segments: Vec::new(),
            language: None,
            duration: 12.34,
            processing: 2.06,
            engine: "Engine".into(),
            date: std::time::SystemTime::UNIX_EPOCH,
        });
        done.saved_as = Some(PathBuf::from("/media/talk 2.md"));
        assert_eq!(
            status_text(&done),
            "Audio 12.3 s · processed in 2.1 s\nSaved as talk 2.md"
        );
    }
}
