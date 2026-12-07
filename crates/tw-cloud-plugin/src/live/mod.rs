//! Live transcription over a service's WebSocket, as the streaming models of
//! the macOS and Windows plugins do it: the audio goes out while the user
//! speaks, at most at three times real time, the text so far comes back as
//! `transcription.partial`, and a session that breaks off before the end of
//! the audio says so with `transcription.interrupted`. Until the end of the
//! audio is on its way, the session pings the server, so that a connection
//! that drops without a word is noticed within ten seconds.
//!
//! [`socket`] opens the connection, [`exchange`] runs it with a service's
//! [`Protocol`], and [`session`] runs a session in the background of a cloud
//! plugin, which falls back to the batch API at the end where the stream
//! cannot finish the recording.

pub mod exchange;
pub mod session;
pub mod socket;
pub mod text;

pub use exchange::{LiveError, Protocol, pcm16, pcm16_bytes};
pub use session::{Final, Live, LiveSession};
pub use socket::SocketError;
pub use text::{Pieces, joined};
pub use tungstenite::{self, Message};
