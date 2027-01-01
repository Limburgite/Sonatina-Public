//! The singer's own voice on a shared stream of its own, beside the music's
//! on the same endpoint. The engine takes one period from both at the same
//! moment. The music is handed over right after that, with the whole period
//! to spare; the voice waits for the microphone's next packet until shortly
//! before the engine comes again, which saves most of a period. A packet or a
//! wake-up that is late costs a moment of the voice and never of the music.
//!
//! Nothing here can fail loudly: whatever goes wrong ends the thread, and
//! with it [`VoiceOut`], which returns the microphone to the music's stream.

use super::*;
use crate::deck::voice::{Pace, VoiceOut};
use crate::deck::Shared;
use std::sync::{atomic::AtomicU32, Mutex};
use windows::core::PCWSTR;
use windows::Win32::System::Threading::{
    CreateWaitableTimerExW, SetEvent, SetWaitableTimer, WaitForMultipleObjects,
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS,
};

/// Rung by the microphone's callback once a packet can be read.
pub(in crate::deck) struct Bell(Event);
// SAFETY: an event handle may be used from any thread; the owner closes it last.
unsafe impl Send for Bell {}
unsafe impl Sync for Bell {}
impl Bell {
    pub(in crate::deck) fn new() -> WinResult<Self> {
        Ok(Bell(Event(unsafe { CreateEventW(None, false, false, None)? })))
    }
    pub(in crate::deck) fn ring(&self) { unsafe { let _ = SetEvent(self.0.0); } }
}

/// The stream as the loop below sees it. Tests put a pretend engine here.
pub(in crate::deck) trait Line {
    /// Wait for the engine's next pass; false when none came for a moment.
    fn pass(&mut self) -> Fallible<bool>;
    /// Frames the engine has not taken yet.
    fn padding(&mut self) -> Fallible<u32>;
    fn write(&mut self, samples: &[f32]) -> Fallible<()>;
    /// The engine takes the block just written at `pass` (100 ns ticks). How
    /// long it then waits in the driver, in microseconds, if that is known.
    fn held_us(&mut self, pass: u64) -> u64;
}

/// Between the thread and whoever closes it: which of the two came first, the
/// voice moving over or the wish to stop. Only one of them can have been.
#[derive(Default)]
pub(in crate::deck) struct Gate(AtomicU32);
const SPEAKING: u32 = 1;
const CLOSED: u32 = 2;
impl Gate {
    pub(in crate::deck) fn closed(&self) -> bool { self.0.load(Ordering::Acquire) & CLOSED != 0 }
    /// Whether the voice may be taken from the music's stream.
    pub(in crate::deck) fn speak(&self) -> bool { self.0.compare_exchange(0, SPEAKING, Ordering::AcqRel, Ordering::Acquire).is_ok() }
    /// The next attempt has to ask again.
    fn silent(&self) { self.0.fetch_and(!SPEAKING, Ordering::AcqRel); }
    /// Whether the voice was there at that moment and has to be given back.
    pub(in crate::deck) fn close(&self) -> bool { self.0.fetch_or(CLOSED, Ordering::AcqRel) & SPEAKING != 0 }
}

pub(in crate::deck) struct Sizes { pub(in crate::deck) rate: u32, pub(in crate::deck) frames: u32, pub(in crate::deck) capacity: u32, pub(in crate::deck) channels: usize }

/// Passes without a fault before the voice moves here.
const SETTLED: u32 = 10;

/// Hand the voice over for every pass until told to stop or until the stream
/// fails. Allocates and creates handles only before the first pass.
pub(in crate::deck) fn speak(line: &mut impl Line, shared: &Arc<Shared>, size: Sizes, gate: &Gate) -> Fallible<()> {
    let Sizes { rate, frames, capacity, channels } = size;
    let bell = shared.bell.get().ok_or("no packet event")?;
    let timer = Event(unsafe { CreateWaitableTimerExW(None, PCWSTR::null(), CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS.0)? });
    let mut frequency = 0;
    unsafe { QueryPerformanceFrequency(&mut frequency)? };
    let now = || qpc_ticks(frequency).ok_or("no clock");
    let mut work = vec![0f32; capacity as usize * channels];
    let mut pace = Pace::new(rate, frames, capacity);
    // It starts with one period of silence queued.
    pace.wrote(frames);
    let (begun, mut last, mut held, mut clean) = (Instant::now(), Instant::now(), 0, 0);
    let mut out = VoiceOut::new(shared.clone());
    while !gate.closed() {
        if !out.begun() && begun.elapsed() > Duration::from_secs(1) { return Err("the voice's stream does not start".into()); }
        if !line.pass()? {
            if last.elapsed() > Duration::from_millis(500) { return Err("the voice's stream stopped".into()); }
            continue;
        }
        last = Instant::now();
        let turn = pace.turn(now()?, line.padding()?);
        if pace.hopeless() { return Err("this computer is too busy for a stream of its own".into()); }
        if turn.frames == 0 { continue; }
        let samples = &mut work[..turn.frames as usize * channels];
        if out.begun() {
            out.turn(turn.frames as usize, turn.lost as usize, turn.until.saturating_sub(now()?) / 10);
            let mut armed = false;
            while !out.enough(turn.frames as usize) {
                let left = turn.until.saturating_sub(now()?);
                if left == 0 { break; }
                if !std::mem::replace(&mut armed, true) {
                    unsafe { SetWaitableTimer(timer.0, &-(left as i64), 0, None, None, false)? };
                }
                unsafe { WaitForMultipleObjects(&[bell.0.0, timer.0], false, 20) };
            }
            out.render(samples, channels, turn.heard.saturating_sub(now()?) / 10 + held);
        } else {
            // Only a stream that runs well may take the voice from the
            // music's: until then it is silent.
            samples.fill(0.);
            clean = if turn.lost == 0 { clean + 1 } else { 0 };
            if clean >= SETTLED && gate.speak() { out.take_over(); }
        }
        line.write(samples)?;
        pace.wrote(turn.frames);
        held = line.held_us(turn.heard);
    }
    Ok(())
}

