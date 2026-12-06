//! Keeps a window of the app above the others on X11, through the window
//! manager's `_NET_WM_STATE`, which GTK 4 no longer sets. The text of a
//! dictation shows that way while the user works in another window.

use std::time::{Duration, Instant};

use x11rb::connection::Connection;
use x11rb::protocol::xproto::{AtomEnum, ClientMessageEvent, ConnectionExt as _, EventMask};

/// `_NET_WM_STATE_ADD`, and a request from a normal application.
const ADD: u32 = 1;
const FROM_APPLICATION: u32 = 1;

/// How long the window manager may take to take on a window that was just
/// mapped.
const MANAGED_WITHIN: Duration = Duration::from_secs(2);

/// Asks the window manager to keep the mapped top-level window `window`
/// above the others. A window manager takes the request only for a window
/// it manages, so this first waits until it does, at most two seconds; it
/// blocks meanwhile.
pub fn keep_above(window: u32) -> Result<(), String> {
    let (connection, screen) =
        x11rb::connect(None).map_err(|e| format!("no connection to the X server: {e}"))?;
    let root = connection
        .setup()
        .roots
        .get(screen)
        .ok_or("the X server has no such screen")?
        .root;
    let atom = |name: &[u8]| -> Result<u32, String> {
        Ok(connection
            .intern_atom(false, name)
            .map_err(|e| e.to_string())?
            .reply()
            .map_err(|e| e.to_string())?
            .atom)
    };
    // The window manager marks a window it manages with WM_STATE, normal
    // or iconic; a window it no longer manages may keep it as withdrawn.
    let wm_state = atom(b"WM_STATE")?;
    let began = Instant::now();
    loop {
        let reply = connection
            .get_property(false, window, wm_state, AtomEnum::ANY, 0, 1)
            .map_err(|e| e.to_string())?
            .reply()
            .map_err(|e| e.to_string())?;
        if reply
            .value32()
            .and_then(|mut values| values.next())
            .is_some_and(|state| state != 0)
        {
            break;
        }
        if began.elapsed() >= MANAGED_WITHIN {
            return Err("no window manager has taken on the window".into());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let state = atom(b"_NET_WM_STATE")?;
    let above = atom(b"_NET_WM_STATE_ABOVE")?;
    let event = ClientMessageEvent::new(32, window, state, [ADD, above, 0, FROM_APPLICATION, 0]);
    // Waits for the server to handle the request: a connection that closes
    // right after its last request may lose it.
    connection
        .send_event(
            false,
            root,
            EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
            event,
        )
        .map_err(|e| e.to_string())?
        .check()
        .map_err(|e| e.to_string())
}
