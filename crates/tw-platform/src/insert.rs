//! Inserting text into the focused app through the RemoteDesktop and Clipboard portals.
//!
//! The text goes on the clipboard through the Clipboard portal, then the portal's
//! virtual keyboard presses Ctrl+V, or Ctrl+Shift+V in a terminal, which passes
//! Ctrl+V on to the program running in it. Typing characters one by one is no option:
//! keysyms that the active layout lacks (umlauts on a US layout, emoji, CJK) are
//! dropped by the compositor.
//!
//! A session is opened per insertion and closed right after, because GNOME shows
//! a remote-control indicator while one is open. The restore token from the first
//! approval lets later sessions start without a dialog.
//!
//! To preserve the clipboard, the session reads what the clipboard holds before
//! the paste and offers it again afterwards. The desktop fetches it once, as it
//! does with every new selection, and keeps it after the session closes.
//!
//! Where the compositor offers Wayland data-control (KDE Plasma, wlroots), the
//! clipboard goes through that instead, see [`crate::data_control`], and the
//! portal session only presses the keys.
//!
//! [`TextInserter::insert_checked`] asks the caller once more right before the
//! paste keys go down, after the desktop's approval and with the text on the
//! clipboard, so that a paste locked to a field can still be called off.
//!
//! [`TextInserter::copy`] only puts text on the clipboard, the same way. A menu
//! in the panel or the tray leaves the app without a focused window, and
//! Wayland lets only the app in front set the clipboard on its own.
//!
//! The paste keys go as keysyms, so the desktop finds V in the active layout,
//! or as keycodes where keysyms lose the modifiers, see [`KeyInput`].
//!
//! A workflow may ask for Enter after its text, as on macOS. The same session
//! presses Return once the target had [`PASTE_GRACE`] to fetch the text, and
//! only when the paste went out: through the portal, when the text was
//! fetched; in an X11 session, when the app in front fetched it.
//!
//! X11 sessions have no RemoteDesktop portal and need none: there the app owns
//! the clipboard and presses the keys through XTEST itself, see [`crate::x11`].

use std::io::Write;
use std::path::PathBuf;
use std::time::Duration;

use ashpd::desktop::clipboard::{
    Clipboard, RequestClipboardOptions, SelectionOwnerChanged, SetSelectionOptions,
};
use ashpd::desktop::remote_desktop::{
    DeviceType, KeyState, NotifyKeyboardKeycodeOptions, NotifyKeyboardKeysymOptions, RemoteDesktop,
    SelectDevicesOptions, StartOptions,
};
use ashpd::desktop::{CreateSessionOptions, PersistMode, Session};
use ashpd::zbus;
use async_io::Timer;

use crate::i18n::{n_, tr, tr_with};
use futures_util::{AsyncReadExt, FutureExt, Stream, StreamExt, future, pin_mut};

const KEYSYM_CONTROL_L: i32 = 0xffe3;
const KEYSYM_SHIFT_L: i32 = 0xffe1;
const KEYSYM_V: i32 = 0x76;
const KEYSYM_RETURN: i32 = 0xff0d;
/// The evdev code of Return, KEY_ENTER, which layouts leave where it is.
const KEYCODE_ENTER: i32 = 28;
/// The clipboard types of text, in the order they are read.
pub const MIME_TYPES: &[&str] = &[
    "text/plain;charset=utf-8",
    "text/plain",
    "UTF8_STRING",
    "TEXT",
    "STRING",
];
/// Gap between key events. Without it, GNOME pasted nothing in tests.
const KEY_GAP: Duration = Duration::from_millis(50);
/// Time the target app gets to fetch the clipboard after Ctrl+V.
const PASTE_GRACE: Duration = Duration::from_millis(400);
/// The portal reports the current clipboard owner right after the session starts.
const OWNER_WAIT: Duration = Duration::from_millis(300);
/// Longest wait for one clipboard type to be read.
const READ_TIMEOUT: Duration = Duration::from_millis(500);
/// Clipboard text larger than this does not go into a snippet.
pub const TEXT_LIMIT: u64 = 1024 * 1024;
/// Clipboard content larger than this in total is not preserved.
const SNAPSHOT_LIMIT: u64 = 32 * 1024 * 1024;
/// How long a late owner report may take once a read showed the clipboard has content.
const LATE_REPORT_WAIT: Duration = Duration::from_secs(1);
/// Longest wait for the desktop to fetch the restored content.
const RESTORE_WAIT: Duration = Duration::from_millis(500);
/// The restore is done when no further type was fetched for this long.
const RESTORE_QUIET: Duration = Duration::from_millis(150);
/// Longest wait for the desktop to fetch copied text.
const COPY_WAIT: Duration = Duration::from_secs(1);

