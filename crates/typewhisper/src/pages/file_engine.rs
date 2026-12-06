//! The engine, the model and the spoken language that files use, on File
//! Transcription, as on macOS: Dictation's, or ones of their own. A model
//! of an engine other than Dictation's is downloaded here.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use adw::prelude::*;
use tw_platform::i18n::{tr, tr_with};
use tw_plugin_protocol::SpokenLanguages;

use super::file_transcription::{Request, Requests, send};
use super::spoken_language::SpokenLanguageGroup;
use super::{button, granted, row};
use crate::languages::{LanguageSelection, Task};

/// What the model row offers.
#[derive(Clone, Debug, PartialEq)]
pub enum Control {
    Nothing,
    /// The models are listed, or the model is unpacked.
    Busy,
    /// The fraction downloaded, with Cancel unless the download is
    /// Dictation's.
    Progress {
        fraction: f64,
        cancel: bool,
    },
    Download,
    /// Lists the models again after a failure.
    ListAgain,
    /// Opens the engine's page, where its API key is set up, as Dictation's
    /// model row does.
    SetUp,
    Ready,
}

/// The model files use with an engine of their own.
#[derive(Clone, Debug, PartialEq)]
pub struct ModelView {
    pub title: String,
    pub subtitle: String,
    pub control: Control,
}

pub struct EngineView {
    /// The engines files can use, by ID and name.
    pub engines: Vec<(String, String)>,
    /// The chosen one among them; `None` for Dictation's.
    pub engine: Option<usize>,
    /// The name of the engine Dictation uses, if any.
    pub dictation: Option<String>,
    /// What the picker says under it, such as that a saved engine is not
    /// available.
    pub note: Option<String>,
    /// The managed settings set the engine.
    pub locked: bool,
    /// The models of the files' own engine, by ID and name.
    pub models: Vec<(String, String)>,
    pub model: Option<usize>,
    pub status: Option<ModelView>,
    /// The spoken language and task of files, when they have their own.
    pub language: Option<(LanguageSelection, Task)>,
    /// What the model files use does with spoken languages, and its engine.
    pub support: Option<SpokenLanguages>,
    pub engine_name: String,
}

type Ids = Rc<RefCell<Vec<String>>>;

pub struct FileEngineGroup {
    pub group: adw::PreferencesGroup,
    engine: adw::ComboRow,
    engine_names: gtk::StringList,
    engine_ids: Ids,
    model: adw::ComboRow,
    model_names: gtk::StringList,
    model_ids: Ids,
    model_row: adw::ActionRow,
    download: gtk::Button,
    list_again: gtk::Button,
    set_up: gtk::Button,
    progress: gtk::Box,
    progress_bar: gtk::ProgressBar,
    progress_label: gtk::Label,
    cancel: gtk::Button,
    spinner: adw::Spinner,
    ready: gtk::Box,
    same_language: adw::SwitchRow,
    pub spoken_language: Rc<SpokenLanguageGroup>,
    /// Set while the group shows a state, so that only the user's changes
    /// count.
    showing: Rc<Cell<bool>>,
}

impl FileEngineGroup {
    pub fn new(requests: &Requests) -> Self {
        let engine_names = gtk::StringList::new(&[]);
        let engine = adw::ComboRow::builder()
            .title(tr("Engine"))
            .model(&engine_names)
            .build();
        engine.add_prefix(&gtk::Image::from_icon_name(
            "audio-input-microphone-symbolic",
        ));
        super::show_full_choices(&engine);
        let model_names = gtk::StringList::new(&[]);
        let model = adw::ComboRow::builder()
            .title(tr("Model"))
            .model(&model_names)
            .visible(false)
            .build();
        model.add_prefix(&gtk::Image::from_icon_name("view-list-symbolic"));
        super::show_full_choices(&model);
        let model_row = row("", "", "package-x-generic-symbolic");
        model_row.set_visible(false);
        let download = button(&tr("Download"));
        let list_again = button(&tr("Try Again"));
        let set_up = button(&tr("Set Up"));
        let progress_bar = gtk::ProgressBar::builder()
            .valign(gtk::Align::Center)
            .width_request(96)
            .build();
        let progress_label = gtk::Label::builder()
            .css_classes(["numeric", "dim-label"])
            .width_chars(4)
            .xalign(1.0)
            .build();
        let cancel = gtk::Button::builder()
            .label(tr("Cancel"))
            .valign(gtk::Align::Center)
            .build();
        cancel.add_css_class("flat");
        let progress = gtk::Box::builder()
            .spacing(8)
            .valign(gtk::Align::Center)
            .build();
        progress.append(&progress_bar);
        progress.append(&progress_label);
        progress.append(&cancel);
        let spinner = adw::Spinner::builder().valign(gtk::Align::Center).build();
        let ready = granted(&tr("Ready"));
        model_row.add_suffix(&download);
        model_row.add_suffix(&list_again);
        model_row.add_suffix(&set_up);
        model_row.add_suffix(&progress);
        model_row.add_suffix(&spinner);
        model_row.add_suffix(&ready);
        let same_language = adw::SwitchRow::builder()
            .title(tr("Use the spoken language of Dictation"))
            .subtitle(tr("Turn off to set a language and a task for files only."))
            .active(true)
            .build();
        same_language.add_prefix(&gtk::Image::from_icon_name(
            "preferences-desktop-locale-symbolic",
        ));
        let group = adw::PreferencesGroup::builder()
            .title(tr("Transcription"))
            .description(tr(
                "Transcribe All and Watch Folder use this engine and spoken language.",
            ))
            .build();
        group.add(&engine);
        group.add(&model);
        group.add(&model_row);
        group.add(&same_language);
        let spoken_language = SpokenLanguageGroup::new();
        spoken_language.group.set_visible(false);

        let showing: Rc<Cell<bool>> = Rc::default();
        let engine_ids: Ids = Rc::default();
        let model_ids: Ids = Rc::default();
        {
            let (requests, showing, ids) = (
                Rc::clone(requests),
                Rc::clone(&showing),
                Rc::clone(&engine_ids),
            );
            engine.connect_selected_notify(move |row| {
                if showing.get() || row.selected() == gtk::INVALID_LIST_POSITION {
                    return;
                }
                // The first entry is Dictation's engine.
                let id = (row.selected() as usize)
                    .checked_sub(1)
                    .and_then(|index| ids.borrow().get(index).cloned());
                send(&requests, Request::ChooseEngine(id));
            });
        }
        {
            let (requests, showing, ids) = (
                Rc::clone(requests),
                Rc::clone(&showing),
                Rc::clone(&model_ids),
            );
            model.connect_selected_notify(move |row| {
                if showing.get() {
                    return;
                }
                let id = ids.borrow().get(row.selected() as usize).cloned();
                if let Some(id) = id {
                    send(&requests, Request::ChooseModel(id));
                }
            });
        }
        {
            let (requests, showing) = (Rc::clone(requests), Rc::clone(&showing));
            same_language.connect_active_notify(move |row| {
                if !showing.get() {
                    send(&requests, Request::OwnLanguage(!row.is_active()));
                }
            });
        }
        let connect = |button: &gtk::Button, request: fn() -> Request| {
            let requests = Rc::clone(requests);
            button.connect_clicked(move |_| send(&requests, request()));
        };
        connect(&download, || Request::DownloadModel);
        connect(&cancel, || Request::CancelDownload);
        connect(&list_again, || Request::ListModels);
        connect(&set_up, || Request::SetUpEngine);
        {
            let requests = Rc::clone(requests);
            spoken_language.connect_selection(move |selection| {
                send(&requests, Request::Language(selection.clone()))
            });
        }
        {
            let requests = Rc::clone(requests);
            spoken_language.connect_task(move |task| send(&requests, Request::Task(task)));
        }

        Self {
            group,
            engine,
            engine_names,
            engine_ids,
            model,
            model_names,
            model_ids,
            model_row,
            download,
            list_again,
            set_up,
            progress,
            progress_bar,
            progress_label,
            cancel,
            spinner,
            ready,
            same_language,
            spoken_language,
            showing,
        }
    }

