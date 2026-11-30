//! The tray icon on desktops without the GNOME Shell extension: a
//! StatusNotifierItem with the status menu over `com.canonical.dbusmenu`, as
//! KDE Plasma, XFCE, Cinnamon and GNOME's AppIndicator extension show it.
//!
//! The item has a D-Bus connection of its own and registers with the watcher
//! by its object path, so the watcher takes the connection's unique name. A
//! well-known name such as `org.kde.StatusNotifierItem-<pid>-1` is not needed,
//! which a Flatpak could not own: its PID is the same in every sandbox. Closing
//! the connection removes the icon, so the item lives as long as [`Tray`].
//!
//! The icon is drawn here as pixels, the app icon's bars in blue and in red
//! while a dictation records, so that it needs no icon theme on the host,
//! which cannot see icons inside a Flatpak.

use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;

use futures_util::{StreamExt, stream};
use gtk::prelude::*;
use gtk::{gio, glib};
use tw_platform::zbus::{self, Message, MessageStream, ObjectPath, Variant, message};

use crate::APP_ID;
use crate::dbusmenu::{self, Ids, Node, Prop};
use crate::status_menu::Menu;

const WATCHER: &str = "org.kde.StatusNotifierWatcher";
const WATCHER_PATH: &str = "/StatusNotifierWatcher";
const ITEM_PATH: &str = "/StatusNotifierItem";
const ITEM: &str = "org.kde.StatusNotifierItem";
const MENU_PATH: &str = "/MenuBar";
const MENU: &str = "com.canonical.dbusmenu";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
const INTROSPECTABLE: &str = "org.freedesktop.DBus.Introspectable";
const PEER: &str = "org.freedesktop.DBus.Peer";

const ITEM_XML: &str = r#"<node>
  <interface name="org.kde.StatusNotifierItem">
    <property name="Category" type="s" access="read"/>
    <property name="Id" type="s" access="read"/>
    <property name="Title" type="s" access="read"/>
    <property name="Status" type="s" access="read"/>
    <property name="WindowId" type="i" access="read"/>
    <property name="IconName" type="s" access="read"/>
    <property name="IconPixmap" type="a(iiay)" access="read"/>
    <property name="OverlayIconName" type="s" access="read"/>
    <property name="OverlayIconPixmap" type="a(iiay)" access="read"/>
    <property name="AttentionIconName" type="s" access="read"/>
    <property name="AttentionIconPixmap" type="a(iiay)" access="read"/>
    <property name="AttentionMovieName" type="s" access="read"/>
    <property name="ToolTip" type="(sa(iiay)ss)" access="read"/>
    <property name="ItemIsMenu" type="b" access="read"/>
    <property name="Menu" type="o" access="read"/>
    <property name="IconThemePath" type="s" access="read"/>
    <method name="ContextMenu"><arg name="x" type="i" direction="in"/><arg name="y" type="i" direction="in"/></method>
    <method name="Activate"><arg name="x" type="i" direction="in"/><arg name="y" type="i" direction="in"/></method>
    <method name="SecondaryActivate"><arg name="x" type="i" direction="in"/><arg name="y" type="i" direction="in"/></method>
    <method name="Scroll"><arg name="delta" type="i" direction="in"/><arg name="orientation" type="s" direction="in"/></method>
    <method name="ProvideXdgActivationToken"><arg name="token" type="s" direction="in"/></method>
    <signal name="NewTitle"/>
    <signal name="NewIcon"/>
    <signal name="NewAttentionIcon"/>
    <signal name="NewOverlayIcon"/>
    <signal name="NewToolTip"/>
    <signal name="NewStatus"><arg name="status" type="s"/></signal>
  </interface>
</node>"#;

