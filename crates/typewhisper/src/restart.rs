//! Starting the app again, which a new app language needs, as on macOS.
//!
//! Once the app has quit, its process runs the program again with exec. A
//! Flatpak stays in its sandbox that way, which ends with the process it
//! started, and a restart needs no portal. Every file and bus connection the
//! old program had open closes then, its bus name included; the app runs
//! once per session, so the new program waits until that name is free
//! before it takes it. The old program's plugins end as their input closes;
//! they are children of the new program then, which collects them.
//!
//! A new Flatpak add-on needs a new sandbox instead, see `sandbox`.

use std::cell::RefCell;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

use gtk::prelude::*;
use gtk::{gio, glib};

/// The page the new program opens. It also tells the program that it starts
/// again.
pub const PAGE_VARIABLE: &str = "TYPEWHISPER_RESTART_PAGE";
/// The bus frees the old program's name right after it is gone, but the new
/// program does not wait for ever.
const NAME_WAIT: Duration = Duration::from_secs(5);
const NAME_POLL: Duration = Duration::from_millis(50);

thread_local! {
    /// The program to run and the page to open, once the app has quit.
    static REQUESTED: RefCell<Option<(PathBuf, String)>> = const { RefCell::new(None) };
}

/// The page to open, when the program starts again after a restart.
///
/// # Safety
///
/// It changes the environment, so no other thread may run yet: call it
/// first thing in `main`.
pub unsafe fn take_page() -> Option<String> {
    let page = std::env::var(PAGE_VARIABLE).ok()?;
    // SAFETY: the caller makes sure that no other thread runs. The plugins
    // the app starts do not get the variable.
    unsafe { std::env::remove_var(PAGE_VARIABLE) };
    Some(page)
}

/// Waits until the program before the restart has left the session bus, so
/// that this one does not hand its start to the old one.
pub fn wait_for_previous(app_id: &str) {
    let Ok(bus) = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE) else {
        return;
    };
    let deadline = Instant::now() + NAME_WAIT;
    while Instant::now() < deadline {
        let owned = bus
            .call_sync(
                Some("org.freedesktop.DBus"),
                "/org/freedesktop/DBus",
                "org.freedesktop.DBus",
                "NameHasOwner",
                Some(&(app_id,).to_variant()),
                Some(&<(bool,)>::static_variant_type()),
                gio::DBusCallFlags::NONE,
                1000,
                gio::Cancellable::NONE,
            )
            .ok()
            .and_then(|answer| answer.get::<(bool,)>());
        if owned != Some((true,)) {
            return;
        }
        std::thread::sleep(NAME_POLL);
    }
}

/// Collects the plugins of the program before the restart once they have
/// ended, so that they do not stay behind as zombies. They are this
/// process's only children until it starts plugins of its own.
pub fn collect_previous_children() {
    let me = std::process::id();
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return;
    };
    for entry in entries.flatten() {
        let Some(pid) = entry.file_name().to_str().and_then(|n| n.parse().ok()) else {
            continue;
        };
        let Ok(stat) = std::fs::read_to_string(entry.path().join("stat")) else {
            continue;
        };
        // `<pid> (<name>) <state> <parent> …`; the name may hold anything.
        let parent = stat
            .rsplit_once(')')
            .and_then(|(_, rest)| rest.split_whitespace().nth(1))
            .and_then(|parent| parent.parse::<u32>().ok());
        if parent == Some(me) {
            glib::child_watch_add(glib::Pid(pid), |_, _| {});
        }
    }
}

/// Asks for a restart that opens `page`, once the app has quit. Fails when
/// the program cannot be found, so the app can stay.
pub fn request(page: &str) -> std::io::Result<()> {
    let program = tw_platform::executable()?;
    REQUESTED.with(|requested| *requested.borrow_mut() = Some((program, page.to_owned())));
    Ok(())
}

/// Runs the program again, if a restart was asked for, with `LANGUAGE` as
/// the system set it, so that it picks the app language anew. Otherwise
/// gives `code` back.
pub fn run_if_requested(code: glib::ExitCode) -> glib::ExitCode {
    let Some((program, page)) = REQUESTED.with(|requested| requested.borrow_mut().take()) else {
        return code;
    };
    let mut command = Command::new(&program);
    command.env(PAGE_VARIABLE, page);
    match tw_platform::i18n::system_language_variable() {
        Some(language) => command.env("LANGUAGE", language),
        None => command.env_remove("LANGUAGE"),
    };
    let error = command.exec();
    eprintln!(
        "typewhisper: starting {} again failed: {error}",
        program.display()
    );
    glib::ExitCode::FAILURE
}