/// The clipboard content before a paste, one entry per MIME type.
type Snapshot = Vec<(String, Vec<u8>)>;

/// The keys that paste in the focused app.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PasteKeys {
    #[default]
    ControlV,
    /// Terminals paste with these.
    ControlShiftV,
}

/// How the portal's virtual keyboard presses the paste keys.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum KeyInput {
    /// Keysyms: the desktop finds the keys in the active layout.
    #[default]
    Keysyms,
    /// Evdev keycodes of the keys that type Control, Shift and v in the
    /// keymap, which options such as swapping Ctrl and Caps Lock change.
    /// KWin 6.6.0 to 6.6.5 needs them: a keysym clears the modifiers held
    /// at that moment, so Ctrl+V as keysyms arrives as "v" alone.
    Keycodes { control: i32, shift: i32, v: i32 },
}

/// Whether [`TextInserter::insert_checked`] pressed the paste keys.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Paste {
    Sent,
    /// The check right before the keys failed, so none were pressed.
    Withheld,
}

/// A key on the virtual keyboard.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Key {
    Keysym(i32),
    Keycode(i32),
}

#[derive(Debug)]
pub enum InsertError {
    /// The clipboard could not be set through data-control.
    Clipboard(String),
    /// The user denied the request or left keyboard or clipboard access switched off.
    NotAllowed(&'static str),
    /// No clipboard request was answered, so the text cannot have arrived.
    NotDelivered,
    /// The desktop did not fetch copied text.
    NotCopied,
    Portal(ashpd::Error),
    /// The X server did not let the app paste.
    X11(String),
}

impl std::fmt::Display for InsertError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            InsertError::NotAllowed(what) => f.write_str(&tr(what)),
            InsertError::Clipboard(error) => f.write_str(&tr_with(
                "The clipboard could not be set: {error}",
                &[("error", error)],
            )),
            InsertError::NotDelivered => f.write_str(&tr(
                "The text did not reach the clipboard, so nothing was pasted.",
            )),
            InsertError::NotCopied => f.write_str(&tr("The text did not reach the clipboard.")),
            InsertError::Portal(error) => f.write_str(&tr_with(
                "The desktop refused the insertion: {error}",
                &[("error", &error.to_string())],
            )),
            InsertError::X11(error) => f.write_str(&tr_with(
                "The desktop refused the insertion: {error}",
                &[("error", error)],
            )),
        }
    }
}

impl From<ashpd::Error> for InsertError {
    fn from(error: ashpd::Error) -> Self {
        InsertError::Portal(error)
    }
}

pub struct TextInserter {
    connection: zbus::Connection,
    token_file: PathBuf,
}

impl TextInserter {
    pub fn new(connection: zbus::Connection, token_file: PathBuf) -> Self {
        Self {
            connection,
            token_file,
        }
    }

    /// True once the user has approved remote control and the desktop gave a
    /// restore token. X11 asks for no approval.
    pub fn is_approved(&self) -> bool {
        crate::x11::is_session() || self.token_file.exists()
    }

    /// Asks for approval (dialog on first use) without inserting anything.
    pub async fn approve(&self) -> Result<(), InsertError> {
        if crate::x11::is_session() {
            return Ok(());
        }
        let (_, _, session) = self.open().await?;
        let _ = session.close().await;
        Ok(())
    }

    /// Pastes `text` into the focused app with `keys`, pressed as `input`
    /// says, and with `then_enter` presses Return after it. With
    /// `preserve_clipboard`, the clipboard holds its previous content again
    /// afterwards.
    pub async fn insert(
        &self,
        text: &str,
        preserve_clipboard: bool,
        keys: PasteKeys,
        input: KeyInput,
        then_enter: bool,
    ) -> Result<(), InsertError> {
        self.insert_checked(
            text,
            preserve_clipboard,
            keys,
            input,
            then_enter,
            async || true,
        )
        .await
        .map(drop)
    }