const MENU_XML: &str = r#"<node>
  <interface name="com.canonical.dbusmenu">
    <property name="Version" type="u" access="read"/>
    <property name="TextDirection" type="s" access="read"/>
    <property name="Status" type="s" access="read"/>
    <property name="IconThemePath" type="as" access="read"/>
    <method name="GetLayout">
      <arg name="parentId" type="i" direction="in"/>
      <arg name="recursionDepth" type="i" direction="in"/>
      <arg name="propertyNames" type="as" direction="in"/>
      <arg name="revision" type="u" direction="out"/>
      <arg name="layout" type="(ia{sv}av)" direction="out"/>
    </method>
    <method name="GetGroupProperties">
      <arg name="ids" type="ai" direction="in"/>
      <arg name="propertyNames" type="as" direction="in"/>
      <arg name="properties" type="a(ia{sv})" direction="out"/>
    </method>
    <method name="GetProperty">
      <arg name="id" type="i" direction="in"/>
      <arg name="name" type="s" direction="in"/>
      <arg name="value" type="v" direction="out"/>
    </method>
    <method name="Event">
      <arg name="id" type="i" direction="in"/>
      <arg name="eventId" type="s" direction="in"/>
      <arg name="data" type="v" direction="in"/>
      <arg name="timestamp" type="u" direction="in"/>
    </method>
    <method name="EventGroup">
      <arg name="events" type="a(isvu)" direction="in"/>
      <arg name="idErrors" type="ai" direction="out"/>
    </method>
    <method name="AboutToShow">
      <arg name="id" type="i" direction="in"/>
      <arg name="needUpdate" type="b" direction="out"/>
    </method>
    <method name="AboutToShowGroup">
      <arg name="ids" type="ai" direction="in"/>
      <arg name="updatesNeeded" type="ai" direction="out"/>
      <arg name="idErrors" type="ai" direction="out"/>
    </method>
    <signal name="ItemsPropertiesUpdated">
      <arg name="updatedProps" type="a(ia{sv})"/>
      <arg name="removedProps" type="a(ias)"/>
    </signal>
    <signal name="LayoutUpdated">
      <arg name="revision" type="u"/>
      <arg name="parent" type="i"/>
    </signal>
    <signal name="ItemActivationRequested">
      <arg name="id" type="i"/>
      <arg name="timestamp" type="u"/>
    </signal>
  </interface>
</node>"#;

/// What the user does with the tray icon. `token` lets the window take the
/// focus, when the host gave one.
#[derive(Debug)]
pub enum Event {
    /// A click on the icon itself.
    Activate { token: Option<String> },
    /// An entry of the menu, by its ID in [`Menu`].
    Chosen { id: String, token: Option<String> },
}

/// Shows the tray icon while it exists.
pub struct Tray {
    menus: async_channel::Sender<Menu>,
    /// The watcher took the item's registration, and no new watcher has
    /// started since.
    registered: Rc<Cell<bool>>,
}

impl Tray {
    /// Shows `menu` in a tray icon, once a tray host runs, and sends what the
    /// user does to `events`.
    pub fn start(menu: Menu, events: async_channel::Sender<Event>) -> Self {
        let (menus, updates) = async_channel::unbounded();
        let registered = Rc::new(Cell::new(false));
        let serving = Rc::clone(&registered);
        glib::spawn_future_local(async move {
            if let Err(error) = serve(menu, updates, events, serving).await {
                eprintln!("typewhisper: no tray icon: {error}");
            }
        });
        Self { menus, registered }
    }

    /// The watcher took this item's registration. Whether a host shows it is
    /// [`host_shows_items`].
    pub fn registered(&self) -> bool {
        self.registered.get()
    }

    /// Shows a new state of the menu.
    pub fn update(&self, menu: Menu) {
        // The channel is unbounded, and the item reads it while it exists.
        let _ = self.menus.try_send(menu);
    }
}

/// What the item's loop takes in.
enum Input {
    Message(zbus::Result<Message>),
    Menu(Menu),
    /// The tray was dropped.
    Stop,
}

async fn serve(
    menu: Menu,
    updates: async_channel::Receiver<Menu>,
    events: async_channel::Sender<Event>,
    registered: Rc<Cell<bool>>,
) -> zbus::Result<()> {
    let connection = zbus::Connection::session().await?;
    let bus = zbus::fdo::DBusProxy::new(&connection).await?;
    // A watcher that starts later, or starts again after a crash, learns of
    // the item from a new registration.
    let watcher_starts = zbus::MatchRule::builder()
        .msg_type(message::Type::Signal)
        .sender("org.freedesktop.DBus")
        .interface("org.freedesktop.DBus")
        .member("NameOwnerChanged")
        .add_arg(WATCHER)
        .build()?;
    bus.add_match_rule(watcher_starts).await?;
    let messages = MessageStream::from(&connection);
    if bus.name_has_owner(WATCHER.try_into()?).await? {
        register(&connection, &registered);
    }
    let mut item = Item::new(menu);
    let updates = updates
        .map(Input::Menu)
        .chain(stream::once(async { Input::Stop }));
    let mut inputs = std::pin::pin!(stream::select(messages.map(Input::Message), updates));
    while let Some(input) = inputs.next().await {
        match input {
            Input::Stop => break,
            Input::Menu(menu) => item.update(&connection, menu).await,
            Input::Message(Ok(message)) => {
                if watcher_started(&message) {
                    register(&connection, &registered);
                } else if let Err(error) = item.answer(&connection, &message, &events).await {
                    eprintln!("typewhisper: the tray icon could not answer: {error}");
                }
            }
            Input::Message(Err(_)) => {}
        }
    }
    Ok(())
}

