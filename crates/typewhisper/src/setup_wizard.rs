//! The setup wizard, as in the macOS app: its own window, "TypeWhisper
//! Setup", with five steps from the welcome to a first dictation. The steps
//! show the same rows as Home, Hotkeys and Dictation, which the app keeps up
//! to date, and on Linux the desktop's own parts: the remote desktop portal
//! for pasting, the global shortcuts portal for the hotkeys, and on GNOME
//! the TypeWhisper extension.
//!
//! Nothing here decides what happens; `app::setup` does.

use std::cell::{Cell, RefCell};

use adw::prelude::*;
use tw_platform::i18n::{n_, tr, tr_with};

use crate::APP_ID;
use crate::hotkeys::{Action, Row};
use crate::languages::{self, LanguageSelection};
use crate::pages::engine::EngineGroup;
use crate::pages::{AccessRow, ShortcutRow, granted, keycap, row};
use crate::status_menu::LanguageChoice;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Welcome,
    Permissions,
    Hotkey,
    Engine,
    TryItOut,
}

impl Step {
    pub const ALL: [Step; 5] = [
        Step::Welcome,
        Step::Permissions,
        Step::Hotkey,
        Step::Engine,
        Step::TryItOut,
    ];

    pub fn index(self) -> usize {
        Self::ALL
            .iter()
            .position(|s| *s == self)
            .unwrap_or_default()
    }

    /// A stored step that is not one gives the first.
    pub fn from_index(index: i64) -> Self {
        usize::try_from(index)
            .ok()
            .and_then(|i| Self::ALL.get(i))
            .copied()
            .unwrap_or(Step::Welcome)
    }

    pub fn next(self) -> Self {
        Self::ALL
            .get(self.index() + 1)
            .copied()
            .unwrap_or(Step::TryItOut)
    }

    pub fn previous(self) -> Self {
        self.index()
            .checked_sub(1)
            .map_or(Step::Welcome, |i| Self::ALL[i])
    }

    fn name(self) -> &'static str {
        match self {
            Step::Welcome => "welcome",
            Step::Permissions => "permissions",
            Step::Hotkey => "hotkey",
            Step::Engine => "engine",
            Step::TryItOut => "try",
        }
    }

    /// Below the step's number in the progress line, as on macOS.
    fn progress_title(self) -> String {
        tr(match self {
            Step::Welcome => n_("Welcome"),
            Step::Permissions => n_("Permissions"),
            Step::Hotkey => n_("Hotkey"),
            Step::Engine => n_("Engine"),
            Step::TryItOut => n_("Finish"),
        })
    }

    fn title(self) -> String {
        tr(match self {
            Step::Welcome => n_("Welcome to TypeWhisper"),
            Step::Permissions => n_("Permissions"),
            Step::Hotkey => n_("Choose Your Hotkey"),
            Step::Engine => n_("Engine & Language"),
            Step::TryItOut => n_("Try It Out"),
        })
    }

    fn subtitle(self) -> String {
        tr(match self {
            Step::Welcome => n_("Set up voice typing in a few simple steps."),
            Step::Permissions => n_("TypeWhisper needs access to work on your desktop."),
            Step::Hotkey => n_("Start and stop dictation without leaving your app."),
            Step::Engine => n_("Local engines run offline; cloud providers can wait."),
            Step::TryItOut => n_("Press your hotkey and say something."),
        })
    }
}

/// What the user says they use TypeWhisper for, as macOS asks it when it
/// first starts: the macOS key `usageIntent` and its values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UsageIntent {
    PersonalOss,
    WorkSolo,
    Team,
}

impl UsageIntent {
    pub const ALL: [UsageIntent; 3] = [
        UsageIntent::PersonalOss,
        UsageIntent::WorkSolo,
        UsageIntent::Team,
    ];

