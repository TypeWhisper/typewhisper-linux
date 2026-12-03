//! SIGTERM and SIGINT quit the app the way Quit does, so that `kill`, a
//! logout or Ctrl+C in a terminal still give other apps their volume back
//! and unload what the app set up in the desktop. Once one of them came,
//! both have their default action again: a second signal ends the app at
//! once, should cleaning up hang. The same holds once the app quits by any
//! other way.

use std::cell::RefCell;
use std::ffi::c_int;
use std::rc::Rc;

use gtk::glib;
use gtk::glib::translate::{FromGlibPtrFull, ToGlibPtr};
use gtk::prelude::*;

/// The signals that ask a program to end.
const SIGNALS: [c_int; 2] = [libc::SIGTERM, libc::SIGINT];

unsafe extern "C" {
    // GLib has it since 2.30; the glib crate no longer binds it.
    fn g_unix_signal_source_new(signum: c_int) -> *mut glib::ffi::GSource;
}

/// Quits `application` on the first SIGTERM or SIGINT, and gives both
/// their default action back once it quits.
pub fn quit_on_signals(application: &adw::Application) {
    let signals = Signals::watch(
        &glib::MainContext::default(),
        glib::clone!(
            #[weak]
            application,
            move || application.quit()
        ),
    );
    application.connect_shutdown(move |_| signals.release());
}

/// The GLib sources that catch the signals while the app runs.
struct Signals {
    sources: RefCell<Vec<glib::Source>>,
    quit: Box<dyn Fn()>,
}

impl Signals {
    /// Calls `quit` on `context` when the first of the signals comes.
    fn watch(context: &glib::MainContext, quit: impl Fn() + 'static) -> Rc<Self> {
        let signals = Rc::new(Self {
            sources: RefCell::new(Vec::new()),
            quit: Box::new(quit),
        });
        for signal in SIGNALS {
            // SAFETY: GLib returns a new source that this call owns.
            let source = unsafe { glib::Source::from_glib_full(g_unix_signal_source_new(signal)) };
            let data = Box::into_raw(Box::new(Rc::clone(&signals)));
            // SAFETY: GLib passes `data` to `dispatch` and frees it with
            // `free` once the source is gone, and the source is not attached
            // yet.
            unsafe {
                glib::ffi::g_source_set_callback(
                    source.to_glib_none().0,
                    Some(dispatch),
                    data.cast(),
                    Some(free),
                );
            }
            source.attach(Some(context));
            signals.sources.borrow_mut().push(source);
        }
        signals
    }

    /// Removes the sources. GLib gives a signal its default action again
    /// once no source watches it.
    fn release(&self) {
        for source in self.sources.take() {
            source.destroy();
        }
    }
}

unsafe extern "C" fn dispatch(data: glib::ffi::gpointer) -> glib::ffi::gboolean {
    // SAFETY: `data` is the box `watch` made; GLib keeps it while the
    // callback runs.
    let signals = unsafe { &*data.cast::<Rc<Signals>>() };
    signals.release();
    (signals.quit)();
    glib::ffi::G_SOURCE_REMOVE
}

unsafe extern "C" fn free(data: glib::ffi::gpointer) {
    // SAFETY: GLib calls it once, with the box `watch` made.
    drop(unsafe { Box::from_raw(data.cast::<Rc<Signals>>()) });
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::time::{Duration, Instant};

    use super::*;

    fn caught(signal: c_int) -> bool {
        // SAFETY: a null action only reads the current one.
        let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
        let read = unsafe { libc::sigaction(signal, std::ptr::null(), &mut action) };
        assert_eq!(read, 0);
        action.sa_sigaction != libc::SIG_DFL
    }

    fn assert_default() {
        assert!(SIGNALS.iter().all(|&signal| !caught(signal)));
    }

    // One test, since a signal reaches every source in the process.
    #[test]
    fn the_first_signal_quits_and_the_next_one_ends_the_program() {
        let context = glib::MainContext::new();
        let quits = Rc::new(Cell::new(0));
        let count = glib::clone!(
            #[strong]
            quits,
            move || quits.set(quits.get() + 1)
        );

        // Quitting by another way gives the signals their default.
        let signals = Signals::watch(&context, count.clone());
        assert!(SIGNALS.iter().all(|&signal| caught(signal)));
        signals.release();
        assert_default();
        assert_eq!(quits.get(), 0);

        let _signals = Signals::watch(&context, count);
        // SAFETY: GLib catches it now.
        assert_eq!(unsafe { libc::raise(libc::SIGTERM) }, 0);
        let deadline = Instant::now() + Duration::from_secs(5);
        while quits.get() == 0 && Instant::now() < deadline {
            if !context.iteration(false) {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        assert_eq!(quits.get(), 1);
        // SIGINT too, which did not come.
        assert_default();
    }
}