    /// Pastes like [`Self::insert`], but asks `still_wanted` right before the
    /// keys go down: after the desktop's approval, which may wait for the
    /// user, and with the text on the clipboard. When it answers false, no
    /// key is pressed, and the clipboard ends as after a paste: with
    /// `preserve_clipboard` its previous content returns, otherwise the text
    /// stays.
    pub async fn insert_checked(
        &self,
        text: &str,
        preserve_clipboard: bool,
        keys: PasteKeys,
        input: KeyInput,
        then_enter: bool,
        still_wanted: impl AsyncFnOnce() -> bool,
    ) -> Result<Paste, InsertError> {
        if crate::x11::is_session() {
            return insert_x11(text, preserve_clipboard, keys, then_enter, still_wanted).await;
        }
        let keys = key_events(keys, input);
        let enter = if then_enter {
            return_events(input).to_vec()
        } else {
            Vec::new()
        };
        if crate::data_control::available().await {
            return self
                .insert_with_data_control(text, preserve_clipboard, &keys, &enter, still_wanted)
                .await;
        }
        // Subscribed before the session starts, so the first report is not missed.
        let watcher = Clipboard::with_connection(self.connection.clone()).await?;
        let owners = if preserve_clipboard {
            Some(watcher.receive_selection_owner_changed().await?)
        } else {
            None
        };
        let (remote, clipboard, session) = self.open().await?;
        let result = match owners {
            Some(owners) => {
                pin_mut!(owners);
                let saved = snapshot(&clipboard, &session, owners.as_mut()).await;
                paste(
                    &remote,
                    &clipboard,
                    &session,
                    text.as_bytes(),
                    &keys,
                    &enter,
                    saved.as_ref(),
                    owners,
                    still_wanted,
                )
                .await
            }
            None => {
                paste(
                    &remote,
                    &clipboard,
                    &session,
                    text.as_bytes(),
                    &keys,
                    &enter,
                    None,
                    futures_util::stream::pending(),
                    still_wanted,
                )
                .await
            }
        };
        let _ = session.close().await;
        result
    }

    /// Puts `text` on the clipboard, without pasting it. Through the portal,
    /// the session stays open until the desktop has fetched the text, which it
    /// keeps after the session closes.
    pub async fn copy(&self, text: &str) -> Result<(), InsertError> {
        if crate::x11::is_session() {
            let text = text.to_owned();
            return crate::x11::unblock(move || crate::x11::offer(&text))
                .await
                .map(drop)
                .map_err(InsertError::Clipboard);
        }
        if crate::data_control::available().await {
            return crate::data_control::offer_text(text, false)
                .await
                .map(drop)
                .map_err(InsertError::Clipboard);
        }
        let (_remote, clipboard, session) = self.open().await?;
        let result = offer(&clipboard, &session, text.as_bytes()).await;
        let _ = session.close().await;
        result
    }

    /// The clipboard's text, as a snippet's clipboard placeholder needs it.
    /// Through the portal only once the user has approved it, so that
    /// reading asks nothing. `None` when there is no text to read.
    ///
    /// Also `None` in an X11 session, where [`TextInserter::is_approved`] is
    /// true without a restore token: a portal session there would ask for
    /// approval or fail, and any client can read the clipboard, the app's
    /// GTK side included.
    pub async fn read_text(&self) -> Option<String> {
        if crate::x11::is_session() {
            return None;
        }
        if crate::data_control::available().await {
            return crate::data_control::text(TEXT_LIMIT, READ_TIMEOUT * 4).await;
        }
        if !self.is_approved() {
            return None;
        }
        let (_remote, clipboard, session) = self.open().await.ok()?;
        let mut text = None;
        for mime in MIME_TYPES {
            if let Some(bytes) = read_selection(&clipboard, &session, mime, TEXT_LIMIT).await {
                text = String::from_utf8(bytes).ok();
                break;
            }
        }
        let _ = session.close().await;
        text
    }