    pub fn raw(self) -> &'static str {
        match self {
            UsageIntent::PersonalOss => "personalOSS",
            UsageIntent::WorkSolo => "workSolo",
            UsageIntent::Team => "team",
        }
    }

    /// A stored value; macOS's `enterprise` counts as a team, as the choice
    /// closest to it.
    pub fn parse(raw: &str) -> Option<Self> {
        match raw {
            "enterprise" => Some(UsageIntent::Team),
            _ => Self::ALL.into_iter().find(|intent| intent.raw() == raw),
        }
    }

    /// The choice Welcome shows for a stored one: without one, or with one
    /// this version does not know, GPLv3 / OSS, as a missing answer counts
    /// on macOS.
    pub fn shown(stored: Option<Self>) -> Self {
        stored.unwrap_or(UsageIntent::PersonalOss)
    }

    /// macOS's older `userType`, which it writes with it.
    pub fn user_type(self) -> &'static str {
        match self {
            UsageIntent::PersonalOss => "private",
            UsageIntent::WorkSolo | UsageIntent::Team => "business",
        }
    }

    fn title(self) -> String {
        match self {
            UsageIntent::PersonalOss => tr("GPLv3 / OSS"),
            UsageIntent::WorkSolo => tr("Commercial license"),
            UsageIntent::Team => tr("With a team"),
        }
    }

    fn description(self) -> String {
        match self {
            UsageIntent::PersonalOss => {
                tr("Install and run the GPL version as-is, including personal or internal use.")
            }
            UsageIntent::WorkSolo => tr(
                "Non-GPL terms, procurement, support, or proprietary distribution for one person.",
            ),
            UsageIntent::Team => {
                tr("Procurement, support, managed seats, and multi-device rollout.")
            }
        }
    }
}

/// The GNOME Shell extension's state, as the Permissions step shows it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Extension {
    /// Not GNOME, so the row is hidden.
    NotNeeded,
    On,
    /// Installed but off, and the app can turn it on.
    CanEnable,
    Off,
}

/// What the last step's card says.
pub struct Readiness {
    /// The app can dictate: the button completes the setup.
    pub ready: bool,
    /// `None` shows a spinner.
    pub icon: Option<&'static str>,
    pub tone: &'static str,
    pub title: String,
    pub text: String,
}

/// A step in the progress line.
struct Progress {
    item: gtk::Box,
    number: gtk::Label,
    title: gtk::Label,
}

pub struct SetupWizard {
    pub window: adw::Window,
    stack: gtk::Stack,
    progress: Vec<Progress>,
    title: gtk::Label,
    subtitle: gtk::Label,
    pub back: gtk::Button,
    pub skip: gtk::Button,
    pub primary: gtk::Button,
    step: Cell<Step>,
    /// Whether the app can dictate, for the primary button's label.
    ready: Cell<bool>,

    /// The choices of [`UsageIntent`] on Welcome, in its order.
    usage: Vec<(UsageIntent, gtk::CheckButton)>,

    microphone: adw::ActionRow,
    microphone_ready: gtk::Box,
    pub access: AccessRow,
    extension_row: adw::ActionRow,
    pub extension_button: gtk::Button,
    extension_on: gtk::Box,
    extension_off: gtk::Label,

    pub shortcut: ShortcutRow,
    notice_group: adw::PreferencesGroup,
    pub change: gtk::Button,
    hotkeys: Vec<(Action, gtk::Box)>,

    pub language: adw::ComboRow,
    language_names: gtk::StringList,
    /// The choices of the language picker and their names, in its order.
    language_choices: RefCell<Vec<(LanguageChoice, String)>>,
    /// Set while the app fills the language picker.
    filling: Cell<bool>,
    pub engine: EngineGroup,
    pub discover: adw::ButtonRow,

    key: gtk::Label,
    trial: gtk::TextView,
    card_icon: gtk::Image,
    card_spinner: adw::Spinner,
    card_title: gtk::Label,
    card_text: gtk::Label,
}

