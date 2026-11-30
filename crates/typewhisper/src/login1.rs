//! Sleep and the screen lock, from logind, so that the pre-roll releases the
//! microphone meanwhile, as the macOS app does.
//!
//! logind on the system bus reports both: `PrepareForSleep` before the system
//! sleeps and once it has woken, and the session's `LockedHint`, which GNOME
//! Shell and KDE's screen locker set while the screen is locked. No portal
//! reports sleep, so inside Flatpak this needs
//! `--system-talk-name=org.freedesktop.login1`.

use gtk::gio;
use gtk::glib::{self, VariantTy, prelude::ToVariant};

const SERVICE: &str = "org.freedesktop.login1";
const MANAGER_PATH: &str = "/org/freedesktop/login1";
const MANAGER: &str = "org.freedesktop.login1.Manager";
const SESSION: &str = "org.freedesktop.login1.Session";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
const LOCKED_HINT: &str = "LockedHint";
const TIMEOUT_MS: i32 = 2000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// True before the system sleeps, false once it has woken.
    Sleeping(bool),
    /// Whether the session's screen is locked.
    Locked(bool),
}

/// Reports the events while it lives.
pub struct Watch {
    _sleep: gio::SignalSubscription,
    _lock: Option<gio::SignalSubscription>,
}

/// Follows sleep and the screen lock of the user's session and calls `event`
/// for each change. Also returns whether the screen is locked now, as the
/// changes only report later ones, or `None` when logind does not say. Fails
/// without logind, such as in a Flatpak without the permission.
pub async fn watch(
    event: impl Fn(Event) + Clone + 'static,
) -> Result<(Watch, Option<bool>), String> {
    let connection = gio::bus_get_future(gio::BusType::System)
        .await
        .map_err(|e| e.to_string())?;
    let sleeping = event.clone();
    let sleep = connection.subscribe_to_signal(
        Some(SERVICE),
        Some(MANAGER),
        Some("PrepareForSleep"),
        Some(MANAGER_PATH),
        None,
        gio::DBusSignalFlags::NONE,
        move |signal| {
            if let Some((start,)) = signal.parameters.get::<(bool,)>() {
                sleeping(Event::Sleeping(start));
            }
        },
    );
    // "auto" is the caller's session, or the user's graphical session for
    // an app that runs outside one, as desktops start apps and as Flatpak
    // does.
    let session = connection
        .call_future(
            Some(SERVICE),
            MANAGER_PATH,
            MANAGER,
            "GetSession",
            Some(&("auto",).to_variant()),
            Some(VariantTy::new("(o)").expect("valid type")),
            gio::DBusCallFlags::NONE,
            TIMEOUT_MS,
        )
        .await
        .map_err(|e| e.to_string())
        .and_then(|reply| {
            reply
                .get::<(glib::variant::ObjectPath,)>()
                .map(|(path,)| path.as_str().to_owned())
                .ok_or_else(|| "logind named no session".to_owned())
        });
    let session = match session {
        Ok(session) => session,
        Err(error) => {
            eprintln!("typewhisper: the screen lock cannot be followed: {error}");
            return Ok((
                Watch {
                    _sleep: sleep,
                    _lock: None,
                },
                None,
            ));
        }
    };
    let lock = connection.subscribe_to_signal(
        Some(SERVICE),
        Some(PROPERTIES),
        Some("PropertiesChanged"),
        Some(&session),
        Some(SESSION),
        gio::DBusSignalFlags::NONE,
        move |signal| {
            if let Some(locked) = changed_lock(signal.parameters) {
                event(Event::Locked(locked));
            }
        },
    );
    let locked = connection
        .call_future(
            Some(SERVICE),
            &session,
            PROPERTIES,
            "Get",
            Some(&(SESSION, LOCKED_HINT).to_variant()),
            Some(VariantTy::new("(v)").expect("valid type")),
            gio::DBusCallFlags::NONE,
            TIMEOUT_MS,
        )
        .await
        .ok()
        .and_then(|reply| reply.get::<(glib::Variant,)>())
        .and_then(|(value,)| value.get::<bool>());
    if locked.is_none() {
        eprintln!("typewhisper: the screen lock is not known until it changes");
    }
    Ok((
        Watch {
            _sleep: sleep,
            _lock: Some(lock),
        },
        locked,
    ))
}

/// The new `LockedHint` in a `PropertiesChanged` of the session, if it has
/// one.
fn changed_lock(parameters: &glib::Variant) -> Option<bool> {
    let (_, changed, _) = parameters.get::<(
        String,
        std::collections::HashMap<String, glib::Variant>,
        Vec<String>,
    )>()?;
    changed.get(LOCKED_HINT)?.get::<bool>()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn reads_the_lock_from_a_property_change() {
        let change = |key: &str, value: glib::Variant| {
            let changed = HashMap::from([(key.to_owned(), value)]);
            (SESSION, changed, Vec::<String>::new()).to_variant()
        };
        assert_eq!(
            changed_lock(&change(LOCKED_HINT, true.to_variant())),
            Some(true)
        );
        assert_eq!(
            changed_lock(&change(LOCKED_HINT, false.to_variant())),
            Some(false)
        );
        assert_eq!(changed_lock(&change("IdleHint", true.to_variant())), None);
        assert_eq!(changed_lock(&"other".to_variant()), None);
    }
}
