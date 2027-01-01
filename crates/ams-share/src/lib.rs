//! Songs from one Sonatina to another in the same network: computer to
//! phone, phone to computer, phone to phone.
//!
//! Only while its page is open ([`Share::open`] to drop) can a device be
//! found and spoken to. Two devices then agree on keys and show the same six
//! figures; once both people have said that they are the same, either side
//! can offer songs, and the other takes them or does not. Nothing goes
//! through a server, and nothing is remembered afterwards.
//!
//! [`Share::view`] is all a page needs to draw; it is asked for as often as
//! one likes.

mod find;
mod parcel;
mod session;
mod wire;

pub use find::FIND_PORT;
pub use parcel::Label;

use find::{Call, Id, Kind};
use session::{Line, Order};
use std::collections::BTreeSet;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// How often a device calls, and after how long without a call it is gone.
const CALLS: Duration = Duration::from_millis(1500);
const GONE: Duration = Duration::from_millis(6500);
/// How long to try to reach a device directly, and then to wait for it.
const REACH: Duration = Duration::from_millis(1800);
const COME: Duration = Duration::from_secs(7);
/// Connections that have not said yet who they are.
const STRANGERS: usize = 4;
/// Songs in one offer.
pub const MOST_SONGS: usize = 100;

type Told = Box<dyn Fn() + Send + Sync>;
type Landed = Box<dyn Fn(&Path) + Send + Sync>;

pub struct Options {
    /// What the others see.
    pub name: String,
    pub computer: bool,
    /// Where songs that arrive are put.
    pub library: PathBuf,
    /// Something has changed: look again. From any thread.
    pub changed: Option<Told>,
    /// A song has arrived in this folder. Beside the transfer, which goes on.
    pub landed: Option<Landed>,
    /// Tests stay on this computer.
    pub bind: Ipv4Addr,
    pub find_port: u16,
    /// Whom to call instead of everybody.
    pub targets: Option<Vec<SocketAddr>>,
}

