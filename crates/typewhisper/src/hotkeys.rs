//! The hotkeys as the app keeps them: the actions and workflow shortcuts it
//! binds through the desktop's global shortcuts portal and the keys the
//! desktop gave them, pausing them, Esc while a dictation runs, and
//! cancelling.
//!
//! Nothing here touches GTK or the bus, so the tests can play the flows.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tw_platform::i18n::{n_, tr, tr_with};
use tw_platform::shortcuts::{self, Binding, NewBinding, ShortcutEvent, Trigger};

/// What a hotkey does. Each one is its own portal shortcut, all bound in one
/// session.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Action {
    Hybrid,
    PushToTalk,
    Toggle,
    /// Cancels the recording or the transcription that runs.
    Cancel,
    CopyLast,
    PasteLast,
    /// Opens the workflow palette, or closes it.
    WorkflowPalette,
}

impl Action {
    /// Every action, in the order the Hotkeys page lists them. All of them
    /// are bound together, so a new version that adds some shows the
    /// desktop's dialog once.
    pub const ALL: [Action; 7] = [
        Action::Hybrid,
        Action::PushToTalk,
        Action::Toggle,
        Action::Cancel,
        Action::CopyLast,
        Action::PasteLast,
        Action::WorkflowPalette,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Action::Hybrid => shortcuts::DICTATE,
            Action::PushToTalk => "push_to_talk",
            Action::Toggle => "toggle",
            Action::Cancel => "cancel",
            Action::CopyLast => "copy_last",
            Action::PasteLast => "paste_last",
            Action::WorkflowPalette => "workflow_palette",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|action| action.id() == id)
    }

    /// What the desktop's dialog and its settings call the shortcut.
    /// Hybrid keeps the text of the first version.
    fn description(self) -> &'static str {
        match self {
            Action::Hybrid => n_("Start and stop dictation"),
            Action::PushToTalk => n_("Dictate while held"),
            Action::Toggle => n_("Toggle dictation"),
            Action::Cancel => n_("Cancel dictation"),
            Action::CopyLast => n_("Copy last transcription"),
            Action::PasteLast => n_("Paste last transcription"),
            Action::WorkflowPalette => n_("Open the workflow palette"),
        }
    }

    /// The row's title on the Hotkeys page, as on macOS.
    pub fn title(self) -> String {
        tr(match self {
            Action::Hybrid => n_("Hybrid"),
            Action::PushToTalk => n_("Push-to-Talk"),
            Action::Toggle => n_("Toggle"),
            Action::Cancel => n_("Cancel"),
            Action::CopyLast => n_("Copy last transcription shortcut"),
            Action::PasteLast => n_("Paste last transcription shortcut"),
            Action::WorkflowPalette => n_("Palette shortcut"),
        })
    }

    pub fn subtitle(self) -> String {
        tr(match self {
            Action::Hybrid => n_("Short press to toggle, hold to push-to-talk."),
            Action::PushToTalk => n_("Hold to record, release to stop."),
            Action::Toggle => n_("Press to start, press again to stop."),
            Action::Cancel => n_("Cancels the recording or the transcription that runs."),
            Action::CopyLast => n_("Copy your latest transcription to the clipboard."),
            Action::PasteLast => n_("Insert your latest transcription into the focused app."),
            Action::WorkflowPalette => n_(
                "Select or copy text in any app, press the shortcut, and choose a workflow to process the text.",
            ),
        })
    }

    /// How a dictation shortcut's presses start and stop a recording.
    pub fn trigger(self) -> Option<Trigger> {
        match self {
            Action::Hybrid => Some(Trigger::Hybrid),
            Action::PushToTalk => Some(Trigger::PushToTalk),
            Action::Toggle => Some(Trigger::Toggle),
            _ => None,
        }
    }

    /// Only Hybrid suggests a key, so that the first dialog takes no keys
    /// other apps use. The user gives the others keys in the dialog or later.
    fn preferred_trigger(self) -> Option<&'static str> {
        (self == Action::Hybrid).then_some(shortcuts::DEFAULT_TRIGGER)
    }
}

/// A shortcut of the session: an action, or a workflow's own, which starts
/// a dictation through that workflow.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Id {
    Action(Action),
    /// By the workflow's ID.
    Workflow(String),
}

pub const WORKFLOW_PREFIX: &str = "workflow-";

impl Id {
    /// The shortcut of the workflow with this ID, if the ID can name one:
    /// the desktops keep the IDs in their settings files, so only ASCII
    /// letters, digits, `-` and `_` go, as in the UUIDs both apps give.
    pub fn workflow(id: &str) -> Option<Self> {
        let fits = !id.is_empty()
            && id.len() <= 64
            && id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
        fits.then(|| Id::Workflow(id.to_owned()))
    }

    pub fn parse(id: &str) -> Option<Self> {
        Action::from_id(id)
            .map(Id::Action)
            .or_else(|| Self::workflow(id.strip_prefix(WORKFLOW_PREFIX)?))
    }

    /// The ID the portal knows the shortcut by.
    pub fn portal_id(&self) -> String {
        match self {
            Id::Action(action) => action.id().to_owned(),
            Id::Workflow(workflow) => format!("{WORKFLOW_PREFIX}{workflow}"),
        }
    }
}

impl From<Action> for Id {
    fn from(action: Action) -> Self {
        Id::Action(action)
    }
}

/// A workflow with a shortcut of its own: its ID and name, and whether the
/// shortcut runs it on the selected text rather than starting a dictation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkflowShortcut {
    pub id: String,
    pub name: String,
    pub selected_text: bool,
}

/// The ID of the one shortcut of the second session, which takes Esc while
/// a dictation runs on desktops other than GNOME and KDE Plasma.
pub const ESCAPE: &str = "escape";

/// The Esc session's shortcut.
pub fn escape_binding() -> NewBinding {
    NewBinding {
        id: ESCAPE.to_owned(),
        description: tr("Cancel dictation with Esc while it runs"),
        trigger: Some("Escape"),
    }
}

/// What the app remembers of the hotkeys between starts, in its state
/// folder. The keys themselves stay with the desktop.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Stored {
    /// The shortcuts of the last session that bound, in order.
    pub bound: Vec<Id>,
    /// The shortcuts the desktop's dialog has offered, added or not.
    pub offered: Vec<Id>,
    /// What the desktop showed last for each shortcut's keys, by portal
    /// ID, so the keys show while the hotkeys are paused.
    pub keys: BTreeMap<String, String>,
}

impl Stored {
    pub fn from_json(text: &str) -> Self {
        let Ok(value) = serde_json::from_str::<Value>(text) else {
            return Self::default();
        };
        let actions = |key: &str| -> Vec<Id> {
            value[key]
                .as_array()
                .map(|ids| {
                    ids.iter()
                        .filter_map(Value::as_str)
                        .filter_map(Id::parse)
                        .collect()
                })
                .unwrap_or_default()
        };
        let keys = value["keys"]
            .as_object()
            .map(|keys| {
                keys.iter()
                    .filter_map(|(id, key)| Some((id.clone(), key.as_str()?.to_owned())))
                    .collect()
            })
            .unwrap_or_default();
        Self {
            bound: actions("bound"),
            offered: actions("offered"),
            keys,
        }
    }

    /// The first version kept only a flag that its one shortcut was bound.
    pub fn from_first_version() -> Self {
        Self {
            bound: vec![Action::Hybrid.into()],
            offered: vec![Action::Hybrid.into()],
            keys: BTreeMap::new(),
        }
    }

    pub fn to_json(&self) -> String {
        let ids = |list: &[Id]| list.iter().map(Id::portal_id).collect::<Vec<_>>();
        json!({
            "bound": ids(&self.bound),
            "offered": ids(&self.offered),
            "keys": self.keys,
        })
        .to_string()
    }
}

/// Paste Last Transcription goes in once its keys are up. Pasting while the
/// shortcut's modifiers are still held would reach the app as, for example,
/// Ctrl+Alt+V, and the portal cannot lift keys that are physically down.
#[derive(Debug, Default)]
pub struct PasteOnRelease {
    armed: bool,
}

impl PasteOnRelease {
    /// True when the paste should go in now, after the release.
    pub fn on_event(&mut self, event: ShortcutEvent) -> bool {
        match event {
            ShortcutEvent::Pressed => {
                self.armed = true;
                false
            }
            ShortcutEvent::Released => std::mem::take(&mut self.armed),
        }
    }
}

