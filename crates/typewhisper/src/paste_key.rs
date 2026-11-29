//! The keys that type Control, Shift and "v", for the paste keys on KDE
//! Plasma.
//!
//! KWin 6.6.0 to 6.6.5 clears the held modifiers whenever a keysym comes in
//! through the RemoteDesktop portal, so Ctrl+V sent as keysyms arrives as a
//! plain "v" (fixed in 6.6.6 and 6.7.0). On Plasma the app therefore presses
//! keycodes, and which key types v depends on the layout: on Dvorak it is the
//! period key. Options such as swapping Ctrl and Caps Lock move Control as
//! well, so the modifiers come from the keymap too. GDK knows the keymap, but
//! not the active layout: Wayland reports layout switches only to the focused
//! app. So KWin is asked.
//!
//! Inside Flatpak, asking KWin needs `--talk-name=org.kde.keyboard`.

use gtk::gdk;
use gtk::gio;
use gtk::glib::VariantTy;
use gtk::prelude::*;
use tw_platform::insert::KeyInput;

/// `KEY_V`, `KEY_LEFTCTRL` and `KEY_LEFTSHIFT` of
/// `linux/input-event-codes.h`, for a keymap that does not list the keys:
/// where QWERTY, QWERTZ and AZERTY have them without options.
const KEY_V: i32 = 47;
const KEY_LEFTCTRL: i32 = 29;
const KEY_LEFTSHIFT: i32 = 42;
/// XKB keycodes are the evdev codes plus 8.
const XKB_OFFSET: u32 = 8;
const TIMEOUT_MS: i32 = 500;

/// The evdev keycodes that type Control, Shift and v in the active layout.
pub async fn keycodes() -> KeyInput {
    let connection = gio::Application::default().and_then(|app| app.dbus_connection());
    let active = match connection {
        Some(connection) => active_layout(&connection).await,
        None => None,
    };
    let modifier = |left, right, default| {
        pick(&keymap_keys(left), active)
            .or_else(|| pick(&keymap_keys(right), active))
            .unwrap_or(default)
    };
    KeyInput::Keycodes {
        control: modifier(gdk::Key::Control_L, gdk::Key::Control_R, KEY_LEFTCTRL),
        shift: modifier(gdk::Key::Shift_L, gdk::Key::Shift_R, KEY_LEFTSHIFT),
        v: pick(&keymap_keys(gdk::Key::v), active).unwrap_or(KEY_V),
    }
}

/// The keymap's `(keycode, group, level)` entries for `key`.
fn keymap_keys(key: gdk::Key) -> Vec<(u32, i32, i32)> {
    gdk::Display::default()
        .and_then(|display| display.map_keyval(key))
        .unwrap_or_default()
        .iter()
        .map(|key| (key.keycode(), key.group(), key.level()))
        .collect()
}

/// KWin's active layout, the group of the keymap that clients get.
async fn active_layout(connection: &gio::DBusConnection) -> Option<u32> {
    let reply = connection
        .call_future(
            Some("org.kde.keyboard"),
            "/Layouts",
            "org.kde.KeyboardLayouts",
            "getLayout",
            None,
            Some(VariantTy::new("(u)").expect("valid type")),
            gio::DBusCallFlags::NO_AUTO_START,
            TIMEOUT_MS,
        )
        .await
        .ok()?;
    reply.get::<(u32,)>().map(|(index,)| index)
}

/// From the keymap's `(keycode, group, level)` entries for a key: the evdev
/// keycode that types it without Shift in the active group, else in the
/// first group that has it, as with a Cyrillic layout next to a Latin one.
fn pick(keys: &[(u32, i32, i32)], active: Option<u32>) -> Option<i32> {
    let unshifted = || keys.iter().filter(|(_, _, level)| *level == 0);
    let in_active = active
        .and_then(|active| unshifted().find(|(_, group, _)| u32::try_from(*group) == Ok(active)));
    let (keycode, _, _) = in_active.or_else(|| unshifted().min_by_key(|(_, group, _)| *group))?;
    i32::try_from(keycode.checked_sub(XKB_OFFSET)?).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// German, French and US Dvorak, as GDK lists v for them.
    const DE_FR_DVORAK: &[(u32, i32, i32)] = &[(55, 0, 0), (55, 1, 0), (60, 2, 0)];

    #[test]
    fn the_active_layout_decides() {
        assert_eq!(pick(DE_FR_DVORAK, Some(0)), Some(47));
        assert_eq!(pick(DE_FR_DVORAK, Some(1)), Some(47));
        assert_eq!(pick(DE_FR_DVORAK, Some(2)), Some(52));
    }

    #[test]
    fn a_layout_without_v_takes_the_first_with_it() {
        // US and Russian, Russian active.
        assert_eq!(pick(&[(55, 0, 0)], Some(1)), Some(47));
        // Unknown active layout.
        assert_eq!(pick(&[(60, 1, 0), (55, 2, 0)], None), Some(52));
    }

    #[test]
    fn swapped_modifiers_come_from_the_keymap() {
        // `ctrl:swapcaps`: Control_L on the Caps Lock key (XKB 66).
        assert_eq!(pick(&[(66, 0, 0)], Some(0)), Some(58));
        // `ctrl:nocaps` lists Control_L twice; either key types it.
        assert_eq!(pick(&[(37, 0, 0), (66, 0, 0)], Some(0)), Some(29));
    }

    #[test]
    fn only_unshifted_keys_count() {
        assert_eq!(pick(&[(30, 0, 1), (55, 1, 0)], Some(0)), Some(47));
        assert_eq!(pick(&[(30, 0, 1)], Some(0)), None);
        assert_eq!(pick(&[], Some(0)), None);
    }
}