    pub fn show(&self, view: &EngineView) {
        self.showing.set(true);
        let dictation = match &view.dictation {
            Some(name) => tr_with("Default Engine ({engine})", &[("engine", name)]),
            None => tr("Default Engine (none available)"),
        };
        let names: Vec<&str> = std::iter::once(dictation.as_str())
            .chain(view.engines.iter().map(|(_, name)| name.as_str()))
            .collect();
        replace(&self.engine_names, &names);
        *self.engine_ids.borrow_mut() = view.engines.iter().map(|(id, _)| id.clone()).collect();
        self.engine
            .set_selected(view.engine.map_or(0, |index| index as u32 + 1));
        self.engine.set_sensitive(!view.locked);
        let note = if view.locked {
            Some(crate::managed::managed_text())
        } else {
            view.note.clone()
        };
        self.engine
            .set_subtitle(note.as_deref().unwrap_or_default());

        let names: Vec<&str> = view.models.iter().map(|(_, name)| name.as_str()).collect();
        replace(&self.model_names, &names);
        *self.model_ids.borrow_mut() = view.models.iter().map(|(id, _)| id.clone()).collect();
        self.model.set_selected(
            view.model
                .map_or(gtk::INVALID_LIST_POSITION, |index| index as u32),
        );
        // A choice only where there is one, as for Dictation.
        self.model
            .set_visible(view.engine.is_some() && view.models.len() > 1);

        self.model_row.set_visible(view.status.is_some());
        if let Some(status) = &view.status {
            self.model_row.set_title(&status.title);
            self.model_row.set_subtitle(&status.subtitle);
            let control = &status.control;
            self.download.set_visible(*control == Control::Download);
            self.list_again.set_visible(*control == Control::ListAgain);
            self.set_up.set_visible(*control == Control::SetUp);
            self.spinner.set_visible(*control == Control::Busy);
            self.ready.set_visible(*control == Control::Ready);
            self.progress
                .set_visible(matches!(control, Control::Progress { .. }));
            if let Control::Progress { fraction, cancel } = control {
                self.progress_bar.set_fraction(*fraction);
                self.progress_label
                    .set_label(&format!("{}%", crate::catalog::job::percent(*fraction)));
                self.cancel.set_visible(*cancel);
            }
            self.download
                .update_property(&[gtk::accessible::Property::Description(&status.title)]);
        }

        self.same_language.set_active(view.language.is_none());
        self.spoken_language
            .group
            .set_visible(view.language.is_some());
        if let Some((selection, task)) = &view.language {
            self.spoken_language.show(selection, *task);
        }
        self.spoken_language
            .show_engine(view.support.as_ref(), &view.engine_name);
        self.showing.set(false);
    }
}

/// Puts `names` in the list, unless it has them already, so that an open
/// popover stays.
fn replace(list: &gtk::StringList, names: &[&str]) {
    let same = list.n_items() as usize == names.len()
        && names
            .iter()
            .enumerate()
            .all(|(index, name)| list.string(index as u32).as_deref() == Some(*name));
    if !same {
        list.splice(0, list.n_items(), names);
    }
}
