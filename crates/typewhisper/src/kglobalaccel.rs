//! Esc while a dictation runs on KDE Plasma, straight through KGlobalAccel,
//! and Enter while one runs whose workflow submits with it.
//!
//! A second portal session that binds only Esc deletes the other hotkeys on
//! Plasma 6.0.5 to 6.7.3: xdg-desktop-portal-kde registers every shortcut it
//! knows for the app when a session starts, and removes those a bind leaves
//! out. So the app asks kglobalacceld itself, in a component of its own that
//! the portal does not know, and the hotkeys stay in the portal session.
//! There is no dialog. The shortcut exists only while the app holds Esc: it
//! is removed when the dictation ends, when the app quits, by the app's
//! guard after a crash (see `key_guard`), and at the next start.
//! kglobalacceld drops the component with its last shortcut, so System
//! Settings lists it only while a dictation runs. Enter has a component of
//! its own, which comes and goes in the same way.
//!
//! Inside Flatpak the bus name needs `--talk-name=org.kde.kglobalaccel`;
//! without it the app does not see kglobalacceld and uses the portal.

use std::cell::RefCell;
use std::rc::Rc;

use gtk::gio;
use gtk::glib::{self, VariantTy, prelude::ToVariant};
use tw_platform::i18n::{n_, tr};
use tw_platform::shortcuts::{RepeatFilter, ShortcutEvent};

use crate::hotkeys::GrabAnswer;

const SERVICE: &str = "org.kde.kglobalaccel";
const PATH: &str = "/kglobalaccel";
const INTERFACE: &str = "org.kde.KGlobalAccel";
const COMPONENT_INTERFACE: &str = "org.kde.kglobalaccel.Component";
/// `Qt::Key_Escape`, without modifiers.
const KEY_ESCAPE: i32 = 0x0100_0000;
/// `Qt::Key_Return`.
const KEY_RETURN: i32 = 0x0100_0004;
/// The keypad's Enter: `Qt::Key_Enter` with `Qt::KeypadModifier`, as KWin
/// reports it; `Qt::Key_Enter` alone never fires.
const KEY_KEYPAD_ENTER: i32 = 0x2000_0000 | 0x0100_0005;

/// A key the app takes in a component of its own. The portal keeps the
/// hotkeys in the one named after the app ID.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Grab {
    component: &'static str,
    action: &'static str,
    /// The keys, without Ctrl, Alt, Shift or Meta; the shortcut counts as
    /// taken with the first.
    keys: &'static [i32],
    /// What the desktop's settings call the component and the shortcut,
    /// to translate.
    name: &'static str,
    description: &'static str,
}

/// Esc, which cancels a dictation.
pub const ESCAPE: Grab = Grab {
    component: "com.typewhisper.TypeWhisper.Cancel",
    action: "escape",
    keys: &[KEY_ESCAPE],
    name: n_("TypeWhisper: Cancel dictation (Esc)"),
    description: n_("Cancel dictation with Esc while it runs"),
};

/// Return and Enter, which stop a dictation and submit its text.
pub const SUBMIT: Grab = Grab {
    component: "com.typewhisper.TypeWhisper.Submit",
    action: "submit",
    keys: &[KEY_RETURN, KEY_KEYPAD_ENTER],
    name: n_("TypeWhisper: Submit dictation (Enter)"),
    description: n_("Stop the dictation, insert its text and press Enter"),
};
/// `setShortcutKeys`: take the key now (`SetPresent`, 2), and Esc rather
/// than a key stored for the shortcut (`NoAutoloading`, 4).
const SET_PRESENT_NO_AUTOLOADING: u32 = 2 | 4;
const TIMEOUT_MS: i32 = 2000;
/// While the app quits.
const QUIT_TIMEOUT_MS: i32 = 500;
/// Never starts kglobalacceld, which only runs in a Plasma session.
const FLAGS: gio::DBusCallFlags = gio::DBusCallFlags::NO_AUTO_START;

