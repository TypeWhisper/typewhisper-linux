//! Typing, the clipboard and hotkeys in X11 sessions.
//!
//! X11 desktops such as Cinnamon, MATE and XFCE have no RemoteDesktop or
//! GlobalShortcuts portal, and X11 needs none: any client may own the
//! clipboard, fake key presses through the XTEST extension and grab keys on
//! the root window. So in an X11 session the app does these itself:
//!
//! - [`offer`] owns the `CLIPBOARD` selection and answers the requests for
//!   it from a thread of its own, until another client takes it over.
//! - [`snapshot`] reads every type the clipboard holds, to restore it after a
//!   paste, as the portal and data-control paths do.
//! - [`press_paste`] presses Ctrl+V or Ctrl+Shift+V through XTEST.
//! - [`Grabs`] grabs the hotkeys' keys and reports their presses and releases.
//!
//! The calls block; [`unblock`] runs them off the main thread.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use x11rb::connection::{Connection, RequestConnection};
use x11rb::errors::ReplyError;
use x11rb::protocol::xkb::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{
    self, Atom, AtomEnum, ClientMessageEvent, ConnectionExt as _, CreateWindowAux, EventMask,
    GrabMode, ModMask, PropMode, SelectionNotifyEvent, Window, WindowClass,
};
use x11rb::protocol::xtest::ConnectionExt as _;
use x11rb::protocol::{ErrorKind, Event};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;
use x11rb::{CURRENT_TIME, NONE};

use crate::insert::PasteKeys;
use crate::shortcuts::{Binding, NewBinding, RepeatFilter, ShortcutEvent, Signal};

const XK_CONTROL_L: u32 = 0xffe3;
const XK_SHIFT_L: u32 = 0xffe1;
const XK_V: u32 = 0x76;
const XK_RETURN: u32 = 0xff0d;
/// Gap between the faked key events, as the portal path keeps.
const KEY_GAP: Duration = Duration::from_millis(20);
/// How long a poll waits before it looks again.
const POLL: Duration = Duration::from_millis(5);
/// Clipboard types that are no content, which a snapshot leaves out.
const NOT_CONTENT: &[&str] = &[
    "TARGETS",
    "TIMESTAMP",
    "MULTIPLE",
    "SAVE_TARGETS",
    "DELETE",
    "INSERT_SELECTION",
    "INSERT_PROPERTY",
];

/// Whether the app runs in an X11 session: an X display and no Wayland one.
/// Inside Flatpak, `--socket=fallback-x11` gives the X display only there.
/// GTK also finds a compositor at `$XDG_RUNTIME_DIR/wayland-0` without
/// `WAYLAND_DISPLAY`, and the X display is then Xwayland's, so that socket
/// rules X11 out too.
pub fn is_session() -> bool {
    let var = |name| std::env::var_os(name).filter(|v| !v.is_empty());
    let default_socket = var("XDG_RUNTIME_DIR")
        .map(|dir| std::path::Path::new(&dir).join("wayland-0"))
        .is_some_and(|socket| socket.exists());
    var("DISPLAY").is_some()
        && var("WAYLAND_DISPLAY").is_none()
        && var("XDG_SESSION_TYPE").is_none_or(|t| t != "wayland")
        && !default_socket
}

/// Runs the blocking `work` on a thread of its own and waits for it.
pub async fn unblock<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    let (sender, receiver) = async_channel::bounded(1);
    std::thread::spawn(move || {
        let _ = sender.send_blocking(work());
    });
    receiver
        .recv()
        .await
        .expect("the worker thread sends its result")
}

fn connect() -> Result<(RustConnection, Window), String> {
    let (connection, screen) =
        x11rb::connect(None).map_err(|e| format!("no connection to the X server: {e}"))?;
    let root = connection
        .setup()
        .roots
        .get(screen)
        .ok_or("the X server has no such screen")?
        .root;
    Ok((connection, root))
}

fn failed(error: impl std::fmt::Display) -> String {
    error.to_string()
}

fn intern(connection: &RustConnection, name: &str) -> Result<Atom, String> {
    Ok(connection
        .intern_atom(false, name.as_bytes())
        .map_err(failed)?
        .reply()
        .map_err(failed)?
        .atom)
}

/// A window of the app's own that never shows, to own the clipboard, receive
/// a selection or wake a thread.
fn hidden_window(connection: &RustConnection, root: Window) -> Result<Window, String> {
    let window = connection.generate_id().map_err(failed)?;
    connection
        .create_window(
            x11rb::COPY_DEPTH_FROM_PARENT,
            window,
            root,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_ONLY,
            x11rb::COPY_FROM_PARENT,
            &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
        )
        .map_err(failed)?
        .check()
        .map_err(failed)?;
    Ok(window)
}

// The keyboard

/// The keysyms of each keycode, as the X server maps them.
struct Keymap {
    first: u8,
    per_keycode: usize,
    keysyms: Vec<u32>,
}

impl Keymap {
    fn read(connection: &RustConnection) -> Result<Self, String> {
        let setup = connection.setup();
        let (first, last) = (setup.min_keycode, setup.max_keycode);
        let reply = connection
            .get_keyboard_mapping(first, last - first + 1)
            .map_err(failed)?
            .reply()
            .map_err(failed)?;
        Ok(Self {
            first,
            per_keycode: usize::from(reply.keysyms_per_keycode).max(1),
            keysyms: reply.keysyms,
        })
    }