/// How long the paste waits after the release, for modifiers that come up a
/// moment after the key, as on macOS.
pub const PASTE_AFTER_RELEASE: Duration = Duration::from_millis(150);

/// What the hotkey rows on Home and on the Hotkeys page say needs doing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Notice {
    /// All set, or a bind is under way that needs no answer from the user.
    None,
    /// The desktop shows its dialog for the hotkeys and waits for the user.
    Waiting,
    /// Nothing was ever bound.
    NotSetUp,
    /// The portal failed, with its error.
    Failed(String),
    /// The session lacks actions the user closed the desktop's dialog on.
    Missing,
    /// Bound, but no dictation hotkey has a key.
    NoKey,
    /// Bound in an X11 session, but another app or the window manager holds
    /// the dictation keys, which are named.
    Taken(String),
    /// Paused from the status menu, with the reason resuming failed, if it
    /// did.
    Paused(Option<String>),
}

impl Notice {
    /// Title, text and, if the row has one, the label of its button.
    pub fn texts(&self) -> (String, String, Option<String>) {
        match self {
            Notice::None => (String::new(), String::new(), None),
            Notice::NotSetUp => (
                tr("No hotkey"),
                tr("A hotkey still needs to be set before dictation can start."),
                Some(tr("Set Up")),
            ),
            Notice::Failed(error) => (
                tr("No hotkey"),
                tr_with("Not set: {error}", &[("error", error)]),
                Some(tr("Set Up")),
            ),
            Notice::Waiting => (
                tr("Hotkeys not set up yet"),
                tr("Confirm them in the desktop's dialog."),
                None,
            ),
            Notice::Missing => (
                tr("Some hotkeys are not set up"),
                tr("The desktop's dialog was closed before they were added."),
                Some(tr("Set Up")),
            ),
            Notice::NoKey => (
                tr("No hotkey"),
                tr("No key assigned. Assign one in the desktop's keyboard settings."),
                None,
            ),
            Notice::Taken(keys) => (
                tr("No hotkey"),
                // {keys} is a key combination such as Ctrl+Alt+D.
                tr_with(
                    "Another app or a desktop shortcut uses {keys}. Free it in the desktop's keyboard settings, then try again.",
                    &[("keys", keys)],
                ),
                Some(tr("Try Again")),
            ),
            Notice::Paused(error) => (
                tr("Dictation hotkeys paused"),
                match error {
                    Some(error) => tr_with("Resuming failed: {error}", &[("error", error)]),
                    None => tr("The keys reach other apps until the hotkeys are resumed."),
                },
                Some(tr("Resume")),
            ),
        }
    }

    /// A step Home lists while it is open. Pausing is not a step: the
    /// status card shows it.
    pub fn is_step(&self) -> bool {
        !matches!(self, Notice::None | Notice::Paused(_))
    }
}

/// The hotkeys' state: what the desktop bound, and whether the session is
/// open, opening, paused or failed.
#[derive(Debug, Default)]
pub struct Hotkeys {
    stored: Stored,
    /// The session is open with the stored list.
    open: bool,
    /// A bind is under way; the desktop may show its dialog.
    binding: bool,
    /// The bind under way waits for the user in the desktop's dialog.
    waiting: bool,
    /// Counts the binds, so that a late check concerns only its own.
    binds: u64,
    paused: bool,
    error: Option<String>,
    /// The user closed the desktop's dialog, and no other list could bind
    /// instead, so the session stays closed until "Set Up".
    declined: bool,
    /// The desktop can show its settings for the session's shortcuts.
    configurable: bool,
    /// The keys that another app held when the session bound, in an X11
    /// session.
    taken: Vec<String>,
    /// The workflows with a shortcut of their own, in the user's order.
    workflows: Vec<WorkflowShortcut>,
    /// The names the workflows' shortcuts were last bound with, and
    /// whether they ran the workflow on the selected text.
    bound_names: BTreeMap<String, (String, bool)>,
    /// The shortcuts and descriptions of the last bind that began, so that
    /// a change of the workflows binds once, also when the user closes the
    /// desktop's dialog.
    attempt: Vec<(String, String)>,
}

impl Hotkeys {
    pub fn new(stored: Stored, paused: bool) -> Self {
        Self {
            stored,
            paused,
            ..Self::default()
        }
    }

    pub fn stored(&self) -> &Stored {
        &self.stored
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn is_binding(&self) -> bool {
        self.binding
    }

    pub fn is_paused(&self) -> bool {
        self.paused
    }

    /// The desktop has shown that it has settings for the session's
    /// shortcuts; this stays known during a pause.
    pub fn configurable(&self) -> bool {
        self.configurable
    }

    pub fn can_configure(&self) -> bool {
        self.open && self.configurable && !self.binding
    }

    /// Pausing needs a session to close; resuming always has a list to bind.
    /// Pausing waits while a recording runs: closing the session would lose
    /// the release of a held push-to-talk key, and the recording would go on.
    pub fn can_pause(&self, recording: bool) -> bool {
        if self.binding {
            return false;
        }
        self.paused || (self.open && !recording)
    }

    /// Every shortcut this version has: the actions, then the workflows'.
    fn wanted(&self) -> impl Iterator<Item = Id> + '_ {
        Action::ALL.into_iter().map(Id::Action).chain(
            self.workflows
                .iter()
                .map(|workflow| Id::Workflow(workflow.id.clone())),
        )
    }

    /// The shortcuts to bind without asking about those the desktop's
    /// dialog offered before and the user did not add: those that bound
    /// last time and those never offered, such as the actions a new version
    /// brings or a workflow's new shortcut. Those never offered show the
    /// dialog.
    pub fn target_list(&self) -> Vec<Id> {
        self.wanted()
            .filter(|id| self.stored.bound.contains(id) || !self.stored.offered.contains(id))
            .collect()
    }

    /// What to bind at startup, if anything: the last list that bound with
    /// what was added since, so a closed dialog does not come back at every
    /// start.
    pub fn startup_list(&self) -> Option<Vec<Id>> {
        if self.paused || self.stored.bound.is_empty() {
            return None;
        }
        Some(self.target_list())
    }

    /// The list that "Set Up" binds: every shortcut.
    pub fn setup_list(&self) -> Vec<Id> {
        self.wanted().collect()
    }

    /// The list that resuming binds: the one that was paused, with the
    /// workflows' changes since. A pause whose list is lost sets up again,
    /// as binding no shortcut would make the desktop forget every key.
    pub fn resume_list(&self) -> Vec<Id> {
        if self.stored.bound.is_empty() {
            self.setup_list()
        } else {
            self.target_list()
        }
    }

    /// The workflows with a shortcut of their own changed, or were read.
    /// Shortcuts of workflows that are gone, or whose shortcut is off, are
    /// no longer offered, so turning one on again asks the desktop again.
    pub fn set_workflows(&mut self, workflows: Vec<WorkflowShortcut>) {
        self.workflows = workflows;
        let workflows = &self.workflows;
        self.stored.offered.retain(|id| match id {
            Id::Action(_) => true,
            Id::Workflow(id) => workflows.iter().any(|w| &w.id == id),
        });
    }

    pub fn workflows(&self) -> &[WorkflowShortcut] {
        &self.workflows
    }

    /// The open session lacks a workflow's shortcut or has one of a
    /// workflow that is gone, or a workflow has a new name for the
    /// desktop's settings: binding [`Hotkeys::target_list`] again fixes it.
    /// What a bind asked once is not asked again by itself.
    pub fn needs_rebind(&self) -> bool {
        self.open
            && !self.binding
            && !self.paused
            && self.describe(&self.target_list()) != self.attempt
    }

    /// The shortcuts to bind for `list`.
    pub fn new_bindings(&self, list: &[Id]) -> Vec<NewBinding> {
        list.iter()
            .map(|id| NewBinding {
                id: id.portal_id(),
                description: self.description(id),
                trigger: match id {
                    Id::Action(action) => action.preferred_trigger(),
                    Id::Workflow(_) => None,
                },
            })
            .collect()
    }

    /// What the desktop's dialog and settings call the shortcut.
    fn description(&self, id: &Id) -> String {
        match id {
            Id::Action(action) => tr(action.description()),
            Id::Workflow(workflow) => {
                let (name, selected_text) = self
                    .workflow_name(workflow)
                    .or_else(|| {
                        self.bound_names
                            .get(workflow)
                            .map(|(name, selected)| (name.as_str(), *selected))
                    })
                    .unwrap_or_default();
                if selected_text {
                    // {name} is the name the user gave the workflow.
                    tr_with("Run workflow “{name}” on selected text", &[("name", name)])
                } else {
                    // {name} is the name the user gave the workflow.
                    tr_with("Dictate with workflow “{name}”", &[("name", name)])
                }
            }
        }
    }

