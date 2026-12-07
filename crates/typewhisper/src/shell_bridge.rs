//! D-Bus side of the TypeWhisper GNOME Shell extension and of the KWin script.
//!
//! The extension draws the dictation indicator from `StateChanged` and `Level` and reports
//! the focused app with `FocusChanged`. It only talks to the owner of the app's
//! bus name, which GApplication claims at startup. On KDE Plasma, the script
//! from [`crate::kwin_script`] reports the active window with `WindowActivated`.
//! `FocusChangedWithId` and `WindowActivatedWithId` add an ID that tells apart
//! two windows of one app with the same title; reports without it leave the
//! window unknown. An extension calls `FocusChanged` when the app does not
//! know the newer method.
//!
//! The extension also shows the status menu from its panel button: it reads the
//! menu with `GetMenu` and from `MenuChanged`, and passes a chosen entry back with
//! `ActivateMenuItem`. While it shows the menu it owns [`EXTENSION_NAME`], so the
//! app knows not to show a tray icon as well. The name lies in the app's own
//! namespace, whose owners a Flatpak may see without further permissions.
//!
//! While a dictation runs, the app asks the extension with `CancelKey` to take
//! Esc from the other apps, and the extension reports each press with
//! `CancelKeyPressed`. An extension names what it can do with `Features` when it
//! sees the app; one without `cancel-key` leaves Esc alone. `Warning` shows a
//! text in the indicator, such as the one after the first of two Esc presses.
//! An extension with `indicator-layout` draws the indicator as the user set it
//! on Appearance, from `IndicatorLayout`, knows the state `ready` for an
//! indicator that always shows, and shows `Notice` in a card beside it.
//! An extension with `live-text` shows the text of a dictation while the user
//! still speaks, from `LiveText`, in a card between the two.
//! An extension with `submit-key` takes Return and the keypad's Enter
//! while the app asks with `SubmitKey`, during the recording of a dictation
//! whose workflow submits with Enter, and reports each press with
//! `SubmitKeyPressed`.
//! Each addition keeps protocol version 1: an older extension ignores the new
//! signals and never calls the new methods.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use gtk::gio;
use gtk::glib::{self, prelude::ToVariant};

pub const PATH: &str = "/com/typewhisper/TypeWhisper";
pub const INTERFACE: &str = "com.typewhisper.TypeWhisper.Shell";
pub const PROTOCOL_VERSION: u32 = 1;
/// Owned by the extension while it shows the status menu.
pub const EXTENSION_NAME: &str = "com.typewhisper.TypeWhisper.ShellExtension";
/// The extension's feature for taking Esc while a dictation runs.
const CANCEL_KEY: &str = "cancel-key";
/// The extension's feature for the indicator's layout, the state `ready` and
/// the notice card.
const INDICATOR_LAYOUT: &str = "indicator-layout";
/// The extension's feature for the text of a dictation while it records.
const LIVE_TEXT: &str = "live-text";
/// The extension's feature for the look of that text: its size, and a card
/// of its own at a position of its own, from `liveText` in the layout.
const LIVE_TEXT_LAYOUT: &str = "live-text-layout";
/// The extension's feature for taking Enter while a dictation records.
const SUBMIT_KEY: &str = "submit-key";

