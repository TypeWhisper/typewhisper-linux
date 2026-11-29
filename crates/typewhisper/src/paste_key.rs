//! The key that types "v", for the paste keys on KDE Plasma.
//!
//! KWin 6.6.0 to 6.6.5 clears the held modifiers whenever a keysym comes in
//! through the RemoteDesktop portal, so Ctrl+V sent as keysyms arrives as a
//! plain "v" (fixed in 6.6.6 and 6.7.0). On Plasma the app therefore presses
//! keycodes, and which key types v depends on the layout: on Dvorak it is the
//! period key. GDK knows the keymap, but not the active layout: Wayland
//! reports layout switches only to the focused app. So KWin is asked.
//!
//! Inside Flatpak, asking KWin needs `--talk-name=org.kde.keyboard`.

use gtk::gdk;
use gtk::gio;
use gtk::glib::VariantTy;
use gtk::prelude::*;

/// `KEY_V` of `linux/input-event-codes.h`, where QWERTY, QWERTZ and AZERTY
/// have V, for when the keymap does not list it.
const KEY_V: i32 = 47;
/// XKB keycodes are the evdev codes plus 8.
const XKB_OFFSET: u32 = 8;
const TIMEOUT_MS: i32 = 500;

/// The evdev keycode that types v in the active layout.
pub async fn keycode_v() -> i32 {
    let connection = gio::Application::default().and_then(|app| app.dbus_connection());
    let active = match connection {
        Some(connection) => active_layout(&connection).await,
        None => None,
    };
    let keys: Vec<(u32, i32, i32)> = gdk::Display::default()
        .and_then(|display| display.map_keyval(gdk::Key::v))
        .unwrap_or_default()
        .iter()
        .map(|key| (key.keycode(), key.group(), key.level()))
        .collect();
    pick(&keys, active).unwrap_or(KEY_V)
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

/// From the keymap's `(keycode, group, level)` entries for v: the evdev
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
    fn only_unshifted_keys_count() {
        assert_eq!(pick(&[(30, 0, 1), (55, 1, 0)], Some(0)), Some(47));
        assert_eq!(pick(&[(30, 0, 1)], Some(0)), None);
        assert_eq!(pick(&[], Some(0)), None);
    }
}
