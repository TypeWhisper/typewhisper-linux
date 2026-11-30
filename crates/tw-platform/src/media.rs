//! Media pause: players that play when a dictation starts are paused, and
//! resumed when it ends, through MPRIS on the session bus, which nearly every
//! Linux player and browser offers. Only players that were playing are
//! paused, and only those are resumed, as far as they are still paused then.
//!
//! Inside Flatpak the manifest grants `org.mpris.MediaPlayer2.*`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use async_io::Timer;
use futures_util::future::{self, Either};
use futures_util::pin_mut;

use crate::zbus;

const PREFIX: &str = "org.mpris.MediaPlayer2.";
const PATH: &str = "/org/mpris/MediaPlayer2";
const PLAYER: &str = "org.mpris.MediaPlayer2.Player";
/// How long a player may take to answer. A player that hangs is skipped.
const ANSWER_TIMEOUT: Duration = Duration::from_millis(500);
/// How long after the recording playback resumes, as on macOS.
pub const RESUME_DELAY: Duration = Duration::from_millis(600);
/// How often the players are looked at to resume them, each `RESUME_DELAY`
/// apart, when the bus does not list them or one still plays after a pause
/// it did not answer. Those still paused then are resumed with the next
/// recording, or when the app quits.
const RESUME_ATTEMPTS: u32 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Playing,
    Paused,
    Stopped,
}

/// A player on the bus, as MPRIS describes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Player {
    /// The well-known name, such as `org.mpris.MediaPlayer2.vlc`.
    pub name: String,
    /// The connection behind it, so that a player that quits and starts
    /// again under the same name is not taken for the one that was paused.
    pub owner: String,
    pub status: Status,
    pub can_pause: bool,
    pub can_play: bool,
}

/// What a look at the bus found.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Listing {
    pub players: Vec<Player>,
    /// The names of players that are on the bus but did not answer in time.
    pub unreadable: Vec<String>,
}

/// The players to pause: those that play and can pause, each connection
/// once, as one player can own several names.
pub fn to_pause(players: &[Player]) -> Vec<&Player> {
    let mut chosen: Vec<&Player> = Vec::new();
    for player in players {
        if player.status == Status::Playing
            && player.can_pause
            && !chosen.iter().any(|c| c.owner == player.owner)
        {
            chosen.push(player);
        }
    }
    chosen
}

/// A player paused for a recording, known by its connection, so that it
/// is found under whichever of its names the bus lists, and a player that
/// quit and started again under the same name is not taken for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Held {
    pub player: Player,
    /// It answered the `Pause`. One that did not may still pause later.
    pub answered: bool,
    /// How often it was found still playing after a `Pause` it did not
    /// answer.
    pub waits: u32,
}

impl Held {
    fn new(player: Player) -> Self {
        Self {
            player,
            answered: false,
            waits: 0,
        }
    }
}

/// What resuming does after a look at the bus.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Plan {
    /// The players to resume, each connection once.
    pub play: Vec<Player>,
    /// The players to look at again later.
    pub later: Vec<Held>,
}

/// What resuming the `held` players does after `listing`. A player is
/// resumed only if it reports itself paused and can play. One that still
/// plays after a `Pause` it did not answer is looked at again, up to
/// `RESUME_ATTEMPTS` times, as that pause may still come; one the bus lists
/// only by name, as it did not answer, is looked at again as well. Any
/// other is left alone: one the user started or stopped meanwhile, and one
/// that quit.
pub fn plan(held: &[Held], listing: &Listing) -> Plan {
    let mut plan = Plan::default();
    for held in held {
        let current: Vec<&Player> = listing
            .players
            .iter()
            .filter(|p| p.owner == held.player.owner)
            .collect();
        let playing = current.iter().any(|p| p.status == Status::Playing);
        if let Some(paused) = current
            .iter()
            .find(|p| p.status == Status::Paused && p.can_play)
        {
            if !plan.play.iter().any(|p| p.owner == paused.owner) {
                plan.play.push((*paused).clone());
            }
        } else if playing && !held.answered && held.waits + 1 < RESUME_ATTEMPTS {
            plan.later.push(Held {
                waits: held.waits + 1,
                ..held.clone()
            });
        } else if current.is_empty() && listing.unreadable.contains(&held.player.name) {
            plan.later.push(held.clone());
        }
    }
    plan
}

