//! SIGTERM, SIGINT and SIGHUP quit the app the way Quit does, so that
//! `kill`, a logout, Ctrl+C or closing the terminal still give other apps
//! their volume back and unload what the app set up in the desktop. Once
//! one of them came, all have their default action again: a second signal
//! ends the app at once, should cleaning up hang. The same holds once the
//! app quits by any other way. A signal the app was started with ignored,
//! as `nohup` does with SIGHUP, stays ignored, as in bash and Python.

use std::cell::RefCell;
use std::ffi::c_int;
use std::rc::Rc;

use gtk::glib;
use gtk::glib::translate::{FromGlibPtrFull, ToGlibPtr};
use gtk::prelude::*;

/// The signals that ask a program to end.
const SIGNALS: [c_int; 3] = [libc::SIGTERM, libc::SIGINT, libc::SIGHUP];

unsafe extern "C" {
    // GLib has it since 2.30; the glib crate no longer binds it.
    fn g_unix_signal_source_new(signum: c_int) -> *mut glib::ffi::GSource;
}

/// Quits `application` on the first of the signals, and gives them their
/// default action back once it quits.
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
    /// Calls `quit` on `context` when the first of the signals comes that
    /// is not ignored.
    fn watch(context: &glib::MainContext, quit: impl Fn() + 'static) -> Rc<Self> {
        let signals = Rc::new(Self {
            sources: RefCell::new(Vec::new()),
            quit: Box::new(quit),
        });
        for signal in SIGNALS.into_iter().filter(|&signal| !ignored(signal)) {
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

/// Whether `signal` is ignored, as it was when the app started: GLib's
/// handler would replace that.
fn ignored(signal: c_int) -> bool {
    handler(signal) == libc::SIG_IGN
}

/// The current handler of `signal`.
fn handler(signal: c_int) -> libc::sighandler_t {
    // SAFETY: all zeros is a valid `sigaction`, and a null action only
    // reads the current one into it.
    let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
    let read = unsafe { libc::sigaction(signal, std::ptr::null(), &mut action) };
    if read == 0 {
        action.sa_sigaction
    } else {
        libc::SIG_DFL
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
        ![libc::SIG_DFL, libc::SIG_IGN].contains(&handler(signal))
    }

    fn all_are(signals: &[c_int], wanted: libc::sighandler_t) -> bool {
        signals.iter().all(|&signal| handler(signal) == wanted)
    }

    fn assert_default() {
        assert!(all_are(&SIGNALS, libc::SIG_DFL));
    }

    fn set_handler(signal: c_int, handler: libc::sighandler_t) {
        // SAFETY: only the default or ignoring, no function of ours.
        assert_ne!(unsafe { libc::signal(signal, handler) }, libc::SIG_ERR);
    }

    // One test, since a signal reaches every source in the process.
    #[test]
    fn the_first_signal_quits_and_the_next_one_ends_the_program() {
        // As a shell may have started the tests with some of them ignored.
        for signal in SIGNALS {
            set_handler(signal, libc::SIG_DFL);
        }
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

        // Signals ignored at the start, as SIGINT for a program a shell
        // starts in the background and SIGHUP under `nohup`, stay ignored,
        // also once the others have their default again.
        let ignored = [libc::SIGINT, libc::SIGHUP];
        for signal in ignored {
            set_handler(signal, libc::SIG_IGN);
        }
        let signals = Signals::watch(&context, count.clone());
        assert!(caught(libc::SIGTERM));
        assert!(all_are(&ignored, libc::SIG_IGN));
        signals.release();
        assert!(all_are(&ignored, libc::SIG_IGN));
        for signal in ignored {
            set_handler(signal, libc::SIG_DFL);
        }
        assert_default();

        let _signals = Signals::watch(&context, count);
        // Without GLib's handler, the signal would end the tests.
        assert!(caught(libc::SIGTERM));
        // SAFETY: GLib catches it now.
        assert_eq!(unsafe { libc::raise(libc::SIGTERM) }, 0);
        let deadline = Instant::now() + Duration::from_secs(5);
        while quits.get() == 0 && Instant::now() < deadline {
            if !context.iteration(false) {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        assert_eq!(quits.get(), 1);
        // SIGINT and SIGHUP too, which did not come.
        assert_default();
    }
}