    fn workflow_name(&self, workflow: &str) -> Option<(&str, bool)> {
        self.workflows
            .iter()
            .find(|w| w.id == workflow)
            .map(|w| (w.name.as_str(), w.selected_text))
    }

    fn describe(&self, list: &[Id]) -> Vec<(String, String)> {
        list.iter()
            .map(|id| (id.portal_id(), self.description(id)))
            .collect()
    }

    /// A bind of `list` starts; the old session, if any, is closed first.
    /// The desktop asks the user about the shortcuts the last list that
    /// bound lacked. Returns the bind's number for
    /// [`Hotkeys::still_binding`].
    pub fn begin_bind(&mut self, list: &[Id]) -> u64 {
        self.binding = true;
        self.waiting = list.iter().any(|id| !self.stored.bound.contains(id));
        self.binds += 1;
        self.open = false;
        self.error = None;
        self.declined = false;
        self.taken.clear();
        self.attempt = self.describe(list);
        self.binds
    }

    /// The bind with this number still runs a while after it began, so the
    /// desktop waits for the user, even for actions the app bound before,
    /// as after the user removed them in the desktop's settings. True when
    /// that is news.
    pub fn still_binding(&mut self, bind: u64) -> bool {
        let news = self.binding && self.binds == bind && !self.waiting;
        self.waiting |= news;
        news
    }

    /// `list` bound in a new session, and the desktop answered with
    /// `bindings`. Ends a pause.
    pub fn bound(&mut self, list: &[Id], bindings: &[Binding], configurable: bool) {
        self.stored.bound = list.to_vec();
        self.offer(list);
        self.bound_names = list
            .iter()
            .filter_map(|id| match id {
                Id::Workflow(workflow) => Some(workflow),
                Id::Action(_) => None,
            })
            .filter_map(|workflow| {
                let (name, selected_text) = self.workflow_name(workflow).or_else(|| {
                    self.bound_names
                        .get(workflow)
                        .map(|(name, selected)| (name.as_str(), *selected))
                })?;
                Some((workflow.clone(), (name.to_owned(), selected_text)))
            })
            .collect();
        self.take_keys(bindings);
        self.open = true;
        self.binding = false;
        self.waiting = false;
        self.paused = false;
        self.configurable = configurable;
        self.taken.clear();
    }

    /// The X11 grabs found these keys held by another app, so their
    /// hotkeys have none. Call after [`Hotkeys::bound`].
    pub fn set_taken(&mut self, keys: Vec<String>) {
        self.taken = keys;
    }

    /// The user closed the desktop's dialog for `list`. On GNOME the session
    /// then has no shortcuts at all; returns the last list that bound, which
    /// binds again without a dialog, if there is one.
    pub fn declined(&mut self, list: &[Id]) -> Option<Vec<Id>> {
        self.offer(list);
        let fallback = self.stored.bound.clone();
        self.waiting = false;
        if fallback.is_empty() || fallback == list {
            self.binding = false;
            self.declined = true;
            return None;
        }
        // The fallback binds without a dialog.
        self.binds += 1;
        self.attempt = self.describe(&fallback);
        Some(fallback)
    }

    pub fn failed(&mut self, error: String) {
        self.binding = false;
        self.waiting = false;
        self.open = false;
        self.error = Some(error);
    }

    /// The desktop reports the keys again, after a change in its settings or
    /// when the app lists them.
    pub fn changed(&mut self, bindings: &[Binding]) {
        if self.open {
            self.take_keys(bindings);
        }
    }

    /// The session closed for a pause; the keys reach other apps again.
    pub fn pause(&mut self) {
        self.open = false;
        self.paused = true;
    }

    fn offer(&mut self, list: &[Id]) {
        for id in list {
            if !self.stored.offered.contains(id) {
                self.stored.offered.push(id.clone());
            }
        }
    }

    /// The desktop always names every shortcut of the session, but GNOME
    /// leaves out those without a key, so a missing one has none.
    fn take_keys(&mut self, bindings: &[Binding]) {
        self.stored.keys = self
            .stored
            .bound
            .iter()
            .map(|id| {
                let id = id.portal_id();
                let key = bindings
                    .iter()
                    .find(|b| b.id == id)
                    .map(|b| b.trigger_description.clone())
                    .unwrap_or_default();
                (id, key)
            })
            .collect();
    }

    /// The session has the shortcut, or had it before the pause.
    fn has_id(&self, id: &Id) -> bool {
        (self.open || self.paused) && self.stored.bound.contains(id)
    }

    /// The action's keys, readable, one by one.
    pub fn keys(&self, action: Action) -> Vec<String> {
        self.keys_of(&action.into())
    }

    /// The session has the workflow's own shortcut, or had it before the
    /// pause.
    pub fn has_workflow(&self, workflow: &str) -> bool {
        self.has_id(&Id::Workflow(workflow.to_owned()))
    }

    /// The keys of the workflow's own shortcut.
    pub fn workflow_keys(&self, workflow: &str) -> Vec<String> {
        self.keys_of(&Id::Workflow(workflow.to_owned()))
    }

    fn keys_of(&self, id: &Id) -> Vec<String> {
        if !self.has_id(id) {
            return Vec::new();
        }
        self.stored
            .keys
            .get(&id.portal_id())
            .map(|description| shortcuts::trigger_keys(description))
            .unwrap_or_default()
    }

    /// The key to name for dictating, as in "Press Ctrl+Alt+D": Hybrid's
    /// first key, else Toggle's, else Push-to-Talk's. Empty without one.
    pub fn dictation_key(&self) -> String {
        [Action::Hybrid, Action::Toggle, Action::PushToTalk]
            .into_iter()
            .find_map(|action| self.keys(action).into_iter().next())
            .unwrap_or_default()
    }

    pub fn notice(&self) -> Notice {
        if self.paused {
            // A failed resume says why until the next attempt.
            Notice::Paused(self.error.clone())
        } else if self.binding {
            if self.waiting {
                Notice::Waiting
            } else {
                Notice::None
            }
        } else if let Some(error) = &self.error {
            Notice::Failed(error.clone())
        } else if !self.open {
            if self.stored.bound.is_empty() || self.declined {
                Notice::NotSetUp
            } else {
                // Starting: the stored list binds in a moment.
                Notice::None
            }
        } else if self.wanted().any(|id| !self.stored.bound.contains(&id)) {
            Notice::Missing
        } else if self.dictation_key().is_empty() {
            if self.taken.is_empty() {
                Notice::NoKey
            } else {
                Notice::Taken(self.taken.join(", "))
            }
        } else {
            Notice::None
        }
    }

    /// No hotkey can start a dictation now, so Home does not invite the
    /// user to press one. Pausing is shown on its own.
    pub fn blocks_dictation(&self) -> bool {
        match self.notice() {
            Notice::NotSetUp | Notice::Failed(_) | Notice::NoKey | Notice::Taken(_) => true,
            // The old session closed before the bind that waits.
            Notice::Waiting => true,
            // The list that bound again may have no key either.
            Notice::Missing => self.dictation_key().is_empty(),
            Notice::None | Notice::Paused(_) => false,
        }
    }

    /// What a row on the Hotkeys page shows next to the action: its keys,
    /// or why it has none.
    pub fn row(&self, action: Action) -> Row {
        self.row_of(&action.into())
    }

    /// The same for the workflow's own shortcut.
    pub fn workflow_row(&self, workflow: &str) -> Row {
        self.row_of(&Id::Workflow(workflow.to_owned()))
    }

    fn row_of(&self, id: &Id) -> Row {
        let keys = self.keys_of(id);
        let missing = if !keys.is_empty() {
            String::new()
        } else if self.has_id(id) {
            tr("No key")
        } else {
            tr("Not set up")
        };
        Row { keys, missing }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub keys: Vec<String>,
    /// Shown instead of keys, such as "No key".
    pub missing: String,
}

/// What Esc does while a dictation runs, as on macOS, under its key there.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CancellationBehavior {
    /// A second Esc within [`CONFIRMATION_WINDOW`] cancels.
    #[default]
    DoubleEscape,
    SingleEscape,
    /// One Esc cancels without the "Cancelled" banner.
    Instant,
    /// Esc never cancels and reaches the app in front.
    Disabled,
}