    /// The keycode that types `keysym`, preferring one that types it without
    /// Shift or another level. A Latin letter that the layout lacks, as a
    /// Cyrillic or Greek one does, is the key in its place on a US keyboard,
    /// which apps take for the letter in shortcuts.
    fn keycode(&self, keysym: u32) -> Option<u8> {
        (0..self.per_keycode)
            .find_map(|level| {
                self.keysyms
                    .chunks(self.per_keycode)
                    .position(|syms| syms.get(level) == Some(&keysym))
                    .and_then(|index| u8::try_from(usize::from(self.first) + index).ok())
            })
            .or_else(|| us_letter_keycode(keysym))
    }
}

/// The X keycode of a letter key on a US keyboard (evdev code + 8).
fn us_letter_keycode(keysym: u32) -> Option<u8> {
    const ROWS: [(&str, u8); 3] = [("qwertyuiop", 24), ("asdfghjkl", 38), ("zxcvbnm", 52)];
    let letter = char::from_u32(keysym)?.to_ascii_lowercase();
    ROWS.iter().find_map(|(row, first)| {
        let index = row.find(letter)?;
        Some(first + u8::try_from(index).ok()?)
    })
}

/// Presses the paste keys in the focused window through XTEST.
pub fn press_paste(keys: PasteKeys) -> Result<(), String> {
    let mut held = vec![XK_CONTROL_L];
    if keys == PasteKeys::ControlShiftV {
        held.push(XK_SHIFT_L);
    }
    press(&held, XK_V)
}

/// Presses Return in the focused window through XTEST, as a workflow asks
/// for after its text.
pub fn press_return() -> Result<(), String> {
    press(&[], XK_RETURN)
}

/// Presses the keysym `last` with the keysyms `held` down, in order.
fn press(held: &[u32], last: u32) -> Result<(), String> {
    let (connection, root) = connect()?;
    connection
        .extension_information(x11rb::protocol::xtest::X11_EXTENSION_NAME)
        .map_err(failed)?
        .ok_or("the X server has no XTEST extension")?;
    let keymap = Keymap::read(&connection)?;
    let key = |keysym| {
        keymap
            .keycode(keysym)
            .ok_or_else(|| format!("no key for keysym {keysym:#x}"))
    };
    let held = held
        .iter()
        .map(|&keysym| key(keysym))
        .collect::<Result<Vec<_>, _>>()?;
    let last = key(last)?;
    let fake = |kind: u8, keycode: u8| -> Result<(), String> {
        connection
            .xtest_fake_input(kind, keycode, CURRENT_TIME, root, 0, 0, 0)
            .map_err(failed)?;
        connection.flush().map_err(failed)?;
        std::thread::sleep(KEY_GAP);
        Ok(())
    };
    let mut down = Vec::new();
    let pressed = held.iter().chain([&last]).try_for_each(|&keycode| {
        fake(xproto::KEY_PRESS_EVENT, keycode)?;
        down.push(keycode);
        Ok::<(), String>(())
    });
    // Every key that went down goes up again, also after an error, so that
    // no Ctrl or Shift stays held for the user.
    let released = down
        .iter()
        .rev()
        .map(|&keycode| fake(xproto::KEY_RELEASE_EVENT, keycode))
        .fold(Ok(()), Result::and);
    pressed.and(released)?;
    // A round trip, so the server has handled the keys before the caller goes on.
    connection
        .get_input_focus()
        .map_err(failed)?
        .reply()
        .map_err(failed)?;
    Ok(())
}

// The clipboard

/// One type the clipboard holds: what a requestor asks for (`target`), the
/// type and format of the answer, and the answer itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    target: Atom,
    type_: Atom,
    format: u8,
    data: Vec<u8>,
}

/// What the clipboard held before a paste. Empty when nobody owned it.
pub type Snapshot = Vec<Item>;

/// The text types the app offers, as GTK and Qt ask for them.
fn text_items(server: &Server, text: &str) -> Vec<Item> {
    let atoms = &server.atoms;
    let utf8 = |target| Item {
        target,
        type_: atoms.utf8_string,
        format: 8,
        data: text.as_bytes().to_vec(),
    };
    let mut items = vec![
        utf8(atoms.utf8_string),
        Item {
            target: atoms.text_plain_utf8,
            type_: atoms.text_plain_utf8,
            format: 8,
            data: text.as_bytes().to_vec(),
        },
        utf8(atoms.text),
    ];
    // STRING is Latin-1; text beyond it goes as UTF8_STRING only.
    let latin1: Option<Vec<u8>> = text.chars().map(|c| u8::try_from(c).ok()).collect();
    if let Some(latin1) = latin1 {
        items.push(Item {
            target: AtomEnum::STRING.into(),
            type_: AtomEnum::STRING.into(),
            format: 8,
            data: latin1.clone(),
        });
        items.push(Item {
            target: atoms.text_plain,
            type_: atoms.text_plain,
            format: 8,
            data: latin1,
        });
    }
    items
}

struct Atoms {
    clipboard: Atom,
    targets: Atom,
    timestamp: Atom,
    incr: Atom,
    utf8_string: Atom,
    text: Atom,
    text_plain: Atom,
    text_plain_utf8: Atom,
    snapshot: Atom,
}

impl Atoms {
    fn intern(connection: &RustConnection) -> Result<Self, String> {
        Ok(Self {
            clipboard: intern(connection, "CLIPBOARD")?,
            targets: intern(connection, "TARGETS")?,
            timestamp: intern(connection, "TIMESTAMP")?,
            incr: intern(connection, "INCR")?,
            utf8_string: intern(connection, "UTF8_STRING")?,
            text: intern(connection, "TEXT")?,
            text_plain: intern(connection, "text/plain")?,
            text_plain_utf8: intern(connection, "text/plain;charset=utf-8")?,
            snapshot: intern(connection, "TYPEWHISPER_SNAPSHOT")?,
        })
    }
}