pub(super) struct Speaker<'a> {
    event: &'a Event, pub(super) client: &'a IAudioClient, render: IAudioRenderClient, encoding: Encoding, channels: usize,
    behind: Behind, pub(super) first: u64, written: u64,
    /// The music's [`Stream::behind`] and period: the same device holds both.
    music: Option<(Arc<AtomicU64>, u64)>,
}
impl Line for Speaker<'_> {
    fn pass(&mut self) -> Fallible<bool> {
        match unsafe { WaitForSingleObject(self.event.0, 20) } {
            WAIT_OBJECT_0 => Ok(true),
            WAIT_TIMEOUT => Ok(false),
            _ => Err("WASAPI event stream stopped".into()),
        }
    }
    fn padding(&mut self) -> Fallible<u32> { Ok(unsafe { self.client.GetCurrentPadding()? }) }
    fn write(&mut self, samples: &[f32]) -> Fallible<()> {
        let frames = (samples.len() / self.channels) as u32;
        hand_over(&self.render, self.encoding, samples, frames)?;
        self.first = self.written;
        self.written += frames as u64;
        Ok(())
    }
    fn held_us(&mut self, pass: u64) -> u64 {
        let music = self.music.as_ref().map_or(0, |(us, period)| us.load(Ordering::Relaxed).saturating_sub(*period));
        // Frames missing at the start make either of them too small.
        self.behind.look(self.first, pass).max(music)
    }
}

/// Open a stream on the endpoint `name`, for `frames` a period if it can be,
/// and hand it to `work`; everything it needs is gone when that returns.
pub(super) fn beside(name: &str, rate: u32, frames: u32, raw: bool, effects: Option<&effects::Found>, music: Option<Arc<AtomicU64>>, gate: &Gate, work: impl FnOnce(&mut Speaker<'_>, Sizes) -> Fallible<()>) -> Fallible<()> {
    let _com = Apartment::start()?;
    // Any of these steps may take a slow driver long: ask in between.
    let device = endpoint(name, false)?;
    if gate.closed() { return Ok(()); }
    // Before the client, so that it outlives the event's registration.
    let event = Event(unsafe { CreateEventW(None, false, false, None)? });
    let (client, period, encoding, channels) = initialize(&device, rate, frames, if raw { Mode::Raw } else { Mode::Shared })?;
    effects::note(&client, effects);
    if gate.closed() { return Ok(()); }
    let capacity = unsafe { client.GetBufferSize()? };
    // Without room for a second period there is nothing to fall back on.
    if period == 0 || capacity < period * 2 || capacity > rate { return Err("invalid endpoint buffer capacity".into()); }
    unsafe { client.SetEventHandle(event.0)? };
    let render = unsafe { client.GetService::<IAudioRenderClient>()? };
    let behind = Behind::new(&client, rate);
    unsafe {
        render.GetBuffer(period)?;
        render.ReleaseBuffer(period, SILENT)?;
    }
    // It must run at the right moment or not at all.
    let mut task = 0;
    let _priority = AudioPriority(unsafe { AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &mut task)? });
    if gate.closed() { return Ok(()); }
    unsafe { client.Start()? };
    let _running = Running(&client);
    // Some other program may have settled on another period.
    let actual = running_period(&client, capacity / 2).unwrap_or(period);
    let mut line = Speaker { event: &event, client: &client, render, encoding, channels, behind, first: 0, written: period as u64,
        music: music.map(|us| (us, ticks(actual, rate) as u64 / 10)) };
    work(&mut line, Sizes { rate, frames: actual, capacity, channels })
}

