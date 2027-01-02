//! "Engine": the engine, its model and the model's download, loading and
//! errors. Dictation shows it, and so does the setup wizard; the app keeps
//! both up to date.

use adw::prelude::*;
use tw_platform::i18n::{tr, tr_with};

use super::{button, granted, row};
use crate::catalog::job::percent;
use crate::engine_setup::{ModelAction, ModelState};

pub struct EngineGroup {
    pub group: adw::PreferencesGroup,
    pub engine_picker: adw::ComboRow,
    engine_names: gtk::StringList,
    pub model_picker: adw::ComboRow,
    model_names: gtk::StringList,
    /// The model in use: its download, loading and errors.
    model_row: adw::ActionRow,
    pub model_button: gtk::Button,
    /// Opens the engine's page, when its API key or server is missing.
    pub set_up_button: gtk::Button,
    model_progress: gtk::Box,
    model_progress_bar: gtk::ProgressBar,
    model_progress_label: gtk::Label,
    model_spinner: adw::Spinner,
    model_ready: gtk::Box,
}

impl EngineGroup {
    pub fn new() -> Self {
        // Filled once the plugins are found; the model picker shows only for
        // an engine with a choice of models, as on macOS and Windows.
        let engine_names = gtk::StringList::new(&[]);
        let engine_picker = adw::ComboRow::builder()
            .title(tr("Default Engine"))
            .model(&engine_names)
            .visible(false)
            .build();
        engine_picker.add_prefix(&gtk::Image::from_icon_name(
            "audio-input-microphone-symbolic",
        ));
        let model_names = gtk::StringList::new(&[]);
        let model_picker = adw::ComboRow::builder()
            .title(tr("Model"))
            .model(&model_names)
            .visible(false)
            .build();
        super::show_full_choices(&model_picker);
        model_picker.add_prefix(&gtk::Image::from_icon_name("view-list-symbolic"));
        let model_row = row("", "", "package-x-generic-symbolic");
        let model_button = button(&tr("Download"));
        let set_up_button = button(&tr("Set Up"));
        let model_progress_bar = gtk::ProgressBar::builder()
            .valign(gtk::Align::Center)
            .width_request(96)
            .build();
        let model_progress_label = gtk::Label::builder()
            .css_classes(["numeric", "dim-label"])
            // "100 %" in the languages that set a space before the sign.
            .width_chars(5)
            .xalign(1.0)
            .build();
        let model_progress = gtk::Box::builder()
            .spacing(8)
            .valign(gtk::Align::Center)
            .build();
        model_progress.append(&model_progress_bar);
        model_progress.append(&model_progress_label);
        let model_spinner = adw::Spinner::builder()
            .valign(gtk::Align::Center)
            .tooltip_text(tr("Loading"))
            .build();
        let model_ready = granted(&tr("Ready"));
        model_row.add_suffix(&model_button);
        model_row.add_suffix(&set_up_button);
        model_row.add_suffix(&model_progress);
        model_row.add_suffix(&model_spinner);
        model_row.add_suffix(&model_ready);
        let group = adw::PreferencesGroup::builder().title(tr("Engine")).build();
        group.add(&engine_picker);
        group.add(&model_picker);
        group.add(&model_row);
        Self {
            group,
            engine_picker,
            engine_names,
            model_picker,
            model_names,
            model_row,
            model_button,
            set_up_button,
            model_progress,
            model_progress_bar,
            model_progress_label,
            model_spinner,
            model_ready,
        }
    }

    /// Fills the pickers and selects the engine and the model in use. The
    /// model picker shows only when there is a choice.
    pub fn show_pickers(
        &self,
        engines: &[&str],
        engine: Option<usize>,
        models: &[&str],
        model: Option<usize>,
    ) {
        let position =
            |index: Option<usize>| index.map_or(gtk::INVALID_LIST_POSITION, |i| i as u32);
        self.engine_names
            .splice(0, self.engine_names.n_items(), engines);
        self.engine_picker.set_selected(position(engine));
        self.engine_picker.set_visible(!engines.is_empty());
        self.model_names
            .splice(0, self.model_names.n_items(), models);
        self.model_picker.set_selected(position(model));
        self.model_picker.set_visible(models.len() > 1);
    }

    /// `locked` while the managed settings enforce the engine and model:
    /// the pickers then stay as they are and say so.
    pub fn set_pickers_sensitive(&self, sensitive: bool, locked: bool) {
        self.engine_picker.set_sensitive(sensitive && !locked);
        self.model_picker.set_sensitive(sensitive && !locked);
        let subtitle = locked.then(crate::managed::managed_text);
        self.engine_picker
            .set_subtitle(subtitle.as_deref().unwrap_or_default());
    }

    /// Shows the model in use. `button` is what the model button offers;
    /// `set_up` shows the button to the engine's page instead.
    pub fn show_model(
        &self,
        title: &str,
        subtitle: &str,
        state: &ModelState,
        button: Option<ModelAction>,
        set_up: bool,
    ) {
        self.model_row.set_title(title);
        self.model_row.set_subtitle(subtitle);
        self.model_button.set_visible(button.is_some());
        self.model_button.set_label(&match button {
            Some(ModelAction::Restart) => tr("Restart"),
            Some(ModelAction::TryAgain) => tr("Try Again"),
            Some(ModelAction::Download) | None => tr("Download"),
        });
        self.set_up_button.set_visible(set_up);
        if let ModelState::Downloading(Some(fraction)) = state {
            self.model_progress_bar.set_fraction(*fraction);
            self.model_progress_label.set_label(&tr_with(
                "{percent}%",
                &[("percent", &percent(*fraction).to_string())],
            ));
        }
        self.model_progress
            .set_visible(matches!(state, ModelState::Downloading(Some(_))));
        self.model_spinner.set_visible(matches!(
            state,
            ModelState::Searching | ModelState::Downloading(None) | ModelState::Loading
        ));
        // An unloaded model is ready too: it loads again for the dictation.
        self.model_ready
            .set_visible(matches!(state, ModelState::Ready | ModelState::Unloaded));
    }
}