impl SetupWizard {
    pub fn new(application: &adw::Application) -> Self {
        let stack = gtk::Stack::builder()
            .transition_type(gtk::StackTransitionType::SlideLeftRight)
            .vhomogeneous(false)
            .build();

        // Welcome.
        let logo = gtk::Image::builder()
            .icon_name(APP_ID)
            .pixel_size(96)
            .margin_bottom(6)
            .build();
        logo.update_property(&[gtk::accessible::Property::Label("TypeWhisper")]);
        let features = adw::PreferencesGroup::new();
        features.add(&row(
            &tr("Speak naturally"),
            &tr("Press a hotkey and talk in any app."),
            "audio-input-microphone-symbolic",
        ));
        features.add(&row(
            &tr("Type instantly"),
            &tr("Your words appear as text right away."),
            "insert-text-symbolic",
        ));
        // As macOS asks when it first starts, with its texts.
        let usage_group = adw::PreferencesGroup::builder()
            .description(tr(
                "Choose the scenario closest to you. You can change it when you run the setup again.",
            ))
            .build();
        let mut usage = Vec::new();
        let mut first: Option<gtk::CheckButton> = None;
        for intent in UsageIntent::ALL {
            let check = gtk::CheckButton::builder()
                .valign(gtk::Align::Center)
                .active(intent == UsageIntent::PersonalOss)
                .build();
            if let Some(first) = &first {
                check.set_group(Some(first));
            } else {
                first = Some(check.clone());
            }
            let choice = adw::ActionRow::builder()
                .title(intent.title())
                .subtitle(intent.description())
                .activatable_widget(&check)
                .build();
            choice.add_prefix(&check);
            usage_group.add(&choice);
            usage.push((intent, check));
        }
        let welcome = column();
        welcome.append(&logo);
        welcome.append(&features);
        welcome.append(&usage_group);
        stack.add_named(&welcome, Some(Step::Welcome.name()));

        // Permissions.
        let microphone = row(&tr("Microphone"), "", "audio-input-microphone-symbolic");
        let microphone_ready = granted(&tr("Ready"));
        microphone.add_suffix(&microphone_ready);
        let access = AccessRow::new();
        let extension_row = row(
            &tr("GNOME Shell Extension"),
            &tr(
                "Shows the recording indicator and the status menu in the top bar, and lets Esc cancel a dictation.",
            ),
            "application-x-addon-symbolic",
        );
        let extension_button = crate::pages::button(&tr("Enable"));
        let extension_on = granted(&tr("Enabled"));
        let extension_off = gtk::Label::builder()
            .label(tr("Not enabled"))
            .css_classes(["dim-label"])
            .valign(gtk::Align::Center)
            .build();
        extension_row.add_suffix(&extension_button);
        extension_row.add_suffix(&extension_on);
        extension_row.add_suffix(&extension_off);
        let permissions_group = adw::PreferencesGroup::new();
        permissions_group.add(&microphone);
        permissions_group.add(&access.row);
        permissions_group.add(&extension_row);
        let note = gtk::Label::builder()
            .label(desktop_note())
            .wrap(true)
            .xalign(0.0)
            .css_classes(["dim-label", "caption"])
            .build();
        let permissions = column();
        permissions.append(&permissions_group);
        permissions.append(&note);
        stack.add_named(&permissions, Some(Step::Permissions.name()));

        // Hotkey.
        let shortcut = ShortcutRow::new();
        let notice_group = adw::PreferencesGroup::builder().visible(false).build();
        notice_group.add(&shortcut.row);
        let change = gtk::Button::builder()
            .label(tr("Change…"))
            .valign(gtk::Align::Center)
            .css_classes(["flat"])
            .visible(false)
            .build();
        let modes = adw::PreferencesGroup::builder()
            .description(tr("The keys are assigned in the desktop's settings."))
            .header_suffix(&change)
            .build();
        let mut hotkeys = Vec::new();
        for action in [Action::Hybrid, Action::PushToTalk, Action::Toggle] {
            let mode = adw::ActionRow::builder()
                .title(action.title())
                .subtitle(action.subtitle())
                .build();
            if action == Action::Hybrid {
                let badge = gtk::Label::builder()
                    .label(tr("Recommended"))
                    .css_classes(["tw-badge", "tw-badge-accent", "caption"])
                    .valign(gtk::Align::Center)
                    .build();
                mode.add_suffix(&badge);
            }
            let keys = gtk::Box::builder()
                .spacing(6)
                .valign(gtk::Align::Center)
                .build();
            mode.add_suffix(&keys);
            modes.add(&mode);
            hotkeys.push((action, keys));
        }
        let hotkey = column();
        hotkey.append(&notice_group);
        hotkey.append(&modes);
        stack.add_named(&hotkey, Some(Step::Hotkey.name()));

        // Engine and language.
        let language_names = gtk::StringList::new(&[]);
        let language = adw::ComboRow::builder()
            .title(tr("Spoken Language"))
            .subtitle(tr(
                "Also used for dictation. You can change it later on the Dictation page.",
            ))
            .model(&language_names)
            .build();
        language.add_prefix(&gtk::Image::from_icon_name(
            "preferences-desktop-locale-symbolic",
        ));
        crate::pages::show_whole_choices(&language);
        let language_group = adw::PreferencesGroup::new();
        language_group.add(&language);
        let engine = EngineGroup::new();
        let discover = adw::ButtonRow::builder()
            .title(tr("Discover Plugins"))
            .end_icon_name("go-next-symbolic")
            .build();
        let more = adw::PreferencesGroup::builder()
            .description(tr("Cloud providers can be added later in Settings."))
            .build();
        more.add(&discover);
        let engine_step = column();
        engine_step.append(&language_group);
        engine_step.append(&engine.group);
        engine_step.append(&more);
        stack.add_named(&engine_step, Some(Step::Engine.name()));

        // Try it out.
        let key = keycap();
        let key_line = gtk::Box::builder()
            .spacing(8)
            .halign(gtk::Align::Center)
            .build();
        key_line.append(&gtk::Image::from_icon_name("input-keyboard-symbolic"));
        key_line.append(&key);
        let trial = gtk::TextView::builder()
            .wrap_mode(gtk::WrapMode::WordChar)
            .top_margin(12)
            .bottom_margin(12)
            .left_margin(12)
            .right_margin(12)
            .height_request(112)
            .build();
        trial.update_property(&[
            gtk::accessible::Property::Label(&tr("Try dictation text field")),
            gtk::accessible::Property::Description(&tr(
                "Press your hotkey and dictate. Inserted text appears here.",
            )),
        ]);
        let trial_frame = gtk::Frame::builder()
            .child(&trial)
            .css_classes(["view"])
            .build();
        let card_icon = gtk::Image::builder().pixel_size(32).build();
        let card_spinner = adw::Spinner::builder()
            .width_request(32)
            .height_request(32)
            .visible(false)
            .build();
        let card_title = gtk::Label::builder()
            .css_classes(["heading"])
            .wrap(true)
            .xalign(0.0)
            .build();
        let card_text = gtk::Label::builder()
            .css_classes(["dim-label"])
            .wrap(true)
            .xalign(0.0)
            .build();
        let card_texts = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(3)
            .valign(gtk::Align::Center)
            .hexpand(true)
            .build();
        card_texts.append(&card_title);
        card_texts.append(&card_text);
        let card_content = gtk::Box::builder()
            .spacing(14)
            .margin_top(14)
            .margin_bottom(14)
            .margin_start(14)
            .margin_end(14)
            .build();
        card_content.append(&card_icon);
        card_content.append(&card_spinner);
        card_content.append(&card_texts);
        // Screen readers hear the card's news, such as a first dictation
        // that worked.
        let card = adw::Bin::builder()
            .css_classes(["card"])
            .accessible_role(gtk::AccessibleRole::Status)
            .child(&card_content)
            .build();
        let try_step = column();
        try_step.append(&key_line);
        try_step.append(&trial_frame);
        try_step.append(&card);
        stack.add_named(&try_step, Some(Step::TryItOut.name()));

        // The progress line, as on macOS: a number for each step, a check
        // mark for those done.
        let progress_line = gtk::Box::builder()
            .spacing(4)
            .halign(gtk::Align::Center)
            .margin_top(6)
            .margin_bottom(12)
            .margin_start(12)
            .margin_end(12)
            .build();
        progress_line.update_property(&[gtk::accessible::Property::Label(&tr("Setup progress"))]);
        let mut progress = Vec::new();
        for step in Step::ALL {
            if step != Step::Welcome {
                progress_line.append(
                    &gtk::Separator::builder()
                        .width_request(24)
                        .valign(gtk::Align::Start)
                        .margin_top(13)
                        .build(),
                );
            }
            let number = gtk::Label::builder()
                .label((step.index() + 1).to_string())
                .css_classes(["tw-step"])
                .halign(gtk::Align::Center)
                .build();
            let title = gtk::Label::builder()
                .label(step.progress_title())
                .css_classes(["caption"])
                .build();
            let item = gtk::Box::builder()
                .orientation(gtk::Orientation::Vertical)
                .spacing(6)
                .width_request(72)
                .accessible_role(gtk::AccessibleRole::ListItem)
                .build();
            item.append(&number);
            item.append(&title);
            progress_line.append(&item);
            progress.push(Progress {
                item,
                number,
                title,
            });
        }

        let title = gtk::Label::builder()
            .css_classes(["title-1"])
            .wrap(true)
            .justify(gtk::Justification::Center)
            .accessible_role(gtk::AccessibleRole::Heading)
            .build();
        let subtitle = gtk::Label::builder()
            .css_classes(["dim-label"])
            .wrap(true)
            .justify(gtk::Justification::Center)
            .build();
        let body = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(6)
            .margin_top(12)
            .margin_bottom(24)
            .margin_start(12)
            .margin_end(12)
            .build();
        body.append(&title);
        body.append(&subtitle);
        stack.set_margin_top(18);
        body.append(&stack);
        let clamp = adw::Clamp::builder().maximum_size(560).child(&body).build();
        let scrolled = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&clamp)
            .build();