/// True while a tray host shows the items, such as KDE Plasma's panel or
/// GNOME's AppIndicator extension. Without one the tray icon shows nowhere.
pub async fn host_shows_items(bus: &gio::DBusConnection) -> bool {
    let answer = bus
        .call_future(
            Some(WATCHER),
            WATCHER_PATH,
            PROPERTIES,
            "Get",
            Some(&(WATCHER, "IsStatusNotifierHostRegistered").to_variant()),
            Some(&<(glib::Variant,)>::static_variant_type()),
            gio::DBusCallFlags::NO_AUTO_START,
            1000,
        )
        .await;
    answer
        .ok()
        .and_then(|answer| answer.child_value(0).as_variant())
        .and_then(|value| value.get::<bool>())
        .unwrap_or(false)
}

/// Registers the item with the watcher, and notes in `registered` whether
/// the watcher took it. The watcher may ask the item for its properties
/// before it answers, so the loop does not wait for the answer.
fn register(connection: &zbus::Connection, registered: &Rc<Cell<bool>>) {
    // A new watcher knows no item until it took this one.
    registered.set(false);
    let connection = connection.clone();
    let registered = Rc::clone(registered);
    glib::spawn_future_local(async move {
        let answer = connection
            .call_method(
                Some(WATCHER),
                WATCHER_PATH,
                Some(WATCHER),
                "RegisterStatusNotifierItem",
                &(ITEM_PATH,),
            )
            .await;
        match answer {
            Ok(_) => registered.set(true),
            Err(error) => eprintln!("typewhisper: the tray icon could not register: {error}"),
        }
    });
}

fn watcher_started(message: &Message) -> bool {
    let header = message.header();
    if header.message_type() != message::Type::Signal
        || header.member().map(|m| m.as_str()) != Some("NameOwnerChanged")
    {
        return false;
    }
    message
        .body()
        .deserialize::<(String, String, String)>()
        .is_ok_and(|(name, _, owner)| name == WATCHER && !owner.is_empty())
}

/// The item's state: the menu as the host last got it.
struct Item {
    menu: Menu,
    ids: Ids,
    layout: Node,
    revision: u32,
    /// The token the host gave for the next activation.
    token: Option<String>,
    idle: Vec<Pixmap>,
    recording: Vec<Pixmap>,
}

impl Item {
    fn new(menu: Menu) -> Self {
        let mut ids = Ids::default();
        let layout = dbusmenu::layout(&menu, &mut ids);
        Self {
            menu,
            ids,
            layout,
            revision: 1,
            token: None,
            idle: pixmaps(IDLE),
            recording: pixmaps(RECORDING),
        }
    }

    /// Takes a new state of the menu and tells the host what changed.
    async fn update(&mut self, connection: &zbus::Connection, menu: Menu) {
        if menu == self.menu {
            return;
        }
        let layout = dbusmenu::layout(&menu, &mut self.ids);
        let icon = menu.recording != self.menu.recording;
        let tooltip = menu.status != self.menu.status;
        self.menu = menu;
        if layout != self.layout {
            self.layout = layout;
            self.revision += 1;
            emit(
                connection,
                MENU_PATH,
                MENU,
                "LayoutUpdated",
                &(self.revision, 0i32),
            )
            .await;
        }
        if icon {
            emit(connection, ITEM_PATH, ITEM, "NewIcon", &()).await;
        }
        if tooltip {
            emit(connection, ITEM_PATH, ITEM, "NewToolTip", &()).await;
        }
    }

