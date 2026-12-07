//! Gives Esc and Enter back on KDE Plasma when the app ends without doing
//! so itself.
//!
//! While a dictation records, the app takes Esc, and for some workflows
//! Return, in kglobalacceld (see `kglobalaccel`). kglobalacceld keeps a key
//! until it is told otherwise and does not notice that the app is gone. An
//! app that crashed or was killed while it recorded would leave Return taken
//! from every app until it starts again. A panic hook would not help against
//! a crash in C code or `kill -9`.
//!
//! So the app starts a guard: the same program, which waits for its input to
//! end. Only the app holds the other end, so the input ends with the app,
//! however it ends; the guard then removes both shortcuts and quits. When
//! the app quits normally it has removed them already. A restart with exec
//! ends the input too, and the new program starts a guard of its own.
//!
//! A guard the app starts itself runs in the app's systemd scope, and goes
//! with it when the whole scope is killed, as systemd-oomd does under memory
//! pressure; the next start then gives the keys back. A Flatpak does better:
//! the Flatpak portal starts the guard in a new sandbox of the app, which
//! has a scope of its own.

use std::cell::RefCell;
use std::ffi::OsString;
use std::io::Read;
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};

use gtk::{gio, glib};

use crate::kglobalaccel;
use crate::sandbox;

/// The argument that makes the program the guard.
const ARGUMENT: &str = "--give-back-keys";

thread_local! {
    /// The app's end of the guard's input, open while the app runs.
    static INPUT: RefCell<Option<UnixStream>> = const { RefCell::new(None) };
}

/// Whether the program runs as the guard.
pub fn wanted(args: &[OsString]) -> bool {
    args.len() == 2 && args[1] == ARGUMENT
}

/// The guard: waits until the app is gone, then gives Esc and Enter back.
/// Returns the exit code.
pub fn run() -> i32 {
    let mut input = std::io::stdin().lock();
    let mut buffer = [0; 64];
    loop {
        match input.read(&mut buffer) {
            Ok(0) => break,
            // The app writes nothing; anything else is no reason to stop.
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => break,
        }
    }
    let Ok(bus) = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE) else {
        return 1;
    };
    for grab in [kglobalaccel::ESCAPE, kglobalaccel::SUBMIT] {
        kglobalaccel::release_sync(&bus, &grab);
    }
    0
}

/// Starts the guard. Called once the app has found kglobalacceld.
pub async fn start(bus: gio::DBusConnection) {
    if let Err(error) = try_start(&bus).await {
        eprintln!("typewhisper: Esc and Enter have no guard: {error}");
    }
}

async fn try_start(bus: &gio::DBusConnection) -> Result<(), String> {
    let program = tw_platform::executable().map_err(|e| e.to_string())?;
    let (ours, theirs) = UnixStream::pair().map_err(|e| e.to_string())?;
    if sandbox::in_flatpak() {
        let Some(program) = program.to_str() else {
            return Err(format!("{} is not UTF-8", program.display()));
        };
        sandbox::start_with_input(bus, &[program, ARGUMENT], theirs).await?;
    } else {
        start_here(&program, theirs).map_err(|e| e.to_string())?;
    }
    INPUT.set(Some(ours));
    Ok(())
}

fn start_here(program: &Path, input: UnixStream) -> std::io::Result<()> {
    let guard = Command::new(program)
        .arg(ARGUMENT)
        .stdin(Stdio::from(OwnedFd::from(input)))
        .stdout(Stdio::null())
        // Ctrl+C in the terminal that started the app reaches only the app.
        .process_group(0)
        .spawn()?;
    // Collects it once it has ended.
    if let Ok(pid) = i32::try_from(guard.id()) {
        glib::child_watch_add(glib::Pid(pid), |_, _| {});
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_argument_alone_makes_the_guard() {
        let args = |list: &[&str]| -> Vec<OsString> { list.iter().map(OsString::from).collect() };
        assert!(wanted(&args(&["typewhisper", "--give-back-keys"])));
        assert!(!wanted(&args(&["typewhisper"])));
        assert!(!wanted(&args(&["typewhisper", "--background"])));
        assert!(!wanted(&args(&["typewhisper", "--give-back-keys", "x"])));
        // The command line tool does not take it for one of its own.
        assert!(!crate::cli::wanted(&args(&["typewhisper", ARGUMENT])));
    }
}
