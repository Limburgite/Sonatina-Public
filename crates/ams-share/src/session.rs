//! What two devices say to each other once they are connected.

use crate::parcel::{clean, Label, Parcel, Unpacking};
use crate::wire::{agree, broken, Opened, Sealed};
use crate::{find::Id, hex, known, thread, Inner, Moving, News, Offer, Trouble, MOST_SONGS};
use serde::{Deserialize, Serialize};
use std::io::{self, ErrorKind, Read};
use std::net::{Shutdown, TcpStream};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};

const GREETING: Duration = Duration::from_secs(10);
/// A sign of life this often; without one for `SILENCE` the line is dead.
const PULSE: Duration = Duration::from_secs(4);
const SILENCE: Duration = Duration::from_secs(20);
/// How long both screens may show the figures.
const COMPARE: Duration = Duration::from_secs(180);
const PIECE: usize = 64 * 1024;

const WORD: u8 = 0;
const DATA: u8 = 1;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) enum Say {
    Hello { id: String, name: String, computer: bool, token: Option<String> },
    /// The person there has compared the figures.
    Confirm,
    Offer { number: u64, songs: Vec<Label> },
    /// To the offer of that number.
    Answer { number: u64, yes: bool },
    /// The files of the next song; their content follows, then `Whole`.
    Song { files: Vec<(String, u64)> },
    Whole,
    /// The receiving side has the song, or what went wrong with it.
    Stored { trouble: Option<Trouble> },
    /// No more, please.
    Enough,
    /// The offer or the rest of it is taken back.
    Withdraw,
    Pulse,
    Bye { trouble: Trouble },
    /// There are two connections between us: the other one stays.
    Double,
}

pub(crate) enum Order {
    Say(Say),
    Offer(u64, Vec<Parcel>),
    Begin,
    Withdraw,
    /// The receiver wants no more.
    Drop,
    Part,
    Double,
}

/// The songs of one offer on their way.
pub(crate) struct Way {
    /// Which offer it is: an answer may cross with a new one.
    pub number: u64,
    songs: Vec<Label>,
    at: usize,
    /// Of the song in hand; what is over is in `past`.
    done: u64,
    past: u64,
    stored: usize,
    /// Of these, how many did not get there.
    failed: usize,
    since: Option<Instant>,
}

impl Way {
    pub fn new(number: u64, songs: Vec<Label>) -> Self {
        Way { number, songs, at: 0, done: 0, past: 0, stored: 0, failed: 0, since: None }
    }

    pub fn answered(mut self) -> Self {
        self.since = Some(Instant::now());
        self
    }

    fn next(&mut self) {
        self.past += self.done;
        self.done = 0;
        self.at += 1;
    }

    pub fn moving(&self) -> Moving {
        let done = self.past + self.done;
        let bytes = self.songs.iter().map(|s| s.bytes).sum();
        let secs = self.since.map_or(0.0, |t| t.elapsed().as_secs_f64());
        let at = self.at.min(self.songs.len() - 1);
        Moving { song: at, songs: self.songs.len(), name: self.songs[at].name.clone(), done: done.min(bytes), bytes, speed: (secs > 1.0 && done > 0).then(|| done as f64 / secs), waiting: self.since.is_none() }
    }
}

/// The connection there is, as the rest of the program sees it.
pub(crate) struct Line {
    number: u64,
    peer: Id,
    /// Which of the two called the other: decides between two connections.
    caller: Id,
    pub name: String,
    pub figures: u32,
    pub asked: bool,
    pub mine: bool,
    theirs: bool,
    orders: Sender<Order>,
    pub offer: Option<Offer>,
    pub offer_number: u64,
    pub sending: Option<Way>,
    pub receiving: Option<Way>,
}

impl Line {
    pub fn together(&self) -> bool {
        self.mine && self.theirs
    }

    #[cfg(test)]
    pub fn confirmed_there(&self) -> bool {
        self.theirs
    }

