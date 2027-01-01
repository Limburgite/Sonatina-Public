//! Going through the ways, on the real devices, or on whatever a test puts
//! in their place, and what the deck does before and afterwards.
use super::judge::{judge, Kept};
use super::*;
use crate::deck::wasapi::{self, effects::Found, voice};
use crate::deck::{chosen_input, is_playback_input, native_capture, AudioConfig, Deck, Microphone, Output, Seat, Shared, Wake, SILENT_ONLY};
use ams_core::{Error, Result as CoreResult};
use rtrb::RingBuffer;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::{Duration, Instant};

/// Why a way has no result at all.
pub(super) enum Fail { Refused(String), Loud, Stopped }
impl From<String> for Fail { fn from(why: String) -> Self { Fail::Refused(why) } }

pub(super) struct Facts { pub waiting_ms: f32, pub reported_ms: f32, pub frames: (u32, u32), pub own_stream: bool, pub mic_effects: Vec<Effect>, pub out_effects: Vec<Effect> }

/// The computer: opens a way, plays the test on it and closes everything.
pub(super) trait Rig {
    fn run(&mut self, config: &AudioConfig, quit: &AtomicBool) -> Result<(Kept, Facts), Fail>;
}

/// A deck of its own for one way, with nothing to play and the monitoring on.
pub(super) struct Stage { pub shared: Arc<Shared>, pub microphone: Microphone }
impl Stage {
    pub(super) fn new(out_rate: u32, in_rate: u32, tested: bool) -> Self {
        let shared = Arc::new(Shared::new(Vec::new(), out_rate));
        if tested { let _ = shared.tester.set(Tester::new(out_rate, in_rate)); }
        // As with "dry", no reverb and no tuning, which is the fastest.
        shared.monitor_preset.store(0, Relaxed);
        shared.monitor_reverb.store(0, Relaxed);
        shared.monitor_tune.store(0, Relaxed);
        shared.monitor_gain.store(1.0f32.to_bits(), Relaxed);
        shared.monitor_on.store(true, Relaxed);
        let ring = || RingBuffer::<f32>::new(in_rate as usize / 2);
        let (voice, heard) = ring();
        shared.offer_ring(Some((heard, in_rate)));
        let microphone = Microphone::new(shared.clone(), ring().0, voice, ring().0, Wake::default(), in_rate);
        Stage { shared, microphone }
    }
}

/// After the streams are closed.
pub(super) fn collect(shared: &Shared, rates: (u32, u32)) -> Result<Kept, Fail> {
    let tester = shared.tester.get().ok_or_else(|| Fail::Refused("nothing was measured".into()))?;
    match tester.state() {
        DONE => {}
        LOUD => return Err(Fail::Loud),
        STOPPED => return Err(Fail::Stopped),
        _ => return Err(Fail::Refused("the streams did not run".into())),
    }
    let mut sound = tester.sound.lock().unwrap_or_else(|e| e.into_inner());
    let mut raw = tester.mic.lock().unwrap_or_else(|e| e.into_inner());
    let used = raw.at * raw.channels;
    raw.data.truncate(used);
    Ok(Kept { heard: std::mem::take(&mut sound.heard), out_rate: rates.0, mic: std::mem::take(&mut raw.data), mic_channels: raw.channels, in_rate: rates.1 })
}

/// Every way in turn. What fails is noted and passed over; a loud microphone
/// or the wish to stop ends it all.
pub(super) fn examine(rig: &mut dyn Rig, ways: &[AudioConfig], rate: u32, quit: &AtomicBool, at: &AtomicU32) -> Result<Check, Fail> {
    let mut check = Check { ways: Vec::new(), sample_rate: rate };
    for (n, config) in ways.iter().enumerate() {
        at.store(n as u32 + 1, Relaxed);
        if quit.load(Acquire) { return Err(Fail::Stopped); }
        let result = match rig.run(config, quit) {
            Ok((kept, facts)) => judge(&kept).map(|r| Route {
                waiting_ms: facts.waiting_ms, reported_ms: facts.reported_ms, frames: facts.frames, own_stream: facts.own_stream,
                mic_effects: facts.mic_effects, out_effects: facts.out_effects, ..r
            }),
            Err(Fail::Refused(why)) => Err(Skip::Refused(why)),
            Err(end) => return Err(end),
        };
        check.ways.push(Way { config: config.clone(), result });
    }
    Ok(check)
}

/// Today's way first, then the others.
pub(super) fn ways(today: &AudioConfig) -> Vec<AudioConfig> {
    // The compatibility mode is not one of them: it is the usual way, slower.
    let today = if today.driver == 4 { AudioConfig::default() } else { today.clone() };
    let shared = |way| AudioConfig { driver: if today.driver < 2 { today.driver } else { 0 }, frames: if today.driver < 2 { today.frames } else { 0 }, way, ..today.clone() };
    let alone = AudioConfig { driver: 2, frames: if today.driver == 2 { today.frames } else { 0 }, way: 0, ..today.clone() };
    let mut all = vec![today.clone()];
    for config in (0..=4).map(shared).chain([alone]) { if config != today { all.push(config); } }
    all
}

