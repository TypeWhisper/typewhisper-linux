//! Cloud engines such as Groq: the API key in the desktop's keyring, the
//! settings the plugin gets, and the app's own words for what went wrong at the
//! service, as the Windows app explains it.

use std::cell::Cell;

use adw::prelude::*;
use tw_platform::i18n::{n_, tr, tr_with};
use tw_plugin_host::PluginError;
use tw_plugin_protocol::error_kind;

/// The keyring entry of a service's API key, the macOS plugins' secret name.
pub const API_KEY: &str = "api-key";

/// Where the group explains what leaves the computer, for a plugin that
/// transcribes.
const PRIVACY: &str = n_(
    "When {engine} is the selected engine, recorded audio is sent to {engine} for \
     transcription. The API key is stored in the desktop's keyring.",
);
/// The same for a plugin that only offers language models.
const LANGUAGE_MODEL_PRIVACY: &str = n_(
    "Workflows that use {engine} send the dictated text to {engine}. The API key is \
     stored in the desktop's keyring.",
);
/// The same for a plugin that does both.
const BOTH_PRIVACY: &str = n_(
    "When {engine} is the selected engine, recorded audio is sent to {engine} for \
     transcription. Workflows that use {engine} send the dictated text to {engine}. The \
     API key is stored in the desktop's keyring.",
);

/// What a cloud plugin sends to its service, for the text that says so.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Uses {
    pub transcription: bool,
    pub language_models: bool,
}

impl Uses {
    /// From the categories of the plugin's manifest.
    pub fn of(categories: &[String]) -> Self {
        let has = |name: &str| categories.iter().any(|c| c == name);
        Self {
            transcription: has("transcription"),
            language_models: has("llm"),
        }
    }

    fn privacy(self) -> &'static str {
        match (self.transcription, self.language_models) {
            (true, true) => BOTH_PRIVACY,
            (false, true) => LANGUAGE_MODEL_PRIVACY,
            _ => PRIVACY,
        }
    }
}

/// The text the window and the indicator show for a plugin error. Errors of
/// cloud services come with a kind and get the Windows app's texts; any other
/// error keeps the plugin's own message.
pub fn explain(error: &PluginError, engine: &str) -> String {
    let PluginError::Plugin {
        kind: Some(kind),
        message,
        detail,
        ..
    } = error
    else {
        return error.to_string();
    };
    // A server's own reason, such as "Unsupported Media Type", says more than
    // the general text.
    let with_detail = |text: &str| {
        detail
            .as_deref()
            .map(|detail| tr_with(text, &[("engine", engine), ("detail", detail)]))
    };
    let text = match kind.as_str() {
        error_kind::NOT_CONFIGURED => return tr("An API key is required for transcription."),
        error_kind::AUTHENTICATION => {
            n_("{engine} rejected the API key. Replace it in the TypeWhisper window.")
        }
        error_kind::PERMISSION => n_("This {engine} key does not have permission for the request."),
        error_kind::RATE_LIMIT => n_("{engine} rate limit reached. Wait and try again."),
        error_kind::NETWORK => {
            if let Some(text) = with_detail(n_("Could not reach {engine}: {detail}")) {
                return text;
            }
            n_("Could not reach {engine}. Check your internet connection.")
        }
        error_kind::TIMEOUT => n_("{engine} timed out. Try again."),
        error_kind::REQUEST_TOO_LARGE => {
            n_("Recording exceeds {engine}'s upload limit. Use a shorter recording.")
        }
        error_kind::INVALID_REQUEST | error_kind::SERVER => {
            if let Some(text) = with_detail(n_("{engine} could not complete the request: {detail}"))
            {
                return text;
            }
            n_("{engine} could not complete the request. Check the selected model and try again.")
        }
        error_kind::KEY_WITHHELD => n_(
            "{engine} requires the API key, but the key is sent only over HTTPS or to this \
             computer. Use an HTTPS server URL.",
        ),
        error_kind::OUTPUT_TRUNCATED => n_("{engine} stopped its answer at its token limit."),
        error_kind::EMPTY_RESPONSE => n_("{engine} answered without any text."),
        _ => return message.clone(),
    };
    tr_with(text, &[("engine", engine)])
}

/// The API key of a cloud engine, on the engine's page. It shows whether or
/// not the engine is in use, so a key can be entered before choosing it.
pub struct ApiKeyGroup {
    pub group: adw::PreferencesGroup,
    /// The ID of the engine the key is for.
    engine: String,
    entry: adw::PasswordEntryRow,
    remove: gtk::Button,
    /// The field shows the keyring's key, read or saved.
    known: Cell<bool>,
    /// Opening the page has asked the keyring for the key.
    asked: Cell<bool>,
}