    pub fn order(&self, order: Order) {
        // The writer has gone: so will the line.
        let _ = self.orders.send(order);
    }
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Role {
    /// We went there because our user wants to.
    /// The number of the attempt.
    Calling { number: u64 },
    /// We went there because it knocked.
    Coming { token: Id },
    /// It came here.
    Called,
}

type From = Opened<io::BufReader<TcpStream>>;
type To = Sealed<TcpStream>;

fn say(to: &mut To, word: &Say) -> io::Result<()> {
    to.write(WORD, &serde_json::to_vec(word)?)
}

fn trouble_of(e: &io::Error) -> Trouble {
    match e.kind() {
        ErrorKind::Unsupported => Trouble::Version,
        ErrorKind::StorageFull | ErrorKind::QuotaExceeded | ErrorKind::FileTooLarge => Trouble::NoSpace,
        _ => Trouble::Lost,
    }
}

/// Agree on keys, say who we are, and keep the line until it ends.
pub(crate) fn greet(of: &Arc<Inner>, stream: TcpStream, role: Role) -> Result<(), Trouble> {
    let greeted = shake(of, &stream, role);
    if !matches!(role, Role::Calling { .. }) {
        of.strangers.fetch_sub(1, Relaxed);
    }
    match greeted {
        Ok(Some((from, to, orders, number))) => {
            of.changed();
            hold(of, stream, from, to, orders, number);
            Ok(())
        }
        Ok(None) => Err(Trouble::Busy),
        Err(e) => {
            let _ = stream.shutdown(Shutdown::Both);
            Err(trouble_of(&e))
        }
    }
}

type Greeted = (From, To, Receiver<Order>, u64);

/// `None`: one of us is busy with somebody else.
fn shake(of: &Arc<Inner>, stream: &TcpStream, role: Role) -> io::Result<Option<Greeted>> {
    stream.set_nodelay(true)?;
    stream.set_read_timeout(Some(GREETING))?;
    stream.set_write_timeout(Some(SILENCE))?;
    let calling = role != Role::Called;
    let (mut from, mut to, figures) = agree(io::BufReader::with_capacity(PIECE, stream.try_clone()?), stream.try_clone()?, calling)?;
    let token = match role { Role::Coming { token } => Some(token), _ => None };
    say(&mut to, &Say::Hello { id: hex(&of.me), name: of.options.name.clone(), computer: of.options.computer, token: token.map(|t| hex(&t)) })?;
    let (kind, word) = from.read()?;
    let Say::Hello { id, name, token: brought, .. } = word_of(kind, word)? else { return Err(broken("no greeting")) };
    let peer = id_of(&id).filter(|id| *id != of.me).ok_or_else(|| broken("no greeting"))?;
    let name = Some(clean(&name, 40)).filter(|n| !n.is_empty()).ok_or_else(|| broken("no greeting"))?;
    let (orders, inbox) = channel();
    let mut state = of.state();
    if of.closing.load(Relaxed) {
        return Err(broken("closed"));
    }
    let wanted = state.calling.as_ref().is_some_and(|c| brought.as_deref() == Some(&hex(&c.token)));
    // Somebody who was given up in the meantime is let go again.
    if matches!(role, Role::Calling { number } if number <= state.given_up) {
        drop(state);
        say(&mut to, &Say::Bye { trouble: Trouble::Ended })?;
        return Ok(None);
    }
    let caller = if calling { of.me } else { peer };
    if let Some(old) = &state.line {
        // Both pressed at the same moment: the same connection stays on both
        // sides, that of the lower number.
        if old.peer != peer || old.mine || old.theirs || caller >= old.caller {
            let word = if old.peer == peer { Say::Double } else { Say::Bye { trouble: Trouble::Busy } };
            drop(state);
            say(&mut to, &word)?;
            return Ok(None);
        }
        old.order(Order::Double);
    }
    state.tries += 1;
    let number = state.tries;
    let asked = !(wanted || matches!(role, Role::Calling { .. }));
    state.calling = None;
    state.line = Some(Line { number, peer, caller, name, figures, asked, mine: false, theirs: false, orders, offer: None, offer_number: 0, sending: None, receiving: None });
    drop(state);
    stream.set_read_timeout(Some(SILENCE))?;
    Ok(Some((from, to, inbox, number)))
}

fn id_of(hex: &str) -> Option<Id> {
    if hex.len() != 32 || !hex.is_ascii() {
        return None;
    }
    let mut id = [0; 16];
    for (i, byte) in id.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).ok()?;
    }
    Some(id)
}

