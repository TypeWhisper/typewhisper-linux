//! The dictionary and the snippets: their pages, the terms that go to the
//! engine, and what they change in the text of each dictation and file.

use std::cell::RefCell;
use std::rc::Rc;

use gtk::gdk::prelude::DisplayExt;
use gtk::gio::prelude::InputStreamExt;
use gtk::{gdk, gio, glib};
use serde_json::Value;
use tw_platform::i18n::tr_with;
use tw_platform::insert::{MIME_TYPES, TEXT_LIMIT};
use tw_plugin_host::InstalledPlugin;
use tw_plugin_protocol::TermsSupport;

use super::{App, engines};
use crate::dictionary::{self, Dictionary};
use crate::pages::dictionary::{Engine, Support};
use crate::postprocessing;
use crate::snippets::Snippets;

/// The user's dictionary and snippets, which the pages change and each
/// dictation reads.
pub struct Vocabulary {
    pub dictionary: Rc<RefCell<Dictionary>>,
    pub snippets: Rc<RefCell<Snippets>>,
}

impl Vocabulary {
    /// Reads both from the app's data folder. Without one, both pages say
    /// so and nothing is saved, as when a file cannot be read.
    pub fn load() -> Self {
        let dir = dictionary::data_dir();
        if let Err(error) = &dir {
            eprintln!("typewhisper: the dictionary and snippets cannot be read: {error}");
        }
        Self {
            dictionary: Rc::new(RefCell::new(Dictionary::open(dir.clone()))),
            snippets: Rc::new(RefCell::new(Snippets::open(dir))),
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
            support: support(
                plugin,
                plugin
                    .manifest
                    .terms_on(&settings.plugin_values(&plugin.manifest.id)),
            ),
        })
        .collect();
    drop(settings);
    app.ui.dictionary.show_engines(&list);
}

/// `on` whether the user's switch sends the terms, for an engine that has
/// one.
fn support(plugin: &InstalledPlugin, on: bool) -> Support {
    let Some(terms) = &plugin.manifest.dictionary_terms else {
        return Support::CorrectionsOnly;
    };
    match (terms.support, &terms.setting) {
        (TermsSupport::Supported, _) => Support::Terms,
        (TermsSupport::Setting, Some(name)) => Support::Setting {
            name: name.clone(),
            on,
        },
        _ => Support::CorrectionsOnly,
    }
}

/// The dictionary terms for the engine in use, or `None` when it takes
/// none.
pub fn terms_prompt(app: &App) -> Option<String> {
    terms_prompt_for(app, &app.engine()?)
}

/// The dictionary terms for `engine`, such as the one files use, or `None`
/// when it takes none.
pub fn terms_prompt_for(app: &App, engine: &InstalledPlugin) -> Option<String> {
    let values = app.settings.borrow().plugin_values(&engine.manifest.id);
    let limit = engine
        .manifest
        .terms_limit(&values, dictionary::PROMPT_MAX_CHARS)?;
    app.vocabulary.dictionary.borrow().terms_prompt(limit)
}

/// The snippets and the corrections for `postprocessing`, which also
/// save the counts the macOS app keeps for later statistics.
pub struct Steps<'a> {
    pub app: &'a Rc<App>,
    /// The IDs of the corrections that changed the text before a workflow's
    /// language model, see [`Dictionary::preview_corrections`].
    pub previewed: &'a [String],
}

impl postprocessing::Vocabulary for Steps<'_> {
    /// The clipboard is read only for a snippet that puts it in.
    async fn snippets(&mut self, text: &str) -> String {
        let app = self.app;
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
        if expanded && let Err(error) = app.vocabulary.snippets.borrow().save() {
            eprintln!("typewhisper: the snippets cannot be saved: {error}");
        }
        text
    }

    fn corrections(&mut self, text: &str) -> String {
        let app = self.app;
        let (text, corrected) = app
            .vocabulary
            .dictionary
            .borrow_mut()
            .apply_corrections(text, self.previewed);
        save_counts(app, corrected);
        text
    }
}

/// Applies the dictionary corrections to each of `texts`, such as a file's
/// transcript and its segments, and counts each correction once.
pub fn correct(app: &App, texts: &mut [String]) {
    let corrected = app
        .vocabulary
        .dictionary
        .borrow_mut()
        .apply_corrections_to_all(texts);
    save_counts(app, corrected);
}

fn save_counts(app: &App, corrected: bool) {
    if corrected && let Err(error) = app.vocabulary.dictionary.borrow().save() {
        eprintln!("typewhisper: the dictionary cannot be saved: {error}");
    }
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
    let display = gdk::Display::default()?;
    let read = read_gtk_text(display.clipboard());
    match glib::future_with_timeout(std::time::Duration::from_millis(500), read).await {
        Ok(Some(text)) => Some(text),
        _ => {
            eprintln!("typewhisper: the clipboard could not be read for a snippet");
            None
        }
    }
}

/// The clipboard's text as GTK reads it. `None` above `TEXT_LIMIT`, as
/// `TextInserter::read_text` decides, so a large clipboard is not read whole.
async fn read_gtk_text(clipboard: gdk::Clipboard) -> Option<String> {
    let (stream, _) = clipboard
        .read_future(MIME_TYPES, glib::Priority::DEFAULT)
        .await
        .ok()?;
    let limit = usize::try_from(TEXT_LIMIT).unwrap_or(usize::MAX);
    String::from_utf8(read_limited(&stream, limit).await?).ok()
}

/// All of `stream`, or `None` when it holds more than `limit` bytes.
async fn read_limited(stream: &gio::InputStream, limit: usize) -> Option<Vec<u8>> {
    const CHUNK: usize = 64 * 1024;
    let mut bytes = Vec::new();
    loop {
        let chunk = stream
            .read_bytes_future(CHUNK, glib::Priority::DEFAULT)
            .await
            .ok()?;
        if chunk.is_empty() {
            return Some(bytes);
        }
        bytes.extend_from_slice(&chunk);
        if bytes.len() > limit {
            return None;
        }
    }
}

#[cfg(test)]
mod tests {
    use gtk::glib::prelude::Cast;

    use super::*;

    #[test]
    fn clipboard_reads_stop_above_the_limit() {
        let context = glib::MainContext::new();
        let read = |size: usize, limit: usize| {
            let bytes = glib::Bytes::from_owned(vec![b'a'; size]);
            let stream = gio::MemoryInputStream::from_bytes(&bytes);
            context.block_on(read_limited(stream.upcast_ref(), limit))
        };
        assert_eq!(read(0, 4).as_deref(), Some(&b""[..]));
        assert_eq!(read(4, 4).as_deref(), Some(&b"aaaa"[..]));
        assert_eq!(read(5, 4), None);
        // Above one chunk.
        assert_eq!(
            read(200_000, 200_000).map(|bytes| bytes.len()),
            Some(200_000)
        );
        assert_eq!(read(200_001, 200_000), None);
    }
}