const XML: &str = r#"<node>
  <interface name="com.typewhisper.TypeWhisper.Shell">
    <method name="FocusChanged">
      <arg type="u" name="version" direction="in"/>
      <arg type="s" name="app_id" direction="in"/>
      <arg type="s" name="title" direction="in"/>
    </method>
    <method name="FocusChangedWithId">
      <arg type="u" name="version" direction="in"/>
      <arg type="s" name="app_id" direction="in"/>
      <arg type="s" name="title" direction="in"/>
      <arg type="s" name="window_id" direction="in"/>
    </method>
    <method name="WindowActivated">
      <arg type="s" name="app_id" direction="in"/>
      <arg type="s" name="title" direction="in"/>
    </method>
    <method name="WindowActivatedWithId">
      <arg type="s" name="app_id" direction="in"/>
      <arg type="s" name="title" direction="in"/>
      <arg type="s" name="window_id" direction="in"/>
    </method>
    <signal name="StateChanged">
      <arg type="u" name="version"/>
      <arg type="s" name="state"/>
      <arg type="s" name="text"/>
    </signal>
    <signal name="Level">
      <arg type="u" name="version"/>
      <arg type="d" name="level"/>
    </signal>
    <method name="GetMenu">
      <arg type="u" name="version" direction="in"/>
      <arg type="s" name="menu" direction="out"/>
    </method>
    <method name="ActivateMenuItem">
      <arg type="u" name="version" direction="in"/>
      <arg type="s" name="id" direction="in"/>
      <arg type="a{sv}" name="platform_data" direction="in"/>
    </method>
    <signal name="MenuChanged">
      <arg type="u" name="version"/>
      <arg type="s" name="menu"/>
    </signal>
    <method name="Features">
      <arg type="u" name="version" direction="in"/>
      <arg type="as" name="features" direction="in"/>
    </method>
    <signal name="CancelKey">
      <arg type="u" name="version"/>
      <arg type="b" name="taken"/>
    </signal>
    <method name="CancelKeyPressed">
      <arg type="u" name="version" direction="in"/>
    </method>
    <signal name="Warning">
      <arg type="u" name="version"/>
      <arg type="s" name="text"/>
    </signal>
    <signal name="IndicatorLayout">
      <arg type="u" name="version"/>
      <arg type="s" name="layout"/>
    </signal>
    <signal name="Notice">
      <arg type="u" name="version"/>
      <arg type="s" name="title"/>
      <arg type="s" name="text"/>
      <arg type="u" name="milliseconds"/>
    </signal>
    <signal name="LiveText">
      <arg type="u" name="version"/>
      <arg type="s" name="text"/>
    </signal>
    <signal name="SubmitKey">
      <arg type="u" name="version"/>
      <arg type="b" name="taken"/>
    </signal>
    <method name="SubmitKeyPressed">
      <arg type="u" name="version" direction="in"/>
    </method>
  </interface>
</node>"#;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FocusedApp {
    pub app_id: String,
    pub title: String,
    /// The window's ID from GNOME Shell or KWin, unique while the desktop
    /// runs. `None` when the report had none.
    pub window_id: Option<String>,
}

/// A focus report from the extension, or from the KWin script if
/// `from_kwin`. Other calls give `None`.
fn focus_report(method: &str, params: &glib::Variant, from_kwin: bool) -> Option<FocusedApp> {
    let (app_id, title, window_id) = match method {
        "FocusChanged" => params
            .get::<(u32, String, String)>()
            .filter(|(version, _, _)| *version == PROTOCOL_VERSION)
            .map(|(_, app_id, title)| (app_id, title, None))?,
        "FocusChangedWithId" => params
            .get::<(u32, String, String, String)>()
            .filter(|(version, ..)| *version == PROTOCOL_VERSION)
            .map(|(_, app_id, title, id)| (app_id, title, Some(id)))?,
        "WindowActivated" if from_kwin => params
            .get::<(String, String)>()
            .map(|(app_id, title)| (app_id, title, None))?,
        "WindowActivatedWithId" if from_kwin => params
            .get::<(String, String, String)>()
            .map(|(app_id, title, id)| (app_id, title, Some(id)))?,
        _ => return None,
    };
    Some(FocusedApp {
        app_id,
        title,
        // KWin reports no window with empty strings.
        window_id: window_id.filter(|id| !id.is_empty()),
    })
}

/// Called with the ID of an entry the extension's menu passes back, and the
/// token that lets the window take the focus.
type MenuItemHandler = Box<dyn Fn(&str, Option<String>)>;
type Handler = Box<dyn Fn()>;

/// The extension as the app knows it.
#[derive(Debug, Default)]
struct Extension {
    /// The unique bus name of the owner of [`EXTENSION_NAME`].
    owner: Option<String>,
    /// The features a sender named, which count while it is the owner.
    features: Option<(String, Vec<String>)>,
}

impl Extension {
    /// The extension that owns the name named its features in this
    /// protocol's version. It does so once it sees the app and after each
    /// new menu, which it shows in its panel button.
    fn shows_menu(&self) -> bool {
        matches!(
            (&self.owner, &self.features),
            (Some(owner), Some((sender, _))) if owner == sender
        )
    }

    fn takes_cancel_key(&self) -> bool {
        self.has(CANCEL_KEY)
    }