/// What the app offers on the clipboard while it owns it.
#[derive(Default)]
struct Offer {
    items: Vec<Item>,
    /// Counts the offers, so that a caller knows whether its own still stands.
    generation: u64,
    /// When the app took the clipboard; zero while it does not own it.
    since: u32,
}

/// The connection that owns the clipboard for the app, and the thread that
/// answers for it. One for the whole app, started on first use.
struct Server {
    connection: RustConnection,
    window: Window,
    atoms: Atoms,
    offer: Mutex<Offer>,
    /// The content requests answered for the app in front, to tell whether a
    /// paste fetched the text.
    served: AtomicU64,
    /// The client of the focused window, by the base of its resource IDs, whose
    /// requests count as `served`; 0 counts every requestor.
    focus_client: AtomicU32,
    /// The time of the last change to the server's window, for timestamps.
    time: Mutex<(u64, u32)>,
    time_changed: Condvar,
}

/// The running server. A server whose connection broke is replaced on the
/// next use, and a failed start is tried again then.
static SERVER: Mutex<Option<Arc<Server>>> = Mutex::new(None);

fn server() -> Result<Arc<Server>, String> {
    let mut current = lock(&SERVER);
    if let Some(server) = current.as_ref() {
        return Ok(Arc::clone(server));
    }
    let (connection, root) = connect()?;
    let window = hidden_window(&connection, root)?;
    let atoms = Atoms::intern(&connection)?;
    let server = Arc::new(Server {
        connection,
        window,
        atoms,
        offer: Mutex::default(),
        served: AtomicU64::new(0),
        focus_client: AtomicU32::new(0),
        time: Mutex::default(),
        time_changed: Condvar::new(),
    });
    let serving = Arc::clone(&server);
    std::thread::Builder::new()
        .name("x11-clipboard".into())
        .spawn(move || {
            serving.serve();
            let mut current = lock(&SERVER);
            if current.as_ref().is_some_and(|s| Arc::ptr_eq(s, &serving)) {
                *current = None;
            }
        })
        .map_err(failed)?;
    *current = Some(Arc::clone(&server));
    Ok(server)
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Server {
    fn serve(&self) {
        while let Ok(event) = self.connection.wait_for_event() {
            match event {
                Event::SelectionRequest(request) => {
                    let _ = self.answer(&request);
                }
                Event::SelectionClear(clear) if clear.selection == self.atoms.clipboard => {
                    let mut offer = lock(&self.offer);
                    // A clear from before the app took the clipboard again is old news.
                    if clear.time == CURRENT_TIME || clear.time >= offer.since {
                        offer.items.clear();
                        offer.since = 0;
                    }
                }
                Event::PropertyNotify(change) if change.window == self.window => {
                    let mut time = lock(&self.time);
                    *time = (time.0 + 1, change.time);
                    self.time_changed.notify_all();
                }
                _ => {}
            }
        }
    }

    /// The server's time now, from a change to the app's window: the
    /// timestamp ICCCM wants for taking a selection.
    fn now(&self) -> Result<u32, String> {
        let seen = lock(&self.time).0;
        self.connection
            .change_property8(
                PropMode::APPEND,
                self.window,
                self.atoms.timestamp,
                AtomEnum::INTEGER,
                &[],
            )
            .map_err(failed)?;
        self.connection.flush().map_err(failed)?;
        let time = lock(&self.time);
        let (time, timeout) = self
            .time_changed
            .wait_timeout_while(time, Duration::from_secs(1), |t| t.0 == seen)
            .unwrap_or_else(PoisonError::into_inner);
        if timeout.timed_out() {
            return Err("the X server did not answer".into());
        }
        Ok(time.1)
    }

    /// Takes the clipboard with `items` on offer, but with `replacing` only
    /// while the offer of that number still stands. Returns the new offer's
    /// number, or `None` when another app took the clipboard meanwhile.
    fn take(&self, items: Vec<Item>, replacing: Option<u64>) -> Result<Option<u64>, String> {
        let time = self.now()?;
        let generation = {
            let mut offer = lock(&self.offer);
            if let Some(replacing) = replacing
                && (offer.generation != replacing || offer.since == 0)
            {
                return Ok(None);
            }
            offer.items = items;
            offer.generation += 1;
            offer.since = time;
            offer.generation
        };
        self.connection
            .set_selection_owner(self.window, self.atoms.clipboard, time)
            .map_err(failed)?;
        let owner = self
            .connection
            .get_selection_owner(self.atoms.clipboard)
            .map_err(failed)?
            .reply()
            .map_err(failed)?
            .owner;
        if owner != self.window {
            lock(&self.offer).since = 0;
            return Err("another app keeps the clipboard".into());
        }
        Ok(Some(generation))
    }

    /// Whether the offer numbered `generation` still stands.
    fn holds(&self, generation: u64) -> bool {
        let offer = lock(&self.offer);
        offer.generation == generation && offer.since != 0
    }

    /// Answers a request for the clipboard and tells the requestor.
    fn answer(&self, request: &xproto::SelectionRequestEvent) -> Result<(), String> {
        // Old clients name no property; then the target is the property.
        let property = if request.property == NONE {
            request.target
        } else {
            request.property
        };
        let answered = (|| {
            let offer = lock(&self.offer);
            if request.selection != self.atoms.clipboard
                || offer.since == 0
                || (request.time != CURRENT_TIME && request.time < offer.since)
            {
                return Ok(false);
            }
            let connection = &self.connection;
            if request.target == self.atoms.targets {
                let mut targets = vec![self.atoms.targets, self.atoms.timestamp];
                targets.extend(offer.items.iter().map(|item| item.target));
                connection
                    .change_property32(
                        PropMode::REPLACE,
                        request.requestor,
                        property,
                        AtomEnum::ATOM,
                        &targets,
                    )
                    .map_err(failed)?;
                return Ok(true);
            }
            if request.target == self.atoms.timestamp {
                connection
                    .change_property32(
                        PropMode::REPLACE,
                        request.requestor,
                        property,
                        AtomEnum::INTEGER,
                        &[offer.since],
                    )
                    .map_err(failed)?;
                return Ok(true);
            }
            let Some(item) = offer.items.iter().find(|i| i.target == request.target) else {
                return Ok(false);
            };
            // Larger content would need the INCR protocol; such content is not
            // offered (see `snapshot`), and dictated text is far smaller.
            if item.data.len() > max_property_bytes(connection) {
                return Ok(false);
            }
            let unit = usize::from(item.format / 8).max(1);
            connection
                .change_property(
                    PropMode::REPLACE,
                    request.requestor,
                    property,
                    item.type_,
                    item.format,
                    u32::try_from(item.data.len() / unit).map_err(failed)?,
                    &item.data,
                )
                .map_err(failed)?;
            let focus = self.focus_client.load(Ordering::Acquire);
            if focus == 0 || client(connection, request.requestor) == focus {
                self.served.fetch_add(1, Ordering::AcqRel);
            }
            Ok::<bool, String>(true)
        })()?;
        let notify = SelectionNotifyEvent {
            response_type: xproto::SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time: request.time,
            requestor: request.requestor,
            selection: request.selection,
            target: request.target,
            property: if answered { property } else { NONE },
        };
        self.connection
            .send_event(false, request.requestor, EventMask::NO_EVENT, notify)
            .map_err(failed)?;
        self.connection.flush().map_err(failed)?;
        Ok(())
    }
}

/// The client that created `window`: the base its resource IDs share.
fn client(connection: &RustConnection, window: Window) -> u32 {
    window & !connection.setup().resource_id_mask
}

/// The most bytes one request can carry, with room for the request header.
fn max_property_bytes(connection: &RustConnection) -> usize {
    connection.maximum_request_bytes().saturating_sub(64)
}

/// Owns the clipboard with `text` on offer. Returns the offer's number for
/// [`still_offered`].
pub fn offer(text: &str) -> Result<u64, String> {
    let server = server()?;
    let items = text_items(&server, text);
    server
        .take(items, None)?
        .ok_or_else(|| "another app keeps the clipboard".into())
}

/// Whether the app still owns the clipboard with the offer numbered
/// `generation`, so that no other app copied something since.
pub fn still_offered(generation: u64) -> bool {
    server().is_ok_and(|server| server.holds(generation))
}

/// How many content requests of the app in front the app has answered.
pub fn served() -> u64 {
    server().map_or(0, |server| server.served.load(Ordering::Acquire))
}

/// Counts only the requests of the app that has the focus now, for a paste
/// into it: a clipboard manager that fetches every new content would
/// otherwise count as the paste. Returns [`served`] as it stands.
pub fn watch_focus() -> u64 {
    let Ok(server) = server() else {
        return 0;
    };
    let focus = server
        .connection
        .get_input_focus()
        .ok()
        .and_then(|cookie| cookie.reply().ok())
        .map(|reply| reply.focus)
        // None and PointerRoot name no window.
        .filter(|&focus| focus > 1)
        .map_or(0, |focus| client(&server.connection, focus));
    server.focus_client.store(focus, Ordering::Release);
    server.served.load(Ordering::Acquire)
}

/// Puts `saved` back on the clipboard, or empties it when it held nothing,
/// provided the offer numbered `generation` still stands.
pub fn restore(saved: Snapshot, generation: u64) -> Result<(), String> {
    let server = server()?;
    server.focus_client.store(0, Ordering::Release);
    if saved.is_empty() {
        let time = server.now()?;
        {
            let mut offer = lock(&server.offer);
            if offer.generation != generation || offer.since == 0 {
                return Ok(());
            }
            offer.since = 0;
        }
        server
            .connection
            .set_selection_owner(NONE, server.atoms.clipboard, time)
            .map_err(failed)?;
        server.connection.flush().map_err(failed)?;
        return Ok(());
    }
    server.take(saved, Some(generation)).map(drop)
}

/// Reads every type the clipboard holds, `None` when that is more than
/// `limit` bytes, or a type cannot be read in one piece within `timeout`;
/// then nothing is restored.
pub fn snapshot(limit: u64, timeout: Duration) -> Option<Snapshot> {
    let (connection, root) = connect().ok()?;
    let atoms = Atoms::intern(&connection).ok()?;
    let window = hidden_window(&connection, root).ok()?;
    let owner = connection
        .get_selection_owner(atoms.clipboard)
        .ok()?
        .reply()
        .ok()?
        .owner;
    if owner == NONE {
        return Some(Vec::new());
    }
    let convert = |target: Atom| -> Option<Option<(Atom, u8, Vec<u8>)>> {
        connection
            .convert_selection(
                window,
                atoms.clipboard,
                target,
                atoms.snapshot,
                CURRENT_TIME,
            )
            .ok()?;
        connection.flush().ok()?;
        let deadline = Instant::now() + timeout;
        loop {
            match connection.poll_for_event().ok()? {
                Some(Event::SelectionNotify(notify)) if notify.target == target => {
                    if notify.property == NONE {
                        return Some(None);
                    }
                    let reply = connection
                        .get_property(true, window, atoms.snapshot, AtomEnum::ANY, 0, u32::MAX / 4)
                        .ok()?
                        .reply()
                        .ok()?;
                    // Too large to come in one piece: not preserved.
                    if reply.type_ == atoms.incr || reply.bytes_after > 0 {
                        return None;
                    }
                    return Some(Some((reply.type_, reply.format, reply.value)));
                }
                Some(_) => {}
                None if Instant::now() >= deadline => return None,
                None => std::thread::sleep(POLL),
            }
        }
    };
    let (_, _, list) = convert(atoms.targets)??;
    let not_content: HashSet<Atom> = NOT_CONTENT
        .iter()
        .filter_map(|name| intern(&connection, name).ok())
        .collect();
    let targets: Vec<Atom> = list
        .as_chunks::<4>()
        .0
        .iter()
        .map(|bytes| u32::from_ne_bytes(*bytes))
        .filter(|target| !not_content.contains(target))
        .collect();
    let mut items = Vec::new();
    let mut total = 0u64;
    for target in targets {
        // A type the owner turns down is left out, as it could not be pasted either.
        let Some((type_, format, data)) = convert(target)? else {
            continue;
        };
        total += data.len() as u64;
        if total > limit || data.len() > max_property_bytes(&connection) {
            return None;
        }
        items.push(Item {
            target,
            type_,
            format,
            data,
        });
    }
    let _ = connection.destroy_window(window);
    let _ = connection.flush();
    Some(items)
}

// Hotkeys

/// The modifiers a binding can ask for, by their XDG shortcut names.
fn modifier(name: &str) -> Option<ModMask> {
    match name.to_ascii_uppercase().as_str() {
        "CTRL" | "CONTROL" => Some(ModMask::CONTROL),
        "ALT" => Some(ModMask::M1),
        "SHIFT" => Some(ModMask::SHIFT),
        "LOGO" | "SUPER" | "META" => Some(ModMask::M4),
        _ => None,
    }
}

/// The keysym of a key in a trigger, such as `d`, `Escape` or `F9`.
fn keysym(name: &str) -> Option<u32> {
    let mut chars = name.chars();
    if let (Some(c), None) = (chars.next(), chars.next()) {
        let c = c.to_ascii_lowercase();
        if c.is_ascii_graphic() {
            return Some(u32::from(c));
        }
    }
    if let Some(n) = name.strip_prefix('F').and_then(|n| n.parse::<u32>().ok())
        && (1..=24).contains(&n)
    {
        return Some(0xffbe + n - 1);
    }
    Some(match name {
        "Escape" | "Esc" => 0xff1b,
        "Pause" => 0xff13,
        "space" | "Space" => 0x20,
        "Return" | "Enter" => 0xff0d,
        "Tab" => 0xff09,
        "Insert" => 0xff63,
        "Home" => 0xff50,
        "End" => 0xff57,
        "Print" => 0xff61,
        "Scroll_Lock" | "ScrollLock" => 0xff14,
        _ => return None,
    })
}

/// A trigger in the XDG shortcuts format, such as `CTRL+ALT+d`: its
/// modifiers, its key's keysym and how the app shows it, `Ctrl+Alt+D`.
fn parse_trigger(trigger: &str) -> Option<(ModMask, u32, String)> {
    let mut parts: Vec<&str> = trigger.split('+').collect();
    let key = parts.pop()?;
    let mut modifiers = ModMask::from(0u16);
    let mut shown = Vec::new();
    for part in parts {
        let mask = modifier(part)?;
        modifiers |= mask;
        shown.push(match mask {
            ModMask::CONTROL => "Ctrl",
            ModMask::M1 => "Alt",
            ModMask::SHIFT => "Shift",
            _ => "Meta",
        });
    }
    let sym = keysym(key)?;
    let key_shown = match key {
        "Escape" => "Esc".to_owned(),
        k if k.chars().count() == 1 => k.to_uppercase(),
        k => k.to_owned(),
    };
    shown.push(&key_shown);
    Some((modifiers, sym, shown.join("+")))
}

/// Caps Lock and Num Lock, which a grab ignores.
fn lock_variants() -> [ModMask; 4] {
    let none = ModMask::from(0u16);
    [
        none,
        ModMask::LOCK,
        ModMask::M2,
        ModMask::LOCK | ModMask::M2,
    ]
}

/// A grabbed key: its keycode, modifiers and the shortcut it belongs to.
struct Grab {
    keycode: u8,
    modifiers: ModMask,
    id: String,
}

/// The hotkeys' keys, grabbed on the root window. They stay taken until
/// [`Grabs::close`] or until the value is dropped.
pub struct Grabs {
    session: u64,
    connection: Arc<RustConnection>,
    root: Window,
    window: Window,
    grabs: Vec<(u8, ModMask)>,
    bindings: Vec<Binding>,
    taken: Vec<String>,
    closed: AtomicBool,
}

/// How grabbing one key went.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GrabResult {
    Grabbed,
    /// Another client, often the window manager, holds the key.
    Taken,
    Failed,
}

