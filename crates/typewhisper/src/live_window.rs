//! The text of a dictation while the user speaks, in a window of its own on
//! X11, where no layer shell draws the indicator. The user chooses it as the
//! floating window on Appearance. It is a normal window that the window
//! manager places and the user can move; it never takes the focus, stays
//! above the other windows and is left out of the task bar, so that the text
//! keeps going where the user types. Closed, it stays closed until the next
//! dictation, or the next sample on Appearance.

use std::cell::Cell;
use std::ffi::{CStr, c_char, c_int, c_long, c_ulong, c_void};
use std::rc::Rc;

use gtk::glib::translate::ToGlibPtr;
use gtk::prelude::*;
use gtk::{gdk, glib, pango};

use crate::indicator::LiveLook;

/// The size of the window as it first shows, as on Windows.
const WIDTH: i32 = 420;
const HEIGHT: i32 = 220;

/// Whether the app runs on X11.
pub fn is_x11() -> bool {
    gdk::Display::default().is_some_and(|display| display.type_().name() == "GdkX11Display")
}

pub struct LiveWindow {
    window: gtk::Window,
    text: gtk::Label,
    shown: Rc<Cell<Shown>>,
}

impl LiveWindow {
    pub fn new() -> Self {
        let text = gtk::Label::builder()
            .xalign(0.0)
            .yalign(0.0)
            .wrap(true)
            .wrap_mode(pango::WrapMode::WordChar)
            .selectable(false)
            .margin_top(12)
            .margin_bottom(12)
            .margin_start(14)
            .margin_end(14)
            .build();
        // Not part of the application, which would present it when the app
        // is activated.
        let window = gtk::Window::builder()
            .default_width(WIDTH)
            .default_height(HEIGHT)
            .hide_on_close(true)
            .focusable(false)
            .child(&text)
            .build();
        // The X11 window, once there.
        let window_id = Rc::new(Cell::new(0));
        window.connect_realize(glib::clone!(
            #[strong]
            window_id,
            move |window| {
                let Some(surface) = window.surface() else {
                    return;
                };
                // A user time of 0 asks the window manager not to give it
                // the focus as it maps.
                if let Some(set_user_time) =
                    gdk_x11::<SetUserTime>(c"gdk_x11_surface_set_user_time")
                {
                    // SAFETY: the surface is an X11 surface on X11, and the
                    // function takes it and a time stamp.
                    unsafe { set_user_time(raw(&surface), 0) };
                }
                // GTK puts these into the window's state as it maps.
                for name in [
                    c"gdk_x11_surface_set_skip_taskbar_hint",
                    c"gdk_x11_surface_set_skip_pager_hint",
                ] {
                    if let Some(set_hint) = gdk_x11::<SetHint>(name) {
                        // SAFETY: the surface is an X11 surface on X11, and
                        // the function takes it and a gboolean.
                        unsafe { set_hint(raw(&surface), 1) };
                    }
                }
                window_id.set(xid(&surface).unwrap_or_default());
            }
        ));
        refuse_focus(&window_id);
        window.connect_map(|window| {
            let Some(xid) = window.surface().and_then(|surface| xid(&surface)) else {
                return;
            };
            // GTK 4 can neither keep a window above nor out of the focus;
            // the window manager takes both once it manages the window.
            glib::spawn_future_local(async move {
                let kept =
                    gtk::gio::spawn_blocking(move || tw_platform::x11_above::keep_above(xid)).await;
                if let Ok(Err(error)) = kept {
                    eprintln!("typewhisper: the live text window does not stay above: {error}");
                }
            });
        });
        let shown = Rc::new(Cell::new(Shown::default()));
        window.connect_close_request(glib::clone!(
            #[strong]
            shown,
            move |_| {
                shown.set(shown.get().close());
                glib::Propagation::Proceed
            }
        ));
        Self {
            window,
            text,
            shown,
        }
    }

    /// Shows `text` in the look the user set, under `title`; empty text hides
    /// the window. A window the user closed stays closed, see
    /// [`LiveWindow::reopen`].
    pub fn set_text(&self, text: &str, look: &LiveLook, title: &str) {
        let shows = self.shown.get().shows(text.is_empty());
        if text.is_empty() {
            self.window.set_visible(false);
            self.text.set_label("");
            return;
        }
        self.window.set_title(Some(title));
        let attributes = pango::AttrList::new();
        attributes.insert(pango::AttrSize::new_size_absolute(
            look.font_size() as i32 * pango::SCALE,
        ));
        self.text.set_attributes(Some(&attributes));
        self.text.set_label(text);
        if shows && !self.window.is_visible() {
            self.window.set_visible(true);
        }
    }

    /// Whether the user closed the window, during the dictation that runs or
    /// the sample that shows.
    pub fn is_closed(&self) -> bool {
        self.shown.get().closed
    }

    /// A dictation, or a sample on Appearance, begins: the window shows
    /// its text again, also after the user closed it for the last one.
    pub fn reopen(&self) {
        self.shown.set(Shown::default());
    }

    /// Calls `closed` once the user has closed the window.
    pub fn connect_closed(&self, closed: impl Fn() + 'static) {
        self.window.connect_close_request(move |_| {
            closed();
            glib::Propagation::Proceed
        });
    }
}

