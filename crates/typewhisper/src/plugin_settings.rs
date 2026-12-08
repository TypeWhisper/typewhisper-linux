//! The options a plugin lists in the `settings` of its manifest, such as the
//! context that OpenAI's GPT Transcribe takes, on the plugin's page, as the
//! Windows app shows a plugin's own settings. The plugin writes their texts
//! in English; the app translates those its catalog has.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use gtk::glib;
use serde_json::{Map, Value};
use tw_platform::i18n::{n_, tr};
use tw_plugin_protocol::{Manifest, Setting, SettingKind, SettingOption, TermsSupport};

/// A text is saved this long after the last key, so that the plugin gets
/// it once and not for every key.
const TYPING_PAUSE: Duration = Duration::from_millis(800);

/// Gets the key of a changed setting and its new value; `Null` when the user
/// cleared it.
type Changed = Rc<dyn Fn(&str, Value)>;

/// Reads the saved value of a setting.
type Saved = Rc<dyn Fn(&str) -> Option<Value>>;

/// The settings for the plugin's page: those of its manifest, and the
/// switch that sends the dictionary terms when the manifest names one but
/// does not list it, as Groq's does. macOS shows that switch on the
/// plugin's page too; Dictionary shows it as well. Off until the user turns
/// it on, as there.
pub fn shown(manifest: &Manifest) -> Vec<Setting> {
    let mut settings = manifest.settings();
    let terms = manifest
        .dictionary_terms
        .as_ref()
        .filter(|terms| terms.support == TermsSupport::Setting)
        .and_then(|terms| terms.setting.as_ref());
    if let Some(key) = terms
        && !key.contains('.')
        && !settings.iter().any(|setting| setting.key == *key)
    {
        settings.push(Setting {
            key: key.clone(),
            title: n_("Send Dictionary Terms").to_owned(),
            description: Some(
                n_(
                    "Off by default because dictionary terms can make this engine skip \
                    parts of a dictation. Dictionary corrections after transcription \
                    apply either way.",
                )
                .to_owned(),
            ),
            kind: SettingKind::Switch { default: false },
        });
    }
    settings
}

/// The groups for `settings`, filled with the saved `values`. A text with
/// several lines gets a group of its own, with the setting's title and
/// description above the field; the other settings share one group, in rows.
/// A switch shows the `saved` value again each time it shows, as Dictionary
/// also changes the one for the terms.
pub fn groups(
    settings: &[Setting],
    values: &Map<String, Value>,
    changed: impl Fn(&str, Value) + 'static,
    saved: impl Fn(&str) -> Option<Value> + 'static,
) -> Vec<adw::PreferencesGroup> {
    let changed: Changed = Rc::new(changed);
    let read: Saved = Rc::new(saved);
    let mut groups = Vec::new();
    let mut rows: Option<adw::PreferencesGroup> = None;
    for setting in settings {
        let saved = values.get(&setting.key);
        let row: gtk::Widget = match &setting.kind {
            SettingKind::Text {
                multiline: true,
                max_length,
            } => {
                rows = None;
                let text = saved.and_then(Value::as_str);
                groups.push(text_view(setting, text, *max_length, &changed));
                continue;
            }
            SettingKind::Text {
                multiline: false,
                max_length,
            } => {
                let text = saved.and_then(Value::as_str);
                entry_row(setting, text, *max_length, &changed).upcast()
            }
            SettingKind::Switch { default } => {
                let on = saved.and_then(Value::as_bool).unwrap_or(*default);
                switch_row(setting, on, *default, &changed, &read).upcast()
            }
            SettingKind::Choice { options, default } => {
                let index = chosen(options, saved.and_then(Value::as_str), default.as_deref());
                choice_row(setting, options, index, &changed).upcast()
            }
        };
        let group = rows.get_or_insert_with(|| {
            let group = adw::PreferencesGroup::new();
            groups.push(group.clone());
            group
        });
        group.add(&row);
    }
    groups
}

/// A switch, saved as soon as the user flips it.
fn switch_row(
    setting: &Setting,
    on: bool,
    default: bool,
    changed: &Changed,
    read: &Saved,
) -> adw::SwitchRow {
    let row = adw::SwitchRow::builder()
        .title(tr(&setting.title))
        .active(on)
        .build();
    if let Some(description) = &setting.description {
        row.set_subtitle(&tr(description));
    }
    let key = setting.key.clone();
    let read = Rc::clone(read);
    row.connect_map(move |row| {
        let on = read(&key).and_then(|v| v.as_bool()).unwrap_or(default);
        if row.is_active() != on {
            row.set_active(on);
        }
    });
    let key = setting.key.clone();
    let changed = Rc::clone(changed);
    row.connect_active_notify(move |row| changed(&key, Value::Bool(row.is_active())));
    row
}