        let back = gtk::Button::with_label(&tr("Back"));
        let skip = gtk::Button::with_label(&tr("Skip Setup"));
        let primary = gtk::Button::builder()
            .label(tr("Continue"))
            .css_classes(["suggested-action"])
            .build();
        let footer = gtk::Box::builder()
            .spacing(12)
            .margin_top(12)
            .margin_bottom(12)
            .margin_start(18)
            .margin_end(18)
            .build();
        footer.append(&back);
        footer.append(&gtk::Box::builder().hexpand(true).build());
        footer.append(&skip);
        footer.append(&primary);

        let header = adw::HeaderBar::builder()
            .title_widget(&adw::WindowTitle::new(&tr("TypeWhisper Setup"), ""))
            .build();
        let view = adw::ToolbarView::builder()
            .top_bar_style(adw::ToolbarStyle::Flat)
            .bottom_bar_style(adw::ToolbarStyle::Raised)
            .content(&scrolled)
            .build();
        view.add_top_bar(&header);
        view.add_top_bar(&progress_line);
        view.add_bottom_bar(&footer);
        let window = adw::Window::builder()
            .application(application)
            .title(tr("TypeWhisper Setup"))
            .default_width(640)
            .default_height(720)
            .width_request(360)
            .height_request(400)
            .hide_on_close(true)
            .content(&view)
            .default_widget(&primary)
            .build();