    fn takes_indicator_layout(&self) -> bool {
        self.has(INDICATOR_LAYOUT)
    }

    fn takes_submit_key(&self) -> bool {
        self.has(SUBMIT_KEY)
    }

    /// Where the text of a dictation goes: only to the extension, by its
    /// unique bus name, when it names the feature. Other clients on the
    /// session bus do not get what the user says.
    fn live_text_destination(&self) -> Option<&str> {
        self.owner.as_deref().filter(|_| self.has(LIVE_TEXT))
    }

    /// The extension shows the text of a dictation as `liveText` in the
    /// layout says, also in a card of its own. The layout reaches only an
    /// extension that takes it at all.
    fn takes_live_text_layout(&self) -> bool {
        self.live_text_destination().is_some()
            && self.takes_indicator_layout()
            && self.has(LIVE_TEXT_LAYOUT)
    }

    /// The owner named `feature` among its features.
    fn has(&self, feature: &str) -> bool {
        match (&self.owner, &self.features) {
            (Some(owner), Some((sender, features))) => {
                owner == sender && features.iter().any(|f| f == feature)
            }
            _ => false,
        }
    }
}

pub struct ShellBridge {
    connection: gio::DBusConnection,
    _registration: gio::RegistrationId,
    focused: Rc<RefCell<FocusedApp>>,
    /// KWin's unique bus name once the script runs; other senders are ignored.
    kwin: Rc<RefCell<Option<String>>>,
    /// The status menu in the extension's format, for `GetMenu`.
    menu: Rc<RefCell<String>>,
    menu_item: Rc<RefCell<Option<MenuItemHandler>>>,
    extension: Rc<RefCell<Extension>>,
    /// Called when the extension comes, goes or names its features.
    extension_changed: Rc<RefCell<Option<Handler>>>,
    /// Esc is wanted now, for an extension that comes along.
    cancel_key: Rc<Cell<bool>>,
    cancel_pressed: Rc<RefCell<Option<Handler>>>,
    /// The indicator's layout as JSON, for an extension that comes along.
    layout: Rc<RefCell<String>>,
    /// Enter is wanted now, for an extension that comes along.
    submit_key: Rc<Cell<bool>>,
    submit_pressed: Rc<RefCell<Option<Handler>>>,
}

