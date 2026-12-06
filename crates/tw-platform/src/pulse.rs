//! What every connection to the audio server in the app shares.

use std::sync::{Mutex, MutexGuard, PoisonError, TryLockError};
use std::time::Duration;

/// Held while a connection to the audio server is made. libpulse sets the
/// process's umask to 077 for a moment while it connects and sets it back
/// after. Two threads that connect at once can leave it at 077, and every
/// file the app creates after that, such as a recording, is the user's
/// alone. So the app's connections take turns here.
static CONNECTING: Mutex<()> = Mutex::new(());

/// How often a thread that waits for its turn looks whether it still wants
/// to connect.
const TURN_POLL: Duration = Duration::from_millis(5);

/// Waits for the turn to connect, as long as `waiting` says to go on
/// waiting; `None` once it says no more. Release the turn once the
/// connection is ready or has failed.
pub fn connecting(waiting: &dyn Fn() -> bool) -> Option<MutexGuard<'static, ()>> {
    loop {
        match CONNECTING.try_lock() {
            Ok(turn) => return Some(turn),
            Err(TryLockError::Poisoned(poisoned)) => return Some(poisoned.into_inner()),
            Err(TryLockError::WouldBlock) => {}
        }
        if !waiting() {
            return None;
        }
        std::thread::sleep(TURN_POLL);
    }
}

/// Waits for the turn to connect for as long as it takes.
pub fn connecting_now() -> MutexGuard<'static, ()> {
    CONNECTING.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn a_thread_waits_its_turn_or_gives_up() {
        let turn = connecting(&|| true).unwrap();
        let wanted = AtomicBool::new(true);
        std::thread::scope(|scope| {
            let waiter = scope.spawn(|| connecting(&|| wanted.load(Ordering::Acquire)).is_some());
            std::thread::sleep(Duration::from_millis(30));
            wanted.store(false, Ordering::Release);
            assert!(!waiter.join().unwrap());
        });
        drop(turn);
        assert!(connecting(&|| false).is_some());
    }
}