/// The devices themselves, by name.
struct Devices { output: String, input: String, rate: u32 }

impl Rig for Devices {
    fn run(&mut self, config: &AudioConfig, quit: &AtomicBool) -> Result<(Kept, Facts), Fail> {
        // Some drivers need a moment after an exclusive stream.
        std::thread::sleep(Duration::from_millis(150));
        let (output_mode, input_mode, raw_voice) = config.modes();
        let in_rate = wasapi::limits(&self.input, true)?.0;
        let Stage { shared, microphone, .. } = Stage::new(self.rate, in_rate, true);
        let tester = shared.tester.get().ok_or_else(|| Fail::Refused(String::new()))?;
        let (mic_effects, out_effects) = (Found::default(), Found::default());
        let (mut seat, s) = (Seat::new(shared.clone()), shared.clone());
        let output = wasapi::open(&self.output, false, self.rate, config.frames, output_mode, Some(out_effects.clone()), move |out, channels, delay| {
            s.out_latency_us.store(delay, Relaxed);
            seat.render(out, channels);
        })?;
        let mic = wasapi::open(&self.input, true, in_rate, config.frames, input_mode, Some(mic_effects.clone()), native_capture(microphone))?;
        let own = (config.driver < 2).then(|| voice::Voice::start(shared.clone(), self.output.clone(), output.frames, raw_voice, Some(out_effects.clone()), output.behind.clone())).flatten();
        let wait = |most: f64, enough: &dyn Fn() -> bool| -> Result<bool, Fail> {
            let begun = Instant::now();
            while begun.elapsed().as_secs_f64() < most {
                if quit.load(Acquire) { tester.stop(); return Err(Fail::Stopped); }
                if output.failed() || mic.failed() { return Err(Fail::Refused("the stream stopped".into())); }
                if enough() { return Ok(true); }
                std::thread::sleep(Duration::from_millis(5));
            }
            Ok(false)
        };
        let own_stream = own.is_some() && wait(2.5, &|| shared.voice_apart.load(Acquire))?;
        if raw_voice && !(own_stream && own.as_ref().is_some_and(|v| v.raw())) {
            return Err(Fail::Refused("the headphones offer no unprocessed stream".into()));
        }
        // The delay settles, and the noise reduction gets used to the room.
        wait(0.8, &|| false)?;
        tester.go();
        wait(ALL + 1.5, &|| tester.state() >= DONE)?;
        let waiting_ms = shared.queue_us.load(Relaxed) as f32 / 1000.0;
        let behind = if own_stream { 0 } else { output.behind.load(Relaxed) };
        let reported_ms = (shared.monitor_reported_ms() + behind as f64 / 1000.0) as f32;
        let frames = (mic.frames, output.frames);
        // In this order; each waits for its thread, so nothing sounds on.
        drop(own);
        drop(mic);
        drop(output);
        let take = |f: Found| std::mem::take(&mut *f.lock().unwrap_or_else(|e| e.into_inner()));
        Ok((collect(&shared, (self.rate, in_rate))?, Facts { waiting_ms, reported_ms, frames, own_stream, mic_effects: take(mic_effects), out_effects: take(out_effects) }))
    }
}

/// A check on its way, and what to put back when it is over.
pub(in crate::deck) struct Running {
    pub(super) quit: Arc<AtomicBool>, at: Arc<AtomicU32>, of: u32,
    worker: Option<std::thread::JoinHandle<Result<Check, Fail>>>,
    report: Option<PathBuf>,
    pub(in crate::deck) before: Option<AudioConfig>, pub(in crate::deck) had_mic: bool,
}
impl Running {
    pub(super) fn start(mut rig: Box<dyn Rig + Send>, ways: Vec<AudioConfig>, rate: u32, report: Option<PathBuf>) -> CoreResult<Self> {
        let (quit, at, of) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicU32::new(1)), ways.len() as u32);
        let (stop, now) = (quit.clone(), at.clone());
        let worker = std::thread::Builder::new().name("sonatina-check".into())
            .spawn(move || examine(&mut *rig, &ways, rate, &stop, &now)).map_err(|e| Error::Device(e.to_string()))?;
        Ok(Running { quit, at, of, worker: Some(worker), report, before: None, had_mic: false })
    }
    fn state(&self) -> CheckState { CheckState::Running { way: self.at.load(Relaxed), of: self.of } }
    fn finished(&self) -> bool { self.worker.as_ref().is_none_or(|w| w.is_finished()) }
    /// Waits for the thread, has the devices opened as they were before,
    /// whatever became of the check, and says how it ended.
    pub(super) fn end(&mut self, put_back: impl FnOnce(AudioConfig, bool) -> CoreResult<()>) -> CheckState {
        let state = self.outcome();
        match self.before.take().map(|before| put_back(before, self.had_mic)) {
            Some(Err(e)) => CheckState::Failed(e.to_string()),
            _ => state,
        }
    }
    fn outcome(&mut self) -> CheckState {
        match self.worker.take().map(|w| w.join()) {
            Some(Ok(Ok(check))) => {
                let report = self.report.take().filter(|path| std::fs::write(path, check.report().replace('\n', "\r\n")).is_ok());
                CheckState::Done { check: Arc::new(check), report }
            }
            Some(Ok(Err(Fail::Loud))) => CheckState::Loud,
            Some(Err(_)) => CheckState::Failed("the check broke off".into()),
            _ => CheckState::Idle,
        }
    }
}
impl Drop for Running {
    fn drop(&mut self) {
        self.quit.store(true, std::sync::atomic::Ordering::Release);
        if let Some(worker) = self.worker.take() { let _ = worker.join(); }
    }
}