impl ShellBridge {
    pub fn register(connection: gio::DBusConnection) -> Result<Self, glib::Error> {
        let node = gio::DBusNodeInfo::for_xml(XML)?;
        let interface = node.lookup_interface(INTERFACE).expect("interface in XML");
        let focused = Rc::new(RefCell::new(FocusedApp::default()));
        let kwin = Rc::new(RefCell::new(None::<String>));
        let menu = Rc::new(RefCell::new(String::new()));
        let menu_item = Rc::new(RefCell::new(None::<MenuItemHandler>));
        let extension = Rc::new(RefCell::new(Extension::default()));
        let extension_changed = Rc::new(RefCell::new(None::<Handler>));
        let cancel_pressed = Rc::new(RefCell::new(None::<Handler>));
        let target = Rc::clone(&focused);
        let script_sender = Rc::clone(&kwin);
        let current_menu = Rc::clone(&menu);
        let chosen = Rc::clone(&menu_item);
        let known = Rc::clone(&extension);
        let changed = Rc::clone(&extension_changed);
        let pressed = Rc::clone(&cancel_pressed);
        let submit_pressed = Rc::new(RefCell::new(None::<Handler>));
        let submitted = Rc::clone(&submit_pressed);
        let layout = Rc::new(RefCell::new(String::new()));
        let current_layout = Rc::clone(&layout);
        let registration = connection
            .register_object(PATH, &interface)
            .method_call(
                move |connection, sender, _, _, method, params, invocation| {
                    match method {
                        "Features" => {
                            let named = params
                                .get::<(u32, Vec<String>)>()
                                .filter(|(version, _)| *version == PROTOCOL_VERSION);
                            invocation.return_value(None);
                            if let (Some((_, features)), Some(sender)) = (named, sender) {
                                known.borrow_mut().features = Some((sender.to_owned(), features));
                                // It listens by now, and its indicator starts
                                // with the default layout.
                                if known.borrow().takes_indicator_layout() {
                                    emit_layout(&connection, &current_layout.borrow());
                                }
                                if let Some(handler) = changed.borrow().as_ref() {
                                    handler();
                                }
                            }
                            return;
                        }
                        "CancelKeyPressed" => {
                            let from_extension = sender.is_some()
                                && known.borrow().owner.as_deref() == sender
                                && params.get::<(u32,)>() == Some((PROTOCOL_VERSION,));
                            invocation.return_value(None);
                            if from_extension && let Some(handler) = pressed.borrow().as_ref() {
                                handler();
                            }
                            return;
                        }
                        "SubmitKeyPressed" => {
                            let from_extension = sender.is_some()
                                && known.borrow().owner.as_deref() == sender
                                && params.get::<(u32,)>() == Some((PROTOCOL_VERSION,));
                            invocation.return_value(None);
                            if from_extension && let Some(handler) = submitted.borrow().as_ref() {
                                handler();
                            }
                            return;
                        }
                        "GetMenu" => {
                            if params.get::<(u32,)>() == Some((PROTOCOL_VERSION,)) {
                                let menu = current_menu.borrow().clone();
                                invocation.return_value(Some(&(menu,).to_variant()));
                            } else {
                                invocation.return_error(
                                    gio::DBusError::NotSupported,
                                    "unsupported protocol version",
                                );
                            }
                            return;
                        }
                        "ActivateMenuItem" => {
                            let item = params
                                .get::<(u32, String, HashMap<String, glib::Variant>)>()
                                .filter(|(version, _, _)| *version == PROTOCOL_VERSION);
                            // Answered first: the entry may open a window or quit.
                            invocation.return_value(None);
                            if let Some((_, id, platform_data)) = item {
                                let token = platform_data
                                    .get("activation-token")
                                    .and_then(|token| token.get::<String>())
                                    .filter(|token| !token.is_empty());
                                if let Some(handler) = chosen.borrow().as_ref() {
                                    handler(&id, token);
                                }
                            }
                            return;
                        }
                        _ => {}
                    }
                    let from_kwin = sender.is_some() && sender == script_sender.borrow().as_deref();
                    if let Some(report) = focus_report(method, &params, from_kwin) {
                        *target.borrow_mut() = report;
                    }
                    invocation.return_value(None);
                },
            )
            .build()?;
        Ok(Self {
            connection,
            _registration: registration,
            focused,
            kwin,
            menu,
            menu_item,
            extension,
            extension_changed,
            cancel_key: Rc::default(),
            cancel_pressed,
            layout,
            submit_key: Rc::default(),
            submit_pressed,
        })
    }

    /// Calls `chosen` with the ID of each entry the extension's menu passes
    /// back, and the token that lets the window take the focus.
    pub fn connect_menu_item(&self, chosen: impl Fn(&str, Option<String>) + 'static) {
        *self.menu_item.borrow_mut() = Some(Box::new(chosen));
    }

    /// Hands the extension a new state of the menu, in the format of
    /// [`crate::status_menu::Menu::to_json`].
    pub fn set_menu(&self, menu: String) {
        if *self.menu.borrow() == menu {
            return;
        }
        emit_menu(&self.connection, &menu);
        *self.menu.borrow_mut() = menu;
    }

    /// Calls `changed` when the extension starts or stops to show the menu,
    /// first once the bus has answered, and when it names its features. An
    /// extension that comes along gets the menu and the wish for Esc right
    /// away: its `GetMenu` may have come before the app was ready to answer.
    /// The watch lasts as long as the app.
    pub fn watch_extension(&self, changed: impl Fn() + 'static) {
        *self.extension_changed.borrow_mut() = Some(Box::new(changed));
        let menu = Rc::clone(&self.menu);
        let cancel_key = Rc::clone(&self.cancel_key);
        let submit_key = Rc::clone(&self.submit_key);
        let layout = Rc::clone(&self.layout);
        let appeared = Rc::clone(&self.extension);
        let vanished = Rc::clone(&self.extension);
        let focused = Rc::clone(&self.focused);
        let changed = Rc::clone(&self.extension_changed);
        let gone = Rc::clone(&self.extension_changed);
        gio::bus_watch_name_on_connection(
            &self.connection,
            EXTENSION_NAME,
            gio::BusNameWatcherFlags::NONE,
            move |connection, _, owner| {
                appeared.borrow_mut().owner = Some(owner.to_owned());
                emit_menu(&connection, &menu.borrow());
                if cancel_key.get() {
                    emit_cancel_key(&connection, true);
                }
                if submit_key.get() {
                    emit_submit_key(&connection, true);
                }
                // It may have named its features before the app saw it own the name.
                if appeared.borrow().takes_indicator_layout() {
                    emit_layout(&connection, &layout.borrow());
                }
                if let Some(handler) = changed.borrow().as_ref() {
                    handler();
                }
            },
            move |_, _| {
                // Its last focus report no longer follows the focus. GIO also
                // calls this at once when no extension runs, and a report from
                // KWin must stay then.
                if vanished.borrow().owner.is_some() {
                    *focused.borrow_mut() = FocusedApp::default();
                }
                *vanished.borrow_mut() = Extension::default();
                if let Some(handler) = gone.borrow().as_ref() {
                    handler();
                }
            },
        );
    }