impl Options {
    pub fn new(name: &str, computer: bool, library: &Path) -> Self {
        let name = Some(parcel::clean(name, 40)).filter(|n| !n.is_empty()).unwrap_or_else(|| "Sonatina".into());
        Options { name, computer, library: library.into(), changed: None, landed: None, bind: Ipv4Addr::UNSPECIFIED, find_port: FIND_PORT, targets: None }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Peer {
    /// For [`Share::connect`].
    pub id: String,
    pub name: String,
    pub computer: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Phase {
    #[default]
    Free,
    /// Trying to reach this device.
    Calling { name: String },
    /// Both screens show `figures`. `asked`: the other side came to us.
    Compare { name: String, figures: u32, asked: bool, confirmed: bool },
    /// Songs can go both ways.
    Together { name: String },
}

/// Songs on their way, in one direction.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Moving {
    /// The song in hand, from 0, of `songs`.
    pub song: usize,
    pub songs: usize,
    pub name: String,
    pub done: u64,
    pub bytes: u64,
    /// Bytes a second, once known.
    pub speed: Option<f64>,
    /// Offered and not answered yet.
    pub waiting: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Offer {
    pub songs: Vec<Label>,
    /// Which of them are in the library already.
    pub known: Vec<bool>,
    pub bytes: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Trouble {
    /// No answer: another network, or one that keeps its guests apart.
    Unreachable,
    /// The connection is gone.
    Lost,
    /// The other side ended it, or said that the figures differ.
    Ended,
    /// It is busy with another device.
    Busy,
    /// Another version that cannot be talked to.
    Version,
    NoSpace,
    /// The song did not arrive as it was sent.
    Damaged,
}

/// Things that have happened, each told once.
#[derive(Clone, Debug, PartialEq)]
pub enum News {
    Arrived { folder: PathBuf, name: String },
    /// All songs of an offer are over there.
    Sent { songs: usize, name: String },
    Declined { name: String },
    /// A transfer was stopped, here or there.
    Stopped { name: String },
    Failed { trouble: Trouble, name: String },
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct View {
    pub name: String,
    /// To be typed in on the other device where it does not find this one.
    pub address: Option<String>,
    pub peers: Vec<Peer>,
    pub phase: Phase,
    pub offer: Option<Offer>,
    pub sending: Option<Moving>,
    pub receiving: Option<Moving>,
    pub news: Vec<News>,
}

struct Known {
    call: Call,
    ip: IpAddr,
    /// Where its calls come from: where a knock goes.
    calls_from: SocketAddr,
    seen: Instant,
}

struct Calling {
    name: String,
    /// A connection that brings this along is the answer to our knock.
    token: Id,
    /// One try after the other: an older one that ends late says nothing.
    number: u64,
}

#[derive(Default)]
struct State {
    known: Vec<Known>,
    calling: Option<Calling>,
    line: Option<Line>,
    news: Vec<News>,
    tries: u64,
    /// Attempts up to this one were ended by the user.
    given_up: u64,
}

struct Inner {
    options: Options,
    me: Id,
    port: u16,
    calls: Option<UdpSocket>,
    state: Mutex<State>,
    strangers: AtomicUsize,
    closing: AtomicBool,
}

pub struct Share(Arc<Inner>);

impl Inner {
    fn state(&self) -> MutexGuard<'_, State> {
        // A thread that panicked with the state in hand left it whole enough
        // to say so.
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn changed(&self) {
        if let Some(tell) = &self.options.changed {
            tell();
        }
    }

    fn call(&self, kind: Kind) -> Vec<u8> {
        Call { kind, id: self.me, port: self.port, computer: self.options.computer, name: self.options.name.clone() }.to_bytes()
    }

    fn own_ip(&self) -> Option<Ipv4Addr> {
        if self.options.bind.is_unspecified() { find::networks().first().map(|n| n.0) } else { Some(self.options.bind) }
    }
}

fn hex(id: &Id) -> String {
    ams_core::integrity::hex(id)
}

fn thread(name: &str, run: impl FnOnce() + Send + 'static) {
    // Without threads there is no sharing either; the page then shows nobody.
    let _ = std::thread::Builder::new().name(format!("share-{name}")).spawn(run);
}

impl Share {
    pub fn open(options: Options) -> io::Result<Share> {
        parcel::sweep(&options.library);
        let listener = TcpListener::bind((options.bind, 0))?;
        let port = listener.local_addr()?.port();
        listener.set_nonblocking(true)?;
        let calls = find::socket(options.bind, options.find_port).ok();
        let inner = Arc::new(Inner { me: wire::random()?, port, calls, state: Mutex::default(), strangers: AtomicUsize::new(0), closing: AtomicBool::new(false), options });
        let of = inner.clone();
        thread("door", move || door(&of, &listener));
        let of = inner.clone();
        thread("find", move || look_around(&of));
        Ok(Share(inner))
    }

    pub fn view(&self) -> View {
        let mut state = self.0.state();
        let news = std::mem::take(&mut state.news);
        let peers = state.known.iter().map(|k| Peer { id: hex(&k.call.id), name: k.call.name.clone(), computer: k.call.computer }).collect();
        let mut view = View { name: self.0.options.name.clone(), address: None, peers, news, ..View::default() };
        if let Some(line) = &state.line {
            let name = line.name.clone();
            view.phase = if line.together() { Phase::Together { name } } else { Phase::Compare { name, figures: line.figures, asked: line.asked, confirmed: line.mine } };
            view.offer = line.offer.clone();
            view.sending = line.sending.as_ref().map(session::Way::moving);
            view.receiving = line.receiving.as_ref().map(session::Way::moving);
        } else if let Some(calling) = &state.calling {
            view.phase = Phase::Calling { name: calling.name.clone() };
        }
        drop(state);
        view.address = self.0.own_ip().map(|ip| format!("{ip}:{}", self.0.port));
        view
    }

    /// Reach a device of [`View::peers`].
    pub fn connect(&self, peer: &str) {
        let found = self.0.state().known.iter().find(|k| hex(&k.call.id) == peer).map(|k| (k.call.name.clone(), SocketAddr::new(k.ip, k.call.port), k.calls_from));
        if let Some((name, at, knock)) = found {
            self.reach(name, at, Some(knock));
        }
    }

    /// Reach a device by the address it shows. False: that is no address in
    /// this network.
    pub fn connect_to(&self, address: &str) -> bool {
        let plain: String = address.trim().chars().map(|c| match c { '：' => ':', '。' | '．' => '.', '０'..='９' => char::from_u32(c as u32 - 0xfee0).unwrap(), c => c }).filter(|c| !c.is_whitespace()).collect();
        let Ok(at) = plain.parse::<SocketAddr>() else { return false };
        let ours = at.port() == self.0.port && self.0.own_ip().map(IpAddr::V4) == Some(at.ip());
        if !find::is_near(at.ip()) || ours {
            return false;
        }
        self.reach(at.to_string(), at, None);
        true
    }

    fn reach(&self, name: String, at: SocketAddr, knock: Option<SocketAddr>) {
        let Ok(token) = wire::random() else { return };
        let number = {
            let mut state = self.0.state();
            if state.line.is_some() || state.calling.is_some() {
                return;
            }
            state.tries += 1;
            let number = state.tries;
            state.calling = Some(Calling { name: name.clone(), token, number });
            number
        };
        self.0.changed();
        let of = self.0.clone();
        thread("reach", move || {
            let trouble = match TcpStream::connect_timeout(&at, REACH) {
                Ok(stream) => session::greet(&of, stream, session::Role::Calling { number }).err(),
                Err(_) => {
                    // Perhaps it lets nobody in: ask it to come here.
                    if let (Some(to), Some(calls)) = (knock, &of.calls) {
                        let until = Instant::now() + COME;
                        while Instant::now() < until && of.state().calling.as_ref().is_some_and(|c| c.number == number) && !of.closing.load(Relaxed) {
                            let _ = calls.send_to(&of.call(Kind::Knock(token)), to);
                            std::thread::sleep(Duration::from_millis(700));
                        }
                    }
                    Some(Trouble::Unreachable)
                }
            };
            let mut state = of.state();
            if state.calling.as_ref().is_some_and(|c| c.number == number) {
                state.calling = None;
                if let Some(trouble) = trouble.filter(|_| state.line.is_none()) {
                    state.news.push(News::Failed { trouble, name });
                }
            }
            drop(state);
            of.changed();
        });
    }

    /// The figures on both screens are the same.
    pub fn confirm(&self) {
        let mut state = self.0.state();
        if let Some(line) = state.line.as_mut().filter(|l| !l.mine) {
            line.mine = true;
            line.order(Order::Say(session::Say::Confirm));
        }
        drop(state);
        self.0.changed();
    }

    /// End the connection, or the attempt to make one.
    pub fn part(&self) {
        let mut state = self.0.state();
        state.calling = None;
        state.given_up = state.tries;
        if let Some(line) = state.line.take() {
            line.order(Order::Part);
        }
        drop(state);
        self.0.changed();
    }

    /// Offer songs to the other side. `takes`: with the recordings in them.
    /// Songs that cannot be read are left out; gives how many were offered.
    pub fn offer(&self, songs: &[PathBuf], takes: bool) -> usize {
        if !self.0.state().line.as_ref().is_some_and(|l| l.together() && l.sending.is_none()) {
            return 0;
        }
        let parcels: Vec<_> = songs.iter().take(MOST_SONGS).filter_map(|folder| parcel::Parcel::of(folder, takes).ok()).collect();
        let count = parcels.len();
        let mut state = self.0.state();
        state.tries += 1;
        let number = state.tries;
        let Some(line) = state.line.as_mut().filter(|l| l.together() && l.sending.is_none() && count > 0) else { return 0 };
        line.sending = Some(session::Way::new(number, parcels.iter().map(|p| p.label.clone()).collect()));
        line.order(Order::Offer(number, parcels));
        drop(state);
        self.0.changed();
        count
    }

    /// Take the songs that are offered, or do not.
    pub fn answer(&self, yes: bool) {
        let mut state = self.0.state();
        if let Some((line, offer)) = state.line.as_mut().and_then(|l| { let o = l.offer.take()?; Some((l, o)) }) {
            if yes {
                line.receiving = Some(session::Way::new(line.offer_number, offer.songs).answered());
            }
            line.order(Order::Say(session::Say::Answer { number: line.offer_number, yes }));
        }
        drop(state);
        self.0.changed();
    }

    /// Stop what is on its way, in either direction. Songs that have arrived
    /// whole stay.
    pub fn stop(&self, sending: bool) {
        let mut state = self.0.state();
        if let Some(line) = state.line.as_mut() {
            let way = if sending { &mut line.sending } else { &mut line.receiving };
            if way.take().is_some() {
                line.order(if sending { Order::Withdraw } else { Order::Say(session::Say::Enough) });
            }
        }
        drop(state);
        self.0.changed();
    }
}

impl Drop for Share {
    fn drop(&mut self) {
        self.0.closing.store(true, Relaxed);
        if let Some(line) = self.0.state().line.take() {
            line.order(Order::Part);
        }
    }
}

/// Who comes in.
fn door(of: &Arc<Inner>, listener: &TcpListener) {
    while !of.closing.load(Relaxed) {
        match listener.accept() {
            Ok((stream, from)) if find::is_near(from.ip()) && of.strangers.load(Relaxed) < STRANGERS && stream.set_nonblocking(false).is_ok() => {
                of.strangers.fetch_add(1, Relaxed);
                let of = of.clone();
                thread("guest", move || {
                    let _ = session::greet(&of, stream, session::Role::Called);
                });
            }
            Ok(_) => {}
            // Nobody there, or somebody who has gone again.
            Err(_) => std::thread::sleep(Duration::from_millis(60)),
        }
    }
}

/// Call, listen to calls, forget who calls no longer.
fn look_around(of: &Arc<Inner>) {
    let Some(socket) = &of.calls else { return };
    let mut last: Option<Instant> = None;
    let mut b = [0u8; 1500];
    while !of.closing.load(Relaxed) {
        if last.is_none_or(|t| t.elapsed() >= CALLS) {
            last = Some(Instant::now());
            let call = of.call(Kind::Here);
            for to in of.options.targets.clone().unwrap_or_else(|| find::everybody(of.options.find_port)) {
                let _ = socket.send_to(&call, to);
            }
            let mut state = of.state();
            let before = state.known.len();
            state.known.retain(|k| k.seen.elapsed() < GONE);
            let fewer = state.known.len() != before;
            drop(state);
            if fewer {
                of.changed();
            }
        }
        // Windows reports errors here for calls nobody took; go on listening.
        let Ok((n, from)) = socket.recv_from(&mut b) else { continue };
        let Some(call) = Call::parse(&b[..n]).filter(|c| c.id != of.me && find::is_near(from.ip())) else { continue };
        if call.kind == Kind::Here {
            let _ = socket.send_to(&of.call(Kind::Too), from);
        }
        let mut state = of.state();
        let room = state.known.len() < 64;
        let new = match state.known.iter_mut().find(|k| k.call.id == call.id) {
            Some(k) => {
                (k.ip, k.calls_from, k.seen, k.call.port) = (from.ip(), from, Instant::now(), call.port);
                false
            }
            None if room => {
                state.known.push(Known { call: Call { kind: Kind::Here, ..call.clone() }, ip: from.ip(), calls_from: from, seen: Instant::now() });
                state.known.sort_by(|a, b| a.call.name.cmp(&b.call.name).then(a.call.id.cmp(&b.call.id)));
                true
            }
            None => false,
        };
        let free = state.line.is_none() && state.calling.is_none();
        drop(state);
        if new {
            of.changed();
        }
        if let Kind::Knock(token) = call.kind {
            if free && of.strangers.load(Relaxed) < STRANGERS {
                of.strangers.fetch_add(1, Relaxed);
                let (of, at) = (of.clone(), SocketAddr::new(from.ip(), call.port));
                thread("come", move || match TcpStream::connect_timeout(&at, REACH) {
                    Ok(stream) => { let _ = session::greet(&of, stream, session::Role::Coming { token }); }
                    Err(_) => { of.strangers.fetch_sub(1, Relaxed); }
                });
            }
        }
    }
}

/// Songs that are here already, by the checksums of their originals.
fn known(of: &Inner, songs: &[Label]) -> Vec<bool> {
    let here: BTreeSet<String> = parcel::marks(&of.options.library);
    songs.iter().map(|s| here.contains(&s.mark)).collect()
}

#[cfg(test)]
mod tests;
