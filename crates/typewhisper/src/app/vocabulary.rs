//! The dictionary and the snippets: their pages, the terms that go to the
//! engine, and what they change in the text of each dictation.

use std::cell::RefCell;
use std::rc::Rc;

use gtk::gdk::prelude::DisplayExt;
use gtk::glib;
use serde_json::Value;
use tw_platform::i18n::tr_with;
use tw_plugin_host::InstalledPlugin;
use tw_plugin_protocol::TermsSupport;

use super::{App, engines};
use crate::dictionary::{self, Dictionary};
use crate::pages::dictionary::{Engine, Support};
use crate::snippets::Snippets;

/// The user's dictionary and snippets, which the pages change and each
/// dictation reads.
pub struct Vocabulary {
    pub dictionary: Rc<RefCell<Dictionary>>,
    pub snippets: Rc<RefCell<Snippets>>,
}

impl Vocabulary {
    /// Reads both from the app's data folder.
    pub fn load() -> Self {
        let (dictionary, snippets) = match tw_platform::data_dir() {
            Ok(dir) => (Dictionary::load(&dir), Snippets::load(&dir)),
            Err(error) => {
                eprintln!("typewhisper: the dictionary and snippets cannot be read: {error}");
                (Dictionary::default(), Snippets::default())
            }
        };
        Self {
            dictionary: Rc::new(RefCell::new(dictionary)),
            snippets: Rc::new(RefCell::new(snippets)),
        }
    }
}

/// Connects the pages to the app.
pub fn start(app: &Rc<App>) {
    let toast = |app: &Rc<App>| {
        let weak = Rc::downgrade(app);
        move |text: &str| {
            if let Some(app) = weak.upgrade() {
                app.toast(text);
            }
        }
    };
    app.ui.dictionary.connect_toast(toast(app));
    app.ui.snippets.connect_toast(toast(app));
    let weak = Rc::downgrade(app);
    app.ui.dictionary.connect_setting(move |plugin, name, on| {
        let Some(app) = weak.upgrade() else {
            return;
        };
        let saved = app
            .settings
            .borrow_mut()
            .set_plugin_value(plugin, name, Value::Bool(on));
        if let Err(error) = saved {
            app.toast(&tr_with(
                "The setting could not be saved: {error}",
                &[("error", &error.to_string())],
            ));
        }
    });
}

/// Lists the installed engines on the Dictionary page with what each does
/// with the terms.
pub fn shown(app: &Rc<App>) {
    let plugins = engines(app.state.borrow().plugins.clone());
    let settings = app.settings.borrow();
    let list: Vec<Engine> = plugins
        .iter()
        .map(|plugin| Engine {
            id: plugin.manifest.id.clone(),
            name: plugin.manifest.name.clone(),
            support: support(plugin, |name| {
                settings
                    .plugin_values(&plugin.manifest.id)
                    .get(name)
                    .and_then(Value::as_bool)
                    == Some(true)
            }),
        })
        .collect();
    drop(settings);
    app.ui.dictionary.show_engines(&list);
}

fn support(plugin: &InstalledPlugin, on: impl Fn(&str) -> bool) -> Support {
    let Some(terms) = &plugin.manifest.dictionary_terms else {
        return Support::CorrectionsOnly;
    };
    match (terms.support, &terms.setting) {
        (TermsSupport::Supported, _) => Support::Terms,
        (TermsSupport::Setting, Some(name)) => Support::Setting {
            name: name.clone(),
            on: on(name),
        },
        _ => Support::CorrectionsOnly,
    }
}

/// The dictionary terms for the engine in use, or `None` when it takes
/// none.
pub fn terms_prompt(app: &App) -> Option<String> {
    let engine = app.engine()?;
    let values = app.settings.borrow().plugin_values(&engine.manifest.id);
    let limit = engine
        .manifest
        .terms_limit(&values, dictionary::PROMPT_MAX_CHARS)?;
    app.vocabulary.dictionary.borrow().terms_prompt(limit)
}

/// The text of a dictation once the snippets and then the corrections have
/// changed it, as on macOS. The clipboard is read only for a snippet that
/// puts it in.
pub async fn process(app: &Rc<App>, text: &str) -> String {
    let Ok(now) = glib::DateTime::now_local() else {
        return text.to_owned();
    };
    let clipboard = if app.vocabulary.snippets.borrow().need_clipboard(text, &now) {
        read_clipboard(app).await.unwrap_or_default()
    } else {
        String::new()
    };
    let (text, expanded) = app
        .vocabulary
        .snippets
        .borrow_mut()
        .apply(text, &now, &clipboard);
    let (text, corrected) = app
        .vocabulary
        .dictionary
        .borrow_mut()
        .apply_corrections(&text);
    // The counts are the macOS app's, kept for later statistics.
    if expanded && let Err(error) = app.vocabulary.snippets.borrow().save() {
        eprintln!("typewhisper: the snippets cannot be saved: {error}");
    }
    if corrected && let Err(error) = app.vocabulary.dictionary.borrow().save() {
        eprintln!("typewhisper: the dictionary cannot be saved: {error}");
    }
    text
}

/// The clipboard's text: through the desktop where the app may use it,
/// otherwise as GTK sees it, which on X11 is the clipboard's.
async fn read_clipboard(app: &Rc<App>) -> Option<String> {
    let inserter = app.state.borrow().inserter.clone();
    if let Some(inserter) = inserter
        && let Some(text) = inserter.read_text().await
    {
        return Some(text);
    }
    let display = gtk::gdk::Display::default()?;
    let read = display.clipboard().read_text_future();
    match glib::future_with_timeout(std::time::Duration::from_millis(500), read).await {
        Ok(Ok(Some(text))) => Some(text.to_string()),
        _ => {
            eprintln!("typewhisper: the clipboard could not be read for a snippet");
            None
        }
    }
}