fn word_of(kind: u8, bytes: &[u8]) -> io::Result<Say> {
    if kind != WORD {
        return Err(broken("sound before its time"));
    }
    Ok(serde_json::from_slice(bytes)?)
}

fn hold(of: &Arc<Inner>, stream: TcpStream, mut from: From, to: To, orders: Receiver<Order>, number: u64) {
    let writer = of.clone();
    let end = stream.try_clone();
    thread("send", move || {
        let _ = write(&writer, to, &orders, number);
        // The reader notices.
        if let Ok(end) = end {
            let _ = end.shutdown(Shutdown::Both);
        }
    });
    let mut unpacking = None;
    let trouble = loop {
        match hear(of, &mut from, &mut unpacking, number) {
            Ok(None) => {}
            Ok(Some(over)) => break over,
            Err(e) => break Some(trouble_of(&e)),
        }
    };
    let _ = stream.shutdown(Shutdown::Both);
    let mut state = of.state();
    if let Some(line) = state.line.take_if(|l| l.number == number) {
        if let Some(trouble) = trouble {
            state.news.push(News::Failed { trouble, name: line.name });
        }
    }
    drop(state);
    of.changed();
}

/// One record. `Some`: the line is over, with what to say of it.
fn hear(of: &Arc<Inner>, from: &mut From, unpacking: &mut Option<Result<Unpacking, Trouble>>, number: u64) -> io::Result<Option<Option<Trouble>>> {
    let (kind, content) = from.read()?;
    let mut guard = of.state();
    let state = &mut *guard;
    let Some(line) = state.line.as_mut().filter(|l| l.number == number) else { return Ok(Some(None)) };
    if kind == DATA {
        // Songs only after both people agreed and this one said yes. What is
        // still under way after "enough" is let through and forgotten.
        if !line.together() {
            return Err(broken("sound before its time"));
        }
        match &mut line.receiving {
            Some(way) => way.done += content.len() as u64,
            None => *unpacking = None,
        }
        drop(guard);
        if let Some(to @ Ok(_)) = unpacking {
            if let Err(e) = to.as_mut().unwrap().write(content) {
                *to = Err(storing(&e));
            }
        }
        of.changed();
        return Ok(None);
    }
    let word = word_of(kind, content)?;
    let early = matches!(word, Say::Confirm | Say::Pulse | Say::Bye { .. } | Say::Double);
    if !early && !line.together() {
        return Err(broken("a song before its time"));
    }
    match word {
        Say::Hello { .. } => return Err(broken("a second greeting")),
        Say::Confirm => line.theirs = true,
        Say::Pulse => return Ok(None),
        Say::Bye { trouble } => return Ok(Some(Some(trouble))),
        Say::Double => return Ok(Some(None)),
        Say::Offer { number: offered, songs } => {
            if songs.is_empty() || songs.len() > MOST_SONGS {
                return Err(broken("an offer of nothing"));
            }
            if line.offer.is_some() || line.receiving.is_some() {
                line.order(Order::Say(Say::Answer { number: offered, yes: false }));
                return Ok(None);
            }
            let songs: Vec<Label> = songs.into_iter().map(|s| Label { name: clean(&s.name, 200), mark: clean(&s.mark, 64), bytes: s.bytes.min(1 << 40), ..s }).collect();
            drop(guard);
            let known = known(of, &songs);
            let bytes = songs.iter().map(|s| s.bytes).sum();
            if let Some(line) = of.state().line.as_mut().filter(|l| l.number == number) {
                (line.offer, line.offer_number) = (Some(Offer { songs, known, bytes }), offered);
            }
            of.changed();
            return Ok(None);
        }
        Say::Answer { number: offered, yes } => {
            if let Some(way) = line.sending.as_mut().filter(|w| w.since.is_none() && w.number == offered) {
                if yes {
                    way.since = Some(Instant::now());
                    line.order(Order::Begin);
                } else {
                    line.sending = None;
                    line.order(Order::Drop);
                    let name = line.name.clone();
                    state.news.push(News::Declined { name });
                }
            }
        }
        Say::Song { files } => {
            if unpacking.is_some() {
                return Err(broken("a song inside another"));
            }
            let library = line.receiving.is_some().then(|| of.options.library.clone());
            drop(guard);
            *unpacking = library.map(|library| Unpacking::new(&library, files).map_err(|e| storing(&e)));
            return Ok(None);
        }
        Say::Whole => {
            // Nothing in hand: it was stopped here.
            let Some(song) = unpacking.take().filter(|_| line.receiving.is_some()) else { return Ok(None) };
            drop(guard);
            let stored = song.and_then(|song| song.finish().map_err(|e| storing(&e)));
            let mut guard = of.state();
            let state = &mut *guard;
            let Some(line) = state.line.as_mut().filter(|l| l.number == number) else {
                return Ok(Some(None));
            };
            line.order(Order::Say(Say::Stored { trouble: stored.as_ref().err().copied() }));
            let mut title = String::new();
            if let Some(way) = &mut line.receiving {
                title = way.songs.get(way.at).map(|s| s.name.clone()).unwrap_or_default();
                way.next();
                if way.at >= way.songs.len() {
                    line.receiving = None;
                }
            }
            match stored {
                Ok((folder, name)) => {
                    state.news.push(News::Arrived { folder: folder.clone(), name });
                    if of.options.landed.is_some() {
                        let of = of.clone();
                        thread("landed", move || of.options.landed.as_ref().unwrap()(&folder));
                    }
                }
                Err(trouble) => state.news.push(News::Failed { trouble, name: title }),
            }
            drop(guard);
            of.changed();
            return Ok(None);
        }
        Say::Stored { trouble } => {
            // Of an offer taken back, if this one is not answered yet.
            if let Some(way) = line.sending.as_mut().filter(|w| w.since.is_some()) {
                way.stored += 1;
                let title = way.songs.get(way.stored - 1).map(|s| s.name.clone()).unwrap_or_default();
                way.failed += usize::from(trouble.is_some());
                let over = way.stored >= way.songs.len();
                let songs = way.songs.len() - way.failed;
                if over {
                    line.sending = None;
                }
                let name = line.name.clone();
                if let Some(trouble) = trouble {
                    state.news.push(News::Failed { trouble, name: title });
                }
                if over && songs > 0 {
                    state.news.push(News::Sent { songs, name });
                }
            }
        }
        Say::Enough => {
            if line.sending.take_if(|w| w.since.is_some()).is_some() {
                line.order(Order::Drop);
                let name = line.name.clone();
                state.news.push(News::Stopped { name });
            }
        }
        Say::Withdraw => {
            let had = line.offer.take().is_some() | line.receiving.take().is_some();
            let name = line.name.clone();
            if had {
                state.news.push(News::Stopped { name });
            }
            *unpacking = None;
        }
    }
    drop(guard);
    of.changed();
    Ok(None)
}