    /// Answers a method call to the item or its menu.
    async fn answer(
        &mut self,
        connection: &zbus::Connection,
        message: &Message,
        events: &async_channel::Sender<Event>,
    ) -> zbus::Result<()> {
        let header = message.header();
        if header.message_type() != message::Type::MethodCall {
            return Ok(());
        }
        let path = header.path().map(|p| p.as_str()).unwrap_or_default();
        let interface = header.interface().map(|i| i.as_str());
        let member = header.member().map(|m| m.as_str()).unwrap_or_default();
        let body = message.body();
        match (path, interface, member) {
            (ITEM_PATH | MENU_PATH, Some(INTROSPECTABLE), "Introspect") => {
                let xml = if path == ITEM_PATH {
                    ITEM_XML
                } else {
                    MENU_XML
                };
                connection.reply(&header, &(xml,)).await
            }
            (_, Some(PEER), "Ping") => connection.reply(&header, &()).await,
            (ITEM_PATH | MENU_PATH, Some(PROPERTIES), "Get") => {
                let (interface, name): (String, String) = body.deserialize()?;
                match self.properties(path, &interface).remove(name.as_str()) {
                    Some(value) => connection.reply(&header, &(value,)).await,
                    None => unknown(connection, &header, "UnknownProperty").await,
                }
            }
            (ITEM_PATH | MENU_PATH, Some(PROPERTIES), "GetAll") => {
                let (interface,): (String,) = body.deserialize()?;
                let properties = self.properties(path, &interface);
                connection.reply(&header, &(properties,)).await
            }
            (ITEM_PATH, Some(ITEM) | None, "Activate") => {
                let token = self.token.take();
                let _ = events.send(Event::Activate { token }).await;
                connection.reply(&header, &()).await
            }
            (ITEM_PATH, Some(ITEM) | None, "ProvideXdgActivationToken") => {
                let (token,): (String,) = body.deserialize()?;
                self.token = Some(token).filter(|t| !t.is_empty());
                connection.reply(&header, &()).await
            }
            // The host shows the menu itself; scrolling and the middle
            // button do nothing.
            (ITEM_PATH, Some(ITEM) | None, "ContextMenu" | "SecondaryActivate" | "Scroll") => {
                connection.reply(&header, &()).await
            }
            (MENU_PATH, Some(MENU) | None, "GetLayout") => {
                let (parent, depth, names): (i32, i32, Vec<String>) = body.deserialize()?;
                match self.layout.find(parent) {
                    Some(node) => {
                        let layout = wire(&node.layout(depth, &names));
                        connection.reply(&header, &(self.revision, layout)).await
                    }
                    None => unknown(connection, &header, "InvalidArgs").await,
                }
            }
            (MENU_PATH, Some(MENU) | None, "GetGroupProperties") => {
                let (ids, names): (Vec<i32>, Vec<String>) = body.deserialize()?;
                let found: Vec<(i32, HashMap<String, Variant<'static>>)> = ids
                    .iter()
                    .filter_map(|&id| self.layout.find(id))
                    .map(|node| (node.id, props(&node.props_named(&names))))
                    .collect();
                connection.reply(&header, &(found,)).await
            }
            (MENU_PATH, Some(MENU) | None, "GetProperty") => {
                let (id, name): (i32, String) = body.deserialize()?;
                let value = self
                    .layout
                    .find(id)
                    .and_then(|node| props(&node.props_named(&[name])).into_values().next());
                match value {
                    Some(value) => connection.reply(&header, &(value,)).await,
                    None => unknown(connection, &header, "InvalidArgs").await,
                }
            }
            (MENU_PATH, Some(MENU) | None, "Event") => {
                let (id, event, _, _): (i32, String, zbus::OwnedVariant, u32) =
                    body.deserialize()?;
                self.event(id, &event, events).await;
                connection.reply(&header, &()).await
            }
            (MENU_PATH, Some(MENU) | None, "EventGroup") => {
                let (group,): (Vec<(i32, String, zbus::OwnedVariant, u32)>,) =
                    body.deserialize()?;
                let mut missing = Vec::new();
                for (id, event, _, _) in group {
                    if self.layout.find(id).is_some() {
                        self.event(id, &event, events).await;
                    } else {
                        missing.push(id);
                    }
                }
                connection.reply(&header, &(missing,)).await
            }
            // The menu is always up to date, so it never needs an update
            // before it opens.
            (MENU_PATH, Some(MENU) | None, "AboutToShow") => {
                connection.reply(&header, &(false,)).await
            }
            (MENU_PATH, Some(MENU) | None, "AboutToShowGroup") => {
                connection
                    .reply(&header, &(Vec::<i32>::new(), Vec::<i32>::new()))
                    .await
            }
            _ => unknown(connection, &header, "UnknownMethod").await,
        }
    }

    /// A click on an entry goes to the app; the menu decides there whether
    /// it can be chosen.
    async fn event(&mut self, id: i32, event: &str, events: &async_channel::Sender<Event>) {
        if event != "clicked" {
            return;
        }
        if let Some(key) = self.ids.key(id) {
            let token = self.token.take();
            let chosen = Event::Chosen {
                id: key.to_owned(),
                token,
            };
            let _ = events.send(chosen).await;
        }
    }

    fn properties(&self, path: &str, interface: &str) -> HashMap<&'static str, Variant<'static>> {
        let mut properties = HashMap::new();
        if path == ITEM_PATH && interface == ITEM {
            let icon = if self.menu.recording {
                &self.recording
            } else {
                &self.idle
            };
            let tooltip = (
                String::new(),
                Vec::<Pixmap>::new(),
                "TypeWhisper".to_owned(),
                self.menu.status.clone(),
            );
            let menu = ObjectPath::try_from(MENU_PATH).expect("a valid path");
            properties.extend([
                ("Category", Variant::from("ApplicationStatus")),
                ("Id", Variant::from(APP_ID)),
                ("Title", Variant::from("TypeWhisper")),
                ("Status", Variant::from("Active")),
                ("WindowId", Variant::from(0i32)),
                ("IconName", Variant::from("")),
                ("IconPixmap", Variant::from(icon.clone())),
                ("OverlayIconName", Variant::from("")),
                ("OverlayIconPixmap", Variant::from(Vec::<Pixmap>::new())),
                ("AttentionIconName", Variant::from("")),
                ("AttentionIconPixmap", Variant::from(Vec::<Pixmap>::new())),
                ("AttentionMovieName", Variant::from("")),
                ("ToolTip", Variant::from(tooltip)),
                // A click on the icon opens the window, as on Windows.
                ("ItemIsMenu", Variant::from(false)),
                ("Menu", Variant::from(menu)),
                ("IconThemePath", Variant::from("")),
            ]);
        } else if path == MENU_PATH && interface == MENU {
            properties.extend([
                ("Version", Variant::from(3u32)),
                ("TextDirection", Variant::from("ltr")),
                ("Status", Variant::from("normal")),
                ("IconThemePath", Variant::from(Vec::<String>::new())),
            ]);
        }
        properties
    }
}

async fn emit(
    connection: &zbus::Connection,
    path: &str,
    interface: &str,
    name: &str,
    body: &(impl zbus::export::serde::Serialize + zbus::DynamicType),
) {
    let emitted = connection
        .emit_signal(None::<&str>, path, interface, name, body)
        .await;
    if let Err(error) = emitted {
        eprintln!("typewhisper: the tray icon could not send {name}: {error}");
    }
}

async fn unknown(
    connection: &zbus::Connection,
    header: &message::Header<'_>,
    error: &str,
) -> zbus::Result<()> {
    connection
        .reply_error(header, format!("org.freedesktop.DBus.Error.{error}"), &())
        .await
}

/// An entry with its submenu in the format's `(ia{sv}av)`.
type WireNode = (
    i32,
    HashMap<String, Variant<'static>>,
    Vec<Variant<'static>>,
);

fn wire(node: &Node) -> WireNode {
    let children = node
        .children
        .iter()
        .map(|child| Variant::from(wire(child)))
        .collect();
    (node.id, props(&node.props), children)
}

fn props(props: &[(&'static str, Prop)]) -> HashMap<String, Variant<'static>> {
    props
        .iter()
        .map(|(name, value)| {
            let value = match value {
                Prop::Str(text) => Variant::from(text.clone()),
                Prop::Bool(flag) => Variant::from(*flag),
                Prop::Int(number) => Variant::from(*number),
            };
            ((*name).to_owned(), value)
        })
        .collect()
}

/// An icon in one size: width, height and ARGB32 pixels in network byte
/// order, as the format has it.
type Pixmap = (i32, i32, Vec<u8>);

/// The app's blue, and the red of a dictation that records, which reads on
/// light and dark panels alike.
const IDLE: [u8; 3] = [0x00, 0x78, 0xd7];
const RECORDING: [u8; 3] = [0xda, 0x44, 0x53];
/// Hosts pick the size closest to their panel's, including for high
/// resolution screens.
const SIZES: [i32; 6] = [16, 22, 24, 32, 48, 64];
/// The five bars of `packaging/com.typewhisper.TypeWhisper.svg` in its
/// 1024-unit square: each a line from `top` to `bottom` at `x`, drawn
/// `RADIUS` wide on either side with round ends.
const BARS: [(f32, f32, f32); 5] = [
    (130.0, 386.0, 642.0),
    (322.0, 256.0, 770.0),
    (514.0, 128.0, 898.0),
    (706.0, 256.0, 770.0),
    (898.0, 386.0, 642.0),
];
const RADIUS: f32 = 64.0;
const UNITS: f32 = 1024.0;

fn pixmaps(color: [u8; 3]) -> Vec<Pixmap> {
    SIZES.iter().map(|&size| pixmap(size, color)).collect()
}

/// Draws the bars with smooth edges: each pixel's cover follows its distance
/// from the nearest bar's outline.
fn pixmap(size: i32, [red, green, blue]: [u8; 3]) -> Pixmap {
    let pixels_per_unit = size as f32 / UNITS;
    let mut data = Vec::with_capacity((size * size * 4) as usize);
    for row in 0..size {
        for column in 0..size {
            let x = (column as f32 + 0.5) / pixels_per_unit;
            let y = (row as f32 + 0.5) / pixels_per_unit;
            let distance = BARS
                .iter()
                .map(|&(bar_x, top, bottom)| {
                    let nearest_y = y.clamp(top, bottom);
                    (x - bar_x).hypot(y - nearest_y) - RADIUS
                })
                .fold(f32::INFINITY, f32::min);
            let cover = (0.5 - distance * pixels_per_unit).clamp(0.0, 1.0);
            let alpha = (cover * 255.0).round() as u8;
            data.extend_from_slice(&[alpha, red, green, blue]);
        }
    }
    (size, size, data)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn alpha(pixmap: &Pixmap, x: i32, y: i32) -> u8 {
        let (width, _, data) = pixmap;
        data[((y * width + x) * 4) as usize]
    }

    #[test]
    fn draws_the_bars_in_every_size() {
        let icons = pixmaps(RECORDING);
        assert_eq!(icons.len(), SIZES.len());
        for (size, icon) in SIZES.iter().zip(&icons) {
            assert_eq!((icon.0, icon.1), (*size, *size));
            assert_eq!(icon.2.len(), (size * size * 4) as usize);
        }
        let large = &icons[SIZES.len() - 1];
        // The middle of the middle bar is covered, the space between two
        // bars and the corners are not.
        assert_eq!(alpha(large, 32, 32), 255);
        assert_eq!(alpha(large, 26, 32), 0);
        assert_eq!(alpha(large, 0, 0), 0);
        // The outer bars are shorter than the middle one.
        assert_eq!(alpha(large, 8, 10), 0);
        assert_eq!(alpha(large, 32, 10), 255);
        let pixel = &large.2[((32 * 64 + 32) * 4) as usize..][..4];
        assert_eq!(pixel, [255, 0xda, 0x44, 0x53]);
    }

    #[test]
    fn writes_entries_in_the_wire_format() {
        let node = Node {
            id: 0,
            props: vec![("children-display", Prop::Str("submenu".into()))],
            children: vec![Node {
                id: 1,
                props: vec![
                    ("label", Prop::Str("Quit".into())),
                    ("enabled", Prop::Bool(false)),
                    ("toggle-state", Prop::Int(1)),
                ],
                children: Vec::new(),
            }],
        };
        let (id, props, children) = wire(&node);
        assert_eq!(id, 0);
        assert_eq!(props["children-display"], Variant::from("submenu"));
        assert_eq!(children.len(), 1);
        assert_eq!(zbus::DynamicType::signature(&children[0]).to_string(), "v");
        let Variant::Structure(child) = &children[0] else {
            panic!("a child is a structure in a variant");
        };
        assert_eq!(
            zbus::DynamicType::signature(child).to_string(),
            "(ia{sv}av)"
        );
        assert_eq!(
            <(u32, WireNode) as zbus::Type>::SIGNATURE.to_string(),
            "(u(ia{sv}av))"
        );
    }
}