/// A method of `org.kde.KGlobalAccel` with its arguments.
struct Call {
    method: &'static str,
    parameters: glib::Variant,
}

/// The component, the shortcut, and what the desktop's settings call them.
fn action_id(grab: &Grab) -> Vec<String> {
    vec![
        grab.component.to_owned(),
        grab.action.to_owned(),
        tr(grab.name),
        tr(grab.description),
    ]
}

fn do_register(grab: &Grab) -> Call {
    Call {
        method: "doRegister",
        parameters: (action_id(grab),).to_variant(),
    }
}

fn set_keys(grab: &Grab) -> Call {
    let keys: Vec<(Vec<i32>,)> = grab.keys.iter().map(|key| (vec![*key, 0, 0, 0],)).collect();
    Call {
        method: "setShortcutKeys",
        parameters: (action_id(grab), keys, SET_PRESENT_NO_AUTOLOADING).to_variant(),
    }
}

fn set_inactive(grab: &Grab) -> Call {
    Call {
        method: "setInactive",
        parameters: (action_id(grab),).to_variant(),
    }
}

fn unregister(grab: &Grab) -> Call {
    Call {
        method: "unregister",
        parameters: (grab.component, grab.action).to_variant(),
    }
}

/// `setShortcutKeys` answers with the keys the shortcut has now. Plasma 6.6
/// leaves out a key that another global shortcut has; Plasma 6.8 gives it
/// anyway, and the presses go to the shortcut that had it first.
fn answer(grab: &Grab, reply: &glib::Variant) -> GrabAnswer {
    match reply.get::<(Vec<(Vec<i32>,)>,)>() {
        Some((keys,)) if keys.iter().any(|(key,)| key.first() == grab.keys.first()) => {
            GrabAnswer::Taken
        }
        Some(_) => GrabAnswer::Refused,
        None => GrabAnswer::Failed,
    }
}

/// kglobalacceld, which takes a key for the app and reports its presses.
pub struct KGlobalAccel {
    grab: Grab,
    connection: gio::DBusConnection,
    /// Counts a held Esc as one press, as on the portal route, so that
    /// holding it cannot confirm a double press by itself. Plasma 6.6 and
    /// 6.8 report a held key with `globalShortcutRepeated`, which the app
    /// does not hear, and one `globalShortcutReleased`; this guards against
    /// a version that repeats `globalShortcutPressed` instead.
    repeats: Rc<RefCell<RepeatFilter>>,
    _pressed: gio::SignalSubscription,
    _released: gio::SignalSubscription,
}

impl KGlobalAccel {
    /// kglobalacceld when it runs, which says KDE Plasma. Calls `pressed`
    /// for each press of Esc while the app holds it; repeats of a held key
    /// do not count.
    pub async fn find(
        connection: &gio::DBusConnection,
        pressed: impl Fn() + 'static,
    ) -> Option<Self> {
        Self::find_for(ESCAPE, connection, pressed).await
    }

