//! One heavy model at a time. The song model, the recogniser and the lyric
//! writer each fill a graphics card or half the memory: the next one starts
//! only when the process of the one before has ended.
//!
//! Two things are counted under one lock:
//! - jobs (lyrics, plan, recognition, separation): a [`Ticket`] is taken
//!   where the job is asked for, on the window's thread, and becomes a
//!   [`Slot`] when its turn comes;
//! - the song model, which stays in memory between songs: a [`Song`] is
//!   held as long as its process lives.
//!
//! No song model is started while any job waits or runs, and no lyric
//! writer or recogniser before every song model has gone. Separation runs
//! on the processor and only asks for a slot.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

#[derive(Default)]
struct State { tickets: usize, running: bool, on_card: bool, songs: usize, ended: Option<Instant> }

pub(crate) struct Queue { state: Mutex<State>, changed: Condvar }

static QUEUE: Queue = Queue::new();

pub(crate) struct Ticket<'a>(&'a Queue);
pub(crate) struct Slot<'a>(&'a Queue);
pub(crate) struct Song<'a>(&'a Queue);

impl Queue {
    const fn new() -> Queue {
        Queue { state: Mutex::new(State { tickets: 0, running: false, on_card: false, songs: 0, ended: None }), changed: Condvar::new() }
    }
    fn lock(&self) -> MutexGuard<'_, State> { self.state.lock().unwrap_or_else(|e| e.into_inner()) }
    fn change(&self, with: impl FnOnce(&mut State)) {
        with(&mut self.lock());
        self.changed.notify_all();
    }
    fn wait<'a>(&'a self, state: MutexGuard<'a, State>, most: Duration) -> MutexGuard<'a, State> {
        self.changed.wait_timeout(state, most).unwrap_or_else(|e| e.into_inner()).0
    }
    fn ticket(&self) -> Ticket<'_> {
        self.lock().tickets += 1;
        Ticket(self)
    }
    fn busy(&self) -> bool {
        let state = self.lock();
        state.running || state.tickets > 0
    }
    /// For a song model about to be started. An earlier one may be on its
    /// way out: it is waited for, not longer than `most`. `None` while any
    /// job waits or runs, or when that one does not go.
    fn song(&self, most: Duration) -> Option<Song<'_>> {
        let until = Instant::now() + most;
        let mut state = self.lock();
        loop {
            if state.running || state.tickets > 0 { return None; }
            if state.songs == 0 {
                state.songs = 1;
                return Some(Song(self));
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() { return None; }
            state = self.wait(state, left);
        }
    }
}

impl<'a> Ticket<'a> {
    /// Waits for the job before to end.
    #[cfg(test)]
    fn turn(self) -> Slot<'a> {
        self.acquire(None).expect("an unconditional ticket cannot be cancelled")
    }

    /// The UI can cancel while another model is still running. In that case
    /// release the ticket without claiming the device or waiting for the job.
    pub(crate) fn acquire(self, cancel: Option<&AtomicBool>) -> Option<Slot<'a>> {
        let queue = self.0;
        let mut state = queue.lock();
        loop {
            if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
                return None;
            }
            if !state.running { break; }
            let wait = if cancel.is_some() { Duration::from_millis(40) } else { Duration::from_secs(60) };
            state = queue.wait(state, wait);
        }
        state.running = true;
        drop(state);
        Some(Slot(queue))
        // The ticket goes here, after the slot is taken: never idle between.
    }
}

impl Slot<'_> {
    /// Waits until no song model is in memory. `false`: cancelled before.
    pub(crate) fn alone(&self, cancelled: &AtomicBool) -> bool {
        let mut state = self.0.lock();
        while !cancelled.load(Ordering::Relaxed) {
            if state.songs == 0 { return true; }
            state = self.0.wait(state, Duration::from_millis(80));
        }
        false
    }
}

impl Drop for Ticket<'_> { fn drop(&mut self) { self.0.change(|s| s.tickets -= 1); } }
impl Drop for Slot<'_> {
    fn drop(&mut self) {
        self.0.change(|s| {
            s.running = false;
            if std::mem::take(&mut s.on_card) { s.ended = Some(Instant::now()); }
        });
    }
}
impl Drop for Song<'_> { fn drop(&mut self) { self.0.change(|s| { s.songs -= 1; s.ended = Some(Instant::now()); }); } }

pub(crate) fn ticket() -> Ticket<'static> { QUEUE.ticket() }
pub(crate) fn busy() -> bool { QUEUE.busy() }
pub(crate) fn song(most: Duration) -> Option<Song<'static>> { QUEUE.song(most) }
/// The job that has its turn works on the graphics card.
pub(crate) fn on_card() { QUEUE.lock().on_card = true; }
/// One of our own models left the card a moment ago: what Windows says is
/// taken of it may still count it.
pub(crate) fn just_ended() -> bool { QUEUE.lock().ended.is_some_and(|at| at.elapsed() < Duration::from_secs(5)) }

