//! D-Bus side of the TypeWhisper GNOME Shell extension and of the KWin script.
//!
//! The extension draws the dictation indicator from `StateChanged` and `Level` and reports
//! the focused app with `FocusChanged`. It only talks to the owner of the app's
//! bus name, which GApplication claims at startup. On KDE Plasma, the script
//! from [`crate::kwin_script`] reports the active window with `WindowActivated`.
//!
//! The extension also shows the status menu from its panel button: it reads the
//! menu with `GetMenu` and from `MenuChanged`, and passes a chosen entry back with
//! `ActivateMenuItem`. While it shows the menu it owns [`EXTENSION_NAME`], so the
//! app knows not to show a tray icon as well. The name lies in the app's own
//! namespace, whose owners a Flatpak may see without further permissions.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use gtk::gio;
use gtk::glib::{self, prelude::ToVariant};

pub const PATH: &str = "/com/typewhisper/TypeWhisper";
pub const INTERFACE: &str = "com.typewhisper.TypeWhisper.Shell";
pub const PROTOCOL_VERSION: u32 = 1;
/// Owned by the extension while it shows the status menu.
pub const EXTENSION_NAME: &str = "com.typewhisper.TypeWhisper.ShellExtension";

const XML: &str = r#"<node>
  <interface name="com.typewhisper.TypeWhisper.Shell">
    <method name="FocusChanged">
      <arg type="u" name="version" direction="in"/>
      <arg type="s" name="app_id" direction="in"/>
      <arg type="s" name="title" direction="in"/>
    </method>
    <method name="WindowActivated">
      <arg type="s" name="app_id" direction="in"/>
      <arg type="s" name="title" direction="in"/>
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
  </interface>
</node>"#;

#[derive(Debug, Clone, Default)]
pub struct FocusedApp {
    pub app_id: String,
    pub title: String,
}

/// Called with the ID of an entry the extension's menu passes back, and the
/// token that lets the window take the focus.
type MenuItemHandler = Box<dyn Fn(&str, Option<String>)>;

pub struct ShellBridge {
    connection: gio::DBusConnection,
    _registration: gio::RegistrationId,
    focused: Rc<RefCell<FocusedApp>>,
    /// KWin's unique bus name once the script runs; other senders are ignored.
    kwin: Rc<RefCell<Option<String>>>,
    /// The status menu in the extension's format, for `GetMenu`.
    menu: Rc<RefCell<String>>,
    menu_item: Rc<RefCell<Option<MenuItemHandler>>>,
}

impl ShellBridge {
    pub fn register(connection: gio::DBusConnection) -> Result<Self, glib::Error> {
        let node = gio::DBusNodeInfo::for_xml(XML)?;
        let interface = node.lookup_interface(INTERFACE).expect("interface in XML");
        let focused = Rc::new(RefCell::new(FocusedApp::default()));
        let kwin = Rc::new(RefCell::new(None::<String>));
        let menu = Rc::new(RefCell::new(String::new()));
        let menu_item = Rc::new(RefCell::new(None::<MenuItemHandler>));
        let target = Rc::clone(&focused);
        let script_sender = Rc::clone(&kwin);
        let current_menu = Rc::clone(&menu);
        let chosen = Rc::clone(&menu_item);
        let registration = connection
            .register_object(PATH, &interface)
            .method_call(move |_, sender, _, _, method, params, invocation| {
                match method {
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
                let report = match method {
                    "FocusChanged" => params
                        .get::<(u32, String, String)>()
                        .filter(|(version, _, _)| *version == PROTOCOL_VERSION)
                        .map(|(_, app_id, title)| (app_id, title)),
                    "WindowActivated"
                        if sender.is_some() && sender == script_sender.borrow().as_deref() =>
                    {
                        params.get::<(String, String)>()
                    }
                    _ => None,
                };
                if let Some((app_id, title)) = report {
                    *target.borrow_mut() = FocusedApp { app_id, title };
                }
                invocation.return_value(None);
            })
            .build()?;
        Ok(Self {
            connection,
            _registration: registration,
            focused,
            kwin,
            menu,
            menu_item,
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

    /// Calls `shown` with true when the extension starts to show the menu and
    /// with false when it stops, first once the bus has answered. An extension
    /// that comes along gets the menu right away: its `GetMenu` may have come
    /// before the app was ready to answer. The watch lasts as long as the app.
    pub fn watch_extension(&self, shown: impl Fn(bool) + 'static) {
        let shown = Rc::new(shown);
        let vanished = Rc::clone(&shown);
        let menu = Rc::clone(&self.menu);
        gio::bus_watch_name_on_connection(
            &self.connection,
            EXTENSION_NAME,
            gio::BusNameWatcherFlags::NONE,
            move |connection, _, _| {
                emit_menu(&connection, &menu.borrow());
                shown(true);
            },
            move |_, _| vanished(false),
        );
    }

    /// Accepts `WindowActivated` from this unique bus name, KWin's.
    pub fn accept_kwin_reports(&self, sender: String) {
        *self.kwin.borrow_mut() = Some(sender);
    }

    /// `state` is `idle`, `recording`, `processing`, `inserting` or `error`.
    /// `text` names the state in words; for `error` it is the message. An
    /// extension that does not know a state shows `text` until `idle` follows.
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