impl Grabs {
    /// Grabs the suggested keys of `shortcuts`. A shortcut without one, or
    /// whose key another app holds, gets no key; [`Grabs::taken`] names the
    /// keys other apps hold. Returns the bindings and the presses and
    /// releases.
    pub fn bind(
        shortcuts: &[NewBinding],
    ) -> Result<(Self, Vec<Binding>, async_channel::Receiver<Signal>), String> {
        let (connection, root) = connect()?;
        let window = hidden_window(&connection, root)?;
        // Without this, a held key repeats as releases and presses, which
        // would end push-to-talk at once.
        if connection
            .extension_information(xkb::X11_EXTENSION_NAME)
            .map_err(failed)?
            .is_some()
        {
            connection
                .xkb_use_extension(1, 0)
                .map_err(failed)?
                .reply()
                .map_err(failed)?;
            connection
                .xkb_per_client_flags(
                    xkb::ID::USE_CORE_KBD.into(),
                    xkb::PerClientFlag::DETECTABLE_AUTO_REPEAT,
                    xkb::PerClientFlag::DETECTABLE_AUTO_REPEAT,
                    xkb::BoolCtrl::from(0u32),
                    xkb::BoolCtrl::from(0u32),
                    xkb::BoolCtrl::from(0u32),
                )
                .map_err(failed)?
                .reply()
                .map_err(failed)?;
        }
        let keymap = Keymap::read(&connection)?;
        let mut grabs = Vec::new();
        let mut taken = Vec::new();
        let mut held_elsewhere = Vec::new();
        let mut bindings = Vec::new();
        for shortcut in shortcuts {
            let parsed = shortcut
                .trigger
                .and_then(parse_trigger)
                .and_then(|(modifiers, sym, shown)| Some((modifiers, keymap.keycode(sym)?, shown)));
            let mut description = String::new();
            if parsed.is_none()
                && let Some(trigger) = shortcut.trigger
            {
                eprintln!(
                    "typewhisper: no key for {trigger} in this keyboard layout, {} gets no key",
                    shortcut.id
                );
            }
            if let Some((modifiers, keycode, shown)) = parsed {
                let mut grabbed = Vec::new();
                let mut result = GrabResult::Grabbed;
                for lock in lock_variants() {
                    let checked = connection
                        .grab_key(
                            false,
                            root,
                            modifiers | lock,
                            keycode,
                            GrabMode::ASYNC,
                            GrabMode::ASYNC,
                        )
                        .map(|cookie| cookie.check());
                    result = match checked {
                        Ok(Ok(())) => GrabResult::Grabbed,
                        Ok(Err(ReplyError::X11Error(error)))
                            if error.error_kind == ErrorKind::Access =>
                        {
                            GrabResult::Taken
                        }
                        _ => GrabResult::Failed,
                    };
                    if result != GrabResult::Grabbed {
                        break;
                    }
                    grabbed.push((keycode, modifiers | lock));
                }
                if result == GrabResult::Grabbed {
                    description = shown;
                    taken.extend(grabbed);
                    grabs.push(Grab {
                        keycode,
                        modifiers,
                        id: shortcut.id.clone(),
                    });
                } else {
                    // Another app holds the key: give back what was taken.
                    for (keycode, modifiers) in grabbed {
                        let _ = connection.ungrab_key(keycode, root, modifiers);
                    }
                    if result == GrabResult::Taken {
                        eprintln!(
                            "typewhisper: {} is taken by another app, {} gets no key",
                            shown, shortcut.id
                        );
                        if !held_elsewhere.contains(&shown) {
                            held_elsewhere.push(shown);
                        }
                    } else {
                        eprintln!(
                            "typewhisper: the X server did not grab {}, {} gets no key",
                            shown, shortcut.id
                        );
                    }
                }
            }
            bindings.push(Binding {
                id: shortcut.id.clone(),
                trigger_description: description,
            });
        }
        connection.flush().map_err(failed)?;
        let connection = Arc::new(connection);
        let (sender, receiver) = async_channel::unbounded();
        let session = NEXT_SESSION.fetch_add(1, Ordering::Relaxed);
        lock(&BARE_KEYS).extend(
            grabs
                .iter()
                .filter(|grab| u16::from(grab.modifiers) == 0)
                .map(|grab| BareKey {
                    session,
                    keycode: grab.keycode,
                    id: grab.id.clone(),
                    signals: sender.clone(),
                }),
        );
        let listening = Arc::clone(&connection);
        std::thread::Builder::new()
            .name("x11-hotkeys".into())
            .spawn(move || listen(&listening, session, window, &grabs, &sender))
            .map_err(failed)?;
        let this = Self {
            session,
            connection,
            root,
            window,
            grabs: taken,
            bindings: bindings.clone(),
            taken: held_elsewhere,
            closed: AtomicBool::new(false),
        };
        Ok((this, bindings, receiver))
    }