impl ApiKeyGroup {
    /// `engine` is the engine's ID, `name` its name, `uses` what it sends.
    pub fn new(engine: &str, name: &str, uses: Uses) -> Self {
        let entry = adw::PasswordEntryRow::builder()
            .title(tr("API Key"))
            .show_apply_button(true)
            .build();
        entry.add_prefix(&gtk::Image::from_icon_name("dialog-password-symbolic"));
        let remove = gtk::Button::builder()
            .icon_name("user-trash-symbolic")
            .tooltip_text(tr("Remove API key"))
            .valign(gtk::Align::Center)
            .visible(false)
            .build();
        remove.add_css_class("flat");
        entry.add_suffix(&remove);
        let group = adw::PreferencesGroup::builder()
            .title(tr("API Key"))
            .description(tr_with(uses.privacy(), &[("engine", name)]))
            .build();
        group.add(&entry);
        Self {
            group,
            engine: engine.to_owned(),
            entry,
            remove,
            known: Cell::new(false),
            asked: Cell::new(false),
        }
    }

    pub fn engine(&self) -> &str {
        &self.engine
    }

    /// Puts the saved key in the field, hidden behind dots as on macOS.
    pub fn show_key(&self, key: Option<&str>) {
        self.known.set(true);
        self.entry.set_text(key.unwrap_or_default());
        self.remove.set_visible(key.is_some());
    }

    /// True when the page opens while the field does not show the keyring's
    /// key yet and no read is under way; the key is then read. After a
    /// successful read it is not read again.
    pub fn should_read(&self) -> bool {
        !self.known.get() && !self.asked.replace(true)
    }

    /// The setup reads the key of the engine that starts, so opening the page
    /// need not read it as well.
    pub fn expect_key(&self) {
        self.asked.set(true);
    }

    /// The read when the page opened failed, for example because the user
    /// cancelled the unlock dialog, so the next visit tries again.
    pub fn read_failed(&self) {
        self.asked.set(false);
    }

    /// Shows a key read when the page opened, unless the field got the key
    /// another way meanwhile or the user typed one.
    pub fn show_read_key(&self, key: Option<&str>) {
        if !self.known.get() && self.entry.text().is_empty() {
            self.show_key(key);
        }
    }

    /// The key can be changed only while nothing else runs.
    pub fn set_sensitive(&self, sensitive: bool) {
        self.entry.set_sensitive(sensitive);
    }

    /// `save` gets the entered key when the user applies it.
    pub fn connect_save(&self, save: impl Fn(String) + 'static) {
        self.entry
            .connect_apply(move |entry| save(entry.text().trim().to_owned()));
    }

    pub fn connect_remove(&self, remove: impl Fn() + 'static) {
        self.remove.connect_clicked(move |_| remove());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn failed(kind: Option<&str>, message: &str) -> PluginError {
        PluginError::Plugin {
            code: -32020,
            message: message.into(),
            kind: kind.map(str::to_owned),
            detail: None,
        }
    }

    #[test]
    fn explains_service_errors_in_the_apps_words() {
        let explained = |kind| explain(&failed(Some(kind), "Invalid API key"), "Groq");
        assert_eq!(
            explained(error_kind::AUTHENTICATION),
            "Groq rejected the API key. Replace it in the TypeWhisper window."
        );
        assert_eq!(
            explained(error_kind::REQUEST_TOO_LARGE),
            "Recording exceeds Groq's upload limit. Use a shorter recording."
        );
        assert_eq!(
            explained(error_kind::NOT_CONFIGURED),
            "An API key is required for transcription."
        );
        for kind in [error_kind::INVALID_REQUEST, error_kind::SERVER] {
            assert_eq!(
                explained(kind),
                "Groq could not complete the request. Check the selected model and try again."
            );
        }
    }

    #[test]
    fn passes_on_the_servers_reason_and_the_key_rule() {
        let refused = PluginError::Plugin {
            code: -32020,
            message: "API error 415: Unsupported Media Type".into(),
            kind: Some(error_kind::INVALID_REQUEST.into()),
            detail: Some("Unsupported Media Type".into()),
        };
        assert_eq!(
            explain(&refused, "LM Studio"),
            "LM Studio could not complete the request: Unsupported Media Type"
        );
        assert_eq!(
            explain(&failed(Some(error_kind::KEY_WITHHELD), "x"), "LM Studio"),
            "LM Studio requires the API key, but the key is sent only over HTTPS or to this \
             computer. Use an HTTPS server URL."
        );
        assert_eq!(
            explain(&failed(Some(error_kind::OUTPUT_TRUNCATED), "x"), "Local"),
            "Local stopped its answer at its token limit."
        );
    }

    #[test]
    fn says_what_each_plugin_sends() {
        let uses = |categories: &[&str]| {
            Uses::of(&categories.iter().map(|c| c.to_string()).collect::<Vec<_>>()).privacy()
        };
        assert_eq!(uses(&["transcription"]), PRIVACY);
        assert_eq!(uses(&["llm"]), LANGUAGE_MODEL_PRIVACY);
        assert_eq!(uses(&["transcription", "llm"]), BOTH_PRIVACY);
    }

    #[test]
    fn keeps_the_plugins_message_otherwise() {
        assert_eq!(
            explain(&failed(Some("somethingNew"), "Odd failure"), "Groq"),
            "Odd failure"
        );
        assert_eq!(
            explain(&failed(None, "no model loaded"), "Groq"),
            "no model loaded"
        );
    }
}