    /// Sets the clipboard through data-control, presses the paste keys
    /// through the portal, then `enter`, if any, and, if asked, puts the
    /// previous content back. Without a served transfer to count, a failed
    /// paste cannot be detected here.
    async fn insert_with_data_control(
        &self,
        text: &str,
        preserve_clipboard: bool,
        keys: &[(Key, KeyState)],
        enter: &[(Key, KeyState)],
        still_wanted: impl AsyncFnOnce() -> bool,
    ) -> Result<Paste, InsertError> {
        use crate::data_control;
        // The portal comes first: if it refuses, the clipboard stays untouched.
        let (remote, _clipboard, session) = self.open().await?;
        // Read after the portal's dialog, so text copied while it was open counts.
        let saved = if preserve_clipboard {
            data_control::snapshot(SNAPSHOT_LIMIT, READ_TIMEOUT * 4).await
        } else {
            None
        };
        // With the setting on, clipboard managers should not keep the dictation,
        // as on macOS.
        let replaced = match data_control::offer_text(text, preserve_clipboard).await {
            Ok(replaced) => replaced,
            Err(error) => {
                let _ = session.close().await;
                return Err(InsertError::Clipboard(error));
            }
        };
        let pressed = async {
            if !still_wanted().await {
                return Ok(Paste::Withheld);
            }
            press(&remote, &session, keys).await?;
            Timer::after(PASTE_GRACE).await;
            if !enter.is_empty() {
                press(&remote, &session, enter).await?;
            }
            Ok::<Paste, InsertError>(Paste::Sent)
        }
        .await;
        let _ = session.close().await;
        // The previous content comes back even when the keys failed. If another
        // app copied something meanwhile, its content stays.
        let mut restored = Ok(());
        if preserve_clipboard && !replaced.load(std::sync::atomic::Ordering::Acquire) {
            match saved {
                Some(saved) if saved.is_empty() => data_control::clear().await,
                Some(saved) => {
                    restored = data_control::offer_snapshot(saved)
                        .await
                        .map(|_| ())
                        .map_err(InsertError::Clipboard);
                }
                // Not readable in full: the dictated text stays.
                None => {}
            }
        }
        let pasted = pressed?;
        restored.map(|()| pasted)
    }

    async fn open(
        &self,
    ) -> Result<(RemoteDesktop, Clipboard, Session<RemoteDesktop>), InsertError> {
        let remote = RemoteDesktop::with_connection(self.connection.clone()).await?;
        let clipboard = Clipboard::with_connection(self.connection.clone()).await?;
        let session = remote
            .create_session(CreateSessionOptions::default())
            .await?;
        if let Err(error) = self.start(&remote, &clipboard, &session).await {
            let _ = session.close().await;
            return Err(error);
        }
        Ok((remote, clipboard, session))
    }

    async fn start(
        &self,
        remote: &RemoteDesktop,
        clipboard: &Clipboard,
        session: &Session<RemoteDesktop>,
    ) -> Result<(), InsertError> {
        clipboard
            .request(session, RequestClipboardOptions::default())
            .await?;
        let token = std::fs::read_to_string(&self.token_file).ok();
        let mut options = SelectDevicesOptions::default()
            .set_devices(DeviceType::KEYBOARD)
            .set_persist_mode(PersistMode::ExplicitlyRevoked);
        if let Some(token) = token.as_deref() {
            options = options.set_restore_token(token.trim());
        }
        remote.select_devices(session, options).await?.response()?;
        let selected = remote
            .start(session, None, StartOptions::default())
            .await?
            .response()?;
        let refusal = if !selected.devices().contains(DeviceType::KEYBOARD) {
            Some(n_(
                "TypeWhisper may not type. Allow remote interaction in the desktop's dialog.",
            ))
        } else if !selected.is_clipboard_enabled() {
            Some(n_(
                "TypeWhisper may not use the clipboard. Allow clipboard access in the desktop's dialog.",
            ))
        } else {
            None
        };
        // Every start returns a new token; the old one is used up. A token for an
        // incomplete grant is dropped, so the next attempt shows the dialog again
        // and the app does not count it as approved.
        match (refusal, selected.restore_token()) {
            (None, Some(token)) => {
                let _ = crate::files::write_private(&self.token_file, token.as_bytes());
            }
            _ => {
                let _ = std::fs::remove_file(&self.token_file);
            }
        }
        match refusal {
            Some(text) => Err(InsertError::NotAllowed(text)),
            None => Ok(()),
        }
    }
}