/// What the app asks of media pause.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    /// A recording starts.
    Pause,
    /// The recording ended.
    Resume,
}

/// Why a call to a player failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CallError {
    /// The player answered with an error, so the call did nothing.
    Refused(String),
    /// No answer in time; the call may still take effect.
    Unanswered,
}

impl std::fmt::Display for CallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CallError::Refused(error) => f.write_str(error),
            CallError::Unanswered => f.write_str("no answer in time"),
        }
    }
}

/// The calls media pause makes, so that tests can stand in for the bus.
pub trait Bus {
    /// Every player with its state, or why the bus could not list them.
    fn players(&self) -> impl Future<Output = Result<Listing, String>>;
    /// Calls `method`, `Pause` or `Play`, on the player behind `owner`.
    fn call(&self, owner: &str, method: &str) -> impl Future<Output = Result<(), CallError>>;
}

/// The session bus.
pub struct SessionBus(pub zbus::Connection);

impl Bus for SessionBus {
    async fn players(&self) -> Result<Listing, String> {
        players(&self.0).await.map_err(|e| e.to_string())
    }

    async fn call(&self, owner: &str, method: &str) -> Result<(), CallError> {
        let call = self
            .0
            .call_method(Some(owner), PATH, Some(PLAYER), method, &());
        pin_mut!(call);
        match future::select(call, Timer::after(ANSWER_TIMEOUT)).await {
            Either::Left((Ok(_), _)) => Ok(()),
            Either::Left((Err(error), _)) => Err(CallError::Refused(error.to_string())),
            Either::Right(_) => Err(CallError::Unanswered),
        }
    }
}

/// The players paused for the recordings and not resumed yet, shared with
/// [`resume_now`].
#[derive(Clone, Debug, Default)]
pub struct Paused(Rc<RefCell<Vec<Held>>>);

impl Paused {
    pub fn is_empty(&self) -> bool {
        self.0.borrow().is_empty()
    }

    /// Adds players, each connection once.
    fn add(&self, players: &[Player]) {
        self.keep(players.iter().cloned().map(Held::new).collect());
    }

    /// Takes back players to look at again, each connection once.
    fn keep(&self, held: Vec<Held>) {
        let mut paused = self.0.borrow_mut();
        for held in held {
            if !paused.iter().any(|h| h.player.owner == held.player.owner) {
                paused.push(held);
            }
        }
    }

    fn answered(&self, player: &Player) {
        for held in self.0.borrow_mut().iter_mut() {
            if held.player.owner == player.owner {
                held.answered = true;
            }
        }
    }

    fn remove(&self, player: &Player) {
        self.0
            .borrow_mut()
            .retain(|h| h.player.owner != player.owner);
    }

    fn take(&self) -> Vec<Held> {
        std::mem::take(&mut self.0.borrow_mut())
    }
}

/// Pauses and resumes players in the order the commands come, until the
/// sender is gone. Each recording pauses the players that play when it
/// starts. Playback resumes `delay` after the recording, `RESUME_DELAY` in
/// the app; a recording that starts before then keeps the players paused,
/// and its end resumes them together with its own. Players that could not
/// be resumed are tried again, `delay` apart, as long as no recording
/// starts.
pub async fn serve(
    bus: impl Bus,
    commands: async_channel::Receiver<Command>,
    paused: Paused,
    delay: Duration,
) {
    let mut next = commands.recv().await;
    while let Ok(command) = next {
        next = match command {
            Command::Pause => {
                pause_playing(&bus, &paused).await;
                commands.recv().await
            }
            Command::Resume if paused.is_empty() => commands.recv().await,
            Command::Resume => {
                let mut attempts = 0;
                loop {
                    let received = commands.recv();
                    let wait = Timer::after(delay);
                    pin_mut!(received);
                    if let Either::Left((command, _)) = future::select(received, wait).await {
                        break command;
                    }
                    let left = resume(&bus, &paused.take()).await;
                    let done = left.is_empty();
                    paused.keep(left);
                    attempts += 1;
                    if done || attempts == RESUME_ATTEMPTS {
                        break commands.recv().await;
                    }
                }
            }
        };
    }
}

