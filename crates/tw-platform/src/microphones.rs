//! The microphones the audio server offers, and their changes, through the
//! PulseAudio API as in `audio`. PipeWire serves it as well.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use libpulse_binding::callbacks::ListResult;
use libpulse_binding::context::subscribe::{Facility, InterestMaskSet};
use libpulse_binding::context::{Context, FlagSet, State};
use libpulse_binding::mainloop::standard::{IterateResult, Mainloop};

/// How long a lost connection to the audio server waits before it tries again.
const RECONNECT_PAUSE: Duration = Duration::from_secs(2);

/// An input of the audio server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Microphone {
    /// The source's name, such as `alsa_input.usb-…`. It stays the same when
    /// the device comes back and after a restart.
    pub id: String,
    /// What the desktop calls it, such as "USB Microphone".
    pub name: String,
    /// A Bluetooth headset, which an open stream holds in its call-quality
    /// mode.
    pub bluetooth: bool,
}

/// The microphones at one moment.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Microphones {
    /// The inputs in the server's order, without the monitors of outputs.
    pub inputs: Vec<Microphone>,
    /// The source the server records from by default. It can be a monitor.
    /// `None` while the server names none that it lists, as PipeWire does
    /// without any source.
    pub default: Option<Microphone>,
}

impl Microphones {
    pub fn is_connected(&self, id: &str) -> bool {
        self.inputs.iter().any(|m| m.id == id)
    }

    pub fn get(&self, id: &str) -> Option<&Microphone> {
        self.inputs.iter().find(|m| m.id == id)
    }
}

/// Lists the microphones now and again after each change, on a thread of its
/// own, for as long as the receiver lives. After a lost connection to the
/// audio server it connects again and lists them anew.
pub fn watch() -> async_channel::Receiver<Microphones> {
    let (sender, receiver) = async_channel::unbounded();
    let spawned = std::thread::Builder::new()
        .name("tw-microphones".into())
        .spawn(move || {
            let mut last = None;
            // Each failure is told once, not at every try while it lasts.
            let mut told = None;
            while !sender.is_closed() {
                if let Err(error) = follow(&sender, &mut last)
                    && told.as_ref() != Some(&error)
                {
                    eprintln!("typewhisper: listing the microphones: {error}");
                    told = Some(error);
                }
                std::thread::sleep(RECONNECT_PAUSE);
            }
        });
    if let Err(error) = spawned {
        eprintln!("typewhisper: the microphones cannot be listed: {error}");
    }
    receiver
}

/// A source as the server lists it.
#[derive(Clone, Debug)]
struct Source {
    name: String,
    description: String,
    /// The monitor of an output.
    monitor: bool,
    bluetooth: bool,
}

/// What a listing has collected so far.
#[derive(Default)]
struct Listing {
    default: Option<Option<String>>,
    /// The sources, once the list is complete.
    sources: Option<Vec<Source>>,
    collecting: Vec<Source>,
    /// The server could not list the sources. A partial list would make
    /// microphones look disconnected, so none is sent.
    failed: bool,
}

/// Connects to the audio server and sends a list after each change, until the
/// connection ends or the receiver is gone.
fn follow(
    sender: &async_channel::Sender<Microphones>,
    last: &mut Option<Microphones>,
) -> Result<(), String> {
    // The other connections in the app take turns with this one.
    let turn = crate::pulse::connecting_now();
    let mut mainloop = Mainloop::new().ok_or("no main loop")?;
    let mut context = Context::new(&mainloop, "TypeWhisper").ok_or("no context")?;
    context
        .connect(None, FlagSet::NOAUTOSPAWN, None)
        .map_err(|e| format!("{e}"))?;
    loop {
        match context.get_state() {
            State::Ready => break,
            State::Failed | State::Terminated => return Err("no connection".into()),
            _ => {}
        }
        iterate(&mut mainloop)?;
    }
    drop(turn);

    // Each change marks the list as stale; a new listing starts once the
    // running one is complete, so a burst of changes gives few listings.
    let stale = Rc::new(Cell::new(true));
    let marked = Rc::clone(&stale);
    context.set_subscribe_callback(Some(Box::new(move |facility, _, _| {
        if matches!(facility, Some(Facility::Source | Facility::Server)) {
            marked.set(true);
        }
    })));
    context.subscribe(InterestMaskSet::SOURCE | InterestMaskSet::SERVER, |_| {});

    let mut listing: Option<Rc<RefCell<Listing>>> = None;
    loop {
        if listing.as_ref().is_some_and(|l| l.borrow().failed) {
            return Err("the sources could not be listed".into());
        }
        if let Some(done) = listing.as_ref().and_then(|l| finished(&l.borrow())) {
            listing = None;
            if last.as_ref() != Some(&done) {
                if sender.try_send(done.clone()).is_err() {
                    return Ok(());
                }
                *last = Some(done);
            }
        }
        if listing.is_none() && stale.replace(false) {
            let started = Rc::new(RefCell::new(Listing::default()));
            let introspect = context.introspect();
            let server = Rc::clone(&started);
            introspect.get_server_info(move |info| {
                server.borrow_mut().default =
                    Some(info.default_source_name.as_deref().map(str::to_owned));
            });
            let sources = Rc::clone(&started);
            introspect.get_source_info_list(move |result| {
                let mut listing = sources.borrow_mut();
                match result {
                    ListResult::Item(info) => {
                        let Some(name) = info.name.as_deref() else {
                            return;
                        };
                        let description = info.description.as_deref().unwrap_or(name);
                        let property = |key: &str| info.proplist.get_str(key);
                        listing.collecting.push(Source {
                            name: name.to_owned(),
                            description: description.to_owned(),
                            monitor: info.monitor_of_sink.is_some(),
                            bluetooth: is_bluetooth(name, property),
                        });
                    }
                    ListResult::End => {
                        listing.sources = Some(std::mem::take(&mut listing.collecting));
                    }
                    ListResult::Error => listing.failed = true,
                }
            });
            listing = Some(started);
        }
        if sender.is_closed() {
            return Ok(());
        }
        iterate(&mut mainloop)?;
        if context.get_state() != State::Ready {
            return Err("the connection ended".into());
        }
    }
}