/// Try again after each of these pauses if `work` fails, for a device that was
/// busy for a moment or changed its period; then leave it at that.
pub(super) fn attempts(gate: &Gate, pauses: [Duration; 3], mut work: impl FnMut() -> Fallible<()>) -> Fallible<()> {
    let mut last = Ok(());
    for pause in pauses {
        let begun = Instant::now();
        while begun.elapsed() < pause && !gate.closed() { thread::sleep(Duration::from_millis(20)); }
        if gate.closed() { return Ok(()); }
        last = work();
        gate.silent();
        if last.is_ok() { break; }
    }
    last
}

/// Try it unprocessed while `raw` says so; refused once, never again.
fn first_raw(raw: &AtomicBool, gate: &Gate, mut work: impl FnMut(bool) -> Fallible<()>) -> Fallible<()> {
    if raw.load(Ordering::Relaxed) {
        let end = work(true);
        if end.is_ok() || gate.closed() { return end; }
        raw.store(false, Ordering::Relaxed);
        gate.silent();
    }
    work(false)
}

/// Streams closed while they were still being opened. Their threads end when
/// the driver lets go of them; nobody at the screen waits for that.
static LEAVING: Mutex<Vec<thread::JoinHandle<()>>> = Mutex::new(Vec::new());

/// Wait for those: whoever wants the device for himself, or once more.
pub(in crate::deck) fn wait_for_the_last() {
    let leaving = std::mem::take(&mut *LEAVING.lock().unwrap_or_else(|e| e.into_inner()));
    for worker in leaving { let _ = worker.join(); }
}

/// The thread and its stream. Dropping it returns the voice to the music's.
pub(in crate::deck) struct Voice { gate: Arc<Gate>, raw: Arc<AtomicBool>, worker: Option<thread::JoinHandle<()>> }
impl Voice {
    /// Opens in the background; until it runs, and if it never does, the
    /// voice is heard in the music's stream: `frames` is its period and
    /// `behind` its [`Stream::behind`]. `raw`: past the driver's effects if
    /// it can be had, and otherwise like the music.
    pub(in crate::deck) fn start(shared: Arc<Shared>, name: String, frames: u32, raw: bool, effects: Option<effects::Found>, behind: Arc<AtomicU64>) -> Option<Self> {
        if shared.bell.get().is_none() { let _ = shared.bell.set(Bell::new().ok()?); }
        // Opening takes a tenth of a second or two.
        shared.voice_due_us.store(shared.now_us() + 600_000, Ordering::Relaxed);
        let s = shared.clone();
        let is_raw = Arc::new(AtomicBool::new(raw));
        let still = is_raw.clone();
        let mut voice = Self::spawn(move |gate| {
            wait_for_the_last();
            attempts(gate, [0, 3, 30].map(Duration::from_secs), || {
                let end = first_raw(&still, gate, |raw| beside(&name, s.rate, frames, raw, effects.as_ref(), Some(behind.clone()), gate, |line, size| speak(line, &s, size, gate)));
                // Closed: the moment may be the next stream's by now.
                if !gate.closed() { s.voice_due_us.store(0, Ordering::Relaxed); }
                end
            })
        });
        match &mut voice {
            Some(voice) => voice.raw = is_raw,
            None => shared.voice_due_us.store(0, Ordering::Relaxed),
        }
        voice
    }

    /// Whether the voice goes, or is going to go, past the driver's effects.
    pub(in crate::deck) fn raw(&self) -> bool { self.raw.load(Ordering::Relaxed) }

    pub(in crate::deck) fn spawn(work: impl FnOnce(&Gate) -> Fallible<()> + Send + 'static) -> Option<Self> {
        let gate = Arc::new(Gate::default());
        let own = gate.clone();
        let worker = thread::Builder::new().name("WASAPI voice".into()).spawn(move || { let _ = work(&own); }).ok()?;
        Some(Voice { gate, raw: Default::default(), worker: Some(worker) })
    }

    #[cfg(test)]
    pub(super) fn ended(&self) -> bool { self.worker.as_ref().is_none_or(|w| w.is_finished()) }
}
impl Drop for Voice {
    fn drop(&mut self) {
        let speaking = self.gate.close();
        let Some(worker) = self.worker.take() else { return };
        // The loop looks at the gate at every pass. While the stream is only
        // being opened the voice is not there and never will be.
        if speaking || worker.is_finished() { let _ = worker.join(); }
        else { LEAVING.lock().unwrap_or_else(|e| e.into_inner()).push(worker); }
    }
}

#[test]
fn a_refused_unprocessed_stream_becomes_an_ordinary_one_and_stays_it() {
    let (raw, gate) = (AtomicBool::new(true), Gate::default());
    let mut asked = Vec::new();
    for _ in 0..2 {
        let end = first_raw(&raw, &gate, |r| { asked.push(r); if r { Err("no".into()) } else { Ok(()) } });
        assert!(end.is_ok());
    }
    assert_eq!(asked, [true, false, false]);
    // Closed while it was being tried: that is no refusal.
    let raw = AtomicBool::new(true);
    gate.close();
    assert!(first_raw(&raw, &gate, |_| Err("closed".into())).is_err() && raw.load(Ordering::Relaxed));
}