impl Deck {
    /// Go through every way the voice can take on this computer, with an ear
    /// cup held against the microphone. Playback stops, microphone and output
    /// are closed for about half a minute, and [`Deck::poll_check`] opens
    /// them again. Only for a user who asked for it: it plays two short quiet
    /// sounds on each way. `report`: a text file to leave the result in.
    /// Drop other decks before, or the exclusive ways are refused. The
    /// monitoring is off from here on, also afterwards: see `leave_devices`.
    pub fn start_check(&mut self, report: Option<PathBuf>) -> CoreResult<()> {
        let (before, input) = self.check_ready()?;
        let devices = Devices { output: self.output_device.clone(), input, rate: self.shared.rate };
        let had_mic = self.leave_devices();
        voice::wait_for_the_last();
        let started = Running::start(Box::new(devices), ways(&before), self.shared.rate, report);
        self.checked = CheckState::Idle;
        match started {
            Ok(mut running) => { (running.before, running.had_mic) = (Some(before), had_mic); self.check = Some(running); Ok(()) }
            Err(e) => { self.put_back(before, had_mic)?; Err(e) }
        }
    }

    /// Whether a check could start now, and why not: asked before the user is
    /// told to get ready. The way in use and the microphone's name.
    pub fn check_ready(&self) -> CoreResult<(AudioConfig, String)> {
        if self.is_recording() || self.check.is_some() { return Err(Error::Device("recording or measuring in progress".into())); }
        if SILENT_ONLY.load(Relaxed) { return Err(Error::Device("decks play into nothing and listen to nothing".into())); }
        let before = match &self._output {
            Output::Native(port) if port.config().driver != 3 => port.config().clone(),
            Output::Device(_) => AudioConfig { driver: 4, ..Default::default() },
            _ => return Err(Error::Device("only for Windows audio".into())),
        };
        use crate::host::traits::DeviceTrait;
        let input = chosen_input()?.name().unwrap_or_default();
        if is_playback_input(&input) { return Err(Error::Device("Stereo Mix / Loopback → Microphone".into())); }
        Ok((before, input))
    }

    /// Nothing sounds and nothing is heard any more; says whether the
    /// microphone was open. The monitoring does not come back with the
    /// devices: an ear cup still lies beside the microphone then, and at
    /// four times the level that howls. `set_monitor` turns it on again.
    pub(super) fn leave_devices(&mut self) -> bool {
        self.pause();
        self.shared.monitor_on.store(false, Relaxed);
        let had_mic = self.input.is_some();
        self.close_input();
        self._output = Output::Detached;
        had_mic
    }

    /// To be called with every frame while a check runs, and once after it:
    /// when it is over this opens the output and the microphone as before.
    pub fn poll_check(&mut self) -> CheckState {
        if let Some(mut running) = self.check.take_if(|c| c.finished()) {
            self.checked = running.end(|before, had_mic| self.put_back(before, had_mic));
        }
        self.check.as_ref().map_or_else(|| self.checked.clone(), |c| c.state())
    }

    /// The sound stops within a few hundredths of a second; keep polling.
    pub fn cancel_check(&self) {
        if let Some(c) = &self.check { c.quit.store(true, std::sync::atomic::Ordering::Release); }
    }

    /// Forget the last result.
    pub fn close_check(&mut self) { self.checked = CheckState::Idle; }

    /// The same output again; if the device refuses, the same one through the
    /// compatibility mode, which it hardly ever refuses.
    fn put_back(&mut self, before: AudioConfig, had_mic: bool) -> CoreResult<()> {
        let name = self.output_device.clone();
        self._output = once_more(&[&before, &before, &before, &AudioConfig { driver: 4, ..Default::default() }], |config| Self::reattach(&self.shared, &name, config))?;
        self.notified.store(false, Relaxed);
        if had_mic { self.open_input()?; }
        Ok(())
    }
}

/// The first of these that opens, with a pause before each further attempt.
pub(super) fn once_more<T>(configs: &[&AudioConfig], mut open: impl FnMut(&AudioConfig) -> CoreResult<T>) -> CoreResult<T> {
    let mut last = Err(Error::Device("no output".into()));
    for (n, config) in configs.iter().enumerate() {
        std::thread::sleep(Duration::from_millis(200 * n as u64));
        last = open(config);
        if last.is_ok() { break; }
    }
    last
}