/// Resumes the paused players at once and waits at most `timeout`, for
/// when the app quits.
pub fn resume_now(bus: &impl Bus, paused: &Paused, timeout: Duration) {
    let held = paused.take();
    if held.is_empty() {
        return;
    }
    async_io::block_on(async {
        let resumed = resume(bus, &held);
        pin_mut!(resumed);
        if let Either::Right(_) = future::select(resumed, Timer::after(timeout)).await {
            eprintln!("typewhisper: the media players did not resume in time");
        }
    });
}

/// Pauses the players that play. They count as paused from the call on,
/// so that quitting meanwhile resumes them; a player that refused is
/// taken off again. One that did not answer in time may still pause, so it
/// stays, and is looked at again while it plays: like every other, it is
/// resumed only if it reports itself paused then.
async fn pause_playing(bus: &impl Bus, paused: &Paused) {
    let players = match bus.players().await {
        Ok(listing) => listing.players,
        Err(error) => {
            eprintln!("typewhisper: listing the media players: {error}");
            return;
        }
    };
    let chosen: Vec<Player> = to_pause(&players).into_iter().cloned().collect();
    paused.add(&chosen);
    let calls = chosen.iter().map(|p| bus.call(&p.owner, "Pause"));
    let results = future::join_all(calls).await;
    for (player, result) in chosen.iter().zip(results) {
        match result {
            Ok(()) => paused.answered(player),
            Err(CallError::Refused(error)) => {
                eprintln!("typewhisper: pausing {}: {error}", player.name);
                paused.remove(player);
            }
            Err(CallError::Unanswered) => {
                eprintln!("typewhisper: pausing {}: no answer in time", player.name);
            }
        }
    }
}

/// Resumes the `held` players as [`plan`] says, and returns those to look
/// at again: all of them when the bus did not list the players, those the
/// plan keeps, and those whose `Play` failed.
async fn resume(bus: &impl Bus, held: &[Held]) -> Vec<Held> {
    let listing = match bus.players().await {
        Ok(listing) => listing,
        Err(error) => {
            eprintln!("typewhisper: listing the media players: {error}");
            return held.to_vec();
        }
    };
    let Plan { play, mut later } = plan(held, &listing);
    let calls = play
        .iter()
        .map(|p| async move { (p, bus.call(&p.owner, "Play").await) });
    for (player, resumed) in future::join_all(calls).await {
        if let Err(error) = resumed {
            eprintln!("typewhisper: resuming {}: {error}", player.name);
            later.extend(
                held.iter()
                    .find(|h| h.player.owner == player.owner)
                    .cloned(),
            );
        }
    }
    later
}

/// Every MPRIS player on the bus with its state. A player that does not
/// answer in time is listed by name as unreadable.
async fn players(connection: &zbus::Connection) -> zbus::Result<Listing> {
    let names: Vec<String> = within(dbus(connection, "ListNames", &())).await?;
    let found = names
        .into_iter()
        .filter(|name| name.starts_with(PREFIX))
        .map(|name| async move {
            let read = read_player(connection, &name).await;
            (name, read)
        });
    let mut listing = Listing::default();
    for (name, read) in future::join_all(found).await {
        match read {
            Ok(Some(player)) => listing.players.push(player),
            // Not a player MPRIS describes; nothing to pause.
            Ok(None) => {}
            Err(_) => listing.unreadable.push(name),
        }
    }
    Ok(listing)
}

async fn read_player(connection: &zbus::Connection, name: &str) -> zbus::Result<Option<Player>> {
    let owner: String = within(dbus(connection, "GetNameOwner", &(name,))).await?;
    let properties: HashMap<String, zbus::OwnedVariant> = within(async {
        connection
            .call_method(
                Some(owner.as_str()),
                PATH,
                Some("org.freedesktop.DBus.Properties"),
                "GetAll",
                &(PLAYER,),
            )
            .await?
            .body()
            .deserialize()
    })
    .await?;
    Ok(player(name.to_owned(), owner, &properties))
}