fn storing(e: &io::Error) -> Trouble {
    match trouble_of(e) {
        Trouble::NoSpace => Trouble::NoSpace,
        _ => Trouble::Damaged,
    }
}

/// What is being sent.
struct Carrying {
    songs: Vec<Parcel>,
    /// Song, file in it, bytes left of the file.
    at: (usize, usize, u64),
    file: Option<Box<dyn Read + Send>>,
    begun: bool,
}

/// Orders first, then the next piece of the songs.
fn write(of: &Arc<Inner>, mut to: To, orders: &Receiver<Order>, number: u64) -> io::Result<()> {
    let opened = Instant::now();
    let mut carrying: Option<Carrying> = None;
    let mut piece = vec![0u8; PIECE];
    loop {
        let busy = carrying.as_ref().is_some_and(|c| c.begun);
        let order = if busy {
            match orders.try_recv() {
                Ok(order) => Some(order),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => return Ok(()),
            }
        } else {
            match orders.recv_timeout(PULSE) {
                Ok(order) => Some(order),
                Err(RecvTimeoutError::Timeout) => {
                    let late = opened.elapsed() > COMPARE && of.state().line.as_ref().is_some_and(|l| l.number == number && !l.together());
                    if late {
                        return say(&mut to, &Say::Bye { trouble: Trouble::Ended });
                    }
                    Some(Order::Say(Say::Pulse))
                }
                Err(RecvTimeoutError::Disconnected) => return Ok(()),
            }
        };
        match order {
            Some(Order::Say(word)) => say(&mut to, &word)?,
            Some(Order::Offer(number, songs)) => {
                say(&mut to, &Say::Offer { number, songs: songs.iter().map(|p| p.label.clone()).collect() })?;
                carrying = Some(Carrying { songs, at: (0, 0, 0), file: None, begun: false });
            }
            Some(Order::Begin) => {
                if let Some(c) = &mut carrying {
                    c.begun = true;
                }
            }
            Some(Order::Withdraw) => {
                carrying = None;
                say(&mut to, &Say::Withdraw)?;
            }
            Some(Order::Drop) => {
                // The song in hand has to end before another can begin.
                if carrying.take().is_some_and(|c| c.begun && c.file.is_some()) {
                    say(&mut to, &Say::Whole)?;
                }
            }
            Some(Order::Part) => return say(&mut to, &Say::Bye { trouble: Trouble::Ended }),
            Some(Order::Double) => return say(&mut to, &Say::Double),
            None => {
                let Some(c) = &mut carrying else { continue };
                if !c.step(&mut to, &mut piece, |n| {
                    if let Some(way) = of.state().line.as_mut().filter(|l| l.number == number).and_then(|l| l.sending.as_mut()) {
                        match n {
                            Some(n) => way.done += n as u64,
                            None => way.next(),
                        }
                    }
                    of.changed();
                })? {
                    carrying = None;
                }
            }
        }
    }
}

