//! The status menu in the `com.canonical.dbusmenu` format, which tray hosts
//! read: KDE Plasma, XFCE, Cinnamon and GNOME's AppIndicator extension.
//!
//! The format numbers its entries. Each entry keeps its number for as long as
//! the app runs, so that a host that clicks an entry of an older layout still
//! reaches the entry it showed. The root has number 0.

use std::collections::HashMap;

use crate::status_menu::{Item, Kind, Menu};

/// A property value of an entry.
#[derive(Clone, Debug, PartialEq)]
pub enum Prop {
    Str(String),
    Bool(bool),
    Int(i32),
}

/// An entry with its properties and its submenu.
#[derive(Clone, Debug, PartialEq)]
pub struct Node {
    pub id: i32,
    pub props: Vec<(&'static str, Prop)>,
    pub children: Vec<Node>,
}

impl Node {
    /// The entry with this number, in a submenu too.
    pub fn find(&self, id: i32) -> Option<&Node> {
        if self.id == id {
            return Some(self);
        }
        self.children.iter().find_map(|child| child.find(id))
    }

    /// The entry with `depth` levels of its submenus, all of them for a
    /// negative depth, and only the properties in `names`, or all of them
    /// when `names` is empty. This is what `GetLayout` asks for.
    pub fn layout(&self, depth: i32, names: &[String]) -> Node {
        let children = if depth == 0 {
            Vec::new()
        } else {
            self.children
                .iter()
                .map(|child| child.layout(depth - 1, names))
                .collect()
        };
        Node {
            id: self.id,
            props: self.props_named(names),
            children,
        }
    }

    pub fn props_named(&self, names: &[String]) -> Vec<(&'static str, Prop)> {
        self.props
            .iter()
            .filter(|(name, _)| names.is_empty() || names.iter().any(|n| n == name))
            .cloned()
            .collect()
    }
}

/// The numbers of the entries, by the menu's IDs.
#[derive(Debug, Default)]
pub struct Ids {
    numbers: HashMap<String, i32>,
    /// The ID of number `n` at `n - 1`.
    keys: Vec<String>,
}

impl Ids {
    fn number(&mut self, key: &str) -> i32 {
        if let Some(&number) = self.numbers.get(key) {
            return number;
        }
        self.keys.push(key.to_owned());
        let number = i32::try_from(self.keys.len()).unwrap_or(i32::MAX);
        self.numbers.insert(key.to_owned(), number);
        number
    }