impl CancellationBehavior {
    pub const ALL: [CancellationBehavior; 4] = [
        CancellationBehavior::DoubleEscape,
        CancellationBehavior::SingleEscape,
        CancellationBehavior::Instant,
        CancellationBehavior::Disabled,
    ];

    /// The saved value; an unknown one gives the default.
    pub fn from_value(value: Option<&str>) -> Self {
        Self::ALL
            .into_iter()
            .find(|b| Some(b.value()) == value)
            .unwrap_or_default()
    }

    pub fn value(self) -> &'static str {
        match self {
            CancellationBehavior::DoubleEscape => "doubleEscape",
            CancellationBehavior::SingleEscape => "singleEscape",
            CancellationBehavior::Instant => "instant",
            CancellationBehavior::Disabled => "disabled",
        }
    }

    pub fn title(self) -> String {
        tr(match self {
            CancellationBehavior::DoubleEscape => n_("Double"),
            CancellationBehavior::SingleEscape => n_("Single"),
            CancellationBehavior::Instant => n_("Instant"),
            CancellationBehavior::Disabled => n_("Disabled"),
        })
    }

    /// The "Cancelled" banner shows after a cancel. The Cancel hotkey
    /// follows this too.
    pub fn shows_banner(self) -> bool {
        self != CancellationBehavior::Instant
    }

    /// Esc is taken from other apps while a dictation runs.
    pub fn takes_escape(self) -> bool {
        self != CancellationBehavior::Disabled
    }
}

/// How long the first Esc waits for the second, as on macOS.
pub const CONFIRMATION_WINDOW: Duration = Duration::from_secs(3);
/// How long "Cancelled" shows, as on macOS.
pub const CANCELLED_FEEDBACK: Duration = Duration::from_millis(1500);

/// What can be cancelled now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CancelTarget {
    Recording,
    Transcription,
}

impl CancelTarget {
    /// The text the indicator shows after the first of two Esc presses.
    pub fn warning(self) -> String {
        match self {
            CancelTarget::Recording => tr("Press Esc again to cancel recording"),
            CancelTarget::Transcription => tr("Press Esc again to cancel transcription"),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EscapeOutcome {
    Cancel,
    /// Shows the warning for the target; the next Esc in time cancels.
    Warn(CancelTarget),
    Ignore,
}

/// Counts Esc presses for [`CancellationBehavior::DoubleEscape`].
#[derive(Debug, Default)]
pub struct EscapeConfirmation {
    armed: Option<(CancelTarget, Instant)>,
}

impl EscapeConfirmation {
    pub fn on_escape(
        &mut self,
        behavior: CancellationBehavior,
        target: Option<CancelTarget>,
        now: Instant,
    ) -> EscapeOutcome {
        let armed = self.armed.take();
        let Some(target) = target.filter(|_| behavior.takes_escape()) else {
            return EscapeOutcome::Ignore;
        };
        if behavior != CancellationBehavior::DoubleEscape {
            return EscapeOutcome::Cancel;
        }
        match armed {
            Some((armed, at))
                if armed == target && now.duration_since(at) < CONFIRMATION_WINDOW =>
            {
                EscapeOutcome::Cancel
            }
            _ => {
                self.armed = Some((target, now));
                EscapeOutcome::Warn(target)
            }
        }
    }

    /// The target of a warning that still shows. It lasts the confirmation
    /// window and only while its target runs.
    pub fn warning(&self, target: Option<CancelTarget>, now: Instant) -> Option<CancelTarget> {
        let (armed, at) = self.armed?;
        (Some(armed) == target && now.duration_since(at) < CONFIRMATION_WINDOW).then_some(armed)
    }

    pub fn clear(&mut self) {
        self.armed = None;
    }
}

/// Numbers the dictations, so that a transcription that comes back after
/// its dictation was cancelled is dropped. A cancelled dictation is over at
/// once, also for the engine setup; the plugin finishes the transcription
/// in the background, and the next one waits for it.
#[derive(Debug, Default)]
pub struct Runs {
    last: u64,
    running: Option<u64>,
}

impl Runs {
    /// A recording starts; returns its number.
    pub fn begin(&mut self) -> u64 {
        self.last += 1;
        self.running = Some(self.last);
        self.last
    }

    /// The dictation that runs and can still be cancelled.
    pub fn current(&self) -> Option<u64> {
        self.running
    }

    /// A recording or its transcription runs and can still be cancelled.
    pub fn is_running(&self) -> bool {
        self.running.is_some()
    }

    /// Dictation `run` has not been cancelled, and its text is not back.
    pub fn is_current(&self, run: u64) -> bool {
        self.running == Some(run)
    }

    /// Cancels the dictation that runs. True if one ran: it is over now,
    /// and the setup hears so.
    pub fn cancel(&mut self) -> bool {
        self.running.take().is_some()
    }

    /// The transcription of dictation `run` is back. True if it still counts:
    /// the text goes in and the setup hears that the dictation ended. From
    /// here on it can no longer be cancelled.
    pub fn finish(&mut self, run: u64) -> bool {
        self.running.take_if(|r| *r == run).is_some()
    }
}

/// How Esc reaches the app while a dictation runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EscapeRoute {
    /// The GNOME Shell extension takes it.
    Extension,
    /// KDE Plasma's KGlobalAccel, in a component of the app's own. See
    /// [`crate::kglobalaccel`].
    KGlobalAccel,
    /// A second portal session binds only Esc. GNOME stores exactly the list
    /// a session binds, so this would make it forget the other hotkeys, and
    /// KDE Plasma 6.0.5 to 6.7.3 deletes them.
    Portal,
    /// GNOME without the extension, or no portal.
    None,
}

/// What the desktop offers for taking Esc.
#[derive(Clone, Copy, Debug, Default)]
pub struct EscapeMeans {
    pub gnome: bool,
    /// The GNOME Shell extension runs and can take Esc.
    pub extension: bool,
    /// Someone owns `org.kde.kglobalaccel` on the session bus.
    pub kglobalaccel: bool,
    /// The app reaches the portals.
    pub portal: bool,
}

impl EscapeRoute {
    /// The first that works of the extension, KGlobalAccel and a portal
    /// session. GNOME takes Esc only through the extension.
    pub fn new(means: EscapeMeans) -> Self {
        if means.extension {
            EscapeRoute::Extension
        } else if means.gnome {
            EscapeRoute::None
        } else if means.kglobalaccel {
            EscapeRoute::KGlobalAccel
        } else if means.portal {
            EscapeRoute::Portal
        } else {
            EscapeRoute::None
        }
    }
}

/// What to tell KGlobalAccel next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GrabStep {
    /// Take Esc; the answer comes back with this number.
    Grab(u64),
    /// Give Esc back and remove the shortcut.
    Release,
    Nothing,
}

/// How KGlobalAccel answered a grab.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GrabAnswer {
    Taken,
    /// Another global shortcut has Esc.
    Refused,
    /// The call failed.
    Failed,
}

/// Esc through KGlobalAccel while a dictation runs. The calls go out in
/// order on one connection, so the daemon ends up as the last one says; this
/// remembers what was asked last and what went wrong.
#[derive(Debug, Default)]
pub struct EscapeGrab {
    held: bool,
    /// Counts the grabs, so that the answer to an earlier one is ignored.
    grabs: u64,
    /// The last grab did not take Esc. It is not tried again until Esc is no
    /// longer wanted, so one dictation does not ask over and over.
    failed: bool,
    /// Another shortcut had Esc at the last answer; Advanced says so.
    refused: bool,
}

impl EscapeGrab {
    /// The app wants Esc now, or no longer.
    pub fn want(&mut self, wanted: bool) -> GrabStep {
        if !wanted {
            self.failed = false;
            if !self.held {
                return GrabStep::Nothing;
            }
            self.held = false;
            return GrabStep::Release;
        }
        if self.held || self.failed {
            return GrabStep::Nothing;
        }
        self.held = true;
        self.grabs += 1;
        GrabStep::Grab(self.grabs)
    }

    /// KGlobalAccel answered grab `grab`. A grab that did not take Esc is
    /// released, which removes the shortcut it left without a key.
    pub fn answered(&mut self, grab: u64, answer: GrabAnswer) -> GrabStep {
        if !self.held || grab != self.grabs {
            return GrabStep::Nothing;
        }
        self.refused = answer == GrabAnswer::Refused;
        if answer == GrabAnswer::Taken {
            return GrabStep::Nothing;
        }
        self.held = false;
        self.failed = true;
        GrabStep::Release
    }