/// Whether the window shows the dictation's text, as the user lets it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Shown {
    /// The user closed the window during this dictation, or this sample.
    closed: bool,
}

impl Shown {
    /// Whether the window shows a text, `empty` or not. Empty text, as
    /// after a switch to Attached during the dictation, does not open a
    /// closed window again.
    fn shows(self, empty: bool) -> bool {
        !empty && !self.closed
    }

    fn close(self) -> Self {
        Self { closed: true }
    }
}

/// Lets the X11 window `window_id` ignore the window manager's offer of the
/// focus, as on a click to move it: GTK 4 would take it. With `WM_HINTS`
/// saying it takes no input, see [`tw_platform::x11_above::keep_above`],
/// the focus stays where the user types. The window lives as long as the
/// app, and so does the handler.
fn refuse_focus(window_id: &Rc<Cell<u32>>) {
    let Some(display) = gdk::Display::default().filter(|_| is_x11()) else {
        return;
    };
    let Some(atom) = gdk_x11::<GetAtom>(c"gdk_x11_get_xatom_by_name_for_display") else {
        return;
    };
    let gdk_display: *mut gdk::ffi::GdkDisplay = display.to_glib_none().0;
    // SAFETY: the display is an X11 display, and the names end in NUL.
    let (protocols, take_focus) = unsafe {
        (
            atom(gdk_display.cast(), c"WM_PROTOCOLS".as_ptr()),
            atom(gdk_display.cast(), c"WM_TAKE_FOCUS".as_ptr()),
        )
    };
    let window_id = Rc::clone(window_id);
    display.connect_local("xevent", false, move |values| {
        let event = values
            .get(1)
            .and_then(|value| value.get::<glib::Pointer>().ok())
            .unwrap_or(std::ptr::null_mut());
        // SAFETY: GDK hands over the XEvent it received, which starts with
        // its type; a client message has the layout of ClientMessage.
        let ignored = !event.is_null()
            && window_id.get() != 0
            && unsafe {
                let message = &*event.cast::<ClientMessage>();
                message.kind == CLIENT_MESSAGE
                    && message.window == c_ulong::from(window_id.get())
                    && message.message_type == protocols
                    && message.data[0] as c_ulong == take_focus
            };
        Some(ignored.to_value())
    });
}

/// The start of an X11 `XClientMessageEvent`, as Xlib lays it out.
#[repr(C)]
struct ClientMessage {
    kind: c_int,
    serial: c_ulong,
    send_event: c_int,
    display: *mut c_void,
    window: c_ulong,
    message_type: c_ulong,
    format: c_int,
    data: [c_long; 5],
}

/// Xlib's `ClientMessage` event type.
const CLIENT_MESSAGE: c_int = 33;

type GetXid = unsafe extern "C" fn(*mut c_void) -> c_ulong;
type SetUserTime = unsafe extern "C" fn(*mut c_void, u32);
type SetHint = unsafe extern "C" fn(*mut c_void, i32);
type GetAtom = unsafe extern "C" fn(*mut c_void, *const c_char) -> c_ulong;

/// The X11 window of `surface`.
fn xid(surface: &gdk::Surface) -> Option<u32> {
    let get_xid = gdk_x11::<GetXid>(c"gdk_x11_surface_get_xid")?;
    // SAFETY: the surface is an X11 surface on X11.
    let xid = unsafe { get_xid(raw(surface)) };
    u32::try_from(xid).ok().filter(|xid| *xid != 0)
}

/// The C object of `surface`, for GTK's X11 functions.
fn raw(surface: &gdk::Surface) -> *mut c_void {
    let surface: *mut gdk::ffi::GdkSurface = surface.to_glib_none().0;
    surface.cast()
}

/// A function of GTK's X11 backend, looked up at run time, so that the app
/// also starts with a GTK built without X11.
fn gdk_x11<T: Copy>(name: &CStr) -> Option<T> {
    assert_eq!(size_of::<T>(), size_of::<*mut c_void>());
    // SAFETY: dlsym with RTLD_DEFAULT looks the name up in the loaded
    // libraries; a pointer it finds is that function.
    let found = unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) };
    // SAFETY: `T` is the function pointer type of the symbol, of the size
    // of a pointer.
    (!found.is_null()).then(|| unsafe { std::mem::transmute_copy::<*mut c_void, T>(&found) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_the_user_closed_stays_closed_for_the_dictation() {
        let shown = Shown::default();
        assert!(shown.shows(false));
        let shown = shown.close();
        // The text grows, but the window stays closed.
        assert!(!shown.shows(false));
        // No text, as after a switch to Attached and back, does not open
        // it again.
        assert!(!shown.shows(true));
        assert!(!shown.shows(false));
        // The next dictation shows its text again, see LiveWindow::reopen.
        assert!(Shown::default().shows(false));
    }

    #[test]
    fn a_client_message_has_the_layout_of_xlib() {
        // XClientMessageEvent on LP64: its data starts after 56 bytes, and
        // the event fits into an XEvent of 24 longs.
        if size_of::<c_long>() == 8 {
            assert_eq!(std::mem::offset_of!(ClientMessage, window), 32);
            assert_eq!(std::mem::offset_of!(ClientMessage, data), 56);
        }
        assert!(size_of::<ClientMessage>() <= 24 * size_of::<c_long>());
    }
}