fn iterate(mainloop: &mut Mainloop) -> Result<(), String> {
    match mainloop.iterate(true) {
        IterateResult::Success(_) => Ok(()),
        IterateResult::Quit(_) => Err("the main loop quit".into()),
        IterateResult::Err(error) => Err(format!("{error}")),
    }
}

/// Whether a source is a Bluetooth device: PulseAudio and PipeWire name the
/// bus, PipeWire also the BlueZ API, and both name such sources `bluez_…`.
fn is_bluetooth(name: &str, property: impl Fn(&str) -> Option<String>) -> bool {
    property("device.bus").as_deref() == Some("bluetooth")
        || property("device.api").as_deref() == Some("bluez5")
        || property("api.bluez5.address").is_some()
        || name.starts_with("bluez_")
}

/// The microphones, once both answers are in.
fn finished(listing: &Listing) -> Option<Microphones> {
    let default = listing.default.as_ref()?;
    let sources = listing.sources.as_ref()?;
    Some(microphones(sources, default.as_deref()))
}

/// The inputs among `sources` and the default.
fn microphones(sources: &[Source], default: Option<&str>) -> Microphones {
    let microphone = |source: &Source| Microphone {
        id: source.name.clone(),
        name: source.description.clone(),
        bluetooth: source.bluetooth,
    };
    Microphones {
        inputs: sources
            .iter()
            .filter(|source| !source.monitor)
            .map(microphone)
            .collect(),
        default: default.and_then(|id| {
            sources
                .iter()
                .find(|source| source.name == id)
                .map(microphone)
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(name: &str, description: &str, monitor: bool) -> Source {
        Source {
            name: name.to_owned(),
            description: description.to_owned(),
            monitor,
            bluetooth: false,
        }
    }

    #[test]
    fn leaves_out_the_monitors_of_outputs() {
        let sources = [
            source(
                "alsa_output.pci.analog-stereo.monitor",
                "Monitor of Speakers",
                true,
            ),
            source("alsa_input.pci.analog-stereo", "Built-in Audio", false),
            source("alsa_input.usb-mic", "USB Microphone", false),
        ];
        let found = microphones(&sources, Some("alsa_input.usb-mic"));
        let ids: Vec<&str> = found.inputs.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["alsa_input.pci.analog-stereo", "alsa_input.usb-mic"]);
        assert!(found.is_connected("alsa_input.usb-mic"));
        assert!(!found.is_connected("alsa_output.pci.analog-stereo.monitor"));
        assert_eq!(
            found.get("alsa_input.usb-mic").unwrap().name,
            "USB Microphone"
        );
        assert_eq!(found.default.unwrap().name, "USB Microphone");
    }

    #[test]
    fn names_a_default_monitor_but_no_unknown_default() {
        let sources = [source("out.monitor", "Monitor of Speakers", true)];
        let monitor = microphones(&sources, Some("out.monitor"));
        assert!(monitor.inputs.is_empty());
        assert_eq!(monitor.default.unwrap().name, "Monitor of Speakers");
        // PipeWire without any source.
        assert_eq!(microphones(&[], Some("@DEFAULT_SOURCE@")).default, None);
        assert_eq!(microphones(&sources, None).default, None);
    }

    #[test]
    fn knows_bluetooth_headsets() {
        let none = |_: &str| None;
        assert!(!is_bluetooth("alsa_input.usb-mic", none));
        assert!(is_bluetooth("bluez_input.00_11_22_33_44_55.0", none));
        assert!(is_bluetooth(
            "bluez_source.00_11_22_33_44_55.handsfree_head_unit",
            none
        ));
        let bus = |key: &str| (key == "device.bus").then(|| "bluetooth".to_owned());
        assert!(is_bluetooth("headset", bus));
        let api = |key: &str| (key == "device.api").then(|| "bluez5".to_owned());
        assert!(is_bluetooth("headset", api));
        let usb = |key: &str| (key == "device.bus").then(|| "usb".to_owned());
        assert!(!is_bluetooth("alsa_input.usb-mic", usb));
    }
}