    /// The extension shows the status menu. The app hides its tray icon
    /// from the moment the extension owns its name.
    pub fn extension_shown(&self) -> bool {
        self.extension.borrow().owner.is_some()
    }

    /// The extension that owns its name speaks this protocol, so its panel
    /// button shows the status menu, see [`Extension::shows_menu`].
    pub fn extension_shows_menu(&self) -> bool {
        self.extension.borrow().shows_menu()
    }

    /// The extension can take Esc while a dictation runs.
    pub fn takes_cancel_key(&self) -> bool {
        self.extension.borrow().takes_cancel_key()
    }

    /// Asks the extension to take Esc from the other apps, or to give it
    /// back. It reports each press while it has the key.
    pub fn set_cancel_key(&self, taken: bool) {
        if self.cancel_key.replace(taken) != taken {
            emit_cancel_key(&self.connection, taken);
        }
    }

    /// Calls `pressed` for each Esc press the extension reports.
    pub fn connect_cancel_key(&self, pressed: impl Fn() + 'static) {
        *self.cancel_pressed.borrow_mut() = Some(Box::new(pressed));
    }

    /// The extension can take Enter while a dictation records.
    pub fn takes_submit_key(&self) -> bool {
        self.extension.borrow().takes_submit_key()
    }

    /// Asks the extension to take Return and the keypad's Enter from the
    /// other apps, or to give them back. It reports each press while it
    /// has the keys.
    pub fn set_submit_key(&self, taken: bool) {
        if self.submit_key.replace(taken) != taken {
            emit_submit_key(&self.connection, taken);
        }
    }

    /// Calls `pressed` for each Enter press the extension reports.
    pub fn connect_submit_key(&self, pressed: impl Fn() + 'static) {
        *self.submit_pressed.borrow_mut() = Some(Box::new(pressed));
    }

    /// The extension draws the indicator as the user set it on Appearance.
    pub fn takes_indicator_layout(&self) -> bool {
        self.extension.borrow().takes_indicator_layout()
    }

    /// The extension shows the text of a dictation beside its indicator.
    pub fn takes_live_text(&self) -> bool {
        self.extension.borrow().live_text_destination().is_some()
    }

    /// The extension shows the text of a dictation as the layout's
    /// `liveText` says, also in a card of its own.
    pub fn takes_live_text_layout(&self) -> bool {
        self.extension.borrow().takes_live_text_layout()
    }

    /// Hands the extension the indicator's layout and the details its
    /// content names, as [`crate::indicator::protocol_json`] gives them.
    pub fn set_indicator_layout(&self, layout: String) {
        if *self.layout.borrow() == layout {
            return;
        }
        if self.takes_indicator_layout() {
            emit_layout(&self.connection, &layout);
        }
        *self.layout.borrow_mut() = layout;
    }

    /// Shows `text` under `title` in the notice card for `duration`; empty
    /// text hides it.
    pub fn show_notice(&self, title: &str, text: &str, duration: std::time::Duration) {
        let milliseconds = u32::try_from(duration.as_millis()).unwrap_or(u32::MAX);
        let _ = self.connection.emit_signal(
            None,
            PATH,
            INTERFACE,
            "Notice",
            Some(&(PROTOCOL_VERSION, title, text, milliseconds).to_variant()),
        );
    }