    /// [`Self::find`] for the key `grab`.
    pub async fn find_for(
        grab: Grab,
        connection: &gio::DBusConnection,
        pressed: impl Fn() + 'static,
    ) -> Option<Self> {
        let reply = connection
            .call_future(
                Some("org.freedesktop.DBus"),
                "/org/freedesktop/DBus",
                "org.freedesktop.DBus",
                "NameHasOwner",
                Some(&(SERVICE,).to_variant()),
                Some(VariantTy::new("(b)").expect("valid type")),
                gio::DBusCallFlags::NONE,
                TIMEOUT_MS,
            )
            .await
            .ok()?;
        if !reply.get::<(bool,)>().is_some_and(|(owned,)| owned) {
            return None;
        }
        let repeats = Rc::new(RefCell::new(RepeatFilter::default()));
        let filter = Rc::clone(&repeats);
        let on_escape: Rc<dyn Fn(bool)> = Rc::new(move |down| {
            let first =
                filter.borrow_mut().filter(grab.action, down) == Some(ShortcutEvent::Pressed);
            if first {
                pressed();
            }
        });
        let subscribe = |member: &str, down: bool| {
            let on_escape = Rc::clone(&on_escape);
            connection.subscribe_to_signal(
                Some(SERVICE),
                Some(COMPONENT_INTERFACE),
                Some(member),
                None,
                Some(grab.component),
                gio::DBusSignalFlags::NONE,
                move |signal| {
                    let action = signal.parameters.try_child_value(1);
                    if action.and_then(|a| a.get::<String>()).as_deref() == Some(grab.action) {
                        on_escape(down);
                    }
                },
            )
        };
        Some(Self {
            grab,
            connection: connection.clone(),
            repeats,
            _pressed: subscribe("globalShortcutPressed", true),
            _released: subscribe("globalShortcutReleased", false),
        })
    }

    /// Registers the shortcut and gives it Esc, then calls `answered`.
    /// The calls go out in order with those of [`Self::release`], so a
    /// release made in between still wins: `setShortcutKeys` then finds no
    /// shortcut.
    pub fn grab(&self, answered: impl FnOnce(GrabAnswer) + 'static) {
        // Esc held while the last grab ended sends no release once the
        // shortcut is gone.
        *self.repeats.borrow_mut() = RepeatFilter::default();
        let connection = self.connection.clone();
        let grab = self.grab;
        self.call(do_register(&grab), None, move |registered| {
            if let Err(error) = registered {
                eprintln!("typewhisper: no {} while dictating: {error}", grab.action);
                answered(GrabAnswer::Failed);
                return;
            }
            call(&connection, set_keys(&grab), Some("(a(ai))"), move |keys| {
                answered(match keys {
                    Ok(keys) => answer(&grab, &keys),
                    Err(error) => {
                        eprintln!("typewhisper: no {} while dictating: {error}", grab.action);
                        GrabAnswer::Failed
                    }
                });
            });
        });
    }

    /// Gives Esc back to the other apps and removes the shortcut, also one
    /// that a run that crashed left behind.
    pub fn release(&self) {
        let action = self.grab.action;
        for request in [set_inactive(&self.grab), unregister(&self.grab)] {
            self.call(request, None, move |result| {
                if let Err(error) = result {
                    eprintln!("typewhisper: {action} could not be given back: {error}");
                }
            });
        }
    }

    /// [`Self::release`] while the app quits, waiting briefly at most.
    pub fn release_now(&self) {
        release_sync(&self.connection, &self.grab);
    }

    fn call(
        &self,
        request: Call,
        reply: Option<&str>,
        done: impl FnOnce(Result<glib::Variant, glib::Error>) + 'static,
    ) {
        call(&self.connection, request, reply, done);
    }
}

/// Gives the key of `grab` back and removes its shortcut, waiting briefly at
/// most, as the app quits or after it has gone.
pub fn release_sync(connection: &gio::DBusConnection, grab: &Grab) {
    for request in [set_inactive(grab), unregister(grab)] {
        let _ = connection.call_sync(
            Some(SERVICE),
            PATH,
            INTERFACE,
            request.method,
            Some(&request.parameters),
            None,
            FLAGS,
            QUIT_TIMEOUT_MS,
            None::<&gio::Cancellable>,
        );
    }
}