impl Carrying {
    /// The next piece; false when there is none. `sent` hears how many bytes
    /// went, or `None` at the end of a song.
    fn step(&mut self, to: &mut To, piece: &mut [u8], sent: impl Fn(Option<usize>)) -> io::Result<bool> {
        let (song, file, left) = self.at;
        let Some(parcel) = self.songs.get(song) else { return Ok(false) };
        if self.file.is_none() {
            say(to, &Say::Song { files: parcel.files.clone() })?;
            self.open(song, 0)?;
            return Ok(true);
        }
        if left == 0 {
            if file + 1 < parcel.files.len() {
                self.open(song, file + 1)?;
            } else {
                say(to, &Say::Whole)?;
                self.file = None;
                self.at = (song + 1, 0, 0);
                sent(None);
            }
            return Ok(true);
        }
        let want = piece.len().min(left.min(usize::MAX as u64) as usize);
        let n = self.file.as_mut().unwrap().read(&mut piece[..want])?;
        if n == 0 {
            // The file has become shorter since: the other side sees that
            // the song is not whole. Fill up, so that the next one can come.
            piece[..want].fill(0);
        }
        let n = if n == 0 { want } else { n };
        to.write(DATA, &piece[..n])?;
        self.at.2 -= n as u64;
        sent(Some(n));
        Ok(true)
    }

    fn open(&mut self, song: usize, file: usize) -> io::Result<()> {
        let parcel = &self.songs[song];
        self.at = (song, file, parcel.files[file].1);
        self.file = Some(parcel.read(file)?);
        Ok(())
    }
}