        let wizard = Self {
            window,
            stack,
            progress,
            title,
            subtitle,
            back,
            skip,
            primary,
            step: Cell::new(Step::Welcome),
            ready: Cell::new(false),
            usage,
            microphone,
            microphone_ready,
            access,
            extension_row,
            extension_button,
            extension_on,
            extension_off,
            shortcut,
            notice_group,
            change,
            hotkeys,
            language,
            language_names,
            language_choices: RefCell::default(),
            filling: Cell::new(false),
            engine,
            discover,
            key,
            trial,
            card_icon,
            card_spinner,
            card_title,
            card_text,
        };
        wizard.show_step(Step::Welcome);
        wizard
    }

    pub fn step(&self) -> Step {
        self.step.get()
    }

    /// The choice on Welcome.
    pub fn usage_intent(&self) -> UsageIntent {
        self.usage
            .iter()
            .find(|(_, check)| check.is_active())
            .map_or(UsageIntent::PersonalOss, |(intent, _)| *intent)
    }

    /// Shows the stored choice, see [`UsageIntent::shown`].
    pub fn show_usage_intent(&self, intent: Option<UsageIntent>) {
        let intent = UsageIntent::shown(intent);
        for (choice, check) in &self.usage {
            if *choice == intent {
                check.set_active(true);
            }
        }
    }

    /// Opens `step`: its page, its title, the progress line and the buttons.
    pub fn show_step(&self, step: Step) {
        self.step.set(step);
        self.stack.set_visible_child_name(step.name());
        self.title.set_label(&step.title());
        self.subtitle.set_label(&step.subtitle());
        let count = Step::ALL.len().to_string();
        for (index, progress) in self.progress.iter().enumerate() {
            let done = index < step.index();
            let current = index == step.index();
            progress.number.set_label(&if done {
                "✓".to_owned()
            } else {
                (index + 1).to_string()
            });
            if done || current {
                progress.number.add_css_class("tw-step-active");
            } else {
                progress.number.remove_css_class("tw-step-active");
            }
            if current {
                progress.title.add_css_class("heading");
                progress.title.remove_css_class("dim-label");
            } else {
                progress.title.remove_css_class("heading");
                progress.title.add_css_class("dim-label");
            }
            let position = (index + 1).to_string();
            progress.item.update_property(&[
                gtk::accessible::Property::Label(&tr_with(
                    "Step {index} of {count}, {title}",
                    &[
                        ("index", &position),
                        ("count", &count),
                        ("title", &Step::ALL[index].progress_title()),
                    ],
                )),
                gtk::accessible::Property::Description(&if done {
                    tr("Completed")
                } else if current {
                    tr("Current")
                } else {
                    tr("Upcoming")
                }),
            ]);
        }
        self.back.set_visible(step != Step::Welcome);
        self.show_primary();
    }

    fn show_primary(&self) {
        self.primary.set_label(&match self.step.get() {
            Step::TryItOut if self.ready.get() => tr("Complete Setup"),
            Step::TryItOut => tr("Finish Later"),
            _ => tr("Continue"),
        });
    }

    /// The microphone dictations record from; `None` when there is none.
    pub fn show_microphone(&self, name: Option<&str>) {
        match name {
            Some(name) => {
                self.microphone.set_subtitle(&tr_with(
                    "Required to capture your voice. Dictations record from {microphone}.",
                    &[("microphone", name)],
                ));
                self.microphone.remove_css_class("tw-disconnected");
            }
            None => {
                self.microphone.set_subtitle(&tr(
                    "Required to capture your voice. No microphone is connected.",
                ));
                self.microphone.add_css_class("tw-disconnected");
            }
        }
        self.microphone_ready.set_visible(name.is_some());
    }

    pub fn show_extension(&self, extension: Extension) {
        self.extension_row
            .set_visible(extension != Extension::NotNeeded);
        self.extension_on.set_visible(extension == Extension::On);
        self.extension_button
            .set_visible(extension == Extension::CanEnable);
        self.extension_off.set_visible(extension == Extension::Off);
    }

    /// Shows each dictation mode's keys, or why it has none.
    pub fn show_hotkeys(&self, row: impl Fn(Action) -> Row) {
        for (action, keys) in &self.hotkeys {
            while let Some(child) = keys.first_child() {
                keys.remove(&child);
            }
            let row = row(*action);
            for key in &row.keys {
                let cap = keycap();
                cap.set_label(key);
                cap.set_visible(true);
                keys.append(&cap);
            }
            if row.keys.is_empty() {
                keys.append(
                    &gtk::Label::builder()
                        .label(&row.missing)
                        .css_classes(["dim-label"])
                        .build(),
                );
            }
        }
    }

    pub fn show_notice(&self, visible: bool) {
        self.notice_group.set_visible(visible);
    }

    pub fn show_change(&self, visible: bool, sensitive: bool) {
        self.change.set_visible(visible);
        self.change.set_sensitive(sensitive);
    }

    /// The dictation key, such as Ctrl+Alt+D; empty while none is set.
    pub fn show_key(&self, key: &str) {
        self.key.set_label(key);
        self.key.set_visible(!key.is_empty());
        self.key
            .update_property(&[gtk::accessible::Property::Label(&tr_with(
                "Your hotkey: {key}",
                &[("key", key)],
            ))]);
    }

    /// Fills the language picker with automatic detection, the user's list
    /// while there is one, then the languages the model knows, those shown
    /// first at the top, as in the status menu, and the others by name.
    pub fn show_languages(&self, selection: &LanguageSelection, supported: &[String]) {
        let (choices, selected) = language_choices(selection, supported);
        // The user's list is one choice whatever languages it holds, so its
        // name tells a new list apart.
        let changed = *self.language_choices.borrow() != choices;
        self.filling.set(true);
        if changed {
            let names: Vec<&str> = choices.iter().map(|(_, name)| name.as_str()).collect();
            self.language_names
                .splice(0, self.language_names.n_items(), &names);
            *self.language_choices.borrow_mut() = choices;
        }
        self.language
            .set_selected(selected.map_or(gtk::INVALID_LIST_POSITION, |i| i as u32));
        self.filling.set(false);
    }

    /// The language the user picked, unless the app is filling the picker.
    pub fn chosen_language(&self) -> Option<LanguageChoice> {
        if self.filling.get() {
            return None;
        }
        self.language_choices
            .borrow()
            .get(self.language.selected() as usize)
            .map(|(choice, _)| choice.clone())
    }

    /// Shows the card on the last step, and what the button does.
    pub fn show_readiness(&self, readiness: &Readiness) {
        self.ready.set(readiness.ready);
        self.card_icon.set_visible(readiness.icon.is_some());
        self.card_spinner.set_visible(readiness.icon.is_none());
        if let Some(icon) = readiness.icon {
            self.card_icon.set_icon_name(Some(icon));
            self.card_icon.set_css_classes(&[readiness.tone]);
        }
        self.card_title.set_label(&readiness.title);
        self.card_text.set_label(&readiness.text);
        self.card_text.set_visible(!readiness.text.is_empty());
        self.show_primary();
    }

    /// Whether a dictation now goes into the test field: the window is in
    /// front on the last step.
    pub fn takes_trial(&self) -> bool {
        self.window.is_visible() && self.window.is_active() && self.step.get() == Step::TryItOut
    }

    /// Puts a dictation's text into the test field, at the cursor.
    pub fn insert_trial(&self, text: &str) {
        let buffer = self.trial.buffer();
        let mut cursor = buffer.iter_at_mark(&buffer.get_insert());
        let before = {
            let mut start = cursor;
            start
                .backward_char()
                .then(|| buffer.text(&start, &cursor, false))
        };
        let spaced = match before {
            Some(before) if !before.trim().is_empty() => format!(" {text}"),
            _ => text.to_owned(),
        };
        buffer.insert(&mut cursor, &spaced);
        self.trial.grab_focus();
    }

    /// Empties the test field, for a new run of the wizard.
    pub fn clear_trial(&self) {
        self.trial.buffer().set_text("");
    }

    /// Moves the focus into the test field.
    pub fn focus_trial(&self) {
        self.trial.grab_focus();
    }
}