/// Removes the shortcuts of workflows that have none any more from the
/// portal's `component`, the app ID: those whose names start with
/// `prefix` and are not `kept`. Plasma up to 6.7.3 removes them itself when
/// the app binds again without them; from 6.7.4 xdg-desktop-portal-kde
/// leaves them, with their keys, in System Settings, where they do nothing.
/// Nothing happens before the portal made the component. Before each
/// further call, `current` says whether `kept` still holds: a bind that
/// began meanwhile may bring a shortcut back.
///
/// Whether the cleanup is done: false when kglobalacceld did not answer, a
/// removal failed or `current` stopped it, so that it runs again.
pub async fn remove_stale(
    connection: &gio::DBusConnection,
    component: &str,
    prefix: &str,
    kept: &[String],
    current: impl Fn() -> bool,
) -> bool {
    if !current() {
        return false;
    }
    let path = connection
        .call_future(
            Some(SERVICE),
            PATH,
            INTERFACE,
            "getComponent",
            Some(&(component,).to_variant()),
            Some(VariantTy::new("(o)").expect("valid type")),
            FLAGS,
            TIMEOUT_MS,
        )
        .await;
    let path = match path {
        Ok(reply) => reply
            .try_child_value(0)
            .and_then(|path| path.str().map(str::to_owned)),
        Err(error) if no_such_component(&error) => return true,
        Err(error) => {
            eprintln!("typewhisper: the desktop's shortcuts could not be read: {error}");
            return false;
        }
    };
    let Some(path) = path else {
        return true;
    };
    if !current() {
        return false;
    }
    let names = connection
        .call_future(
            Some(SERVICE),
            &path,
            COMPONENT_INTERFACE,
            "shortcutNames",
            None,
            Some(VariantTy::new("(as)").expect("valid type")),
            FLAGS,
            TIMEOUT_MS,
        )
        .await;
    let names = match names.map(|reply| reply.get::<(Vec<String>,)>()) {
        Ok(Some((names,))) => names,
        Ok(None) => return true,
        Err(error) => {
            eprintln!("typewhisper: the desktop's workflow shortcuts could not be listed: {error}");
            return false;
        }
    };
    let mut done = true;
    for name in stale(&names, prefix, kept) {
        if !current() {
            return false;
        }
        let removed = connection
            .call_future(
                Some(SERVICE),
                PATH,
                INTERFACE,
                "unregister",
                Some(&(component, name).to_variant()),
                None,
                FLAGS,
                TIMEOUT_MS,
            )
            .await;
        match removed {
            Ok(_) => {
                eprintln!("typewhisper: removed the shortcut {name} of a workflow without one")
            }
            Err(error) => {
                eprintln!("typewhisper: the shortcut {name} could not be removed: {error}");
                done = false;
            }
        }
    }
    done
}

/// kglobalacceld's answer for a component it does not know.
fn no_such_component(error: &glib::Error) -> bool {
    gio::DBusError::remote_error(error).is_some_and(|name| name.ends_with(".NoSuchComponent"))
}

/// The `names` that start with `prefix` and are not `kept`.
fn stale<'a>(names: &'a [String], prefix: &str, kept: &[String]) -> Vec<&'a str> {
    names
        .iter()
        .filter(|name| name.starts_with(prefix) && !kept.contains(name))
        .map(String::as_str)
        .collect()
}

