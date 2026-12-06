//! The text of a dictation while the user speaks, in a window of its own on
//! X11, where no layer shell draws the indicator. The user chooses it as the
//! floating window on Appearance. It is a normal window that the window
//! manager places and the user can move; it takes no focus when it appears,
//! stays above the other windows and is left out of the task bar, so that
//! the text keeps going where the user types.

use std::ffi::{CStr, c_ulong, c_void};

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
        window.connect_realize(|window| {
            if let Some(surface) = window.surface() {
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
            }
        });
        window.connect_map(|window| {
            let Some(xid) = window.surface().and_then(|surface| xid(&surface)) else {
                return;
            };
            // GTK 4 cannot keep a window above; the window manager takes it
            // once it manages the window.
            glib::spawn_future_local(async move {
                let kept =
                    gtk::gio::spawn_blocking(move || tw_platform::x11_above::keep_above(xid)).await;
                if let Ok(Err(error)) = kept {
                    eprintln!("typewhisper: the live text window does not stay above: {error}");
                }
            });
        });
        Self { window, text }
    }

    /// Shows `text` in the look the user set, under `title`; empty text hides
    /// the window.
    pub fn set_text(&self, text: &str, look: &LiveLook, title: &str) {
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
        if !self.window.is_visible() {
            self.window.set_visible(true);
        }
    }
}

type GetXid = unsafe extern "C" fn(*mut c_void) -> c_ulong;
type SetUserTime = unsafe extern "C" fn(*mut c_void, u32);
type SetHint = unsafe extern "C" fn(*mut c_void, i32);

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