    /// Shows the text of the running dictation so far beside the indicator;
    /// empty text hides it. Only an extension that names the feature gets it.
    pub fn set_live_text(&self, text: &str) {
        let Some(destination) = self
            .extension
            .borrow()
            .live_text_destination()
            .map(str::to_owned)
        else {
            return;
        };
        let _ = self.connection.emit_signal(
            Some(&destination),
            PATH,
            INTERFACE,
            "LiveText",
            Some(&(PROTOCOL_VERSION, text).to_variant()),
        );
    }

    /// Shows `text` in the indicator in place of the waveform or the step,
    /// until the state changes; empty text removes it.
    pub fn set_warning(&self, text: &str) {
        let _ = self.connection.emit_signal(
            None,
            PATH,
            INTERFACE,
            "Warning",
            Some(&(PROTOCOL_VERSION, text).to_variant()),
        );
    }

    /// Accepts `WindowActivated` from this unique bus name, KWin's.
    pub fn accept_kwin_reports(&self, sender: String) {
        *self.kwin.borrow_mut() = Some(sender);
        // A KWin that quits or is replaced takes the script along, so its last
        // report no longer follows the focus, and a new KWin is another sender.
        let kwin = Rc::clone(&self.kwin);
        let focused = Rc::clone(&self.focused);
        gio::bus_watch_name_on_connection(
            &self.connection,
            crate::kwin_script::KWIN,
            gio::BusNameWatcherFlags::NONE,
            |_, _, _| {},
            move |_, _| {
                if kwin.borrow_mut().take().is_some() {
                    *focused.borrow_mut() = FocusedApp::default();
                }
            },
        );
    }

    /// `state` is `idle`, `ready`, `recording`, `processing`, `inserting`,
    /// `copied`, `error` or `cancelled`; `ready` only for an extension that
    /// [takes the layout](Self::takes_indicator_layout). `text` names the
    /// state in words; for `copied`, `error` and `cancelled` the indicator
    /// shows it. A new state ends a warning. An extension that does not know
    /// a state shows `text` until `idle` follows.
    pub fn set_state(&self, state: &str, text: &str) {
        let _ = self.connection.emit_signal(
            None,
            PATH,
            INTERFACE,
            "StateChanged",
            Some(&(PROTOCOL_VERSION, state, text).to_variant()),
        );
    }

    /// The input level while recording, from 0 to 1, 30 times a second. An
    /// extension that does not know the signal ignores it.
    pub fn set_level(&self, level: f32) {
        let _ = self.connection.emit_signal(
            None,
            PATH,
            INTERFACE,
            "Level",
            Some(&(PROTOCOL_VERSION, f64::from(level)).to_variant()),
        );
    }

    pub fn focused_app(&self) -> FocusedApp {
        self.focused.borrow().clone()
    }
}

fn emit_cancel_key(connection: &gio::DBusConnection, taken: bool) {
    let _ = connection.emit_signal(
        None,
        PATH,
        INTERFACE,
        "CancelKey",
        Some(&(PROTOCOL_VERSION, taken).to_variant()),
    );
}

fn emit_submit_key(connection: &gio::DBusConnection, taken: bool) {
    let _ = connection.emit_signal(
        None,
        PATH,
        INTERFACE,
        "SubmitKey",
        Some(&(PROTOCOL_VERSION, taken).to_variant()),
    );
}

fn emit_layout(connection: &gio::DBusConnection, layout: &str) {
    if layout.is_empty() {
        return;
    }
    let _ = connection.emit_signal(
        None,
        PATH,
        INTERFACE,
        "IndicatorLayout",
        Some(&(PROTOCOL_VERSION, layout).to_variant()),
    );
}