/// Sends the call right away, so calls reach kglobalacceld in the order made.
fn call(
    connection: &gio::DBusConnection,
    request: Call,
    reply: Option<&str>,
    done: impl FnOnce(Result<glib::Variant, glib::Error>) + 'static,
) {
    connection.call(
        Some(SERVICE),
        PATH,
        INTERFACE,
        request.method,
        Some(&request.parameters),
        reply.and_then(|reply| VariantTy::new(reply).ok()),
        FLAGS,
        TIMEOUT_MS,
        None::<&gio::Cancellable>,
        done,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_calls_have_kglobalaccels_signatures() {
        for grab in [ESCAPE, SUBMIT] {
            assert_eq!(do_register(&grab).parameters.type_().as_str(), "(as)");
            assert_eq!(set_keys(&grab).parameters.type_().as_str(), "(asa(ai)u)");
            assert_eq!(set_inactive(&grab).parameters.type_().as_str(), "(as)");
            assert_eq!(unregister(&grab).parameters.type_().as_str(), "(ss)");
        }
    }

    #[test]
    fn the_grab_forces_plain_esc_on_the_apps_own_component() {
        let (id, keys, flags) = set_keys(&ESCAPE)
            .parameters
            .get::<(Vec<String>, Vec<(Vec<i32>,)>, u32)>()
            .unwrap();
        assert_eq!(id.len(), 4);
        assert_eq!(&id[..2], [ESCAPE.component, ESCAPE.action]);
        assert_eq!(keys, [(vec![0x0100_0000, 0, 0, 0],)]);
        assert_eq!(flags, 6);
        // The portal's component is the app ID; this one must differ.
        assert_ne!(ESCAPE.component, crate::APP_ID);
        assert_eq!(
            unregister(&ESCAPE)
                .parameters
                .get::<(String, String)>()
                .unwrap(),
            (ESCAPE.component.to_owned(), ESCAPE.action.to_owned())
        );
    }

    #[test]
    fn enter_has_a_component_of_its_own_with_return_and_the_keypads_enter() {
        let (id, keys, _) = set_keys(&SUBMIT)
            .parameters
            .get::<(Vec<String>, Vec<(Vec<i32>,)>, u32)>()
            .unwrap();
        assert_eq!(&id[..2], [SUBMIT.component, SUBMIT.action]);
        assert_eq!(
            keys,
            [(vec![0x0100_0004, 0, 0, 0],), (vec![0x2100_0005, 0, 0, 0],)]
        );
        assert_ne!(SUBMIT.component, ESCAPE.component);
        assert_ne!(SUBMIT.component, crate::APP_ID);
        let reply = |keys: Vec<(Vec<i32>,)>| (keys,).to_variant();
        assert_eq!(
            answer(&SUBMIT, &reply(vec![(vec![KEY_RETURN, 0, 0, 0],)])),
            GrabAnswer::Taken
        );
        assert_eq!(
            answer(&SUBMIT, &reply(vec![(vec![KEY_ESCAPE, 0, 0, 0],)])),
            GrabAnswer::Refused
        );
    }

    #[test]
    fn only_shortcuts_of_workflows_without_one_are_stale() {
        let names: Vec<String> = ["hybrid", "workflow-A", "workflow-B", "workflow-C", "toggle"]
            .into_iter()
            .map(str::to_owned)
            .collect();
        let kept = ["workflow-B".to_owned()];
        assert_eq!(
            stale(&names, "workflow-", &kept),
            ["workflow-A", "workflow-C"]
        );
        assert!(stale(&names, "workflow-", &names).is_empty());
    }

    #[test]
    fn only_an_unknown_component_means_nothing_to_clean_up() {
        let unknown = gio::DBusError::new_for_dbus_error(
            "org.kde.kglobalaccel.NoSuchComponent",
            "com.typewhisper.TypeWhisper",
        );
        assert!(no_such_component(&unknown));
        let gone =
            gio::DBusError::new_for_dbus_error("org.freedesktop.DBus.Error.ServiceUnknown", "");
        assert!(!no_such_component(&gone));
        let late = glib::Error::new(gio::IOErrorEnum::TimedOut, "Timeout was reached");
        assert!(!no_such_component(&late));
    }

    #[test]
    fn the_answer_says_whether_esc_was_taken() {
        let reply = |keys: Vec<(Vec<i32>,)>| (keys,).to_variant();
        assert_eq!(
            answer(&ESCAPE, &reply(vec![(vec![KEY_ESCAPE, 0, 0, 0],)])),
            GrabAnswer::Taken
        );
        assert_eq!(answer(&ESCAPE, &reply(vec![])), GrabAnswer::Refused);
        assert_eq!(
            answer(&ESCAPE, &reply(vec![(vec![0x44, 0, 0, 0],)])),
            GrabAnswer::Refused
        );
        assert_eq!(answer(&ESCAPE, &"other".to_variant()), GrabAnswer::Failed);
    }
}