    /// The menu's ID of the entry with this number.
    pub fn key(&self, number: i32) -> Option<&str> {
        let index = usize::try_from(number).ok()?.checked_sub(1)?;
        self.keys.get(index).map(String::as_str)
    }
}

/// The layout of the whole menu, under the root.
pub fn layout(menu: &Menu, ids: &mut Ids) -> Node {
    Node {
        id: 0,
        props: vec![("children-display", Prop::Str("submenu".into()))],
        children: menu.items.iter().map(|item| node(item, ids)).collect(),
    }
}

fn node(item: &Item, ids: &mut Ids) -> Node {
    let id = ids.number(&item.id);
    if item.kind == Kind::Separator {
        return Node {
            id,
            props: vec![("type", Prop::Str("separator".into()))],
            children: Vec::new(),
        };
    }
    // A line of text is shown as an entry that cannot be chosen. `enabled`
    // goes along even where it is true, its default: Plasma takes only the
    // properties a new layout names, so an entry would stay locked otherwise.
    let enabled = item.enabled && item.kind != Kind::Info;
    let mut props = vec![
        ("label", Prop::Str(label(&item.label))),
        ("enabled", Prop::Bool(enabled)),
    ];
    let mut children = Vec::new();
    match &item.kind {
        Kind::Choice { selected } => {
            props.push(("toggle-type", Prop::Str("radio".into())));
            props.push(("toggle-state", Prop::Int(i32::from(*selected))));
        }
        Kind::Submenu(items) => {
            props.push(("children-display", Prop::Str("submenu".into())));
            children = items.iter().map(|item| node(item, ids)).collect();
        }
        Kind::Info | Kind::Action | Kind::Separator => {}
    }
    Node {
        id,
        props,
        children,
    }
}

/// An underscore marks the access key in the format, so one that is part of
/// a name, such as a model's, is doubled.
fn label(text: &str) -> String {
    text.replace('_', "__")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::languages::LanguageSelection;
    use crate::status_menu::{Activity, Choice, MenuState, MicrophoneChoice, Status};

    fn state() -> MenuState {
        let choice = |id: &str, label: &str, selected| Choice {
            id: id.to_owned(),
            label: label.to_owned(),
            selected,
        };
        MenuState {
            status: Status::Ready,
            hotkey: "Ctrl+Alt+D".to_owned(),
            activity: Activity::Idle,
            can_start: true,
            default_microphone: Some("Built-in Audio".to_owned()),
            microphones: vec![MicrophoneChoice {
                id: "usb".to_owned(),
                label: "USB_Mic".to_owned(),
                selected: false,
                connected: false,
            }],
            microphone_enabled: true,
            engines: vec![
                choice("com.typewhisper.parakeet", "NVIDIA Parakeet", true),
                choice("com.typewhisper.whisper-cpp", "Whisper", false),
            ],
            models: vec![
                choice("ggml-base", "base_q5", false),
                choice("ggml-small", "Small", true),
            ],
            choices_enabled: true,
            language: LanguageSelection::Exact("de".to_owned()),
            languages: vec!["de".to_owned(), "en".to_owned()],
            has_last_transcription: false,
            hotkeys_paused: false,
            can_pause: true,
        }
    }

    fn prop<'a>(node: &'a Node, name: &str) -> Option<&'a Prop> {
        node.props.iter().find(|(n, _)| *n == name).map(|(_, p)| p)
    }

    fn by_key<'a>(root: &'a Node, ids: &Ids, key: &str) -> &'a Node {
        let number = (1..1000)
            .find(|&n| ids.key(n) == Some(key))
            .unwrap_or_else(|| panic!("no number for {key}"));
        root.find(number).unwrap()
    }

    #[test]
    fn numbers_the_entries_under_the_root() {
        let mut ids = Ids::default();
        let root = layout(&Menu::new(&state()), &mut ids);
        assert_eq!(root.id, 0);
        assert_eq!(
            prop(&root, "children-display"),
            Some(&Prop::Str("submenu".into()))
        );
        assert_eq!(root.children.len(), 18);
        assert_eq!(ids.key(root.children[0].id), Some("status"));
        assert_eq!(ids.key(0), None);
        assert_eq!(ids.key(-1), None);
        assert_eq!(ids.key(1000), None);
    }

    #[test]
    fn keeps_the_numbers_when_the_menu_changes() {
        let mut ids = Ids::default();
        let before = layout(&Menu::new(&state()), &mut ids);
        let quit = by_key(&before, &ids, "quit").id;
        let recording = MenuState {
            status: Status::Recording,
            activity: Activity::Recording,
            models: Vec::new(),
            ..state()
        };
        let after = layout(&Menu::new(&recording), &mut ids);
        assert_eq!(by_key(&after, &ids, "quit").id, quit);
        assert_eq!(after.children.len(), 17, "no model submenu");
    }

    #[test]
    fn shows_lines_of_text_as_disabled_entries() {
        let mut ids = Ids::default();
        let root = layout(&Menu::new(&state()), &mut ids);
        let status = by_key(&root, &ids, "status");
        assert_eq!(
            status.props,
            [
                ("label", Prop::Str("Ready".into())),
                ("enabled", Prop::Bool(false))
            ]
        );
        let start = by_key(&root, &ids, "dictation");
        assert_eq!(
            start.props,
            [
                ("label", Prop::Str("Start Dictation".into())),
                ("enabled", Prop::Bool(true))
            ]
        );
        let copy = by_key(&root, &ids, "copy-last-transcription");
        assert_eq!(prop(copy, "enabled"), Some(&Prop::Bool(false)));
        let separator = by_key(&root, &ids, "separator-app");
        assert_eq!(separator.props, [("type", Prop::Str("separator".into()))]);
    }

    #[test]
    fn shows_choices_as_radio_items_in_submenus() {
        let mut ids = Ids::default();
        let root = layout(&Menu::new(&state()), &mut ids);
        let engines = by_key(&root, &ids, "engine");
        assert_eq!(
            prop(engines, "children-display"),
            Some(&Prop::Str("submenu".into()))
        );
        assert_eq!(engines.children.len(), 2);
        let parakeet = &engines.children[0];
        assert_eq!(
            parakeet.props,
            [
                ("label", Prop::Str("NVIDIA Parakeet".into())),
                ("enabled", Prop::Bool(true)),
                ("toggle-type", Prop::Str("radio".into())),
                ("toggle-state", Prop::Int(1)),
            ]
        );
        assert_eq!(
            prop(&engines.children[1], "toggle-state"),
            Some(&Prop::Int(0))
        );
        assert_eq!(
            ids.key(engines.children[1].id),
            Some("engine:com.typewhisper.whisper-cpp")
        );
        let models = by_key(&root, &ids, "model");
        assert_eq!(
            prop(&models.children[0], "label"),
            Some(&Prop::Str("base__q5".into())),
            "underscores are doubled"
        );
        let german = by_key(&root, &ids, "language:de");
        assert_eq!(prop(german, "toggle-state"), Some(&Prop::Int(1)));
        let unplugged = by_key(&root, &ids, "microphone:usb");
        assert_eq!(
            unplugged.props,
            [
                ("label", Prop::Str("USB__Mic (disconnected)".into())),
                ("enabled", Prop::Bool(false)),
                ("toggle-type", Prop::Str("radio".into())),
                ("toggle-state", Prop::Int(0)),
            ]
        );
        let languages = by_key(&root, &ids, "language");
        assert_eq!(
            languages.children.len(),
            5,
            "auto, two languages, a separator and more"
        );
    }

    #[test]
    fn locks_submenus_and_their_choices() {
        let mut ids = Ids::default();
        let locked = MenuState {
            choices_enabled: false,
            ..state()
        };
        let root = layout(&Menu::new(&locked), &mut ids);
        for key in ["engine", "model"] {
            let submenu = by_key(&root, &ids, key);
            assert_eq!(prop(submenu, "enabled"), Some(&Prop::Bool(false)));
            for choice in &submenu.children {
                assert_eq!(prop(choice, "enabled"), Some(&Prop::Bool(false)));
            }
        }
    }

    #[test]
    fn answers_get_layout_with_depth_and_names() {
        let mut ids = Ids::default();
        let root = layout(&Menu::new(&state()), &mut ids);
        let top = root.layout(1, &[]);
        let engines = by_key(&root, &ids, "engine").id;
        let shallow = top.children.iter().find(|c| c.id == engines).unwrap();
        assert!(shallow.children.is_empty(), "depth 1 leaves out submenus");
        assert_eq!(root.layout(-1, &[]), root);
        assert!(root.layout(0, &[]).children.is_empty());

        let labels = root.layout(-1, &["label".to_owned()]);
        assert!(labels.props.is_empty());
        let status = labels.children[0].clone();
        assert_eq!(status.props, [("label", Prop::Str("Ready".into()))]);

        let submenu = root.find(engines).unwrap().layout(-1, &[]);
        assert_eq!(submenu.children.len(), 2);
    }
}