/// There is one queue, and tests run side by side: those that start or hold
/// a model take turns.
#[cfg(test)]
pub(crate) fn alone_in_tests() -> MutexGuard<'static, ()> {
    static PLACE: Mutex<()> = Mutex::new(());
    PLACE.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn a_song_waits_for_jobs_and_jobs_for_the_song() {
        let queue = Queue::new();
        let never = AtomicBool::new(false);
        let short = Duration::from_millis(30);
        // Asked for, not yet running: no song model any more.
        let ticket = queue.ticket();
        assert!(queue.busy() && queue.song(short).is_none());
        let slot = ticket.turn();
        assert!(queue.busy() && queue.song(short).is_none() && slot.alone(&never));
        drop(slot);
        assert!(!queue.busy());
        let song = queue.song(short).unwrap();
        // A second song model neither, while the first is there.
        assert!(!queue.busy() && queue.song(short).is_none());
        let gone = AtomicBool::new(false);
        std::thread::scope(|s| {
            let job = s.spawn(|| { let slot = queue.ticket().turn(); assert!(slot.alone(&never)); gone.load(Ordering::SeqCst) });
            std::thread::sleep(Duration::from_millis(120));
            assert!(!job.is_finished());
            gone.store(true, Ordering::SeqCst);
            drop(song);
            assert!(job.join().unwrap());
        });
        // A song model on its way out is waited for.
        let song = queue.song(short).unwrap();
        std::thread::scope(|s| {
            s.spawn(|| { std::thread::sleep(Duration::from_millis(80)); drop(song) });
            assert!(queue.song(Duration::from_secs(5)).is_some());
        });
        // Cancelled while it waits for a song model that stays.
        let _song = queue.song(short).unwrap();
        assert!(!queue.ticket().turn().alone(&AtomicBool::new(true)));
    }

    #[test]
    fn cancellation_does_not_wait_for_an_unrelated_job_or_claim_its_slot() {
        let queue = Queue::new();
        let held = queue.ticket().turn();
        let cancel = AtomicBool::new(false);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::scope(|s| {
            let ticket = queue.ticket();
            s.spawn(|| tx.send(ticket.acquire(Some(&cancel)).is_none()).unwrap());
            cancel.store(true, Ordering::Release);
            let result = rx.recv_timeout(Duration::from_secs(2));
            assert!(queue.lock().running);
            drop(held);
            assert_eq!(result, Ok(true));
        });
        assert!(!queue.busy());
        assert!(queue.ticket().acquire(Some(&cancel)).is_none());
        assert!(!queue.busy());
        assert!(queue.song(Duration::ZERO).is_some());
    }

    /// Only what was on the card is waited for there.
    #[test]
    fn a_job_beside_the_card_leaves_nothing_to_wait_for() {
        let queue = Queue::new();
        drop(queue.ticket().turn());
        assert!(queue.lock().ended.is_none());
        let slot = queue.ticket().turn();
        queue.lock().on_card = true;
        drop(slot);
        assert!(queue.lock().ended.is_some() && !queue.lock().on_card);
    }

    /// Jobs started and cancelled all at once, songs started in between:
    /// never two in memory.
    #[test]
    fn never_two_at_once() {
        let (queue, inside, worst) = (Queue::new(), AtomicUsize::new(0), AtomicUsize::new(0));
        let hold = |ms| {
            worst.fetch_max(inside.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(ms));
            inside.fetch_sub(1, Ordering::SeqCst);
        };
        let songs = AtomicUsize::new(0);
        std::thread::scope(|s| {
            for n in 0..4u64 {
                let (queue, hold) = (&queue, &hold);
                s.spawn(move || {
                    for i in 0..15 {
                        let ticket = queue.ticket();
                        let slot = ticket.turn();
                        if slot.alone(&AtomicBool::new((n + i) % 3 == 0)) { hold(1); }
                        drop(slot);
                        std::thread::sleep(Duration::from_millis(3 + 4 * n));
                    }
                });
            }
            for _ in 0..3 {
                s.spawn(|| for _ in 0..60 {
                    if let Some(song) = queue.song(Duration::from_millis(2)) { hold(1); songs.fetch_add(1, Ordering::SeqCst); drop(song); }
                    std::thread::sleep(Duration::from_millis(1));
                });
            }
        });
        assert_eq!(worst.load(Ordering::SeqCst), 1);
        assert!(songs.load(Ordering::SeqCst) > 0 && !queue.busy());
    }
}