    /// Another shortcut had Esc when the app last asked.
    pub fn refused(&self) -> bool {
        self.refused
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn binding(id: &str, trigger: &str) -> Binding {
        Binding {
            id: id.to_owned(),
            trigger_description: trigger.to_owned(),
        }
    }

    fn all() -> Vec<Id> {
        Action::ALL.into_iter().map(Id::Action).collect()
    }

    fn all_bound() -> Vec<Binding> {
        vec![
            binding("dictate", "Press <Control><Alt>d"),
            binding("push_to_talk", ""),
            binding("toggle", "Press <Control><Alt>t or Pause"),
            binding("cancel", ""),
            binding("copy_last", ""),
            binding("paste_last", ""),
            binding("workflow_palette", ""),
        ]
    }

    #[test]
    fn ids_stay_and_only_hybrid_suggests_a_key() {
        assert_eq!(Action::Hybrid.id(), "dictate");
        for action in Action::ALL {
            assert_eq!(Action::from_id(action.id()), Some(action));
        }
        assert_eq!(Action::from_id("escape"), None);
        let new = Hotkeys::default().new_bindings(&all());
        assert_eq!(new.len(), 7);
        assert_eq!(new[0].trigger, Some("CTRL+ALT+d"));
        assert_eq!(new[0].description, "Start and stop dictation");
        assert!(new[1..].iter().all(|n| n.trigger.is_none()));
    }

    #[test]
    fn paste_last_waits_for_the_release() {
        use ShortcutEvent::{Pressed, Released};
        let mut paste = PasteOnRelease::default();
        // A tap, and a long hold: GNOME's repeats are filtered before.
        assert!(!paste.on_event(Pressed));
        assert!(paste.on_event(Released));
        assert!(!paste.on_event(Pressed));
        assert!(paste.on_event(Released));
        // A release without its press, such as after resuming, does nothing.
        assert!(!paste.on_event(Released));
    }

    #[test]
    fn a_new_user_sets_up_every_action() {
        let mut hotkeys = Hotkeys::new(Stored::default(), false);
        assert_eq!(hotkeys.startup_list(), None);
        assert_eq!(hotkeys.notice(), Notice::NotSetUp);
        assert!(hotkeys.blocks_dictation());
        assert!(!hotkeys.can_pause(false));

        // The desktop asks about every action.
        hotkeys.begin_bind(&hotkeys.setup_list());
        assert_eq!(hotkeys.notice(), Notice::Waiting);
        assert!(hotkeys.notice().is_step());
        assert!(hotkeys.blocks_dictation());
        let (title, text, button) = hotkeys.notice().texts();
        assert_eq!(title, "Hotkeys not set up yet");
        assert_eq!(text, "Confirm them in the desktop's dialog.");
        assert_eq!(button, None);
        hotkeys.bound(&hotkeys.setup_list(), &all_bound(), true);
        assert_eq!(hotkeys.notice(), Notice::None);
        assert_eq!(hotkeys.dictation_key(), "Ctrl+Alt+D");
        assert_eq!(hotkeys.keys(Action::Toggle), ["Ctrl+Alt+T", "Pause"]);
        assert_eq!(
            hotkeys.row(Action::Cancel),
            Row {
                keys: vec![],
                missing: "No key".into()
            }
        );
        assert!(hotkeys.can_configure());
        assert!(hotkeys.can_pause(false));
        // Not while a recording runs; a held key's release would be lost.
        assert!(!hotkeys.can_pause(true));
        // The next start binds the same list, without a dialog.
        assert_eq!(hotkeys.startup_list(), Some(all()));
    }

    #[test]
    fn closing_the_first_dialog_leaves_the_hotkeys_not_set_up() {
        let mut hotkeys = Hotkeys::new(Stored::default(), false);
        hotkeys.begin_bind(&all());
        assert_eq!(hotkeys.declined(&all()), None);
        assert_eq!(hotkeys.notice(), Notice::NotSetUp);
        assert!(!hotkeys.is_binding());
        // No dialog at the next start; "Set Up" shows it again.
        assert_eq!(hotkeys.startup_list(), None);
    }

    #[test]
    fn the_first_version_binds_every_action_once() {
        let mut hotkeys = Hotkeys::new(Stored::from_first_version(), false);
        // The new actions bind with the old one: GNOME shows its dialog
        // for all of them, KDE for the new ones.
        assert_eq!(hotkeys.startup_list(), Some(all()));

        // KDE: closing the dialog binds the new ones without keys.
        let mut kde = Hotkeys::new(Stored::from_first_version(), false);
        kde.begin_bind(&all());
        let mut bindings = all_bound();
        bindings[2].trigger_description.clear();
        kde.bound(&all(), &bindings, true);
        assert_eq!(kde.notice(), Notice::None);
        assert_eq!(kde.row(Action::Toggle).missing, "No key");

        // GNOME: closing it leaves the session without shortcuts, so the
        // old list binds again at once, without a dialog.
        let bind = hotkeys.begin_bind(&all());
        assert_eq!(hotkeys.notice(), Notice::Waiting);
        let fallback = hotkeys.declined(&all());
        assert_eq!(fallback, Some(vec![Action::Hybrid.into()]));
        assert!(hotkeys.is_binding());
        assert_eq!(hotkeys.notice(), Notice::None);
        // A late check of the first bind does not concern the fallback.
        assert!(!hotkeys.still_binding(bind));
        assert_eq!(hotkeys.notice(), Notice::None);
        hotkeys.bound(
            &[Action::Hybrid.into()],
            &[binding("dictate", "Press <Control><Alt>d")],
            true,
        );
        assert_eq!(hotkeys.notice(), Notice::Missing);
        assert!(!hotkeys.blocks_dictation());
        assert!(hotkeys.notice().is_step());
        assert_eq!(hotkeys.dictation_key(), "Ctrl+Alt+D");
        assert_eq!(hotkeys.row(Action::Toggle).missing, "Not set up");
        // The dialog does not come back at every start; "Set Up" brings it.
        assert_eq!(hotkeys.startup_list(), Some(vec![Action::Hybrid.into()]));
        assert_eq!(hotkeys.setup_list(), all());
    }

    #[test]
    fn pausing_keeps_the_keys_and_resumes_the_same_list() {
        let mut hotkeys = Hotkeys::new(Stored::default(), false);
        hotkeys.begin_bind(&all());
        hotkeys.bound(&all(), &all_bound(), true);
        hotkeys.pause();
        assert!(hotkeys.is_paused());
        assert_eq!(hotkeys.notice(), Notice::Paused(None));
        assert!(!hotkeys.notice().is_step());
        assert!(!hotkeys.can_configure());
        assert!(hotkeys.can_pause(false), "resuming is possible");
        assert!(hotkeys.can_pause(true), "also while recording");
        assert_eq!(hotkeys.dictation_key(), "Ctrl+Alt+D");
        assert_eq!(hotkeys.resume_list(), all());

        // Paused across a restart: nothing binds until the user resumes.
        let restarted = Hotkeys::new(hotkeys.stored().clone(), true);
        assert_eq!(restarted.startup_list(), None);
        assert_eq!(restarted.notice(), Notice::Paused(None));
        assert_eq!(restarted.dictation_key(), "Ctrl+Alt+D");

        hotkeys.begin_bind(&hotkeys.resume_list());
        hotkeys.bound(&hotkeys.resume_list(), &all_bound(), true);
        assert!(!hotkeys.is_paused());
        assert_eq!(hotkeys.notice(), Notice::None);
    }

    #[test]
    fn a_pause_without_its_list_sets_up_again() {
        // The pause is kept in the settings, the list in the state folder,
        // so one can be there without the other.
        let mut hotkeys = Hotkeys::new(Stored::default(), true);
        assert_eq!(hotkeys.startup_list(), None);
        assert_eq!(hotkeys.notice(), Notice::Paused(None));
        assert!(hotkeys.can_pause(false), "resuming is possible");
        assert_eq!(hotkeys.resume_list(), hotkeys.setup_list());

        // The desktop asks about every action, as at the first start.
        hotkeys.begin_bind(&hotkeys.resume_list());
        assert!(!hotkeys.can_pause(false));
        hotkeys.bound(&hotkeys.resume_list(), &all_bound(), true);
        assert!(!hotkeys.is_paused());
        assert_eq!(hotkeys.notice(), Notice::None);
        assert_eq!(hotkeys.resume_list(), all());
    }

    #[test]
    fn gnome_names_only_shortcuts_with_a_key() {
        // GNOME's answer after "Add" with five shortcuts still disabled.
        let mut hotkeys = Hotkeys::new(Stored::from_first_version(), false);
        hotkeys.begin_bind(&all());
        hotkeys.bound(&all(), &[binding("dictate", "Press <Control><Alt>y")], true);
        assert_eq!(hotkeys.notice(), Notice::None);
        assert_eq!(hotkeys.dictation_key(), "Ctrl+Alt+Y");
        assert_eq!(hotkeys.row(Action::Toggle).missing, "No key");
        assert_eq!(hotkeys.startup_list(), Some(all()));
    }

    #[test]
    fn a_bind_that_takes_a_while_waits_for_the_dialog() {
        // The app bound every action before, but the desktop no longer has
        // them, so it asks again at the start.
        let mut hotkeys = Hotkeys::new(Stored::default(), false);
        hotkeys.begin_bind(&all());
        hotkeys.bound(&all(), &all_bound(), true);
        let list = hotkeys.startup_list().unwrap_or_default();
        let bind = hotkeys.begin_bind(&list);
        assert_eq!(hotkeys.notice(), Notice::None, "most binds need no dialog");
        assert!(hotkeys.still_binding(bind));
        assert_eq!(hotkeys.notice(), Notice::Waiting);
        assert!(!hotkeys.still_binding(bind), "no news the second time");
        hotkeys.bound(&list, &all_bound(), true);
        assert_eq!(hotkeys.notice(), Notice::None);
        // A check that comes after the bind, or for an older one, changes nothing.
        assert!(!hotkeys.still_binding(bind));
        let older = hotkeys.begin_bind(&list);
        let newer = hotkeys.begin_bind(&list);
        assert!(!hotkeys.still_binding(older));
        assert!(hotkeys.still_binding(newer));
        hotkeys.failed("no portal".into());
        assert_eq!(hotkeys.notice(), Notice::Failed("no portal".into()));
    }

    #[test]
    fn a_declined_startup_bind_offers_set_up_again() {
        // The stored list itself brought the dialog back, and the user
        // closed it: there is nothing else to bind.
        let mut hotkeys = Hotkeys::new(Stored::from_first_version(), false);
        hotkeys.begin_bind(&all());
        hotkeys.bound(&all(), &all_bound(), true);
        hotkeys.begin_bind(&all());
        assert_eq!(hotkeys.declined(&all()), None);
        assert_eq!(hotkeys.notice(), Notice::NotSetUp);
        assert!(hotkeys.blocks_dictation());
        let (_, _, button) = hotkeys.notice().texts();
        assert_eq!(button.as_deref(), Some("Set Up"));
        // "Set Up" starts over.
        hotkeys.begin_bind(&hotkeys.setup_list());
        assert_eq!(hotkeys.notice(), Notice::None);
        hotkeys.bound(&all(), &all_bound(), true);
        assert_eq!(hotkeys.notice(), Notice::None);
    }

    #[test]
    fn a_failed_resume_says_why() {
        let mut hotkeys = Hotkeys::new(Stored::default(), false);
        hotkeys.begin_bind(&all());
        hotkeys.bound(&all(), &all_bound(), true);
        hotkeys.pause();
        hotkeys.begin_bind(&hotkeys.resume_list());
        hotkeys.failed("no portal".into());
        assert!(hotkeys.is_paused());
        assert_eq!(hotkeys.notice(), Notice::Paused(Some("no portal".into())));
        let (title, text, button) = hotkeys.notice().texts();
        assert_eq!(title, "Dictation hotkeys paused");
        assert_eq!(text, "Resuming failed: no portal");
        assert_eq!(button.as_deref(), Some("Resume"));
        // The next attempt clears it.
        hotkeys.begin_bind(&hotkeys.resume_list());
        assert_eq!(hotkeys.notice(), Notice::Paused(None));
    }

    #[test]
    fn a_key_another_app_holds_is_named_until_a_bind_gets_it() {
        let mut hotkeys = Hotkeys::new(Stored::from_first_version(), false);
        let empty: Vec<Binding> = Action::ALL
            .iter()
            .map(|action| binding(action.id(), ""))
            .collect();
        hotkeys.begin_bind(&all());
        hotkeys.bound(&all(), &empty, false);
        hotkeys.set_taken(vec!["Ctrl+Alt+D".to_owned()]);
        assert_eq!(hotkeys.notice(), Notice::Taken("Ctrl+Alt+D".to_owned()));
        assert!(hotkeys.blocks_dictation());
        let (_, text, button) = hotkeys.notice().texts();
        assert!(text.contains("Ctrl+Alt+D"), "{text}");
        assert!(button.is_some(), "the notice can bind again");
        // Trying again once the key is free.
        hotkeys.begin_bind(&hotkeys.setup_list());
        assert_eq!(hotkeys.notice(), Notice::None);
        let mut keys = empty;
        keys[0] = binding(Action::ALL[0].id(), "Ctrl+Alt+D");
        hotkeys.bound(&all(), &keys, false);
        assert_eq!(hotkeys.notice(), Notice::None);
        assert!(!hotkeys.blocks_dictation());
    }

    #[test]
    fn a_fallback_without_a_dictation_key_blocks_dictation() {
        let mut hotkeys = Hotkeys::new(Stored::from_first_version(), false);
        hotkeys.begin_bind(&all());
        hotkeys.declined(&all());
        hotkeys.bound(&[Action::Hybrid.into()], &[binding("dictate", "")], true);
        assert_eq!(hotkeys.notice(), Notice::Missing);
        assert!(hotkeys.blocks_dictation());
        assert_eq!(hotkeys.dictation_key(), "");
    }

    #[test]
    fn follows_changes_from_the_desktop() {
        let mut hotkeys = Hotkeys::new(Stored::default(), false);
        hotkeys.begin_bind(&all());
        hotkeys.bound(&all(), &all_bound(), false);
        assert!(!hotkeys.can_configure(), "portal version 1");
        // Each change names the session's shortcuts again: KDE all of them,
        // GNOME those with a key.
        hotkeys.changed(&[
            binding("dictate", "Press <Control><Alt>d"),
            binding("push_to_talk", "Ctrl+Alt+P, Pause"),
        ]);
        assert_eq!(hotkeys.keys(Action::PushToTalk), ["Ctrl+Alt+P", "Pause"]);
        assert_eq!(hotkeys.dictation_key(), "Ctrl+Alt+D");
        assert!(
            hotkeys.keys(Action::Toggle).is_empty(),
            "its key was removed"
        );
        // The user removed every dictation key in the desktop's settings.
        hotkeys.changed(&[binding("copy_last", "Press <Control><Alt>c")]);
        assert_eq!(hotkeys.notice(), Notice::NoKey);
        assert!(hotkeys.blocks_dictation());
        assert_eq!(hotkeys.keys(Action::CopyLast), ["Ctrl+Alt+C"]);
        // Unknown IDs are ignored.
        hotkeys.changed(&[binding("escape", "Esc")]);
        assert!(!hotkeys.stored().keys.contains_key("escape"));
    }

    #[test]
    fn a_portal_error_shows_until_a_bind_works() {
        let mut hotkeys = Hotkeys::new(Stored::default(), false);
        hotkeys.begin_bind(&all());
        hotkeys.failed("no portal".into());
        assert_eq!(hotkeys.notice(), Notice::Failed("no portal".into()));
        let (_, text, button) = hotkeys.notice().texts();
        assert_eq!(text, "Not set: no portal");
        assert_eq!(button.as_deref(), Some("Set Up"));
        hotkeys.begin_bind(&all());
        hotkeys.bound(&all(), &all_bound(), true);
        assert_eq!(hotkeys.notice(), Notice::None);
    }

    #[test]
    fn stored_state_reads_back_and_skips_unknown_ids() {
        let mut stored = Stored::from_first_version();
        stored.offered.push(Action::PasteLast.into());
        stored
            .keys
            .insert("dictate".into(), "Press <Control><Alt>d".into());
        assert_eq!(Stored::from_json(&stored.to_json()), stored);
        let read = Stored::from_json(
            r#"{"bound": ["dictate", "palette", 3], "offered": ["toggle"], "keys": {"toggle": 1}}"#,
        );
        assert_eq!(read.bound, [Id::Action(Action::Hybrid)]);
        assert_eq!(read.offered, [Id::Action(Action::Toggle)]);
        assert!(read.keys.is_empty());
        assert_eq!(Stored::from_json("not json"), Stored::default());
    }

    #[test]
    fn workflow_shortcuts_read_back_and_need_a_plain_id() {
        let read = Stored::from_json(
            r#"{"bound": ["dictate", "workflow-6F1C3D3E-0E4B", "workflow-", "workflow-a b", "workflow-ü"], "offered": [], "keys": {}}"#,
        );
        assert_eq!(
            read.bound,
            [
                Id::Action(Action::Hybrid),
                Id::Workflow("6F1C3D3E-0E4B".into())
            ]
        );
        assert_eq!(Stored::from_json(&read.to_json()), read);
        assert_eq!(Id::workflow("a/b"), None);
        assert_eq!(Id::workflow(&"x".repeat(65)), None);
        assert_eq!(Id::Workflow("W1".into()).portal_id(), "workflow-W1");
    }

    fn shortcut(id: &str, name: &str) -> WorkflowShortcut {
        WorkflowShortcut {
            id: id.to_owned(),
            name: name.to_owned(),
            selected_text: false,
        }
    }

    #[test]
    fn the_version_with_the_palette_asks_for_it_once() {
        // The six actions before the palette, bound and offered.
        let before: Vec<Id> = all()
            .into_iter()
            .filter(|id| *id != Id::Action(Action::WorkflowPalette))
            .collect();
        let stored = Stored {
            bound: before.clone(),
            offered: before.clone(),
            keys: BTreeMap::new(),
        };
        let mut hotkeys = Hotkeys::new(stored, false);
        assert_eq!(hotkeys.startup_list(), Some(all()));
        hotkeys.begin_bind(&all());
        assert_eq!(hotkeys.notice(), Notice::Waiting, "the desktop asks");
        // Closed on GNOME: the old list binds again, and it is not asked
        // at the next start.
        assert_eq!(hotkeys.declined(&all()), Some(before.clone()));
        hotkeys.bound(&before, &all_bound(), true);
        assert_eq!(hotkeys.row(Action::WorkflowPalette).missing, "Not set up");
        let restarted = Hotkeys::new(hotkeys.stored().clone(), false);
        assert_eq!(restarted.startup_list(), Some(before));
    }

    #[test]
    fn the_palette_binds_without_a_key_and_a_selected_text_shortcut_says_so() {
        let new = Hotkeys::default().new_bindings(&[Action::WorkflowPalette.into()]);
        assert_eq!(new[0].id, "workflow_palette");
        assert_eq!(new[0].description, "Open the workflow palette");
        assert_eq!(new[0].trigger, None);

        let mut hotkeys = set_up();
        let mut selected = shortcut("W1", "Fix");
        selected.selected_text = true;
        hotkeys.set_workflows(vec![selected]);
        let list = with_workflows(&["W1"]);
        assert_eq!(
            hotkeys.new_bindings(&list)[7].description,
            "Run workflow “Fix” on selected text"
        );
        hotkeys.begin_bind(&list);
        hotkeys.bound(&list, &all_bound(), true);
        assert!(!hotkeys.needs_rebind());
        // Another behavior is a new description, which binds again.
        hotkeys.set_workflows(vec![shortcut("W1", "Fix")]);
        assert!(hotkeys.needs_rebind());
        // A fallback names the workflow that is gone as it was bound.
        hotkeys.set_workflows(Vec::new());
        assert_eq!(
            hotkeys.new_bindings(&[Id::Workflow("W1".into())])[0].description,
            "Run workflow “Fix” on selected text"
        );
    }

    fn with_workflows(ids: &[&str]) -> Vec<Id> {
        all()
            .into_iter()
            .chain(ids.iter().map(|id| Id::Workflow((*id).to_owned())))
            .collect()
    }

    /// Every action bound, as most users have them.
    fn set_up() -> Hotkeys {
        let mut hotkeys = Hotkeys::new(Stored::default(), false);
        hotkeys.begin_bind(&all());
        hotkeys.bound(&all(), &all_bound(), true);
        hotkeys
    }

    #[test]
    fn a_new_workflow_shortcut_binds_with_the_desktops_dialog() {
        let mut hotkeys = set_up();
        assert!(!hotkeys.needs_rebind());
        hotkeys.set_workflows(vec![shortcut("W1", "Mail")]);
        assert!(hotkeys.needs_rebind());
        let list = with_workflows(&["W1"]);
        assert_eq!(hotkeys.target_list(), list);
        let new = hotkeys.new_bindings(&list);
        assert_eq!(new[7].id, "workflow-W1");
        assert_eq!(new[7].description, "Dictate with workflow “Mail”");
        assert_eq!(new[7].trigger, None, "the user picks the key");

        hotkeys.begin_bind(&list);
        assert_eq!(hotkeys.notice(), Notice::Waiting);
        assert!(!hotkeys.needs_rebind(), "not while a bind runs");
        let mut bindings = all_bound();
        bindings.push(binding("workflow-W1", "Press <Control><Alt>m"));
        hotkeys.bound(&list, &bindings, true);
        assert!(!hotkeys.needs_rebind());
        assert_eq!(hotkeys.notice(), Notice::None);
        assert_eq!(hotkeys.workflow_keys("W1"), ["Ctrl+Alt+M"]);
        assert_eq!(hotkeys.workflow_row("W1").keys, ["Ctrl+Alt+M"]);

        // The next start binds it again, without a dialog.
        let mut restarted = Hotkeys::new(hotkeys.stored().clone(), false);
        restarted.set_workflows(vec![shortcut("W1", "Mail")]);
        assert_eq!(restarted.startup_list(), Some(list));
    }

    #[test]
    fn a_closed_dialog_for_a_workflow_does_not_come_back_by_itself() {
        // GNOME: the session lost its shortcuts, the old list binds again.
        let mut hotkeys = set_up();
        hotkeys.set_workflows(vec![shortcut("W1", "Mail")]);
        let list = hotkeys.target_list();
        hotkeys.begin_bind(&list);
        let fallback = hotkeys.declined(&list).unwrap();
        assert_eq!(fallback, all());
        hotkeys.bound(&fallback, &all_bound(), true);
        assert!(!hotkeys.needs_rebind());
        assert_eq!(hotkeys.notice(), Notice::Missing);
        assert_eq!(hotkeys.workflow_row("W1").missing, "Not set up");
        assert_eq!(hotkeys.setup_list(), list, "Set Up asks again");

        // Nor at the next start.
        let mut restarted = Hotkeys::new(hotkeys.stored().clone(), false);
        restarted.set_workflows(vec![shortcut("W1", "Mail")]);
        assert_eq!(restarted.startup_list(), Some(all()));

        // Turning the shortcut off and on again asks again.
        hotkeys.set_workflows(Vec::new());
        assert!(!hotkeys.needs_rebind());
        assert_eq!(hotkeys.notice(), Notice::None);
        hotkeys.set_workflows(vec![shortcut("W1", "Mail")]);
        assert!(hotkeys.needs_rebind());
        assert_eq!(hotkeys.target_list(), list);
    }

    #[test]
    fn renaming_or_removing_a_workflow_binds_again() {
        let mut hotkeys = set_up();
        hotkeys.set_workflows(vec![shortcut("W1", "Mail"), shortcut("W2", "Notes")]);
        let list = with_workflows(&["W1", "W2"]);
        hotkeys.begin_bind(&list);
        // KDE binds a shortcut without a key when its dialog is closed.
        hotkeys.bound(&list, &all_bound(), true);
        assert_eq!(hotkeys.workflow_row("W1").missing, "No key");
        assert!(!hotkeys.needs_rebind());

        hotkeys.set_workflows(vec![shortcut("W1", "Email"), shortcut("W2", "Notes")]);
        assert!(hotkeys.needs_rebind());
        assert_eq!(hotkeys.target_list(), list);
        assert_eq!(
            hotkeys.new_bindings(&list)[7].description,
            "Dictate with workflow “Email”"
        );
        hotkeys.begin_bind(&list);
        hotkeys.bound(&list, &all_bound(), true);
        assert!(!hotkeys.needs_rebind());

        hotkeys.set_workflows(vec![shortcut("W2", "Notes")]);
        assert!(hotkeys.needs_rebind());
        let without = with_workflows(&["W2"]);
        assert_eq!(hotkeys.target_list(), without);
        assert!(
            !hotkeys
                .stored()
                .offered
                .contains(&Id::Workflow("W1".into()))
        );
        // A fallback to the old list still names the workflow that is gone.
        assert_eq!(
            hotkeys.new_bindings(&[Id::Workflow("W1".into())])[0].description,
            "Dictate with workflow “Email”"
        );

        // Changes wait while the hotkeys are paused, and resuming binds them.
        hotkeys.pause();
        assert!(!hotkeys.needs_rebind());
        assert_eq!(hotkeys.resume_list(), without);
        assert_eq!(
            Hotkeys::new(hotkeys.stored().clone(), true).startup_list(),
            None
        );
    }

    #[test]
    fn double_escape_cancels_on_the_second_press_in_time() {
        use CancelTarget::{Recording, Transcription};
        use CancellationBehavior::DoubleEscape;
        let t = Instant::now();
        let mut esc = EscapeConfirmation::default();
        assert_eq!(
            esc.on_escape(DoubleEscape, Some(Recording), t),
            EscapeOutcome::Warn(Recording)
        );
        assert_eq!(
            esc.warning(Some(Recording), t + Duration::from_secs(1)),
            Some(Recording)
        );
        assert_eq!(
            esc.on_escape(DoubleEscape, Some(Recording), t + Duration::from_secs(2)),
            EscapeOutcome::Cancel
        );
        assert_eq!(
            esc.warning(Some(Recording), t + Duration::from_secs(2)),
            None
        );

        // Too late: the second press warns again.
        assert_eq!(
            esc.on_escape(DoubleEscape, Some(Recording), t),
            EscapeOutcome::Warn(Recording)
        );
        assert_eq!(esc.warning(Some(Recording), t + CONFIRMATION_WINDOW), None);
        assert_eq!(
            esc.on_escape(DoubleEscape, Some(Recording), t + CONFIRMATION_WINDOW),
            EscapeOutcome::Warn(Recording)
        );

        // The recording turned into a transcription in between: the warning
        // was for something else.
        let mut esc = EscapeConfirmation::default();
        esc.on_escape(DoubleEscape, Some(Recording), t);
        assert_eq!(esc.warning(Some(Transcription), t), None);
        assert_eq!(
            esc.on_escape(
                DoubleEscape,
                Some(Transcription),
                t + Duration::from_secs(1)
            ),
            EscapeOutcome::Warn(Transcription)
        );
        assert_eq!(
            esc.on_escape(
                DoubleEscape,
                Some(Transcription),
                t + Duration::from_secs(2)
            ),
            EscapeOutcome::Cancel
        );
    }

    #[test]
    fn single_instant_and_disabled_escape() {
        use CancelTarget::Transcription;
        use CancellationBehavior::{Disabled, DoubleEscape, Instant as Now, SingleEscape};
        let t = Instant::now();
        let mut esc = EscapeConfirmation::default();
        for behavior in [SingleEscape, Now] {
            assert_eq!(
                esc.on_escape(behavior, Some(Transcription), t),
                EscapeOutcome::Cancel
            );
        }
        assert!(SingleEscape.shows_banner());
        assert!(!Now.shows_banner());
        assert_eq!(
            esc.on_escape(Disabled, Some(Transcription), t),
            EscapeOutcome::Ignore
        );
        assert!(!Disabled.takes_escape());
        // Nothing runs: Esc does nothing, and forgets a warning.
        esc.on_escape(DoubleEscape, Some(Transcription), t);
        assert_eq!(esc.on_escape(DoubleEscape, None, t), EscapeOutcome::Ignore);
        assert_eq!(
            esc.on_escape(DoubleEscape, Some(Transcription), t),
            EscapeOutcome::Warn(Transcription)
        );
    }

    #[test]
    fn cancellation_behavior_uses_the_mac_values() {
        assert_eq!(
            CancellationBehavior::from_value(None),
            CancellationBehavior::DoubleEscape
        );
        assert_eq!(
            CancellationBehavior::from_value(Some("instant")),
            CancellationBehavior::Instant
        );
        assert_eq!(
            CancellationBehavior::from_value(Some("unknown")),
            CancellationBehavior::DoubleEscape
        );
        let values: Vec<&str> = CancellationBehavior::ALL
            .iter()
            .map(|b| b.value())
            .collect();
        assert_eq!(
            values,
            ["doubleEscape", "singleEscape", "instant", "disabled"]
        );
    }

    #[test]
    fn a_cancelled_transcription_that_comes_back_is_dropped() {
        let mut runs = Runs::default();
        let first = runs.begin();
        assert!(runs.is_running());
        assert!(runs.cancel());
        assert!(!runs.is_running());
        assert!(!runs.cancel(), "only once");
        let second = runs.begin();
        // The first one's text comes back while the second one records.
        assert!(!runs.finish(first));
        assert!(runs.is_running());
        assert!(runs.finish(second));
        // Inserting can no longer be cancelled.
        assert!(!runs.cancel());
    }

    #[test]
    fn escape_goes_through_the_extension_then_kglobalaccel_then_a_portal_session() {
        let route = |gnome, extension, kglobalaccel, portal| {
            EscapeRoute::new(EscapeMeans {
                gnome,
                extension,
                kglobalaccel,
                portal,
            })
        };
        // GNOME: only the extension, whatever else runs.
        assert_eq!(route(true, true, true, true), EscapeRoute::Extension);
        assert_eq!(route(true, false, true, true), EscapeRoute::None);
        assert_eq!(route(true, false, false, true), EscapeRoute::None);
        // KDE Plasma: KGlobalAccel, also without the portals.
        assert_eq!(route(false, false, true, true), EscapeRoute::KGlobalAccel);
        assert_eq!(route(false, false, true, false), EscapeRoute::KGlobalAccel);
        // Flatpak without the bus name, and other desktops: the portal.
        assert_eq!(route(false, false, false, true), EscapeRoute::Portal);
        assert_eq!(route(false, false, false, false), EscapeRoute::None);
        // The extension wins elsewhere too.
        assert_eq!(route(false, true, true, true), EscapeRoute::Extension);
    }

    #[test]
    fn esc_is_grabbed_once_per_dictation_and_released_at_its_end() {
        let mut grab = EscapeGrab::default();
        assert_eq!(grab.want(false), GrabStep::Nothing, "nothing to give back");
        assert_eq!(grab.want(true), GrabStep::Grab(1));
        // Recording, then processing: still the same grab.
        assert_eq!(grab.want(true), GrabStep::Nothing);
        assert_eq!(grab.answered(1, GrabAnswer::Taken), GrabStep::Nothing);
        assert_eq!(grab.want(true), GrabStep::Nothing);
        assert_eq!(grab.want(false), GrabStep::Release);
        assert_eq!(grab.want(false), GrabStep::Nothing, "only once");
        assert_eq!(grab.want(true), GrabStep::Grab(2), "the next dictation");
        assert!(!grab.refused());
    }

    #[test]
    fn a_grab_that_fails_is_removed_and_not_retried_until_the_next_dictation() {
        for answer in [GrabAnswer::Refused, GrabAnswer::Failed] {
            let mut grab = EscapeGrab::default();
            assert_eq!(grab.want(true), GrabStep::Grab(1));
            // The shortcut was registered without a key, or maybe not at all.
            assert_eq!(grab.answered(1, answer), GrabStep::Release);
            assert_eq!(grab.refused(), answer == GrabAnswer::Refused);
            assert_eq!(grab.want(true), GrabStep::Nothing, "no loop");
            assert_eq!(grab.want(false), GrabStep::Nothing, "already given back");
            assert_eq!(grab.want(true), GrabStep::Grab(2));
            // Advanced keeps the note until a grab takes Esc.
            assert_eq!(grab.refused(), answer == GrabAnswer::Refused);
            assert_eq!(grab.answered(2, GrabAnswer::Taken), GrabStep::Nothing);
            assert!(!grab.refused());
        }
    }

    #[test]
    fn a_late_answer_to_a_grab_given_back_meanwhile_is_ignored() {
        let mut grab = EscapeGrab::default();
        assert_eq!(grab.want(true), GrabStep::Grab(1));
        assert_eq!(grab.want(false), GrabStep::Release);
        assert_eq!(grab.answered(1, GrabAnswer::Refused), GrabStep::Nothing);
        assert!(!grab.refused());
        assert_eq!(grab.want(true), GrabStep::Grab(2));
        assert_eq!(grab.answered(1, GrabAnswer::Failed), GrabStep::Nothing);
        assert_eq!(grab.want(true), GrabStep::Nothing, "grab 2 still holds");
        assert_eq!(grab.answered(2, GrabAnswer::Taken), GrabStep::Nothing);
        assert_eq!(grab.want(false), GrabStep::Release);
    }
}