fn player(
    name: String,
    owner: String,
    properties: &HashMap<String, zbus::OwnedVariant>,
) -> Option<Player> {
    let flag = |key: &str| {
        properties
            .get(key)
            .and_then(|v| bool::try_from(v).ok())
            .unwrap_or(false)
    };
    let status = properties
        .get("PlaybackStatus")
        .and_then(|v| <&str>::try_from(v).ok())?;
    Some(Player {
        name,
        owner,
        status: match status {
            "Playing" => Status::Playing,
            "Paused" => Status::Paused,
            _ => Status::Stopped,
        },
        can_pause: flag("CanPause"),
        can_play: flag("CanPlay"),
    })
}

async fn dbus<R>(
    connection: &zbus::Connection,
    method: &str,
    body: &(impl zbus::export::serde::Serialize + zbus::DynamicType),
) -> zbus::Result<R>
where
    R: for<'d> zbus::wire::DynamicDeserialize<'d>,
{
    connection
        .call_method(
            Some("org.freedesktop.DBus"),
            "/org/freedesktop/DBus",
            Some("org.freedesktop.DBus"),
            method,
            body,
        )
        .await?
        .body()
        .deserialize()
}

async fn within<T>(work: impl Future<Output = zbus::Result<T>>) -> zbus::Result<T> {
    pin_mut!(work);
    match future::select(work, Timer::after(ANSWER_TIMEOUT)).await {
        Either::Left((result, _)) => result,
        Either::Right(_) => Err(zbus::Error::Failure("no answer in time".into())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn player(name: &str, owner: &str, status: Status) -> Player {
        Player {
            name: format!("{PREFIX}{name}"),
            owner: owner.to_owned(),
            status,
            can_pause: true,
            can_play: true,
        }
    }

    /// Players that follow the calls, as real ones do.
    #[derive(Default)]
    struct FakeBus {
        players: RefCell<Vec<Player>>,
        calls: RefCell<Vec<String>>,
        /// A player that refuses every call.
        refusing: Option<&'static str>,
        /// Owners of players that act on a call too late for its answer.
        late: RefCell<Vec<String>>,
        /// Owners of players that neither answer nor act on a call.
        deaf: RefCell<Vec<String>>,
        /// How many of the next listings fail.
        failing_lists: std::cell::Cell<u32>,
        /// Owners of players that do not answer.
        silent: RefCell<Vec<String>>,
    }

    impl FakeBus {
        fn with(players: &[Player]) -> Rc<Self> {
            Rc::new(Self {
                players: RefCell::new(players.to_vec()),
                ..Self::default()
            })
        }

        fn status(&self, owner: &str) -> Status {
            self.players
                .borrow()
                .iter()
                .find(|p| p.owner == owner)
                .unwrap()
                .status
        }

        /// What the user does in the player.
        fn set(&self, owner: &str, status: Status) {
            for player in self.players.borrow_mut().iter_mut() {
                if player.owner == owner {
                    player.status = status;
                }
            }
        }
    }

    impl Bus for Rc<FakeBus> {
        async fn players(&self) -> Result<Listing, String> {
            if self.failing_lists.get() > 0 {
                self.failing_lists.set(self.failing_lists.get() - 1);
                return Err("no answer in time".into());
            }
            let silent = self.silent.borrow();
            let (unreadable, players): (Vec<Player>, Vec<Player>) = self
                .players
                .borrow()
                .iter()
                .cloned()
                .partition(|p| silent.contains(&p.owner));
            Ok(Listing {
                players,
                unreadable: unreadable.into_iter().map(|p| p.name).collect(),
            })
        }

        async fn call(&self, owner: &str, method: &str) -> Result<(), CallError> {
            self.calls.borrow_mut().push(format!("{method} {owner}"));
            if self.refusing == Some(owner) {
                return Err(CallError::Refused("refused".into()));
            }
            if self.deaf.borrow().iter().any(|o| o == owner) {
                return Err(CallError::Unanswered);
            }
            self.set(
                owner,
                if method == "Play" {
                    Status::Playing
                } else {
                    Status::Paused
                },
            );
            if self.late.borrow().iter().any(|o| o == owner) {
                return Err(CallError::Unanswered);
            }
            Ok(())
        }
    }

    /// Lets `serve` handle what was sent.
    async fn settle() {
        Timer::after(Duration::from_millis(30)).await;
    }

    #[test]
    fn each_recording_pauses_what_plays_and_the_last_end_resumes_all() {
        let bus = FakeBus::with(&[
            player("vlc", ":1.1", Status::Playing),
            player("mpv", ":1.2", Status::Paused),
        ]);
        let (send, commands) = async_channel::unbounded();
        let delay = Duration::from_millis(100);
        let served = serve(Rc::clone(&bus), commands, Paused::default(), delay);
        let fake = Rc::clone(&bus);
        let script = async move {
            send.send(Command::Pause).await.unwrap();
            settle().await;
            assert_eq!(fake.status(":1.1"), Status::Paused);
            // The user starts mpv during the recording.
            fake.set(":1.2", Status::Playing);
            // The recording ends and the next starts at once, as after a
            // cancel: vlc stays paused, and mpv is paused as well.
            send.send(Command::Resume).await.unwrap();
            send.send(Command::Pause).await.unwrap();
            settle().await;
            assert_eq!(fake.status(":1.1"), Status::Paused);
            assert_eq!(fake.status(":1.2"), Status::Paused);
            send.send(Command::Resume).await.unwrap();
            settle().await;
            // Not before the delay.
            assert_eq!(fake.status(":1.1"), Status::Paused);
            Timer::after(delay * 2).await;
            assert_eq!(fake.status(":1.1"), Status::Playing);
            assert_eq!(fake.status(":1.2"), Status::Playing);
        };
        async_io::block_on(future::join(served, script));
        assert_eq!(
            *bus.calls.borrow(),
            ["Pause :1.1", "Pause :1.2", "Play :1.1", "Play :1.2"]
        );
    }

    #[test]
    fn players_the_bus_did_not_list_are_resumed_later() {
        let bus = FakeBus::with(&[player("vlc", ":1.1", Status::Playing)]);
        let (send, commands) = async_channel::unbounded();
        let delay = Duration::from_millis(100);
        let paused = Paused::default();
        let served = serve(Rc::clone(&bus), commands, paused.clone(), delay);
        let fake = Rc::clone(&bus);
        let script = async move {
            send.send(Command::Pause).await.unwrap();
            settle().await;
            // The listing fails at the first try to resume.
            fake.failing_lists.set(1);
            send.send(Command::Resume).await.unwrap();
            Timer::after(delay + delay / 2).await;
            assert_eq!(fake.status(":1.1"), Status::Paused);
            assert!(!paused.is_empty());
            Timer::after(delay).await;
            assert_eq!(fake.status(":1.1"), Status::Playing);
            assert!(paused.is_empty());

            // Again, but a recording starts before the next try: the player
            // stays paused, and the end of that recording resumes it.
            send.send(Command::Pause).await.unwrap();
            settle().await;
            fake.failing_lists.set(1);
            send.send(Command::Resume).await.unwrap();
            Timer::after(delay + delay / 2).await;
            send.send(Command::Pause).await.unwrap();
            Timer::after(delay * 2).await;
            assert_eq!(fake.status(":1.1"), Status::Paused);
            send.send(Command::Resume).await.unwrap();
            Timer::after(delay * 2).await;
            assert_eq!(fake.status(":1.1"), Status::Playing);
        };
        async_io::block_on(future::join(served, script));
    }

    #[test]
    fn a_player_that_does_not_answer_is_tried_again_and_one_that_quit_is_not() {
        let bus = FakeBus::with(&[
            player("vlc", ":1.1", Status::Playing),
            player("mpv", ":1.2", Status::Playing),
        ]);
        let (send, commands) = async_channel::unbounded();
        let delay = Duration::from_millis(100);
        let paused = Paused::default();
        let served = serve(Rc::clone(&bus), commands, paused.clone(), delay);
        let fake = Rc::clone(&bus);
        let script = async move {
            send.send(Command::Pause).await.unwrap();
            settle().await;
            // vlc hangs for a moment; mpv quits.
            fake.silent.borrow_mut().push(":1.1".into());
            fake.players.borrow_mut().retain(|p| p.owner != ":1.2");
            send.send(Command::Resume).await.unwrap();
            Timer::after(delay + delay / 2).await;
            assert_eq!(fake.status(":1.1"), Status::Paused);
            let waiting: Vec<String> = paused
                .0
                .borrow()
                .iter()
                .map(|h| h.player.owner.clone())
                .collect();
            assert_eq!(waiting, [":1.1"]);
            fake.silent.borrow_mut().clear();
            Timer::after(delay).await;
            assert_eq!(fake.status(":1.1"), Status::Playing);
            assert!(paused.is_empty());
        };
        async_io::block_on(future::join(served, script));
    }

    fn held(name: &str, owner: &str, answered: bool) -> Held {
        Held {
            player: player(name, owner, Status::Playing),
            answered,
            waits: 0,
        }
    }

    fn owners(players: &[Player]) -> Vec<&str> {
        players.iter().map(|p| p.owner.as_str()).collect()
    }

    #[test]
    fn keeps_only_unreadable_players_that_were_paused() {
        let held = [held("vlc", ":1.1", true), held("mpv", ":1.2", true)];
        let listing = Listing {
            players: Vec::new(),
            unreadable: vec![format!("{PREFIX}vlc"), format!("{PREFIX}spotify")],
        };
        let plan = plan(&held, &listing);
        assert!(plan.play.is_empty());
        let later: Vec<&str> = plan.later.iter().map(|h| h.player.owner.as_str()).collect();
        assert_eq!(later, [":1.1"]);
    }

    #[test]
    fn finds_a_paused_player_under_its_other_name() {
        let held = [held("firefox", ":1.3", true)];
        let listing = Listing {
            players: vec![
                // Its first name is gone; the connection still has another.
                player("firefox.instance_1_7", ":1.3", Status::Paused),
                player("plasma-browser-integration", ":1.3", Status::Paused),
            ],
            unreadable: Vec::new(),
        };
        assert_eq!(owners(&plan(&held, &listing).play), [":1.3"]);
    }

    #[test]
    fn a_player_whose_pause_got_no_answer_is_looked_at_while_it_plays() {
        let mut waiting = vec![held("vlc", ":1.1", false)];
        let playing = Listing {
            players: vec![player("vlc", ":1.1", Status::Playing)],
            unreadable: Vec::new(),
        };
        for _ in 1..RESUME_ATTEMPTS {
            let plan = plan(&waiting, &playing);
            assert!(plan.play.is_empty());
            assert_eq!(plan.later.len(), 1);
            waiting = plan.later;
        }
        // It never paused: no Play, and it is let go.
        assert_eq!(plan(&waiting, &playing), Plan::default());
        // One that answered and plays was started by the user.
        assert_eq!(
            plan(&[held("vlc", ":1.1", true)], &playing),
            Plan::default()
        );
    }

    #[test]
    fn a_player_that_pauses_too_late_for_its_answer_is_resumed() {
        let bus = FakeBus::with(&[
            player("vlc", ":1.1", Status::Playing),
            // Paused by the user before the recording.
            player("mpv", ":1.2", Status::Paused),
        ]);
        bus.late.borrow_mut().push(":1.1".into());
        let paused = Paused::default();
        async_io::block_on(pause_playing(&bus, &paused));
        assert_eq!(bus.status(":1.1"), Status::Paused);
        assert!(!paused.is_empty());
        bus.late.borrow_mut().clear();
        let left = async_io::block_on(resume(&bus, &paused.take()));
        assert!(left.is_empty());
        assert_eq!(bus.status(":1.1"), Status::Playing);
        assert_eq!(bus.status(":1.2"), Status::Paused);
        assert_eq!(*bus.calls.borrow(), ["Pause :1.1", "Play :1.1"]);
    }

    #[test]
    fn a_pause_that_lands_after_the_first_look_is_resumed() {
        let bus = FakeBus::with(&[player("vlc", ":1.1", Status::Playing)]);
        // It neither answers nor pauses at once.
        bus.deaf.borrow_mut().push(":1.1".into());
        let (send, commands) = async_channel::unbounded();
        let delay = Duration::from_millis(100);
        let served = serve(Rc::clone(&bus), commands, Paused::default(), delay);
        let fake = Rc::clone(&bus);
        let script = async move {
            send.send(Command::Pause).await.unwrap();
            settle().await;
            send.send(Command::Resume).await.unwrap();
            // The first look finds it still playing.
            Timer::after(delay + delay / 2).await;
            assert_eq!(fake.status(":1.1"), Status::Playing);
            // Then its pause lands, and it answers again.
            fake.set(":1.1", Status::Paused);
            fake.deaf.borrow_mut().clear();
            Timer::after(delay).await;
            assert_eq!(fake.status(":1.1"), Status::Playing);
        };
        async_io::block_on(future::join(served, script));
        assert_eq!(*bus.calls.borrow(), ["Pause :1.1", "Play :1.1"]);
    }

    #[test]
    fn quitting_resumes_at_once_what_was_paused() {
        let bus = FakeBus::with(&[
            player("vlc", ":1.1", Status::Playing),
            player("mpv", ":1.2", Status::Playing),
        ]);
        let paused = Paused::default();
        async_io::block_on(pause_playing(&bus, &paused));
        // The user resumed mpv meanwhile; it is left alone.
        bus.set(":1.2", Status::Playing);
        resume_now(&bus, &paused, Duration::from_secs(1));
        assert_eq!(bus.status(":1.1"), Status::Playing);
        assert!(paused.is_empty());
        assert_eq!(
            *bus.calls.borrow(),
            ["Pause :1.1", "Pause :1.2", "Play :1.1"]
        );
    }

    #[test]
    fn a_player_that_refuses_to_pause_is_not_resumed() {
        let bus = Rc::new(FakeBus {
            players: RefCell::new(vec![
                player("vlc", ":1.1", Status::Playing),
                player("radio", ":1.3", Status::Playing),
            ]),
            refusing: Some(":1.3"),
            ..FakeBus::default()
        });
        let paused = Paused::default();
        async_io::block_on(pause_playing(&bus, &paused));
        assert_eq!(paused.take().len(), 1);
    }

    #[test]
    fn pauses_only_players_that_play() {
        let mut radio = player("radio", ":1.4", Status::Playing);
        radio.can_pause = false;
        let players = [
            player("vlc", ":1.1", Status::Playing),
            player("spotify", ":1.2", Status::Paused),
            player("rhythmbox", ":1.3", Status::Stopped),
            radio,
            // A second name of the same player.
            player("vlc.instance2", ":1.1", Status::Playing),
            player("firefox.instance_1_7", ":1.5", Status::Playing),
        ];
        let names: Vec<&str> = to_pause(&players).iter().map(|p| p.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "org.mpris.MediaPlayer2.vlc",
                "org.mpris.MediaPlayer2.firefox.instance_1_7"
            ]
        );
    }

    #[test]
    fn resumes_only_the_players_it_paused_that_are_still_paused() {
        let held = [
            held("vlc", ":1.1", true),
            held("mpv", ":1.2", true),
            held("firefox", ":1.3", true),
            held("totem", ":1.4", true),
        ];
        let now = Listing {
            players: vec![
                player("vlc", ":1.1", Status::Paused),
                // The user started it again.
                player("mpv", ":1.2", Status::Playing),
                // It quit and started again under the same name.
                player("firefox", ":1.9", Status::Paused),
                // The user stopped it.
                player("totem", ":1.4", Status::Stopped),
                // Paused before the recording, so not by TypeWhisper.
                player("spotify", ":1.5", Status::Paused),
            ],
            unreadable: Vec::new(),
        };
        let plan = plan(&held, &now);
        assert_eq!(owners(&plan.play), [":1.1"]);
        assert!(plan.later.is_empty());
    }

    #[test]
    fn reads_the_state_of_a_player() {
        let mut properties = HashMap::new();
        properties.insert(
            "PlaybackStatus".to_owned(),
            zbus::OwnedVariant::try_from(zbus::Variant::from("Playing")).unwrap(),
        );
        properties.insert("CanPause".to_owned(), zbus::OwnedVariant::from(true));
        let found = super::player(
            "org.mpris.MediaPlayer2.vlc".into(),
            ":1.1".into(),
            &properties,
        )
        .unwrap();
        assert_eq!(found.status, Status::Playing);
        assert!(found.can_pause);
        assert!(!found.can_play);
        assert_eq!(
            super::player("x".into(), ":1.2".into(), &HashMap::new()),
            None
        );
    }
}