/// Pastes in an X11 session: owns the clipboard with `text`, presses the keys
/// through XTEST, with `then_enter` Return once the text was fetched, and,
/// if asked, puts the previous content back, unless another app copied
/// something meanwhile.
async fn insert_x11(
    text: &str,
    preserve_clipboard: bool,
    keys: PasteKeys,
    then_enter: bool,
    still_wanted: impl AsyncFnOnce() -> bool,
) -> Result<Paste, InsertError> {
    use crate::x11;
    let saved = if preserve_clipboard {
        x11::unblock(|| x11::snapshot(SNAPSHOT_LIMIT, READ_TIMEOUT)).await
    } else {
        None
    };
    let owned = text.to_owned();
    let offer = x11::unblock(move || x11::offer(&owned))
        .await
        .map_err(InsertError::Clipboard)?;
    let pasted = async {
        if !still_wanted().await {
            return Ok(Paste::Withheld);
        }
        let served = x11::unblock(x11::watch_focus).await;
        x11::unblock(move || x11::press_paste(keys))
            .await
            .map_err(InsertError::X11)?;
        // The app in front fetches the text once the keys are in. Without a
        // fetch the text cannot have arrived, unless another owner, such as
        // a clipboard manager, took the clipboard over and served it.
        let deadline = std::time::Instant::now() + PASTE_GRACE + COPY_WAIT;
        Timer::after(PASTE_GRACE).await;
        while x11::served() == served && x11::still_offered(offer) {
            if std::time::Instant::now() >= deadline {
                return Err(InsertError::NotDelivered);
            }
            Timer::after(Duration::from_millis(50)).await;
        }
        if then_enter {
            x11::unblock(x11::press_return)
                .await
                .map_err(InsertError::X11)?;
        }
        Ok(Paste::Sent)
    }
    .await;
    // The previous content comes back even when the keys failed.
    let restored = match saved {
        Some(saved) => x11::unblock(move || x11::restore(saved, offer))
            .await
            .map_err(InsertError::Clipboard),
        // Not readable in full, or not asked for: the dictated text stays.
        None => Ok(()),
    };
    let pasted = pasted?;
    restored.map(|()| pasted)
}

/// Reads every type the clipboard offers. `None` when the content cannot be
/// read in full or is too large; then nothing is restored.
///
/// GNOME reports no owner for an empty clipboard. An empty clipboard comes back
/// as empty text, because an empty selection does not clear it there.
async fn snapshot(
    clipboard: &Clipboard,
    session: &Session<RemoteDesktop>,
    mut owners: std::pin::Pin<
        &mut impl Stream<Item = (Session<RemoteDesktop>, SelectionOwnerChanged)>,
    >,
) -> Option<Snapshot> {
    let empty = || {
        MIME_TYPES
            .iter()
            .map(|mime| ((*mime).to_owned(), Vec::new()))
            .collect()
    };
    let first = future::select(owners.next(), Timer::after(OWNER_WAIT)).await;
    let owner = match first {
        future::Either::Left((Some((_, owner)), _)) => owner,
        _ => {
            // GNOME reports no owner for an empty clipboard and fails a read of
            // it, while a filled clipboard answers. So a failed read means empty.
            if clipboard
                .selection_read(session, MIME_TYPES[0])
                .await
                .is_err()
            {
                return Some(empty());
            }
            // There is content, but only its report lists every type. Without
            // it, a restore could drop formats, so nothing is restored.
            match future::select(owners.next(), Timer::after(LATE_REPORT_WAIT)).await {
                future::Either::Left((Some((_, owner)), _)) => owner,
                _ => return None,
            }
        }
    };
    if owner.session_is_owner() == Some(true) {
        return None;
    }
    if owner.mime_types().is_empty() {
        return Some(empty());
    }
    let mut saved = Snapshot::new();
    let mut total = 0u64;
    for mime in owner.mime_types() {
        // A type that cannot be read in full would come back damaged.
        let bytes = read_selection(clipboard, session, mime, SNAPSHOT_LIMIT - total).await?;
        total += bytes.len() as u64;
        saved.push((mime.clone(), bytes));
    }
    Some(saved)
}

