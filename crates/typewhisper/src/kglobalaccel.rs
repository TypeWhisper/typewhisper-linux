//! Esc while a dictation runs on KDE Plasma, straight through KGlobalAccel.
//!
//! A second portal session that binds only Esc deletes the other hotkeys on
//! Plasma 6.0.5 to 6.7.3: xdg-desktop-portal-kde registers every shortcut it
//! knows for the app when a session starts, and removes those a bind leaves
//! out. So the app asks kglobalacceld itself, in a component of its own that
//! the portal does not know, and the hotkeys stay in the portal session.
//! There is no dialog. The shortcut exists only while the app holds Esc: it
//! is removed when the dictation ends, when the app quits, and at the next
//! start after a crash. kglobalacceld drops the component with its last
//! shortcut, so System Settings lists it only while a dictation runs.
//!
//! Inside Flatpak the bus name needs `--talk-name=org.kde.kglobalaccel`;
//! without it the app does not see kglobalacceld and uses the portal.

use std::cell::RefCell;
use std::rc::Rc;

use gtk::gio;
use gtk::glib::{self, VariantTy, prelude::ToVariant};
use tw_platform::i18n::tr;
use tw_platform::shortcuts::{RepeatFilter, ShortcutEvent};

use crate::hotkeys::GrabAnswer;

const SERVICE: &str = "org.kde.kglobalaccel";
const PATH: &str = "/kglobalaccel";
const INTERFACE: &str = "org.kde.KGlobalAccel";
const COMPONENT_INTERFACE: &str = "org.kde.kglobalaccel.Component";
/// The app's own component. The portal keeps the hotkeys in the one named
/// after the app ID.
const COMPONENT: &str = "com.typewhisper.TypeWhisper.Cancel";
const ACTION: &str = "escape";
/// `Qt::Key_Escape`, without modifiers.
const KEY_ESCAPE: i32 = 0x0100_0000;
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
fn action_id() -> Vec<String> {
    vec![
        COMPONENT.to_owned(),
        ACTION.to_owned(),
        tr("TypeWhisper: Cancel dictation (Esc)"),
        tr("Cancel dictation with Esc while it runs"),
    ]
}

fn do_register() -> Call {
    Call {
        method: "doRegister",
        parameters: (action_id(),).to_variant(),
    }
}

fn set_escape() -> Call {
    let keys = vec![(vec![KEY_ESCAPE, 0, 0, 0],)];
    Call {
        method: "setShortcutKeys",
        parameters: (action_id(), keys, SET_PRESENT_NO_AUTOLOADING).to_variant(),
    }
}

fn set_inactive() -> Call {
    Call {
        method: "setInactive",
        parameters: (action_id(),).to_variant(),
    }
}

fn unregister() -> Call {
    Call {
        method: "unregister",
        parameters: (COMPONENT, ACTION).to_variant(),
    }
}

/// `setShortcutKeys` answers with the keys the shortcut has now. Plasma 6.6
/// leaves out a key that another global shortcut has; Plasma 6.8 gives it
/// anyway, and the presses go to the shortcut that had it first.
fn answer(reply: &glib::Variant) -> GrabAnswer {
    match reply.get::<(Vec<(Vec<i32>,)>,)>() {
        Some((keys,)) if keys.iter().any(|(key,)| key.first() == Some(&KEY_ESCAPE)) => {
            GrabAnswer::Taken
        }
        Some(_) => GrabAnswer::Refused,
        None => GrabAnswer::Failed,
    }
}

/// kglobalacceld, which takes Esc for the app and reports its presses.
pub struct KGlobalAccel {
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
            let first = filter.borrow_mut().filter(ACTION, down) == Some(ShortcutEvent::Pressed);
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
                Some(COMPONENT),
                gio::DBusSignalFlags::NONE,
                move |signal| {
                    let action = signal.parameters.try_child_value(1);
                    if action.and_then(|a| a.get::<String>()).as_deref() == Some(ACTION) {
                        on_escape(down);
                    }
                },
            )
        };
        Some(Self {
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
        self.call(do_register(), None, move |registered| {
            if let Err(error) = registered {
                eprintln!("typewhisper: no Esc while dictating: {error}");
                answered(GrabAnswer::Failed);
                return;
            }
            call(&connection, set_escape(), Some("(a(ai))"), move |keys| {
                answered(match keys {
                    Ok(keys) => answer(&keys),
                    Err(error) => {
                        eprintln!("typewhisper: no Esc while dictating: {error}");
                        GrabAnswer::Failed
                    }
                });
            });
        });
    }

    /// Gives Esc back to the other apps and removes the shortcut, also one
    /// that a run that crashed left behind.
    pub fn release(&self) {
        for request in [set_inactive(), unregister()] {
            self.call(request, None, |result| {
                if let Err(error) = result {
                    eprintln!("typewhisper: Esc could not be given back: {error}");
                }
            });
        }
    }

    /// [`Self::release`] while the app quits, waiting briefly at most.
    pub fn release_now(&self) {
        for request in [set_inactive(), unregister()] {
            let _ = self.connection.call_sync(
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

    fn call(
        &self,
        request: Call,
        reply: Option<&str>,
        done: impl FnOnce(Result<glib::Variant, glib::Error>) + 'static,
    ) {
        call(&self.connection, request, reply, done);
    }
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
        assert_eq!(do_register().parameters.type_().as_str(), "(as)");
        assert_eq!(set_escape().parameters.type_().as_str(), "(asa(ai)u)");
        assert_eq!(set_inactive().parameters.type_().as_str(), "(as)");
        assert_eq!(unregister().parameters.type_().as_str(), "(ss)");
    }

    #[test]
    fn the_grab_forces_plain_esc_on_the_apps_own_component() {
        let (id, keys, flags) = set_escape()
            .parameters
            .get::<(Vec<String>, Vec<(Vec<i32>,)>, u32)>()
            .unwrap();
        assert_eq!(id.len(), 4);
        assert_eq!(&id[..2], [COMPONENT, ACTION]);
        assert_eq!(keys, [(vec![0x0100_0000, 0, 0, 0],)]);
        assert_eq!(flags, 6);
        // The portal's component is the app ID; this one must differ.
        assert_ne!(COMPONENT, crate::APP_ID);
        assert_eq!(
            unregister().parameters.get::<(String, String)>().unwrap(),
            (COMPONENT.to_owned(), ACTION.to_owned())
        );
    }

    #[test]
    fn the_answer_says_whether_esc_was_taken() {
        let reply = |keys: Vec<(Vec<i32>,)>| (keys,).to_variant();
        assert_eq!(
            answer(&reply(vec![(vec![KEY_ESCAPE, 0, 0, 0],)])),
            GrabAnswer::Taken
        );
        assert_eq!(answer(&reply(vec![])), GrabAnswer::Refused);
        assert_eq!(
            answer(&reply(vec![(vec![0x44, 0, 0, 0],)])),
            GrabAnswer::Refused
        );
        assert_eq!(answer(&"other".to_variant()), GrabAnswer::Failed);
    }
}