    /// The keys as they were grabbed.
    pub fn bindings(&self) -> Vec<Binding> {
        self.bindings.clone()
    }

    /// The keys, as the app shows them, that another app or the window
    /// manager held, so their shortcuts got none.
    pub fn taken(&self) -> &[String] {
        &self.taken
    }

    /// Gives the keys back and ends the listening thread.
    pub fn close(&self) {
        if self.closed.swap(true, Ordering::AcqRel) {
            return;
        }
        lock(&BARE_KEYS).retain(|key| key.session != self.session);
        for &(keycode, modifiers) in &self.grabs {
            let _ = self.connection.ungrab_key(keycode, self.root, modifiers);
        }
        let wake = ClientMessageEvent::new(32, self.window, AtomEnum::NOTICE, [0u32; 5]);
        let _ = self
            .connection
            .send_event(false, self.window, EventMask::NO_EVENT, wake);
        // A round trip, so the keys are free before a new session grabs them.
        let _ = self
            .connection
            .get_input_focus()
            .map(|cookie| cookie.reply());
    }
}

impl Drop for Grabs {
    fn drop(&mut self) {
        self.close();
    }
}

/// A key grabbed without modifiers, such as Esc, by session.
struct BareKey {
    session: u64,
    keycode: u8,
    id: String,
    signals: async_channel::Sender<Signal>,
}