/// A list of options with the one at `index` shown, saved as soon as the
/// user picks another.
fn choice_row(
    setting: &Setting,
    options: &[SettingOption],
    index: usize,
    changed: &Changed,
) -> adw::ComboRow {
    let titles: Vec<String> = options.iter().map(option_title).collect();
    let titles: Vec<&str> = titles.iter().map(String::as_str).collect();
    let row = adw::ComboRow::builder()
        .title(tr(&setting.title))
        .model(&gtk::StringList::new(&titles))
        .selected(index as u32)
        .build();
    if let Some(description) = &setting.description {
        row.set_subtitle(&tr(description));
        row.connect_map(show_the_whole_choice);
    }
    let key = setting.key.clone();
    let values: Vec<String> = options.iter().map(|o| o.value.clone()).collect();
    let changed = Rc::clone(changed);
    row.connect_selected_notify(move |row| {
        if let Some(value) = values.get(row.selected() as usize) {
            changed(&key, Value::String(value.clone()));
        }
        show_the_whole_choice(row);
    });
    row
}

/// Shows the chosen option in full. libadwaita shortens it to make room for
/// a long description, down to its first letter; the description wraps
/// instead. The option's label exists once the row is shown, so this runs
/// then and after each pick.
fn show_the_whole_choice(row: &adw::ComboRow) {
    let Some(chosen) = row.selected_item().and_downcast::<gtk::StringObject>() else {
        return;
    };
    let mut widgets = vec![row.clone().upcast::<gtk::Widget>()];
    while let Some(widget) = widgets.pop() {
        if let Some(label) = widget.downcast_ref::<gtk::Label>()
            && label.text() == chosen.string()
            && !label.has_css_class("title")
        {
            label.set_ellipsize(gtk::pango::EllipsizeMode::None);
        }
        let mut child = widget.first_child();
        while let Some(widget) = child {
            child = widget.next_sibling();
            widgets.push(widget);
        }
    }
}

/// The name of an option in the app's language, or its value.
fn option_title(option: &SettingOption) -> String {
    match &option.title {
        Some(title) => tr(title),
        None => option.value.clone(),
    }
}

/// The place among `options` of the saved value, else of the default, else
/// the first: a plugin update may drop an option or a default.
fn chosen(options: &[SettingOption], saved: Option<&str>, default: Option<&str>) -> usize {
    let place = |value: &str| options.iter().position(|o| o.value == value);
    saved
        .and_then(place)
        .or_else(|| default.and_then(place))
        .unwrap_or(0)
}

/// The value to save for a text: trimmed and cut at the plugin's limit, or
/// `Null` for a blank one, which removes the setting.
fn text_value(text: &str, max_length: Option<usize>) -> Value {
    let mut text = text.trim();
    if let Some((end, _)) = max_length.and_then(|max| text.char_indices().nth(max)) {
        text = text[..end].trim_end();
    }
    if text.is_empty() {
        Value::Null
    } else {
        Value::String(text.to_owned())
    }
}

/// A field for several lines, saved a moment after the user stops typing.
fn text_view(
    setting: &Setting,
    saved: Option<&str>,
    max_length: Option<usize>,
    changed: &Changed,
) -> adw::PreferencesGroup {
    let title = tr(&setting.title);
    let group = adw::PreferencesGroup::builder().title(&title).build();
    if let Some(description) = &setting.description {
        group.set_description(Some(&tr(description)));
    }
    let buffer = gtk::TextBuffer::new(None);
    buffer.set_text(saved.unwrap_or_default());
    let view = gtk::TextView::builder()
        .buffer(&buffer)
        .wrap_mode(gtk::WrapMode::WordChar)
        .accepts_tab(false)
        .top_margin(12)
        .bottom_margin(12)
        .left_margin(12)
        .right_margin(12)
        .build();
    view.update_property(&[gtk::accessible::Property::Label(&title)]);
    let scrolled = gtk::ScrolledWindow::builder()
        .child(&view)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .min_content_height(96)
        .max_content_height(240)
        .propagate_natural_height(true)
        .build();
    group.add(&gtk::Frame::builder().child(&scrolled).build());

    let pending: Rc<RefCell<Option<glib::SourceId>>> = Rc::default();
    let key = setting.key.clone();
    let changed = Rc::clone(changed);
    buffer.connect_changed(move |buffer| {
        // Text beyond the plugin's limit is cut off as it comes in.
        if let Some(max) = max_length.filter(|&max| buffer.char_count() as usize > max) {
            buffer.delete(
                &mut buffer.iter_at_offset(max as i32),
                &mut buffer.end_iter(),
            );
            return;
        }
        if let Some(source) = pending.take() {
            source.remove();
        }
        let text = buffer.text(&buffer.start_iter(), &buffer.end_iter(), false);
        let save = glib::timeout_add_local_once(
            TYPING_PAUSE,
            glib::clone!(
                #[strong]
                pending,
                #[strong]
                key,
                #[strong]
                changed,
                move || {
                    pending.take();
                    changed(&key, text_value(&text, max_length));
                }
            ),
        );
        pending.replace(Some(save));
    });
    group
}