fn emit_menu(connection: &gio::DBusConnection, menu: &str) {
    if menu.is_empty() {
        return;
    }
    let _ = connection.emit_signal(
        None,
        PATH,
        INTERFACE,
        "MenuChanged",
        Some(&(PROTOCOL_VERSION, menu).to_variant()),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn notes(window_id: Option<&str>) -> FocusedApp {
        FocusedApp {
            app_id: "org.example.Notes".to_owned(),
            title: "Notes".to_owned(),
            window_id: window_id.map(str::to_owned),
        }
    }

    #[test]
    fn the_menu_shows_once_the_owner_named_its_features() {
        let features = |sender: &str| Some((sender.to_owned(), vec![CANCEL_KEY.to_owned()]));
        let extension = |owner: Option<&str>, named: Option<(String, Vec<String>)>| Extension {
            owner: owner.map(str::to_owned),
            features: named,
        };
        assert!(extension(Some(":1.5"), features(":1.5")).shows_menu());
        // Running, but it has not spoken this protocol yet.
        assert!(!extension(Some(":1.5"), None).shows_menu());
        // A former owner named them, not the one that runs now.
        assert!(!extension(Some(":1.7"), features(":1.5")).shows_menu());
        assert!(!extension(None, features(":1.5")).shows_menu());
    }

    #[test]
    fn only_an_extension_that_names_the_feature_takes_the_layout() {
        let extension = |features: &[&str]| Extension {
            owner: Some(":1.5".to_owned()),
            features: Some((
                ":1.5".to_owned(),
                features.iter().map(|f| (*f).to_owned()).collect(),
            )),
        };
        assert!(extension(&[CANCEL_KEY, INDICATOR_LAYOUT]).takes_indicator_layout());
        // An extension from before Appearance draws the indicator as it always did.
        assert!(!extension(&[CANCEL_KEY]).takes_indicator_layout());
        assert!(extension(&[CANCEL_KEY]).takes_cancel_key());
        assert!(!extension(&[CANCEL_KEY]).takes_submit_key());
        assert!(extension(&[CANCEL_KEY, SUBMIT_KEY]).takes_submit_key());
        // The text of a dictation goes only to the extension that asked.
        assert_eq!(
            extension(&[INDICATOR_LAYOUT, LIVE_TEXT]).live_text_destination(),
            Some(":1.5")
        );
        assert_eq!(
            extension(&[CANCEL_KEY, INDICATOR_LAYOUT]).live_text_destination(),
            None
        );
        let former = Extension {
            owner: Some(":1.7".to_owned()),
            features: Some((":1.5".to_owned(), vec![LIVE_TEXT.to_owned()])),
        };
        assert_eq!(former.live_text_destination(), None);
        // The look of the text needs the text itself, and the layout that
        // carries it.
        assert!(
            extension(&[INDICATOR_LAYOUT, LIVE_TEXT, LIVE_TEXT_LAYOUT]).takes_live_text_layout()
        );
        assert!(!extension(&[LIVE_TEXT, LIVE_TEXT_LAYOUT]).takes_live_text_layout());
        assert!(!extension(&[INDICATOR_LAYOUT, LIVE_TEXT]).takes_live_text_layout());
        assert!(!extension(&[INDICATOR_LAYOUT, LIVE_TEXT_LAYOUT]).takes_live_text_layout());
    }

    #[test]
    fn reads_the_extension_reports_with_and_without_a_window_id() {
        let old = (PROTOCOL_VERSION, "org.example.Notes", "Notes").to_variant();
        assert_eq!(focus_report("FocusChanged", &old, false), Some(notes(None)));
        let new = (PROTOCOL_VERSION, "org.example.Notes", "Notes", "42").to_variant();
        assert_eq!(
            focus_report("FocusChangedWithId", &new, false),
            Some(notes(Some("42")))
        );
        let newer = (PROTOCOL_VERSION + 1, "org.example.Notes", "Notes", "42").to_variant();
        assert_eq!(focus_report("FocusChangedWithId", &newer, false), None);
    }

    #[test]
    fn takes_window_reports_only_from_kwin() {
        let report = ("org.example.Notes", "Notes", "{a1}").to_variant();
        assert_eq!(focus_report("WindowActivatedWithId", &report, false), None);
        assert_eq!(
            focus_report("WindowActivatedWithId", &report, true),
            Some(notes(Some("{a1}")))
        );
        let old = ("org.example.Notes", "Notes").to_variant();
        assert_eq!(
            focus_report("WindowActivated", &old, true),
            Some(notes(None))
        );
        // KWin reports that no window is active with empty strings.
        let nothing = ("", "", "").to_variant();
        assert_eq!(
            focus_report("WindowActivatedWithId", &nothing, true),
            Some(FocusedApp::default())
        );
    }
}
