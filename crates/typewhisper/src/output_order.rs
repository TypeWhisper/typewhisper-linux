//! The primary output on compositors that name one: KWin sends the outputs
//! in the order of their priority through `kde_output_order_v1`, the
//! primary one first. wlroots compositors have no primary output and do not
//! offer the protocol, nor does GNOME, where the extension knows the primary
//! monitor itself.
//!
//! A thread of its own keeps a Wayland connection open, as the order changes
//! whenever the user picks another primary screen. It works inside Flatpak
//! too, as it needs only the Wayland socket.

use wayland_client::protocol::wl_registry;
use wayland_client::{Connection, Dispatch, QueueHandle};

#[allow(
    dead_code,
    non_camel_case_types,
    non_upper_case_globals,
    unused_imports
)]
#[allow(clippy::all)]
mod protocol {
    use wayland_client;
    use wayland_client::protocol::*;

    pub mod __interfaces {
        use wayland_client::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!("protocols/kde-output-order-v1.xml");
    }
    use self::__interfaces::*;

    wayland_scanner::generate_client_code!("protocols/kde-output-order-v1.xml");
}

use protocol::kde_output_order_v1::{self, KdeOutputOrderV1};

const INTERFACE: &str = "kde_output_order_v1";

struct State {
    /// The names of the round that runs, until its `done`.
    pending: Vec<String>,
    bound: bool,
    sender: async_channel::Sender<Option<String>>,
}

impl Dispatch<wl_registry::WlRegistry, ()> for State {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        queue: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name, interface, ..
        } = event
            && interface == INTERFACE
            && !state.bound
        {
            registry.bind::<KdeOutputOrderV1, _, _>(name, 1, queue, ());
            state.bound = true;
        }
    }
}

impl Dispatch<KdeOutputOrderV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &KdeOutputOrderV1,
        event: kde_output_order_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            kde_output_order_v1::Event::Output { output_name } => state.pending.push(output_name),
            kde_output_order_v1::Event::Done => {
                let names = std::mem::take(&mut state.pending);
                let _ = state.sender.send_blocking(primary(&names));
            }
        }
    }
}

/// The primary output of an order: its first entry.
fn primary(names: &[String]) -> Option<String> {
    names.first().cloned()
}

/// Sends the connector name of the primary output each time the compositor
/// names it, until the app quits. Nothing comes where the compositor does
/// not offer the protocol.
pub fn watch() -> async_channel::Receiver<Option<String>> {
    let (sender, receiver) = async_channel::unbounded();
    let spawned = std::thread::Builder::new()
        .name("tw-output-order".into())
        .spawn(move || run(sender));
    if let Err(error) = spawned {
        eprintln!("typewhisper: no thread for the output order: {error}");
    }
    receiver
}

fn run(sender: async_channel::Sender<Option<String>>) {
    let Ok(connection) = Connection::connect_to_env() else {
        return;
    };
    let mut queue = connection.new_event_queue();
    let handle = queue.handle();
    connection.display().get_registry(&handle, ());
    let mut state = State {
        pending: Vec::new(),
        bound: false,
        sender,
    };
    // The globals, then the first order.
    for _ in 0..2 {
        if queue.roundtrip(&mut state).is_err() {
            return;
        }
    }
    if !state.bound {
        return;
    }
    while !state.sender.is_closed() {
        if queue.blocking_dispatch(&mut state).is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_output_is_the_primary_one() {
        let names = ["DP-2".to_owned(), "eDP-1".to_owned()];
        assert_eq!(primary(&names), Some("DP-2".to_owned()));
        assert_eq!(primary(&[]), None);
    }
}