/// Reads one clipboard type. `None` when it fails, times out or exceeds `limit`.
async fn read_selection(
    clipboard: &Clipboard,
    session: &Session<RemoteDesktop>,
    mime: &str,
    limit: u64,
) -> Option<Vec<u8>> {
    let fd = clipboard.selection_read(session, mime).await.ok()?;
    let file = std::fs::File::from(std::os::fd::OwnedFd::from(fd));
    let reader = async_io::Async::new(file).ok()?;
    let mut bytes = Vec::new();
    let complete = {
        // One byte more than the limit shows that the content is too large.
        let mut limited = reader.take(limit + 1);
        let read = limited.read_to_end(&mut bytes);
        pin_mut!(read);
        matches!(
            future::select(read, Timer::after(READ_TIMEOUT)).await,
            future::Either::Left((Ok(_), _))
        )
    };
    (complete && bytes.len() as u64 <= limit).then_some(bytes)
}

#[allow(clippy::too_many_arguments)]
async fn paste(
    remote: &RemoteDesktop,
    clipboard: &Clipboard,
    session: &Session<RemoteDesktop>,
    bytes: &[u8],
    keys: &[(Key, KeyState)],
    enter: &[(Key, KeyState)],
    saved: Option<&Snapshot>,
    owners: impl Stream<Item = (Session<RemoteDesktop>, SelectionOwnerChanged)>,
    still_wanted: impl AsyncFnOnce() -> bool,
) -> Result<Paste, InsertError> {
    let mut transfers = std::pin::pin!(
        clipboard
            .receive_selection_transfer::<RemoteDesktop>()
            .await?
    );
    clipboard
        .set_selection(
            session,
            SetSelectionOptions::default().set_mime_types(MIME_TYPES),
        )
        .await?;

    // The compositor asks for the data right away and again when the target
    // pastes, so transfers are served while the keys are pressed.
    let delivered = std::cell::Cell::new(false);
    let restoring = std::cell::Cell::new(false);
    let restored = Restored::default();
    let serve = async {
        // Portals send session signals only to the session's owner, and this
        // connection has no other remote desktop session open.
        while let Some((_, mime, serial)) = transfers.next().await {
            let data = if restoring.get() {
                saved
                    .into_iter()
                    .flatten()
                    .find(|(saved_mime, _)| *saved_mime == mime)
                    .map(|(_, data)| data.as_slice())
            } else {
                Some(bytes)
            };
            let written = match (data, clipboard.selection_write(session, serial).await) {
                (Some(data), Ok(fd)) => std::fs::File::from(std::os::fd::OwnedFd::from(fd))
                    .write_all(data)
                    .is_ok(),
                _ => false,
            };
            if written {
                if restoring.get() {
                    restored.served(mime);
                } else {
                    delivered.set(true);
                }
            }
            let _ = clipboard
                .selection_write_done(session, serial, written)
                .await;
        }
    };
    let press = async {
        // Asked while the transfers are served, so the desktop gets the text
        // meanwhile; a withheld paste then restores like any other.
        let pasted = if still_wanted().await {
            press(remote, session, keys).await?;
            Timer::after(PASTE_GRACE).await;
            // Only after a paste that went out: Enter alone would send what
            // the field held before.
            if !enter.is_empty() && delivered.get() {
                press(remote, session, enter).await?;
            }
            Paste::Sent
        } else {
            Paste::Withheld
        };
        if let Some(saved) = saved
            && !taken_by_another_app(owners)
        {
            restore(clipboard, session, saved, &restoring, &restored).await?;
        }
        Ok::<Paste, InsertError>(pasted)
    };
    pin_mut!(serve, press);
    let pasted = match future::select(press, serve).await {
        future::Either::Left((result, _)) => result?,
        future::Either::Right(((), press)) => press.await?,
    };
    // A served transfer shows that a reader got the text, not that the target
    // inserted it. Without one, the paste certainly failed.
    if pasted == Paste::Withheld || delivered.get() {
        Ok(pasted)
    } else {
        Err(InsertError::NotDelivered)
    }
}