static NEXT_SESSION: AtomicU64 = AtomicU64::new(0);
/// While a session's key is held, X sends that session every key, so Esc
/// pressed during push-to-talk reaches the hotkeys' session, not the one that
/// grabbed Esc. Sessions hand such keys on through this list.
static BARE_KEYS: Mutex<Vec<BareKey>> = Mutex::new(Vec::new());

/// Hands a key that another session grabbed without modifiers on to it.
fn hand_on(session: u64, keycode: u8, event: ShortcutEvent) {
    for key in lock(&BARE_KEYS).iter() {
        if key.session != session && key.keycode == keycode {
            let _ = key.signals.try_send(Signal::Key(key.id.clone(), event));
        }
    }
}

/// Reports the grabbed keys going down and up, until [`Grabs::close`].
fn listen(
    connection: &RustConnection,
    session: u64,
    window: Window,
    grabs: &[Grab],
    signals: &async_channel::Sender<Signal>,
) {
    let mut repeats = RepeatFilter::default();
    let mut held: Vec<(u8, String)> = Vec::new();
    let ignored = u16::from(ModMask::LOCK | ModMask::M2);
    while let Ok(event) = connection.wait_for_event() {
        let signal = match event {
            Event::KeyPress(press) => {
                let state = u16::from(press.state) & !ignored & 0xff;
                let grab = grabs
                    .iter()
                    .find(|g| g.keycode == press.detail && u16::from(g.modifiers) == state);
                if grab.is_none() {
                    hand_on(session, press.detail, ShortcutEvent::Pressed);
                }
                grab.and_then(|grab| {
                    if !held.iter().any(|(k, _)| *k == grab.keycode) {
                        held.push((grab.keycode, grab.id.clone()));
                    }
                    repeats
                        .filter(&grab.id, true)
                        .map(|event| Signal::Key(grab.id.clone(), event))
                })
            }
            // A release counts whatever modifiers went up first.
            Event::KeyRelease(release) => {
                let index = held
                    .iter()
                    .position(|(keycode, _)| *keycode == release.detail);
                if index.is_none() {
                    hand_on(session, release.detail, ShortcutEvent::Released);
                }
                index.map(|index| held.remove(index).1).and_then(|id| {
                    repeats
                        .filter(&id, false)
                        .map(|event| Signal::Key(id, event))
                })
            }
            Event::ClientMessage(message) if message.window == window => break,
            _ => None,
        };
        if let Some(signal) = signal
            && signals.send_blocking(signal).is_err()
        {
            break;
        }
    }
    let _ = connection.destroy_window(window);
    let _ = connection.flush();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_xdg_triggers() {
        let (modifiers, sym, shown) = parse_trigger("CTRL+ALT+d").unwrap();
        assert_eq!(modifiers, ModMask::CONTROL | ModMask::M1);
        assert_eq!(sym, u32::from(b'd'));
        assert_eq!(shown, "Ctrl+Alt+D");
        let (modifiers, sym, shown) = parse_trigger("Escape").unwrap();
        assert_eq!(u16::from(modifiers), 0);
        assert_eq!(sym, 0xff1b);
        assert_eq!(shown, "Esc");
        assert_eq!(parse_trigger("SHIFT+F9").unwrap().1, 0xffc6);
        assert!(parse_trigger("HYPER+d").is_none());
        assert!(parse_trigger("CTRL+Nonsense").is_none());
    }

    #[test]
    fn finds_the_keycode_of_the_lowest_level() {
        // Keycodes 10 to 12, two levels each: v/V, Cyrillic, then a key with v on level 2.
        let keymap = Keymap {
            first: 10,
            per_keycode: 2,
            keysyms: vec![0x30, 0x76, 0x76, 0x56, 0x6c6, 0x6e6],
        };
        assert_eq!(keymap.keycode(0x76), Some(11));
        assert_eq!(keymap.keycode(0x30), Some(10));
        assert_eq!(keymap.keycode(0xffe3), None);
    }

    /// Against the X server of the session: `cargo test -p tw-platform -- --ignored x11`.
    #[test]
    #[ignore = "needs an X11 display"]
    fn offers_reads_back_and_restores_the_clipboard() {
        let before = snapshot(1 << 20, Duration::from_millis(500)).expect("readable clipboard");
        let generation = offer("Grüße 🎙").unwrap();
        let mine = snapshot(1 << 20, Duration::from_millis(500)).unwrap();
        let utf8 = intern(&connect().unwrap().0, "UTF8_STRING").unwrap();
        let text = mine.iter().find(|item| item.target == utf8).unwrap();
        assert_eq!(text.data, "Grüße 🎙".as_bytes());
        // No STRING: the text is not Latin-1.
        assert!(
            !mine
                .iter()
                .any(|item| item.target == u32::from(AtomEnum::STRING))
        );
        assert!(still_offered(generation));
        restore(before.clone(), generation).unwrap();
        let after = snapshot(1 << 20, Duration::from_millis(500)).unwrap();
        let data = |items: &Snapshot| {
            let mut data: Vec<_> = items.iter().map(|i| (i.target, i.data.clone())).collect();
            data.sort();
            data
        };
        assert_eq!(data(&after), data(&before));
    }

    #[test]
    #[ignore = "needs an X11 display"]
    fn hears_a_grabbed_key_go_down_and_up() {
        let shortcut = NewBinding {
            id: "test".into(),
            description: "test".into(),
            trigger: Some("CTRL+SHIFT+Pause"),
        };
        let (grabs, bindings, signals) = Grabs::bind(&[shortcut]).unwrap();
        assert_eq!(bindings[0].trigger_description, "Ctrl+Shift+Pause");
        let (connection, root) = connect().unwrap();
        let keymap = Keymap::read(&connection).unwrap();
        let fake = |kind, keysym| {
            let keycode = keymap.keycode(keysym).unwrap();
            connection
                .xtest_fake_input(kind, keycode, CURRENT_TIME, root, 0, 0, 0)
                .unwrap();
            connection.flush().unwrap();
            std::thread::sleep(KEY_GAP);
        };
        fake(xproto::KEY_PRESS_EVENT, XK_CONTROL_L);
        fake(xproto::KEY_PRESS_EVENT, XK_SHIFT_L);
        fake(xproto::KEY_PRESS_EVENT, 0xff13);
        fake(xproto::KEY_RELEASE_EVENT, XK_SHIFT_L);
        fake(xproto::KEY_RELEASE_EVENT, XK_CONTROL_L);
        fake(xproto::KEY_RELEASE_EVENT, 0xff13);
        let next = || {
            let deadline = Instant::now() + Duration::from_secs(2);
            loop {
                match signals.try_recv() {
                    Ok(signal) => return Some(signal),
                    Err(_) if Instant::now() >= deadline => return None,
                    Err(_) => std::thread::sleep(POLL),
                }
            }
        };
        let event = |event| Some(Signal::Key("test".into(), event));
        assert_eq!(next(), event(crate::shortcuts::ShortcutEvent::Pressed));
        assert_eq!(next(), event(crate::shortcuts::ShortcutEvent::Released));
        grabs.close();
    }

    #[test]
    #[ignore = "needs an X11 display"]
    fn names_a_key_that_another_client_holds() {
        let (other, root) = connect().unwrap();
        let keymap = Keymap::read(&other).unwrap();
        let keycode = keymap.keycode(0xff13).unwrap();
        let modifiers = ModMask::CONTROL | ModMask::SHIFT;
        other
            .grab_key(
                false,
                root,
                modifiers,
                keycode,
                GrabMode::ASYNC,
                GrabMode::ASYNC,
            )
            .unwrap()
            .check()
            .unwrap();
        let shortcut = NewBinding {
            id: "test".into(),
            description: "test".into(),
            trigger: Some("CTRL+SHIFT+Pause"),
        };
        let (grabs, bindings, _signals) = Grabs::bind(&[shortcut]).unwrap();
        assert_eq!(bindings[0].trigger_description, "");
        assert_eq!(grabs.taken(), ["Ctrl+Shift+Pause"]);
        grabs.close();
        // Once the other client lets go, a new session gets the key.
        other.ungrab_key(keycode, root, modifiers).unwrap();
        other.get_input_focus().unwrap().reply().unwrap();
        let shortcut = NewBinding {
            id: "test".into(),
            description: "test".into(),
            trigger: Some("CTRL+SHIFT+Pause"),
        };
        let (grabs, bindings, _signals) = Grabs::bind(&[shortcut]).unwrap();
        assert_eq!(bindings[0].trigger_description, "Ctrl+Shift+Pause");
        assert!(grabs.taken().is_empty());
        grabs.close();
    }

    #[test]
    #[ignore = "needs an X11 display"]
    fn esc_reaches_its_session_while_a_hotkey_is_held() {
        let binding = |id: &str, trigger| NewBinding {
            id: id.into(),
            description: id.into(),
            trigger: Some(trigger),
        };
        let (hotkey, _, _hotkey_signals) =
            Grabs::bind(&[binding("hold", "CTRL+SHIFT+Pause")]).unwrap();
        let (escape, bindings, escape_signals) = Grabs::bind(&[binding("esc", "Escape")]).unwrap();
        assert_eq!(bindings[0].trigger_description, "Esc");
        let (connection, root) = connect().unwrap();
        let keymap = Keymap::read(&connection).unwrap();
        let fake = |kind, keysym| {
            let keycode = keymap.keycode(keysym).unwrap();
            connection
                .xtest_fake_input(kind, keycode, CURRENT_TIME, root, 0, 0, 0)
                .unwrap();
            connection.flush().unwrap();
            std::thread::sleep(KEY_GAP);
        };
        let held = [XK_CONTROL_L, XK_SHIFT_L, 0xff13];
        for keysym in held {
            fake(xproto::KEY_PRESS_EVENT, keysym);
        }
        fake(xproto::KEY_PRESS_EVENT, 0xff1b);
        fake(xproto::KEY_RELEASE_EVENT, 0xff1b);
        for keysym in held.into_iter().rev() {
            fake(xproto::KEY_RELEASE_EVENT, keysym);
        }
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(
            escape_signals.try_recv().ok(),
            Some(Signal::Key("esc".into(), ShortcutEvent::Pressed))
        );
        hotkey.close();
        escape.close();
    }

    #[test]
    fn types_a_latin_letter_that_the_layout_lacks() {
        // A Cyrillic layout: no Latin letters at all.
        let keymap = Keymap {
            first: 8,
            per_keycode: 1,
            keysyms: vec![0x6c6; 100],
        };
        assert_eq!(keymap.keycode(u32::from(b'v')), Some(55));
        assert_eq!(keymap.keycode(u32::from(b'd')), Some(40));
        assert_eq!(keymap.keycode(0xff1b), None);
    }
}