/// The language picker's choices with their names, and which one is
/// `selection`.
fn language_choices(
    selection: &LanguageSelection,
    supported: &[String],
) -> (Vec<(LanguageChoice, String)>, Option<usize>) {
    let mut choices = vec![(LanguageChoice::Auto, tr("Auto-detect"))];
    if let LanguageSelection::Hints(codes) = selection {
        choices.push((LanguageChoice::Selection, languages::list(codes)));
    }
    let mut codes = supported.to_vec();
    if let LanguageSelection::Exact(code) = selection
        && !codes.contains(code)
    {
        codes.push(code.clone());
    }
    let sorted = languages::sorted_by_name(&codes);
    let (mut featured, rest): (Vec<String>, Vec<String>) = sorted
        .into_iter()
        .partition(|code| languages::featured_rank(code).is_some());
    featured.sort_by_key(|code| languages::featured_rank(code).unwrap_or(usize::MAX));
    for code in featured.into_iter().chain(rest) {
        let name = languages::name(&code);
        choices.push((LanguageChoice::Language(code), name));
    }
    let selected = choices
        .iter()
        .position(|(choice, _)| match (choice, selection) {
            (LanguageChoice::Auto, LanguageSelection::Auto) => true,
            (LanguageChoice::Selection, LanguageSelection::Hints(_)) => true,
            (LanguageChoice::Language(code), LanguageSelection::Exact(chosen)) => code == chosen,
            _ => false,
        });
    (choices, selected)
}