/// Offers `bytes` as the clipboard's text and serves them until the desktop
/// has fetched every type it wants, or until [`COPY_WAIT`] has passed.
async fn offer(
    clipboard: &Clipboard,
    session: &Session<RemoteDesktop>,
    bytes: &[u8],
) -> Result<(), InsertError> {
    let mut transfers = std::pin::pin!(
        clipboard
            .receive_selection_transfer::<RemoteDesktop>()
            .await?
    );
    clipboard
        .set_selection(
            session,
            SetSelectionOptions::default().set_mime_types(MIME_TYPES),
        )
        .await?;
    let served = Restored::default();
    let serve = async {
        while let Some((_, mime, serial)) = transfers.next().await {
            let written = match clipboard.selection_write(session, serial).await {
                Ok(fd) => std::fs::File::from(std::os::fd::OwnedFd::from(fd))
                    .write_all(bytes)
                    .is_ok(),
                Err(_) => false,
            };
            if written {
                served.served(mime);
            }
            let _ = clipboard
                .selection_write_done(session, serial, written)
                .await;
        }
    };
    let wait = async {
        let started = std::time::Instant::now();
        while !served.done(MIME_TYPES.len()) && started.elapsed() < COPY_WAIT {
            Timer::after(Duration::from_millis(20)).await;
        }
    };
    pin_mut!(serve, wait);
    future::select(wait, serve).await;
    // Without a fetch, the text cannot be on the clipboard.
    if served.types.borrow().is_empty() {
        Err(InsertError::NotCopied)
    } else {
        Ok(())
    }
}

/// Presses the paste keys on the portal's virtual keyboard, with gaps between
/// the keys.
async fn press(
    remote: &RemoteDesktop,
    session: &Session<RemoteDesktop>,
    keys: &[(Key, KeyState)],
) -> Result<(), InsertError> {
    Timer::after(KEY_GAP * 2).await;
    for &(key, state) in keys {
        match key {
            Key::Keysym(keysym) => {
                remote
                    .notify_keyboard_keysym(
                        session,
                        keysym,
                        state,
                        NotifyKeyboardKeysymOptions::default(),
                    )
                    .await?
            }
            Key::Keycode(keycode) => {
                remote
                    .notify_keyboard_keycode(
                        session,
                        keycode,
                        state,
                        NotifyKeyboardKeycodeOptions::default(),
                    )
                    .await?
            }
        }
        Timer::after(KEY_GAP).await;
    }
    Ok(())
}

/// The modifiers go down first and come up last, in reverse order.
fn key_events(keys: PasteKeys, input: KeyInput) -> Vec<(Key, KeyState)> {
    let (control, shift, v) = match input {
        KeyInput::Keysyms => (
            Key::Keysym(KEYSYM_CONTROL_L),
            Key::Keysym(KEYSYM_SHIFT_L),
            Key::Keysym(KEYSYM_V),
        ),
        KeyInput::Keycodes { control, shift, v } => {
            (Key::Keycode(control), Key::Keycode(shift), Key::Keycode(v))
        }
    };
    let modifiers = match keys {
        PasteKeys::ControlV => vec![control],
        PasteKeys::ControlShiftV => vec![control, shift],
    };
    let down = modifiers.iter().map(|&key| (key, KeyState::Pressed));
    let up = modifiers.iter().rev().map(|&key| (key, KeyState::Released));
    down.chain([(v, KeyState::Pressed), (v, KeyState::Released)])
        .chain(up)
        .collect()
}

/// Return, pressed and released, as `input` presses keys.
fn return_events(input: KeyInput) -> [(Key, KeyState); 2] {
    let key = match input {
        KeyInput::Keysyms => Key::Keysym(KEYSYM_RETURN),
        KeyInput::Keycodes { .. } => Key::Keycode(KEYCODE_ENTER),
    };
    [(key, KeyState::Pressed), (key, KeyState::Released)]
}

/// True when another app has taken the clipboard since the paste, as the
/// owner reports that arrived in the meantime show. Its content then stays.
fn taken_by_another_app(
    owners: impl Stream<Item = (Session<RemoteDesktop>, SelectionOwnerChanged)>,
) -> bool {
    pin_mut!(owners);
    let mut taken = false;
    while let Some(Some((_, owner))) = owners.next().now_or_never() {
        taken = owner.session_is_owner() == Some(false);
    }
    taken
}