/// A field for one line, saved with its apply button or Enter.
fn entry_row(
    setting: &Setting,
    saved: Option<&str>,
    max_length: Option<usize>,
    changed: &Changed,
) -> adw::EntryRow {
    let row = adw::EntryRow::builder()
        .title(tr(&setting.title))
        .text(saved.unwrap_or_default())
        .show_apply_button(true)
        .build();
    if let Some(description) = &setting.description {
        row.set_tooltip_text(Some(&tr(description)));
    }
    if let Some(max) = max_length {
        // Text beyond the plugin's limit is cut off as it comes in, so that
        // the row shows what it saves.
        row.connect_changed(move |row| {
            let text = row.text();
            if let Some((end, _)) = text.char_indices().nth(max) {
                row.set_text(&text[..end]);
                row.set_position(-1);
            }
        });
    }
    let key = setting.key.clone();
    let changed = Rc::clone(changed);
    row.connect_apply(move |row| changed(&key, text_value(&row.text(), max_length)));
    row
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_page_offers_the_switch_for_the_terms_that_the_manifest_names() {
        let manifest = |extra: serde_json::Value| -> Manifest {
            let mut manifest = serde_json::json!({
                "id": "com.typewhisper.groq", "name": "Groq", "version": "0.1.1",
                "protocolVersion": 1, "minHostVersion": "0.1.0", "executable": "bin/x",
                "categories": ["transcription"], "locality": "cloud", "architectures": ["x64"],
            });
            manifest
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            serde_json::from_value(manifest).unwrap()
        };
        let groq = manifest(serde_json::json!({
            "dictionaryTerms": {"support": "setting", "setting": "sendDictionaryTerms"}
        }));
        let settings = shown(&groq);
        assert_eq!(settings.len(), 1);
        assert_eq!(settings[0].key, "sendDictionaryTerms");
        assert_eq!(settings[0].title, "Send Dictionary Terms");
        assert_eq!(settings[0].kind, SettingKind::Switch { default: false });
        // A manifest that lists the switch keeps its own.
        let listed = manifest(serde_json::json!({
            "dictionaryTerms": {"support": "setting", "setting": "terms"},
            "settings": [{"key": "terms", "type": "switch", "default": true, "title": "Terms"}]
        }));
        assert_eq!(shown(&listed), listed.settings());
        for terms in [
            serde_json::json!({"support": "supported"}),
            serde_json::json!({"support": "setting"}),
            serde_json::json!({"support": "setting", "setting": "a.b"}),
        ] {
            let other = manifest(serde_json::json!({ "dictionaryTerms": terms }));
            assert!(shown(&other).is_empty());
        }
    }

    #[test]
    fn shows_the_saved_option_else_the_default_else_the_first() {
        let option = |value: &str| SettingOption {
            value: value.into(),
            title: None,
        };
        let options = [option("0"), option("1"), option("2")];
        assert_eq!(chosen(&options, Some("2"), Some("1")), 2);
        assert_eq!(chosen(&options, Some("9"), Some("1")), 1);
        assert_eq!(chosen(&options, None, Some("1")), 1);
        assert_eq!(chosen(&options, None, Some("9")), 0);
        assert_eq!(chosen(&options, None, None), 0);
        assert_eq!(option_title(&options[1]), "1");
    }

    #[test]
    fn saves_texts_trimmed_cut_and_blank_ones_as_removed() {
        assert_eq!(text_value("  A talk.\n", None), "A talk.");
        assert_eq!(text_value(" \n ", Some(10)), Value::Null);
        assert_eq!(text_value("äöü ß", Some(4)), "äöü");
        assert_eq!(text_value("äöü", Some(3)), "äöü");
    }
}
