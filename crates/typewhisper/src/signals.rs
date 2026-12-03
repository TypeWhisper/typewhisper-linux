//! SIGTERM, SIGINT and SIGHUP quit the app the way Quit does, so that
//! `kill`, a logout, Ctrl+C or closing the terminal still give other apps
//! their volume back and unload what the app set up in the desktop. Once
//! one of them came, all have their default action again: a second signal
//! ends the app at once, should cleaning up hang. The same holds once the
//! app quits by any other way. A signal the app was started with ignored,
//! as `nohup` does with SIGHUP, stays ignored, as in bash and Python.
//!
//! SIGHUP may mean that the terminal is gone. Writing to it then fails, and
//! `eprintln!` panics on that while the app cleans up, so its output that
//! went to the terminal or through a pipe goes nowhere from then on.

use std::cell::RefCell;
use std::ffi::c_int;
use std::os::fd::AsRawFd;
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
            move |signal| {
                if signal == libc::SIGHUP {
                    leave_terminal(&[libc::STDOUT_FILENO, libc::STDERR_FILENO]);
                }
                application.quit();
            }
        ),
    );
    application.connect_shutdown(move |_| signals.release());
}

/// The GLib sources that catch the signals while the app runs.
struct Signals {
    sources: RefCell<Vec<glib::Source>>,
    quit: Box<dyn Fn(c_int)>,
}

/// What a source hands its callback: the signal it watches.
struct Watch {
    signals: Rc<Signals>,
    signal: c_int,
}

impl Signals {
    /// Calls `quit` with the signal on `context` when the first of the
    /// signals comes that is not ignored.
    fn watch(context: &glib::MainContext, quit: impl Fn(c_int) + 'static) -> Rc<Self> {
        let signals = Rc::new(Self {
            sources: RefCell::new(Vec::new()),
            quit: Box::new(quit),
        });
        for signal in SIGNALS.into_iter().filter(|&signal| !ignored(signal)) {
            // SAFETY: GLib returns a new source that this call owns.
            let source = unsafe { glib::Source::from_glib_full(g_unix_signal_source_new(signal)) };
            let data = Box::into_raw(Box::new(Watch {
                signals: Rc::clone(&signals),
                signal,
            }));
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

/// Sends those of `fds` that may have lost their reader to /dev/null: a
/// terminal, a pipe or anything else but a file or a socket, such as the
/// journal's, which outlive the terminal.
fn leave_terminal(fds: &[c_int]) {
    let Ok(null) = std::fs::OpenOptions::new().write(true).open("/dev/null") else {
        return;
    };
    for &fd in fds {
        if !outlives_terminal(fd) {
            // SAFETY: both are open, and `dup2` replaces `fd` in one step.
            unsafe { libc::dup2(null.as_raw_fd(), fd) };
        }
    }
}

/// Whether `fd` is a file or a socket.
fn outlives_terminal(fd: c_int) -> bool {
    // SAFETY: all zeros is a valid `stat`, which `fstat` fills.
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(fd, &mut stat) } != 0 {
        return false;
    }
    matches!(stat.st_mode & libc::S_IFMT, libc::S_IFREG | libc::S_IFSOCK)
}

unsafe extern "C" fn dispatch(data: glib::ffi::gpointer) -> glib::ffi::gboolean {
    // SAFETY: `data` is the box `watch` made; GLib keeps it while the
    // callback runs.
    let watch = unsafe { &*data.cast::<Watch>() };
    watch.signals.release();
    (watch.signals.quit)(watch.signal);
    glib::ffi::G_SOURCE_REMOVE
}

unsafe extern "C" fn free(data: glib::ffi::gpointer) {
    // SAFETY: GLib calls it once, with the box `watch` made.
    drop(unsafe { Box::from_raw(data.cast::<Watch>()) });
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::fs::File;
    use std::io::{Read, Write};
    use std::os::fd::{FromRawFd, OwnedFd};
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
        let came = Rc::new(Cell::new(0));
        let count = glib::clone!(
            #[strong]
            quits,
            #[strong]
            came,
            move |signal| {
                quits.set(quits.get() + 1);
                came.set(signal);
            }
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

        // The quit learns which signal came, as SIGHUP needs more.
        for (round, signal) in [libc::SIGTERM, libc::SIGHUP].into_iter().enumerate() {
            let _signals = Signals::watch(&context, count.clone());
            // Without GLib's handler, the signal would end the tests.
            assert!(caught(signal));
            // SAFETY: GLib catches it now.
            assert_eq!(unsafe { libc::raise(signal) }, 0);
            let deadline = Instant::now() + Duration::from_secs(5);
            while quits.get() == round && Instant::now() < deadline {
                if !context.iteration(false) {
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
            assert_eq!(quits.get(), round + 1);
            assert_eq!(came.get(), signal);
            // The others too, which did not come.
            assert_default();
        }
    }

    /// A pipe that never blocks, read end first.
    fn pipe() -> (OwnedFd, OwnedFd) {
        let mut fds = [0; 2];
        // SAFETY: `pipe2` fills both on success, and nothing else owns them.
        assert_eq!(
            unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_NONBLOCK) },
            0
        );
        unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) }
    }

    #[test]
    fn output_through_a_pipe_goes_nowhere_after_the_terminal_left() {
        let (read, write) = pipe();
        leave_terminal(&[write.as_raw_fd()]);
        let mut written = File::from(write);
        // A write that would fail once the reader is gone now works.
        written.write_all(b"cleaning up\n").unwrap();
        drop(written);
        let mut text = String::new();
        File::from(read).read_to_string(&mut text).unwrap();
        assert_eq!(text, "");
    }

    #[test]
    fn output_to_a_file_stays_after_the_terminal_left() {
        let path = std::env::temp_dir().join(format!("tw-signals-{}.log", std::process::id()));
        let mut file = File::create(&path).unwrap();
        leave_terminal(&[file.as_raw_fd()]);
        file.write_all(b"cleaning up\n").unwrap();
        drop(file);
        let text = std::fs::read_to_string(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert_eq!(text, "cleaning up\n");
    }
}