/// Offers the saved content and waits until the desktop has fetched it once.
async fn restore(
    clipboard: &Clipboard,
    session: &Session<RemoteDesktop>,
    saved: &Snapshot,
    restoring: &std::cell::Cell<bool>,
    restored: &Restored,
) -> Result<(), InsertError> {
    let mimes: Vec<&str> = saved.iter().map(|(mime, _)| mime.as_str()).collect();
    restoring.set(true);
    clipboard
        .set_selection(
            session,
            SetSelectionOptions::default().set_mime_types(&mimes),
        )
        .await?;
    let started = std::time::Instant::now();
    while !restored.done(mimes.len()) && started.elapsed() < RESTORE_WAIT {
        Timer::after(Duration::from_millis(20)).await;
    }
    Ok(())
}

/// Which restored types the desktop has fetched, and when it last fetched one.
#[derive(Default)]
struct Restored {
    types: std::cell::RefCell<std::collections::HashSet<String>>,
    last: std::cell::Cell<Option<std::time::Instant>>,
}

impl Restored {
    fn served(&self, mime: String) {
        self.types.borrow_mut().insert(mime);
        self.last.set(Some(std::time::Instant::now()));
    }

    /// Every type was fetched, or some were and no further request followed.
    /// GNOME's clipboard manager may fetch only one of them.
    fn done(&self, offered: usize) -> bool {
        self.types.borrow().len() >= offered
            || self
                .last
                .get()
                .is_some_and(|last| last.elapsed() >= RESTORE_QUIET)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminals_get_shift_inside_control() {
        use Key::Keysym;
        use KeyState::{Pressed, Released};
        assert_eq!(
            key_events(PasteKeys::ControlV, KeyInput::Keysyms),
            [
                (Keysym(0xffe3), Pressed),
                (Keysym(0x76), Pressed),
                (Keysym(0x76), Released),
                (Keysym(0xffe3), Released),
            ]
        );
        assert_eq!(
            key_events(PasteKeys::ControlShiftV, KeyInput::Keysyms),
            [
                (Keysym(0xffe3), Pressed),
                (Keysym(0xffe1), Pressed),
                (Keysym(0x76), Pressed),
                (Keysym(0x76), Released),
                (Keysym(0xffe1), Released),
                (Keysym(0xffe3), Released),
            ]
        );
    }

    #[test]
    fn enter_goes_as_the_paste_keys_go() {
        use KeyState::{Pressed, Released};
        assert_eq!(
            return_events(KeyInput::Keysyms),
            [
                (Key::Keysym(0xff0d), Pressed),
                (Key::Keysym(0xff0d), Released)
            ]
        );
        let keycodes = KeyInput::Keycodes {
            control: 29,
            shift: 42,
            v: 47,
        };
        assert_eq!(
            return_events(keycodes),
            [(Key::Keycode(28), Pressed), (Key::Keycode(28), Released)]
        );
    }

    /// The keys the keymap names: KEY_LEFTCTRL 29 and KEY_LEFTSHIFT 42 by
    /// default, and V at 47 on QWERTY, QWERTZ and AZERTY, the period key 52
    /// on Dvorak.
    #[test]
    fn keycodes_press_v_where_the_layout_has_it() {
        use Key::Keycode;
        use KeyState::{Pressed, Released};
        let keycodes = |v| KeyInput::Keycodes {
            control: 29,
            shift: 42,
            v,
        };
        assert_eq!(
            key_events(PasteKeys::ControlV, keycodes(47)),
            [
                (Keycode(29), Pressed),
                (Keycode(47), Pressed),
                (Keycode(47), Released),
                (Keycode(29), Released),
            ]
        );
        assert_eq!(
            key_events(PasteKeys::ControlShiftV, keycodes(52)),
            [
                (Keycode(29), Pressed),
                (Keycode(42), Pressed),
                (Keycode(52), Pressed),
                (Keycode(52), Released),
                (Keycode(42), Released),
                (Keycode(29), Released),
            ]
        );
    }
}