/// A step's content: rows and texts below each other.
fn column() -> gtk::Box {
    gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(18)
        .build()
}

/// Where the desktop asks for access, below the permissions.
fn desktop_note() -> String {
    let desktop = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    if desktop.split(':').any(|d| d.eq_ignore_ascii_case("KDE")) {
        tr(
            "KDE Plasma asks in its own dialogs: allow remote control to paste text, and the global shortcuts for the hotkeys. You can change both later in the System Settings.",
        )
    } else {
        tr(
            "The desktop asks in its own dialogs. You can change your choices later in its settings.",
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_go_forward_and_back_within_bounds() {
        assert_eq!(Step::Welcome.previous(), Step::Welcome);
        assert_eq!(Step::Welcome.next(), Step::Permissions);
        assert_eq!(Step::TryItOut.next(), Step::TryItOut);
        assert_eq!(Step::TryItOut.previous(), Step::Engine);
        assert_eq!(Step::from_index(3), Step::Engine);
        assert_eq!(Step::from_index(-1), Step::Welcome);
        assert_eq!(Step::from_index(9), Step::Welcome);
        for step in Step::ALL {
            assert_eq!(Step::from_index(step.index() as i64), step);
        }
    }

    #[test]
    fn a_new_list_of_languages_gets_its_own_name() {
        let codes = |codes: &[&str]| codes.iter().map(|c| (*c).to_owned()).collect::<Vec<_>>();
        let supported = codes(&["de", "en", "fr"]);
        let (before, selected) =
            language_choices(&LanguageSelection::Hints(codes(&["de", "en"])), &supported);
        let (after, _) =
            language_choices(&LanguageSelection::Hints(codes(&["de", "fr"])), &supported);
        assert_eq!(selected, Some(1));
        assert_eq!(before[1].0, LanguageChoice::Selection);
        // The same choices in the same order, under another name.
        assert!(
            before
                .iter()
                .map(|(c, _)| c)
                .eq(after.iter().map(|(c, _)| c))
        );
        assert_ne!(before[1].1, after[1].1);
        assert_ne!(before, after);
        let (exact, selected) =
            language_choices(&LanguageSelection::Exact("fr".to_owned()), &supported);
        assert_eq!(
            exact[selected.unwrap()].0,
            LanguageChoice::Language("fr".to_owned())
        );
    }
}
