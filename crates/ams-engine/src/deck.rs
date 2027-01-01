//! The karaoke deck: plays several pre-decoded tracks in sync with
//! individual gains, records the microphone against the same clock, and
//! tracks the pitch of what is being sung as it comes in.
//!
//! Real-time rules: the two device callbacks only read immutable sample
//! buffers, exchange atomics and push to a lock-free ring. Recording to
//! memory and pitch analysis run on an ordinary worker thread.
//!
//! The logic the callbacks run lives in [`Shared`] and [`Capture`], which
//! have no device dependency and are what the tests drive.
//!
//! Ear monitoring: with the microphone open, the singer's own voice can be
//! mixed into the output (for headphones). The input callback pushes it to
//! a second lock-free ring that the output callback reads, resampling
//! between the two devices' rates and steering the read speed by a fraction
//! of a percent so that the two clocks cannot drift apart. The delay is
//! what the two devices buffer plus about one input block; it is measured
//! and reported, not assumed. On a shared Windows device the voice has an
//! output stream of its own, which waits for the microphone's packet and so
//! is heard most of a period sooner (see [`voice`] and `wasapi::voice`).

use crate::dev_err;
pub use live_tune::{MonitorStyle,MonitorOptions,MonitorKey,MonitorKeys};
use live_tune::Aim;
use crate::monitor_fx::{self, MonitorFx};
use ams_core::{AudioBuffer, Error, Result};
use ams_dsp::pitch::{PitchFrame, PitchStream, HOP_SECS};
use crate::host::{self as cpal, traits::{DeviceTrait, HostTrait, StreamTrait}};
use crate::host::{FromSample, Sample, SizedSample};
use rtrb::{Consumer, Producer, RingBuffer};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::{Relaxed, SeqCst}};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

#[cfg(windows)]
mod wasapi;
mod practice;
mod echo;
mod in_time;
mod live_tune;
mod mono;
// Its second half is for the voice's own stream, which only Windows has.
#[cfg_attr(not(windows), allow(dead_code))]
mod voice;
#[cfg(test)]
mod monitor_bench;
#[cfg(test)]
mod live_bench;
#[cfg(test)]
mod phone_bench;
#[cfg(all(test, windows))]
mod phone_take_bench;
#[cfg(all(test, windows))]
mod phone_switch_bench;
#[cfg(windows)]
mod native;
#[cfg(all(windows,target_arch="x86_64",feature="native-asio"))]
mod asio;
pub mod check;
mod probe;
mod preview;
mod signal;
pub use probe::ProbeState;
#[cfg(windows)] use check::CheckState;
pub use signal::MicSignal;

/// Driver ids: 0 automatic, 1 shared low period, 2 exclusive,
/// 3 ASIO (internal build only), 4 system compatibility mode.
#[derive(Clone,Debug,Default,PartialEq,Eq)]
pub struct AudioConfig {
    pub driver:u8, pub frames:u32, pub asio:String,
    /// With the drivers 0 and 1, how the voice avoids what the drivers do to
    /// it: 0 not at all, 1 microphone unprocessed, 2 microphone and voice in
    /// the headphones unprocessed, 3 microphone exclusive, 4 microphone
    /// exclusive and voice unprocessed. What is refused falls back to 0.
    pub way:u8,
}
#[cfg(windows)]
impl AudioConfig {
    /// For the output, the microphone, and whether the voice's own stream
    /// is to be unprocessed.
    fn modes(&self)->(wasapi::Mode,wasapi::Mode,bool) {
        use wasapi::Mode::*;
        if self.driver==2 {return (Exclusive,Exclusive,false);}
        if self.driver>2 {return (Shared,Shared,false);}
        (Shared,match self.way {1|2=>Raw,3|4=>Exclusive,_=>Shared},matches!(self.way,2|4))
    }
}
static ROUTE:Mutex<Option<AudioConfig>>=Mutex::new(None);
pub fn choose_audio(mut c:AudioConfig) {
    if c.frames!=0 && !(8..=8192).contains(&c.frames) {c.frames=0;}
    if c.driver>1 || c.way>4 {c.way=0;}
    if c.driver>4 || (c.driver==3 && (!asio_supported() || c.asio.is_empty())) {c.driver=0;}
    *ROUTE.lock().unwrap()=Some(c);
}
fn route()->AudioConfig { ROUTE.lock().unwrap().clone().unwrap_or_default() }
pub const fn asio_supported()->bool {cfg!(all(windows,target_arch="x86_64",feature="native-asio"))}
pub fn asio_drivers()->Vec<String>{
    #[cfg(all(windows,target_arch="x86_64",feature="native-asio"))]
    return asio::drivers();
    #[cfg(not(all(windows,target_arch="x86_64",feature="native-asio")))]
    Vec::new()
}
/// Mix rate, default, step, minimum and maximum shared periods in frames.
pub fn shared_periods(name:&str,input:bool)->Option<(u32,u32,u32,u32,u32)>{
    #[cfg(windows)]
    return wasapi::limits(name,input).ok();
    #[cfg(not(windows))]
    {let _=(name,input);None}
}

enum InputStream {
    Default(#[allow(dead_code)] cpal::Stream),
    /// Read by the output's callback (see [`Tapped`]).
    #[cfg(target_os = "android")] InStep(InStep),
    #[cfg(windows)] Windows(wasapi::Stream),
    #[cfg(all(windows,target_arch="x86_64",feature="native-asio"))]
    Asio(#[allow(dead_code)] asio::Input),
}

/// The microphone's callback, whatever driver calls it: one voice is made of
/// its channels once, and take, headphones and pitch all get that same one.
struct Microphone {
    shared:Arc<Shared>, mono:mono::Mono, in_time:in_time::InTime,
    ring:Producer<f32>, voice:Producer<f32>, preview:Producer<f32>, wake:Wake,
}
impl Microphone {
    /// Everything is allocated here.
    fn new(shared:Arc<Shared>,ring:Producer<f32>,voice:Producer<f32>,preview:Producer<f32>,wake:Wake,rate:u32)->Self {
        Microphone{shared,mono:mono::Mono::new(rate),in_time:in_time::InTime::new(rate),ring,voice,preview,wake}
    }
    fn hear(&mut self,data:&mut [f32],channels:usize) {
        if channels==0{return}
        if let Some(p)=self.shared.probe.get(){p.read(data,channels);}
        if let Some(t)=self.shared.tester.get(){t.hear(data,channels);}
        let taking=self.shared.recording.load(Relaxed);
        let frames=self.mono.fold(data,channels,taking);
        let sung=&data[..frames];
        if !taking {for &x in sung {let _=self.preview.push(x);}}
        let in_time=self.shared.hand_held.load(Relaxed).then_some(&mut self.in_time);
        self.shared.capture_in_time(sung,1,&mut self.ring,&mut self.voice,in_time);
        self.wake.notify();
    }
}

/// A microphone without a callback of its own, and who hears it.
#[cfg(target_os = "android")]
struct Tapped { tap: cpal::Tap, microphone: Microphone }

/// Keeps a [`Tapped`] at its deck; the stream closes with this.
#[cfg(target_os = "android")]
struct InStep { shared: Arc<Shared>, failed: Arc<AtomicBool> }
#[cfg(target_os = "android")]
impl InStep {
    fn begin(shared: Arc<Shared>, tap: cpal::Tap, microphone: Microphone) -> Self {
        let failed = tap.failed();
        shared.in_step.store(true, Relaxed);
        *shared.tapped.lock().unwrap_or_else(|p| p.into_inner()) = Some(Tapped { tap, microphone });
        InStep { shared, failed }
    }
}
#[cfg(target_os = "android")]
impl Drop for InStep {
    fn drop(&mut self) {
        // Closed after the lock is free again: closing takes its time.
        let gone = self.shared.tapped.lock().unwrap_or_else(|p| p.into_inner()).take();
        self.shared.in_step.store(false, Relaxed);
        drop(gone);
    }
}

#[cfg(windows)]
fn native_capture(mut microphone:Microphone) -> impl FnMut(&mut [f32],usize,u64)+Send {
    move |data,channels,delay| {
        microphone.shared.in_latency_us.store(delay,Relaxed);
        microphone.hear(data,channels);
    }
}

pub use practice::{DeckClip, MAX_CLIPS};

pub struct DeckTrack {
    pub name: String,
    /// Interleaved stereo at the deck's sample rate.
    pub samples: Arc<Vec<f32>>,
    pub gain: f32,
}

const NONE: u64 = u64::MAX;
/// Most tracks a deck mixes (stems of one song plus guides).
pub const MAX_TRACKS: usize = 8;

/// A track in half the memory (see [`Deck::open_small`]).
#[derive(Clone)]
pub struct SmallTrack {
    /// Interleaved stereo at the deck's sample rate; full scale is `scale`.
    pub samples: Arc<Vec<i16>>,
    pub scale: f32,
    pub gain: f32,
}

/// Imported stems are shared; a replaceable stereo render uses preview::Queue.
enum Samples {
    Stem(Arc<Vec<f32>>),
    /// And what one step is worth.
    Small(Arc<Vec<i16>>, f32),
}
impl Samples {
    fn len(&self) -> usize {
        match self {
            Self::Stem(v) => v.len(),
            Self::Small(v, _) => v.len(),
        }
    }
    /// Left and right at `i` and `i + 1`, both below `len`.
    #[inline(always)]
    fn pair(&self, i: usize) -> (f32, f32) {
        match self {
            Self::Stem(v) => (v[i], v[i + 1]),
            Self::Small(v, step) => (v[i] as f32 * step, v[i + 1] as f32 * step),
        }
    }
}

/// State shared between the callbacks and the controlling thread.
pub(crate) struct Shared {
    rate: u32,
    tracks: Vec<(Samples, AtomicU32)>,
    preview: Option<preview::Queue>,
    preview_muted: AtomicBool,
    frames: u64,
    position: AtomicU64,
    seek_to: AtomicU64,
    playing: AtomicBool,
    ended: AtomicBool,
    out_latency_us: AtomicU64,
    in_latency_us: AtomicU64,
    history: echo::History,
    input_peak: AtomicU32,
    /// Takes the place of the voice while a way is being checked.
    tester: std::sync::OnceLock<check::Tester>,
    /// A [`MicSignal`], and when the worker last had something to judge.
    signal: AtomicU32,
    signal_us: AtomicU64,
    recording: AtomicBool,
    capture_busy: AtomicBool,
    capture_until_us: AtomicU64,
    last_render_us: AtomicU64,
    take_start_frame: AtomicU64,
    take_generation: AtomicU64,
    /// See [`Deck::hand_held`].
    hand_held: AtomicBool,
    /// The microphone has no callback of its own: the output's reads it right
    /// before it mixes, so nothing has to wait between the two.
    in_step: AtomicBool,
    #[cfg(target_os = "android")] tapped: Mutex<Option<Tapped>>,
    /// Hand-held: frames given to the output, and those of them in which the
    /// song stood still; the delay the take in progress is laid by (0: not
    /// known yet). See [`in_time`].
    written: AtomicU64,
    idle: AtomicU64,
    take_delay_us: AtomicU64,
    /// Hand-held: the voice is being heard, be it only to fade out.
    voice_sounds: AtomicBool,
    /// How late live tuning reads the voice when hand-held, on average.
    tune_us: AtomicU32,
    dropped: AtomicU64,
    error: Mutex<Option<String>>,
    /// Ear monitoring: on, its level, how much reverb (ambience).
    monitor_on: AtomicBool,
    monitor_tune: AtomicU32,
    options: AtomicU64,
    monitor_style: AtomicU32,
    monitor_trim_ms: AtomicU32,
    monitor_guide: std::sync::OnceLock<live_tune::Guide>,
    monitor_key: std::sync::OnceLock<MonitorKeys>,
    // Frame number (high bits) and fundamental, so stalled detectors expire.
    monitor_pitch: AtomicU64,
    /// Where that voice is to go (an [`Aim`], packed).
    monitor_aim: AtomicU64,
    monitor_gain: AtomicU32,
    monitor_reverb: AtomicU32,
    /// Index of the monitor preset this deck uses instead of the one
    /// chosen for the program, or [`FOLLOW`].
    monitor_preset: AtomicU32,
    /// The microphone's side of the monitoring ring, handed to the output
    /// callback when the microphone opens: (reader, input rate).
    monitor_feed: Mutex<Option<(Consumer<f32>, u32)>>,
    /// Changes whenever `monitor_feed` does.
    monitor_generation: AtomicU64,
    /// Recent peak microphone callback size, in input frames.
    monitor_block: AtomicU32,
    guard_frames: AtomicU32,
    clock_start: std::time::Instant,
    #[cfg(test)]
    test_clock: AtomicU64,
    packet_stamp: AtomicU64,
    arrivals: voice::Arrivals,
    /// The voice has an output stream of its own (see [`voice`]); the music's leaves it alone.
    voice_apart: AtomicBool,
    /// That stream is about to open: until this moment, in microseconds, the
    /// voice is not started in the music's, only to be cut off again.
    voice_due_us: AtomicU64,
    /// From handing the voice over to hearing it, in that stream.
    voice_out_us: AtomicU64,
    /// How much of [`voice::Arrivals`] the pitch being followed includes.
    analysed: AtomicU64,
    /// Tells that stream's thread that a microphone packet can be read, or
    /// that its pitch is known.
    #[cfg(windows)] bell: std::sync::OnceLock<wasapi::voice::Bell>,
    queue_us: AtomicU32,
    synchronous: AtomicBool,
    probe: std::sync::OnceLock<probe::Probe>,
    probe_id: AtomicU64,
    /// Microphone samples waiting to be heard (smoothed), times 16.
    monitor_fill: AtomicU32,
    /// Times the output ran out of microphone audio.
    monitor_gaps: AtomicU64,
    /// Times feedback was stopped (see [`crate::ceiling`]).
    monitor_howls: AtomicU64,
    /// Loudest sample each track sent to the output since it was last read
    /// (after its gain), and the same for the monitored voice.
    track_peaks: [AtomicU32; MAX_TRACKS],
    monitor_peak: AtomicU32,
    /// The loop, the practice tempo, takes laid over the tracks and the
    /// log of jumps (see the `practice` module).
    practice: practice::Practice,
}

/// The output callback's half of ear monitoring. Everything is allocated
/// when the deck opens; the callback only reads and writes.
pub(crate) struct MonitorOut {
    feed: Option<Consumer<f32>>,
    preview: preview::Player,
    generation: u64,
    in_rate: u32,
    reader: voice::Reader,
    backlog: voice::Backlog,
    /// `backlog` counts from the same sample as the ring.
    counted: bool,
    /// Microphone samples per output sample in this block.
    step: f64,
    /// Output samples the ring can still serve in this block.
    left: usize,
    /// Samples still to be skipped: they had not arrived yet.
    owed: usize,
    /// Microphone and headphones are served in one callback (ASIO).
    direct: bool,
    /// Until when the voice's own stream waited for its last block.
    waited_us: Option<u64>,
    /// Waiting for enough audio before starting (again).
    filling: bool,
    was_on: bool,
    /// The voice moves to a stream of its own: this block fades it out.
    leaving: bool,
    fill: f32,
    tuner: live_tune::Tuner,
    fx: MonitorFx,
}

impl MonitorOut {
    pub(crate) fn new(out_rate: u32) -> Self {
        MonitorOut { preview: preview::Player::default(), feed: None, generation: 0, in_rate: out_rate, reader: voice::Reader::new(), backlog: voice::Backlog::new(), counted: false, step: 1.0, left: 0, owed: 0, direct: false, waited_us: None, filling: true, was_on: false, leaving: false, fill: 0.0, tuner: live_tune::Tuner::new(out_rate), fx: MonitorFx::new(out_rate) }
    }
}

/// An output stream's place at the deck. However the stream ends, the
/// microphone's ring stays with the deck, for the stream that comes next.
pub(crate) struct Seat {
    pub(crate) shared: Arc<Shared>,
    monitor: MonitorOut,
}

impl Seat {
    pub(crate) fn new(shared: Arc<Shared>) -> Self {
        Seat { monitor: MonitorOut::new(shared.rate), shared }
    }

    pub(crate) fn render<T: SizedSample + FromSample<f32>>(&mut self, out: &mut [T], channels: usize) {
        self.shared.render(out, channels, &mut self.monitor);
    }
}

impl Drop for Seat {
    fn drop(&mut self) {
        self.shared.return_ring(&mut self.monitor);
    }
}

/// `Shared::monitor_preset`: use the preset chosen for the program.
const FOLLOW: u32 = u32::MAX;

/// Kept back where the output's callback reads the microphone itself: the
/// reading speed moves around the right place by less than this.
const IN_STEP_MS: f64 = 0.25;

impl Shared {
    fn new(tracks: Vec<DeckTrack>, rate: u32) -> Self {
        Self::from_tracks(tracks.into_iter().map(|t| (Samples::Stem(t.samples),t.gain)).collect(),rate)
    }

    fn from_tracks(tracks: Vec<(Samples, f32)>, rate: u32) -> Self {
        let frames = tracks.iter().map(|(samples,_)| samples.len() as u64 / 2).max().unwrap_or(0);
        Shared {
            rate,
            preview: None,
            preview_muted: AtomicBool::new(false),
            tracks: tracks.into_iter().map(|(samples,gain)| (samples, AtomicU32::new(gain.to_bits()))).collect(),
            frames,
            position: AtomicU64::new(0),
            seek_to: AtomicU64::new(NONE),
            playing: AtomicBool::new(false),
            ended: AtomicBool::new(false),
            out_latency_us: AtomicU64::new(0),
            in_latency_us: AtomicU64::new(0),
            history: echo::History::new(rate),
            input_peak: AtomicU32::new(0),
            tester: std::sync::OnceLock::new(),
            signal: AtomicU32::new(0),
            signal_us: AtomicU64::new(0),
            recording: AtomicBool::new(false),
            capture_busy: AtomicBool::new(false),
            capture_until_us: AtomicU64::new(NONE),
            last_render_us: AtomicU64::new(0),
            take_start_frame: AtomicU64::new(NONE),
            take_generation: AtomicU64::new(0),
            hand_held: AtomicBool::new(false),
            in_step: AtomicBool::new(false),
            #[cfg(target_os = "android")] tapped: Mutex::new(None),
            written: AtomicU64::new(0),
            idle: AtomicU64::new(0),
            take_delay_us: AtomicU64::new(0),
            voice_sounds: AtomicBool::new(false),
            tune_us: AtomicU32::new(0),
            dropped: AtomicU64::new(0),
            error: Mutex::new(None),
            monitor_on: AtomicBool::new(false),
            monitor_tune: AtomicU32::new(0),
            options: AtomicU64::new(MonitorOptions::default().pack()),
            monitor_style: AtomicU32::new(0),
            monitor_trim_ms: AtomicU32::new(0),
            monitor_guide: std::sync::OnceLock::new(),
            monitor_key: std::sync::OnceLock::new(),
            monitor_pitch: AtomicU64::new(0),
            monitor_aim: AtomicU64::new(0),
            monitor_gain: AtomicU32::new(1.0f32.to_bits()),
            monitor_reverb: AtomicU32::new(0.0f32.to_bits()),
            monitor_preset: AtomicU32::new(FOLLOW),
            monitor_feed: Mutex::new(None),
            monitor_generation: AtomicU64::new(0),
            monitor_block: AtomicU32::new(0),
            guard_frames: AtomicU32::new(0),
            clock_start: std::time::Instant::now(),
            #[cfg(test)]
            test_clock: AtomicU64::new(NONE),
            packet_stamp: AtomicU64::new(0),
            arrivals: voice::Arrivals::default(),
            voice_apart: AtomicBool::new(false),
            voice_due_us: AtomicU64::new(0),
            voice_out_us: AtomicU64::new(0),
            analysed: AtomicU64::new(0),
            #[cfg(windows)] bell: std::sync::OnceLock::new(),
            queue_us: AtomicU32::new(0),
            synchronous: AtomicBool::new(false),
            probe: std::sync::OnceLock::new(),
            probe_id: AtomicU64::new(0),
            monitor_fill: AtomicU32::new(0),
            track_peaks: Default::default(),
            monitor_peak: AtomicU32::new(0),
            monitor_gaps: AtomicU64::new(0),
            monitor_howls: AtomicU64::new(0),
            practice: practice::Practice::new(rate),
        }
    }

    /// Microseconds since the deck opened, on the callbacks' common clock.
    fn now_us(&self) -> u64 {
        #[cfg(test)]
        {
            let set = self.test_clock.load(Relaxed);
            if set != NONE { return set; }
        }
        self.clock_start.elapsed().as_micros() as u64
    }

    /// Simulations put the clock where their virtual time is.
    #[cfg(test)]
    fn set_test_clock(&self, secs: f64) {
        self.test_clock.store((secs * 1e6).round().max(0.0) as u64 + 1_000_000, Relaxed);
    }

    /// What the deck would report for microphone, waiting and output, in ms.
    #[cfg(any(windows, test))]
    fn monitor_reported_ms(&self) -> f64 {
        let out = if self.voice_apart.load(Relaxed) { &self.voice_out_us } else { &self.out_latency_us };
        (self.in_latency_us.load(Relaxed) + self.queue_us.load(Relaxed) as u64 + out.load(Relaxed)) as f64 / 1e3
    }

    fn len_frames(&self)->u64 {
        self.preview.as_ref().map_or(self.frames,|q|q.frames.load(Relaxed))
    }

    /// The song second the newest microphone sound was sung at. A paused or
    /// seeking transport has none.
    fn sung_secs(&self) -> Option<f64> {
        if self.seek_to.load(Relaxed)!=NONE {return None;}
        let seconds=self.position.load(Relaxed) as f64/self.rate as f64;
        let io=(self.out_latency_us.load(Relaxed)+self.in_latency_us.load(Relaxed)) as f64/1e6;
        let trim=f32::from_bits(self.monitor_trim_ms.load(Relaxed)) as f64/1000.;
        Some((seconds-io-trim)*self.practice.tempo())
    }

    fn tell(&self, signal: MicSignal) {
        self.signal.store(signal as u32, Relaxed);
        self.signal_us.store(self.now_us(), Relaxed);
    }

    /// Every microphone packet so far has been through the pitch analysis.
    fn pitch_is_current(&self) -> bool {
        self.arrivals.total().is_some_and(|total| self.analysed.load(std::sync::atomic::Ordering::Acquire) >= total)
    }

    #[cfg(test)]
    fn guide_pitch(&self) -> Option<f32> {
        self.monitor_guide.get()?.at(self.sung_secs()?-0.025*self.practice.tempo())
    }

    /// The worker's half of live tuning. The monitor and the printed take
    /// both go by what is stored here.
    fn listen(&self, listener:&mut live_tune::Listener, block:&[f32]) {
        let song=self.playing.load(Relaxed).then(||self.sung_secs()).flatten().map(|s|(s,self.practice.tempo()));
        let style=MonitorStyle::from_id(self.monitor_style.load(Relaxed));
        let options=MonitorOptions::unpack(self.options.load(Relaxed));
        let Some((hz,aim))=listener.hear(block,song,self.monitor_guide.get(),self.monitor_key.get(),options,style) else {return};
        let seq=(self.monitor_pitch.load(Relaxed)>>32).wrapping_add(1);
        self.monitor_aim.store(aim.pack(),Relaxed);
        self.monitor_pitch.store((seq<<32)|u64::from(hz.to_bits()),std::sync::atomic::Ordering::Release);
    }

    // The capture callback is the sole writer while the microphone is open.
    // Follow bigger blocks immediately, but forget one-off scheduling stalls.
    fn observe_input_block(&self, frames: u32) {
        if frames == 0 { return; }
        let peak = self.monitor_block.load(Relaxed);
        let excess = peak.saturating_sub(frames);
        self.monitor_block.store(frames + (excess - excess.div_ceil(8)), Relaxed);
    }

    /// 1000 for 3 stable seconds after a gap, then easing back to 0 over 3
    /// more. The cumulative fault counter is separate.
    fn unrest(&self) -> u64 {
        let taper = self.rate.max(1) as u64 * 3;
        (self.guard_frames.load(Relaxed) as u64).min(taper) * 1000 / taper
    }

    // (mean backlog of two steady devices, safe first read). With packet
    // sizes I and O the input can fall short by I-gcd(I,O) before the next
    // delivery. Steering towards just max(I,O) starves e.g. 384 -> 480.
    fn monitor_budget(&self, in_rate: u32, output_frames: usize) -> (usize, usize) {
        let denom = self.rate.max(1) as u64;
        let scaled = output_frames as u64 * in_rate as u64;
        let output = scaled.div_ceil(denom) as usize;
        if self.synchronous.load(Relaxed) { return (output, output); }
        let input = self.monitor_block.load(Relaxed) as usize;
        let (mut a, mut b) = (input, output);
        while b != 0 { (a, b) = (b, a % b); }
        let span = input.saturating_sub(if scaled % denom == 0 { a } else { 0 });
        let block = input.max(output + span.div_ceil(2));
        let guard = (in_rate as u64 * (1500 + 2500 * self.unrest() / 1000) / 1_000_000) as usize;
        (block + guard, block.max(output + span) + guard)
    }

    #[cfg(test)]
    fn monitor_target(&self, in_rate: u32, output_frames: usize) -> usize {
        self.monitor_budget(in_rate, output_frames).0
    }

    /// The monitor preset to use now.
    fn monitor_preset(&self) -> usize {
        match self.monitor_preset.load(Relaxed) {
            FOLLOW => monitor_fx::chosen(),
            own => own as usize,
        }
    }

    /// Output callback body: fill `out` (interleaved, `channels` wide) with
    /// the mix at the current position, or silence when paused.
    pub(crate) fn render<T: SizedSample + FromSample<f32>>(&self, out: &mut [T], channels: usize, monitor: &mut MonitorOut) {
        if self.probe.get().is_some_and(|p| p.write(out,channels)){return}
        let playing = self.playing.load(Relaxed);
        if playing && self.recording.load(Relaxed) {
            self.last_render_us.store(self.now_us(), Relaxed);
        }
        if self.hand_held.load(Relaxed) {
            let frames = (out.len() / channels.max(1)) as u64;
            if !playing { self.idle.fetch_add(frames, Relaxed); }
            self.written.fetch_add(frames, Relaxed);
        }
        let end=if let Some(q)=&self.preview {
            monitor.preview.sync(q,self.rate,playing);
            if monitor.preview.frames==0 && self.len_frames()!=0 {out.fill(T::EQUILIBRIUM);return}
            monitor.preview.frames
        }else{self.frames};
        let seek = self.seek_to.swap(NONE, Relaxed);
        if seek != NONE {
            self.position.store(seek.min(end), Relaxed);
            self.ended.store(false, Relaxed);
            self.practice.jumped(seek.min(end));
        }
        let output_frames = out.len() / channels.max(1);
        let gaps_before = self.monitor_gaps.load(Relaxed);
        let monitoring = self.monitor_ready(monitor, output_frames);
        if (!playing && !monitoring) || channels == 0 {
            out.fill(T::EQUILIBRIUM);
            return;
        }
        let voice_gain = if self.voice_wanted() || !self.hand_held.load(Relaxed) { f32::from_bits(self.monitor_gain.load(Relaxed)) } else { 0.0 };
        let reverb = f32::from_bits(self.monitor_reverb.load(Relaxed));
        if monitoring {
            self.begin_voice(monitor,output_frames);
        }
        let mut pos = self.position.load(Relaxed);
        // On the stack: the audio callback must not allocate.
        let mut gains = [0.0f32; MAX_TRACKS];
        for (slot, (_, g)) in gains.iter_mut().zip(&self.tracks) {
            *slot = f32::from_bits(g.load(Relaxed));
        }
        let mut peaks = [0.0f32; MAX_TRACKS];
        let mut voice_peak = 0.0f32;
        let mut leaves = if monitor.leaving { output_frames } else { usize::MAX };
        let mut cycle = self.practice.begin();
        let mut rendered = self.history.end();
        let mut test = self.tester.get().map(|t| t.block());
        for frame in out.chunks_exact_mut(channels) {
            let (mut l, mut r) = (0.0f32, 0.0f32);
            if monitoring {
                let dry = monitor.pull(monitor.step, &self.monitor_gaps);
                let (mut a, mut b) = monitor.fx.process(monitor.tuner.process(dry), reverb, voice_gain);
                if let Some(t) = &mut test { a = t.swap(a); b = a; }
                if monitor.leaving {
                    leaves -= 1;
                    let level = leaves as f32 / output_frames as f32;
                    let level = level * level * (3.0 - 2.0 * level);
                    (a, b) = (a * level, b * level);
                }
                voice_peak = voice_peak.max(a.abs()).max(b.abs());
                l += a;
                r += b;
            }
            if playing && pos < end {
                let i = pos as usize * 2;
                let (mut music_l, mut music_r) = (0.0f32, 0.0f32);
                for (((samples, _), gain), peak) in self.tracks.iter().zip(&gains).zip(&mut peaks) {
                    if i + 1 < samples.len() {
                        let (a, b) = samples.pair(i);
                        let (a, b) = (a * gain, b * gain);
                        *peak = peak.max(a.abs()).max(b.abs());
                        music_l += a;
                        music_r += b;
                    }
                }
                let player=self.preview.as_ref().map(|_|&monitor.preview);
                if let Some(p)=player {(music_l,music_r)=p.at(pos as i64);}
                let (a, b, next) = self.practice_frame(&mut cycle, pos, &gains, music_l, music_r,player);
                if self.preview.is_some(){monitor.preview.advance();}
                l += a;
                r += b;
                if channels==1 { self.history.put_stereo(rendered, 0.5*(a+b), 0.5*(a+b)); }
                else { self.history.put_stereo(rendered, a, b); }
                rendered += 1;
                pos = next;
            }
            match channels {
                1 => frame[0] = T::from_sample(0.5 * (l + r)),
                _ => {
                    frame[0] = T::from_sample(l);
                    frame[1] = T::from_sample(r);
                    for extra in &mut frame[2..] {
                        *extra = T::EQUILIBRIUM;
                    }
                }
            }
        }
        // Positive floats order the same way as their bits.
        for (slot, peak) in self.track_peaks.iter().zip(peaks) {
            slot.fetch_max(peak.to_bits(), Relaxed);
        }
        if monitoring { self.note_gaps(monitor, gaps_before, output_frames); }
        self.monitor_peak.fetch_max(voice_peak.to_bits(), Relaxed);
        self.history.publish(rendered);
        self.practice.end(cycle);
        if playing {
            self.position.store(pos, Relaxed);
            if pos >= end {
                // The window may be hidden and receive no more UI ticks.
                // Bound microphone capture in the engine, but retain the
                // final packet still travelling through the two devices.
                if self.recording.load(SeqCst) {
                    let trim = f32::from_bits(self.monitor_trim_ms.load(Relaxed)) as f64;
                    let path = self.in_latency_us.load(Relaxed) as f64
                        + self.out_latency_us.load(Relaxed) as f64 + trim * 1000.;
                    let last = (output_frames as u64 * 1_000_000) / self.rate.max(1) as u64;
                    let grace = (path.max(0.) as u64).saturating_add(last).clamp(10_000, 750_000);
                    let until = self.now_us() + grace;
                    let _ = self.capture_until_us.compare_exchange(NONE, until, SeqCst, Relaxed);
                }
                self.playing.store(false, Relaxed);
                self.ended.store(true, std::sync::atomic::Ordering::Release);
            }
        }
    }

    /// Set up tuning and effects for the next block of the voice.
    fn begin_voice(&self, monitor: &mut MonitorOut, output_frames: usize) {
        monitor.count_left(output_frames);
        let style=MonitorStyle::from_id(self.monitor_style.load(Relaxed));
        let amount=f32::from_bits(self.monitor_tune.load(Relaxed));
        // In this order: never a new pitch with the aim of the one before.
        let pitch=self.monitor_pitch.load(std::sync::atomic::Ordering::Acquire);
        let aim=Aim::unpack(self.monitor_aim.load(Relaxed));
        let hand_held=self.hand_held.load(Relaxed);
        monitor.tuner.keep_near(if hand_held {live_tune::NEAR_DELAY} else {0.});
        monitor.tuner.configure(MonitorOptions::unpack(self.options.load(Relaxed)));
        monitor.tuner.plan(pitch,amount,output_frames,style,aim);
        if hand_held {self.tune_us.store((monitor.tuner.lag()*1e6) as u32,Relaxed);}
        monitor.fx.begin(self.monitor_preset());
    }

    /// After a block with a gap keep more in reserve for a while.
    fn note_gaps(&self, monitor: &mut MonitorOut, before: u64, output_frames: usize) {
        let howls = monitor.fx.howls();
        if howls > 0 { self.monitor_howls.fetch_add(howls as u64, Relaxed); }
        if self.monitor_gaps.load(Relaxed) != before {
            self.guard_frames.store(self.rate.saturating_mul(6),Relaxed);
        } else if !monitor.filling {
            let left = self.guard_frames.load(Relaxed);
            if left > 0 {self.guard_frames.store(left.saturating_sub(output_frames as u32),Relaxed);}
        }
    }

    /// Read the microphone that has no callback of its own, right before
    /// this callback mixes. The other side holds the lock only while the
    /// microphone opens or closes.
    #[cfg(target_os = "android")]
    fn hear_in_step(&self) {
        let Ok(mut slot) = self.tapped.try_lock() else { return };
        let Some(Tapped { tap, microphone }) = slot.as_mut() else { return };
        tap.drain(|voice, behind_us| {
            if let Ok(us) = u64::try_from(behind_us) { self.in_latency_us.store(us, Relaxed); }
            microphone.hear(voice, 1);
        });
    }

    /// Start of an output block: pick up a newly opened microphone, decide
    /// where in its ring to read, and say whether the voice is to be mixed in.
    fn monitor_ready(&self, monitor: &mut MonitorOut, output_frames: usize) -> bool {
        if self.voice_apart.load(std::sync::atomic::Ordering::Acquire) {
            // What is sounding here fades out over one more block first.
            let sounding = monitor.was_on && !monitor.filling && monitor.feed.is_some();
            if !sounding || std::mem::replace(&mut monitor.leaving, true) {
                self.hand_back(monitor);
                return false;
            }
        } else if std::mem::take(&mut monitor.leaving) {
            // It came back before the ring was gone: start from silence.
            monitor.was_on = false;
        }
        let now = self.now_us();
        if !self.monitor_open(monitor) || now < self.voice_due_us.load(Relaxed) { return false; }
        let (samples, secs) = (output_frames as f64 * monitor.ratio(self.rate), output_frames as f64 / self.rate as f64);
        monitor.backlog.pass(samples);
        // Packets that come only just in time are too late soon: where the two
        // clocks drift apart, the voice moves back before one is missed. What
        // this very callback has read (`in_step`) cannot come late.
        let (tight, loose, spare) = if self.in_step.load(Relaxed) { (0, 0, IN_STEP_MS) } else { (500, 1000, 1.0) };
        monitor.backlog.observe(&self.arrivals, now.saturating_sub(tight), now.saturating_sub(loose), secs, self.monitor_block.load(Relaxed) as usize, monitor.in_rate);
        self.place_voice(monitor, output_frames, monitor.in_rate as f64 * (spare + 2.5 * self.unrest() as f64 / 1000.) / 1000., self.hand_held.load(Relaxed));
        self.report_waiting(monitor);
        true
    }

    /// The microphone's ring (`None`: it was closed), for whichever stream
    /// plays the voice. Its number changes under the same lock: a stream may
    /// be looking for the ring at this very moment.
    fn offer_ring(&self, feed: Option<(Consumer<f32>, u32)>) {
        let mut slot = self.monitor_feed.lock().unwrap_or_else(|e| e.into_inner());
        *slot = feed;
        self.monitor_generation.fetch_add(1, Relaxed);
    }

    /// Put the ring `monitor` reads from back, unless the microphone was
    /// opened anew meanwhile. The number of a ring that stays where it is
    /// must not change: its reader would let go of it.
    fn put_back(&self, slot: &mut Option<(Consumer<f32>, u32)>, monitor: &mut MonitorOut) {
        if slot.is_some() || monitor.generation != self.monitor_generation.load(Relaxed) { return; }
        if let Some(feed) = monitor.feed.take() {
            *slot = Some((feed, monitor.in_rate));
            self.monitor_generation.fetch_add(1, Relaxed);
        }
    }

    /// Leave the microphone's ring to the voice's own stream.
    fn hand_back(&self, monitor: &mut MonitorOut) {
        if monitor.feed.is_none() { return; }
        if let Ok(mut slot) = self.monitor_feed.try_lock() { self.put_back(&mut slot, monitor); }
    }

    /// The same where the output stream ends. Not for a callback: it waits.
    fn return_ring(&self, monitor: &mut MonitorOut) {
        self.put_back(&mut self.monitor_feed.lock().unwrap_or_else(|e| e.into_inner()), monitor);
    }

    fn voice_wanted(&self) -> bool {
        self.monitor_on.load(Relaxed) && !self.preview_muted.load(Relaxed)
    }

    /// The microphone is open and wanted: take over its ring if it is new.
    fn monitor_open(&self, monitor: &mut MonitorOut) -> bool {
        if self.monitor_generation.load(Relaxed) != monitor.generation {
            // The other side holds this lock for a moment only; if it does
            // right now, try again with the next block.
            if let Ok(mut slot) = self.monitor_feed.try_lock() {
                // Read again: whoever had the lock may have changed it.
                monitor.generation = self.monitor_generation.load(Relaxed);
                let feed = slot.take();
                monitor.in_rate = feed.as_ref().map_or(self.rate, |f| f.1);
                monitor.feed = feed.map(|f| f.0);
                monitor.was_on = false;
                monitor.reader.tune(monitor.ratio(self.rate));
            }
        }
        let hand_held = self.hand_held.load(Relaxed);
        // On a phone the voice fades out before it is gone.
        let fades = hand_held && monitor.was_on && !monitor.filling && !monitor.fx.silent();
        let on = (self.voice_wanted() || fades) && monitor.feed.is_some();
        if hand_held { self.voice_sounds.store(on, Relaxed); }
        if on && !monitor.was_on {
            // Just switched on: start from silence with fresh audio.
            monitor.filling = true;
            monitor.counted = false;
            monitor.waited_us = None;
            monitor.reader.clear();
            monitor.tuner.reset();
            monitor.fx.reset(self.monitor_preset(), f32::from_bits(self.monitor_reverb.load(Relaxed)));
            monitor.fx.care(hand_held);
        }
        monitor.was_on = on;
        let Some(feed) = monitor.feed.as_mut() else { return false };
        if !on {
            // Discard any tail before resuming the mic after an audition.
            for _ in 0..feed.slots() { let _ = feed.pop(); }
            return false;
        }
        if !monitor.counted {
            // Agree with the input callback on the count, between two packets.
            let before = self.arrivals.total();
            let waiting = feed.slots() as u64;
            if let (Some(total), true) = (before, self.arrivals.total() == before) {
                monitor.backlog.restart(total.saturating_sub(waiting));
                monitor.counted = true;
            }
        }
        true
    }

    /// Choose the place in the ring to read this block from, and how fast.
    /// `guard` samples are kept back; a `patient` caller stays silent until
    /// it has watched the microphone for a moment and then starts exactly
    /// right, the other starts at the budget and settles.
    fn place_voice(&self, monitor: &mut MonitorOut, output_frames: usize, guard: f64, patient: bool) {
        let target = self.monitor_budget(monitor.in_rate, output_frames).1;
        let ratio = monitor.ratio(self.rate);
        let samples = output_frames as f64 * ratio;
        monitor.direct = self.synchronous.load(Relaxed);
        let knows = monitor.backlog.knows() && !monitor.direct;
        monitor.owed = 0;
        let Some(feed) = monitor.feed.as_ref() else { return };
        let (waiting, room) = (feed.slots(), feed.buffer().capacity() / 2);
        let taken = monitor.backlog.taken as f64 + monitor.reader.phase;
        // Far behind (the output stalled, or it was just switched on): skip
        // to the newest audio rather than play the voice late.
        let most = target * 2 + monitor.in_rate as usize / 50;
        if patient && monitor.filling && !knows && waiting > most {
            // Nothing is read while watching, and a ring left to fill up
            // takes no more packets: there would be nothing to watch.
            monitor.owed = waiting - most;
            monitor.skip_owed();
        } else if waiting > most || monitor.filling {
            let skip = if knows { monitor.backlog.wanted(guard) - samples - taken } else { waiting as f64 - target.min(room) as f64 };
            // With a packet or more missing beyond the next one, the
            // microphone itself stands still: nothing to start with.
            let there = skip <= (waiting + self.monitor_block.load(Relaxed) as usize) as f64 + guard;
            if skip >= 0. && there && (knows || !patient || !monitor.filling) {
                monitor.owed = skip as usize;
                monitor.skip_owed();
                monitor.reader.hush();
                if monitor.filling { monitor.fill = (waiting as f64 - skip).max(0.) as f32; }
                monitor.filling = false;
            }
        }
        monitor.step = if monitor.direct { 1. } else {
            ratio * (1. + monitor.backlog.haste(guard, monitor.reader.phase + samples, monitor.in_rate))
        };
    }

    /// Note how much waits and for how long, for the display.
    fn report_waiting(&self, monitor: &mut MonitorOut) {
        let stamp = self.packet_stamp.load(std::sync::atomic::Ordering::Acquire);
        let Some(feed) = monitor.feed.as_ref() else { return };
        let waiting = feed.slots();
        monitor.fill += (waiting as f32 - monitor.fill) * 0.05;
        self.monitor_fill.store((monitor.fill.max(0.0) * 16.0) as u32, Relaxed);
        if !monitor.filling && stamp!=0 {
            let age=(self.now_us())
                .wrapping_sub(stamp>>20) & ((1u64<<44)-1);
            let inside=if monitor.direct {0.} else {monitor.reader.delay()*1e6/monitor.in_rate.max(1) as f64};
            let now=Self::extra_queue_us(waiting,stamp & 0xfffff,age,monitor.in_rate)+inside as u32;
            let prev=self.queue_us.load(Relaxed);
            self.queue_us.store(if prev==0 {now} else {(prev*15+now)/16},Relaxed);
        }
    }

    // Capture timestamps describe the FIRST frame of the latest packet.
    // Count only older pending frames, plus time from delivery to playback.
    fn extra_queue_us(waiting:usize,packet:u64,age:u64,hz:u32)->u32 {
        (age as f64 + (waiting as f64 - packet as f64)*1e6/hz.max(1) as f64)
            .clamp(0.,2e6).round() as u32
    }

    // Only a playing deck is expected to render. A microphone-only
    // session (e.g. range analysis) deliberately has no playback clock.
    // Where the output's callback reads the microphone, whoever asks is the
    // playback, and what a stall did to the take is put right (`in_time`).
    fn playback_stalled(&self, now_us: u64) -> bool {
        if self.in_step.load(Relaxed) || self.capture_until_us.load(SeqCst) != NONE || !self.playing.load(Relaxed)
            || now_us.saturating_sub(self.last_render_us.load(Relaxed)) <= 2_000_000 {
            return false;
        }
        // Zero latches the failure until the take is collected, even if a
        // sleeping device resumes. Never overwrite the previous good take.
        self.capture_until_us.compare_exchange(NONE, 0, SeqCst, Relaxed).is_ok()
    }

    fn tail_complete(&self) -> bool {
        let until = self.capture_until_us.load(SeqCst);
        until != NONE && self.now_us() >= until
    }

    /// Input callback body: `block` is interleaved with `channels` channels
    /// (one, made by [`Microphone`], in every driver's callback).
    /// Tracks the input level always; while a take is running, forwards a
    /// mono mix to the worker and stamps where playback was when it began.
    #[cfg(test)]
    pub(crate) fn capture<T: SizedSample>(&self, block: &[T], channels: usize, ring: &mut Producer<f32>, monitor: &mut Producer<f32>)
    where
        f32: FromSample<T>,
    {
        self.capture_in_time(block, channels, ring, monitor, None);
    }

    /// The same; a phone's take is kept beside the song by `in_time`.
    fn capture_in_time<T: SizedSample>(&self, block: &[T], channels: usize, ring: &mut Producer<f32>, monitor: &mut Producer<f32>, in_time: Option<&mut in_time::InTime>)
    where
        f32: FromSample<T>,
    {
        if channels == 0 {
            return;
        }
        let monitoring = self.voice_wanted() || self.voice_sounds.load(Relaxed);
        if monitoring {
            self.observe_input_block((block.len() / channels) as u32);
        }
        // A take begins once a seek asked for just before it has been
        // made, so that it is placed where playback really was.
        let starting = self.take_start_frame.load(Relaxed) == NONE;
        // The worker may finish a take only after any producer which
        // observed recording=true has published its final samples.
        struct Capturing<'a>(&'a AtomicBool);
        impl Drop for Capturing<'_> {
            fn drop(&mut self) { self.0.store(false, SeqCst); }
        }
        self.capture_busy.store(true, SeqCst);
        let _capturing = Capturing(&self.capture_busy);
        let recording = self.recording.load(SeqCst)
            && !self.playback_stalled(self.now_us())
            && !self.tail_complete() && !(starting && self.seek_to.load(Relaxed) != NONE);
        if recording && starting {
            self.take_start_frame.store(self.position.load(Relaxed), Relaxed);
            self.practice.take_clock.store(self.practice.clock.load(Relaxed), Relaxed);
        }
        let mut peak = 0.0f32;
        let mut dropped = 0u64;
        let mut passed_on = 0;
        let mut in_time = in_time.filter(|_| recording);
        if let Some(t) = &mut in_time {
            t.arrived(self, block.len() / channels, |x| dropped += u64::from(ring.push(x).is_err()));
        }
        if monitoring { self.arrivals.begin(); }
        for frame in block.chunks_exact(channels) {
            let mono = frame.iter().map(|s| f32::from_sample(*s)).sum::<f32>() / channels as f32;
            peak = peak.max(mono.abs());
            let kept = if let Some(t) = &mut in_time { t.keep(mono) } else { recording.then_some(mono) };
            if kept.is_some_and(|x| ring.push(x).is_err()) {
                dropped += 1;
            }
            // A full monitoring ring means nobody is listening (the output
            // stopped): that audio is simply not heard.
            if monitoring {
                passed_on += usize::from(monitor.push(mono).is_ok());
            }
        }
        if monitoring {
            let count = (block.len()/channels).min(0xfffff) as u64;
            let tick = self.now_us();
            self.arrivals.end(tick, passed_on);
            self.packet_stamp.store((tick<<20)|count, std::sync::atomic::Ordering::Release);
            #[cfg(windows)]
            if let Some(bell) = self.bell.get() { bell.ring(); }
        }
        // Non-negative floats order the same as their bit patterns.
        self.input_peak.fetch_max(peak.to_bits(), Relaxed);
        if dropped > 0 {
            self.dropped.fetch_add(dropped, Relaxed);
        }
    }
}

impl MonitorOut {
    /// Read from `feed` right away, without a deck around it.
    #[cfg(test)]
    fn listen_for_test(&mut self, feed: Consumer<f32>, in_rate: u32, out_rate: u32) {
        self.feed = Some(feed);
        self.in_rate = in_rate;
        self.filling = false;
        self.left = usize::MAX;
        self.reader.tune(self.ratio(out_rate));
    }

    fn ratio(&self, out_rate: u32) -> f64 { self.in_rate as f64 / out_rate.max(1) as f64 }

    fn skip_owed(&mut self) {
        let Some(feed) = self.feed.as_mut() else { return };
        while self.owed > 0 && feed.pop().is_ok() {
            self.owed -= 1;
            self.backlog.taken += 1;
        }
    }

    /// How many of the next `frames` the ring can serve, so that the voice
    /// fades out where it ends instead of being cut off.
    fn count_left(&mut self, frames: usize) {
        let waiting = self.feed.as_ref().map_or(0, |f| f.slots());
        self.left = if waiting >= self.reader.needs(frames, self.step) { usize::MAX }
            else { ((waiting as f64 + 1. - self.reader.phase) / self.step - 1e-9) as usize };
    }

    /// The next sample of the singer's voice at the output rate.
    fn pull(&mut self, step: f64, gaps: &AtomicU64) -> f32 {
        let Some(feed) = self.feed.as_mut() else { return 0.0 };
        if self.filling {
            return 0.0;
        }
        let next = if self.direct {
            // One clock and one block for both: nothing to convert.
            let x = feed.pop().ok();
            self.backlog.taken += u64::from(x.is_some());
            x
        } else {
            self.reader.next(feed, step, self.left, &mut self.backlog.taken)
        };
        self.left = self.left.saturating_sub(1);
        next.unwrap_or_else(|| {
            // Ran dry: stay silent and wait for a backlog instead of
            // crackling on every block.
            self.filling = true;
            gaps.fetch_add(1, Relaxed);
            0.0
        })
    }
}

/// One pitch estimate of the take in progress.
#[derive(Clone, Copy, Debug)]
pub struct LivePitch {
    /// Seconds from the first recorded sample of the take.
    pub take_secs: f64,
    pub frame: PitchFrame,
}

// Parameter history, never monitor audio. Captured on the input worker
// and replayed against the isolated microphone take, without reverb.
#[derive(Clone,Debug)]
struct Cue {
    end:usize, pitch:u64, strength:f32, style:MonitorStyle, guide:Option<Aim>, options:MonitorOptions,
}
type Timeline=Arc<Mutex<Vec<Cue>>>;

fn print_voice(rate:u32, samples:&[f32], cues:&[Cue])->Option<Vec<f32>> {
    let first=cues.first()?;
    if !first.options.dual || !cues.iter().any(|c|c.strength>0.) {return None;}
    let mut t=live_tune::Tuner::new(rate);
    let mut start=0;
    let delay=(rate as f32*first.options.delay() as f32).ceil() as usize;
    let mut out=Vec::with_capacity(samples.len()+delay);
    for c in cues {
        let end=c.end.min(samples.len());
        if end<=start {continue;}
        // Fixed transport latency even if the monitoring quality changed.
        t.configure_print(c.options,first.options.delay());
        t.plan(if c.strength>0. {c.pitch} else {0},c.strength.max(1e-6),end-start,c.style,c.guide.unwrap_or_default());
        for &x in &samples[start..end] {out.push(t.process(x));}
        start=end;
    }
    for &x in &samples[start..] {out.push(t.process(x));}
    // A final pitched tap can read up to one period past the last
    // input. Extend the last cycle, avoiding a discontinuity into zeroes.
    let f0=f32::from_bits(cues.last()?.pitch as u32);
    let period=if (72.0..=1250.0).contains(&f0) {((rate as f32/f0).round() as usize).min(samples.len())} else {0};
    for i in 0..delay {
        let pad=if period==0 {0.} else {samples[samples.len()-period+i%period]};
        out.push(t.process(pad));
    }
    out.drain(..delay);
    Some(out)
}

/// A finished recording.
#[derive(Clone, Debug)]
pub struct Take {
    pub sample_rate: u32,
    /// Mono.
    pub samples: Vec<f32>,
    reference: Vec<f32>,
    cues: Vec<Cue>,
    /// Song position (seconds) the deck was rendering when the first sample
    /// arrived. The first sample was actually *sung* `latency_secs` earlier.
    pub song_start_secs: f64,
    /// Output + input buffering as reported by the audio system. It does not
    /// include everything (converters, wireless headphones), so callers add
    /// a user-adjustable correction on top.
    pub latency_secs: f64,
    /// Samples lost because the worker fell behind (gaps in the take).
    pub dropped_samples: u64,
}

impl Take {
    /// Optional second track, with the monitor DSP delay removed. Call after isolate.
    pub fn corrected(&self)->Option<Vec<f32>> {
        print_voice(self.sample_rate,&self.samples,&self.cues)
    }

    /// Apply only a path verified on separate portions of the take. The
    /// output reference is never mixed into the file or used as a singer.
    pub fn isolate(&mut self) -> bool {
        if self.reference.len() != self.samples.len() || !self.reference.iter().any(|x| x.abs() > 0.001) {
            return true;
        }
        let (clean, bleed) = match ams_dsp::remove_bleed(&self.samples, &self.reference, self.sample_rate) {
            Ok(pair) => pair,
            Err(_) => return true,
        };
        if bleed.share >= 0.02 {
            self.samples = clean;
        }
        // A looped-back output alone must not replace a previous take.
        if bleed.share > 0.98 && !self.samples.chunks((self.sample_rate / 25).max(1) as usize)
            .any(|c| c.iter().map(|x| x*x).sum::<f32>() > 0.000009 * c.len() as f32) {
            return false;
        }
        true
    }
}

struct Preview {
    ring: Consumer<f32>,
    stream: PitchStream,
    echo: echo::Guard,
    latest: Arc<Mutex<Option<PitchFrame>>>,
    reset: bool,
}

/// The non-real-time half of recording: drains the ring into the take
/// buffer and the pitch tracker.
pub(crate) struct Capture {
    shared: Arc<Shared>,
    ring: Consumer<f32>,
    rate: u32,
    generation: u64,
    stream: PitchStream,
    take: Arc<Mutex<Vec<f32>>>,
    pitches: Sender<LivePitch>,
    preview: Option<Preview>,
    reference: Arc<Mutex<Vec<f32>>>,
    lately: Arc<Mutex<Lately>>,
    cues: Timeline,
    echo: echo::Guard,
    listener: live_tune::Listener,
    signal: signal::Signal,
    block: Vec<f32>,
    frames: Vec<PitchFrame>,
}

impl Capture {
    fn new(shared: Arc<Shared>, ring: Consumer<f32>, rate: u32, take: Arc<Mutex<Vec<f32>>>, pitches: Sender<LivePitch>) -> Result<Self> {
        Ok(Capture {
            shared,
            ring,
            rate,
            generation: 0,
            stream: PitchStream::new(rate, HOP_SECS)?,
            take,
            pitches,
            preview: None,
            reference: Arc::new(Mutex::new(Vec::new())),
            lately: Arc::default(),
            cues: Arc::new(Mutex::new(Vec::new())),
            echo: echo::Guard::default(),
            listener: live_tune::Listener::new(rate)?,
            signal: signal::Signal::new(rate),
            block: Vec::with_capacity(8192),
            frames: Vec::new(),
        })
    }

    /// Move whatever the callback delivered into the take and follow its
    /// pitch. Returns whether there was anything to do.
    pub(crate) fn step(&mut self) -> bool {
        let arrived = self.shared.arrivals.total();
        let worked = self.take_in();
        if let (true, Some(total)) = (worked, arrived) {
            self.shared.analysed.store(total, std::sync::atomic::Ordering::Release);
            #[cfg(windows)]
            if let Some(bell) = self.shared.bell.get() { bell.ring(); }
        }
        worked
    }

    fn take_in(&mut self) -> bool {
        let generation = self.shared.take_generation.load(Relaxed);
        if generation != self.generation {
            // A new take: forget the previous one's analysis state.
            self.generation = generation;
            self.echo = echo::Guard::default();
            if let Some(preview) = &mut self.preview {
                while preview.ring.pop().is_ok() {}
                *preview.latest.lock().unwrap() = None;
                preview.reset = true;
            }
            if let Ok(fresh) = PitchStream::new(self.rate, HOP_SECS) {
                self.stream = fresh;
            }
        }
        self.block.clear();
        while self.block.len() < 8192 {
            match self.ring.pop() {
                Ok(s) => self.block.push(s),
                Err(_) => break,
            }
        }
        if self.block.is_empty() {
            let Some(preview) = &mut self.preview else { return false; };
            if self.shared.recording.load(Relaxed) { return false; }
            while self.block.len() < 8192 {
                let Ok(s) = preview.ring.pop() else { break; };
                self.block.push(s);
            }
            if self.block.is_empty() { return false; }
            if preview.reset {
                if let Ok(stream) = PitchStream::new(self.rate, HOP_SECS) { preview.stream = stream; }
                preview.echo = echo::Guard::default();
                preview.reset = false;
            }
            self.signal.arrived(&self.block);
            preview.echo.process(&self.shared.history, self.rate, &mut self.block, None);
            self.frames.clear();
            preview.stream.push(&self.block, &mut self.frames);
            self.signal.sung(&self.frames);
            self.shared.tell(self.signal.state());
            self.shared.listen(&mut self.listener, &self.block);
            if let Some(frame) = self.frames.last() { *preview.latest.lock().unwrap() = Some(*frame); }
            return true;
        }
        self.signal.arrived(&self.block);
        let keep=self.shared.practice.keep.load(Relaxed);
        let mut end=0;
        if keep {
            {
                let mut take=self.take.lock().unwrap();
                take.extend_from_slice(&self.block);
                end=take.len();
            }
            self.echo.process(&self.shared.history, self.rate, &mut self.block, Some(&mut self.reference.lock().unwrap()));
        } else {
            let mut lately = self.lately.lock().unwrap();
            lately.mic.extend_from_slice(&self.block);
            self.echo.process(&self.shared.history, self.rate, &mut self.block, Some(&mut lately.played));
            lately.forget(self.rate);
        }
        self.frames.clear();
        let first = self.stream.frames_emitted();
        self.stream.push(&self.block, &mut self.frames);
        self.signal.sung(&self.frames);
        self.shared.tell(self.signal.state());
        self.shared.listen(&mut self.listener, &self.block);
        if keep {
            let options=MonitorOptions::unpack(self.shared.options.load(Relaxed));
            let mut cues=self.cues.lock().unwrap();
            if !cues.is_empty() || (end==self.block.len() && options.dual) {
                let style=MonitorStyle::from_id(self.shared.monitor_style.load(Relaxed));
                let strength=f32::from_bits(self.shared.monitor_tune.load(Relaxed));
                let guide=Some(Aim::unpack(self.shared.monitor_aim.load(Relaxed)));
                cues.push(Cue {end,options,style,guide,strength,pitch:self.shared.monitor_pitch.load(Relaxed)});
            }
        }
        for (i, frame) in self.frames.iter().enumerate() {
            let _ = self.pitches.send(LivePitch { take_secs: self.stream.frame_time(first + i as u64), frame: *frame });
        }
        true
    }
}

// One signal per opened stream, so reopening a device cannot wake the
// previous worker. The callback never sends through a channel or waits.
#[derive(Clone, Default)]
struct Wake(Arc<std::sync::OnceLock<std::thread::Thread>>);
impl Wake {
    fn notify(&self) {
        if let Some(thread) = self.0.get() { thread.unpark(); }
    }
}

struct CaptureWorker {
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
    flush: Sender<Sender<()>>,
    // Keep exactly one drain fence across retries. A timeout is not a commit.
    pending: Option<Receiver<()>>,
    wake: Wake,
}

impl CaptureWorker {
    fn start(mut capture: Capture, wake: Wake) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let running = stop.clone();
        let signal = wake.clone();
        let (flush, requests) = channel::<Sender<()>>();
        let worker = std::thread::spawn(move || {
            let _ = signal.0.set(std::thread::current());
            let mut pending = None;
            while !running.load(Relaxed) {
                if pending.is_none() { pending = requests.try_recv().ok(); }
                if pending.is_some() && !capture.shared.capture_busy.load(SeqCst)
                    && capture.ring.slots() == 0 {
                    if let Some(done) = pending.take() { let _ = done.send(()); }
                }
                if !capture.step() {
                    std::thread::park_timeout(Duration::from_millis(20));
                }
            }
        });
        Self { stop, worker: Some(worker), flush, pending: None, wake }
    }

    // Only the control thread calls this, after recording is disabled.
    // Wait for the worker to commit samples, reference and cues together.
    fn finish(&mut self, wait: Duration) -> Result<()> {
        use std::sync::mpsc::RecvTimeoutError;
        let stopped = || Error::Device("capture worker stopped before committing the take".into());
        if self.pending.is_none() {
            let (done, ack) = channel();
            self.flush.send(done).map_err(|_| stopped())?;
            self.pending = Some(ack);
            self.wake.notify();
        }
        match self.pending.as_ref().unwrap().recv_timeout(wait) {
            Err(RecvTimeoutError::Timeout) => Err(Error::Device("recording finalization in progress".into())),
            result => {
                self.pending = None;
                result.map_err(|_| stopped())
            }
        }
    }
}

/// How much of practice stays in memory, at least: the longest line at the
/// slowest tempo, and enough before it to tell the playback from the voice.
const LATELY_SECS: usize = 40;

/// The last of what the microphone heard in practice and what the speakers
/// played then. It is never stored: practice keeps no recording. The lines
/// just sung are judged from it, and it is gone when practice ends.
#[derive(Default)]
struct Lately {
    mic: Vec<f32>,
    played: Vec<f32>,
    /// Samples of this practice that are gone already.
    gone: usize,
}

impl Lately {
    /// Not on every block: moving what stays is a millisecond's work.
    fn forget(&mut self, rate: u32) {
        let most = LATELY_SECS * rate as usize;
        if self.mic.len() > most + most / 4 {
            let old = self.mic.len() - most;
            self.mic.drain(..old);
            self.played.drain(..old.min(self.played.len()));
            self.gone += old;
        }
    }

    fn last(&self, secs: f64, rate: u32) -> Option<Heard> {
        let both = self.mic.len().min(self.played.len());
        let from = both.saturating_sub((secs * rate as f64) as usize);
        (both > 0).then(|| Heard { rate, from_secs: (self.gone + from) as f64 / rate as f64, mic: self.mic[from..both].to_vec(), played: self.played[from..both].to_vec() })
    }
}

/// What practice sounded like lately (see [`Deck::heard_lately`]): mono at
/// `rate`, from `from_secs` into it on.
#[derive(Clone, Debug)]
pub struct Heard {
    pub rate: u32,
    pub from_secs: f64,
    pub mic: Vec<f32>,
    /// What the speakers played meanwhile, equally long.
    pub played: Vec<f32>,
}

/// The take and what was played from sample `from` on, equally long: the
/// newest block may have reached only one of the two.
fn both_since(take: &Mutex<Vec<f32>>, reference: &Mutex<Vec<f32>>, from: usize) -> Option<(Vec<f32>, Vec<f32>)> {
    let copy = |buffer: &Mutex<Vec<f32>>| buffer.lock().unwrap().get(from..).map(<[f32]>::to_vec);
    let (mut played, mut mic) = (copy(reference)?, copy(take)?);
    let both = mic.len().min(played.len());
    mic.truncate(both);
    played.truncate(both);
    (both > 0).then_some((mic, played))
}

struct InputSide {
    _stream: InputStream,
    /// The stream the voice is heard in, when it is not the music's.
    #[cfg(windows)] voice: std::cell::RefCell<Option<wasapi::voice::Voice>>,
    fallback: Option<String>,
    /// The [`AudioConfig::way`] it was really opened by.
    #[cfg(windows)] way: u8,
    device: String,
    rate: u32,
    worker: CaptureWorker,
    finalizing: bool,
    take: Arc<Mutex<Vec<f32>>>,
    pitches: Receiver<LivePitch>,
    reference: Arc<Mutex<Vec<f32>>>,
    lately: Arc<Mutex<Lately>>,
    cues: Timeline,
    latest: Arc<Mutex<Option<PitchFrame>>>,
}

impl Drop for CaptureWorker {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
        self.wake.notify();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// Devices chosen by the user, by name; `None` is the system default.
static CHOSEN: Mutex<(Option<String>, Option<String>)> = Mutex::new((None, None));

/// Play through `output` and record from `input` (device names) from now on;
/// `None` means the system default. Applies to decks and microphones opened
/// after the call. A chosen device that is not present (unplugged, say) is
/// replaced by the system default; [`Deck::output_device`] and
/// [`Deck::input_device`] say what is actually in use.
pub fn choose_devices(output: Option<String>, input: Option<String>) {
    *CHOSEN.lock().unwrap() = (output.filter(|s| !s.is_empty()), input.filter(|s| !s.is_empty()));
}

/// Names of the playback devices present now. Nothing is opened.
pub fn output_devices() -> Vec<String> {
    cpal::default_host().output_devices().map(|all| all.filter_map(|d| d.name().ok()).collect()).unwrap_or_default()
}

/// Names of the recording devices present now. Nothing is opened, so this
/// does not switch any microphone on.
pub fn input_devices() -> Vec<String> {
    cpal::default_host().input_devices().map(|all| all.filter_map(|d| d.name().ok()).collect()).unwrap_or_default()
}

/// Names of the system's default playback and recording devices.
pub fn default_devices() -> (Option<String>, Option<String>) {
    let host = cpal::default_host();
    (host.default_output_device().and_then(|d| d.name().ok()), host.default_input_device().and_then(|d| d.name().ok()))
}

/// Where the mix goes: a device, or nowhere at the pace of one.
enum Output {
    #[cfg(windows)] Detached,
    #[cfg(windows)] Native(native::Port),
    Device(#[allow(dead_code)] cpal::Stream),
    /// Keeps the preview's driver alive on its own thread until the last control is dropped.
    PreviewOwner(#[allow(dead_code)] std::sync::mpsc::Sender<()>),
    Silent(#[allow(dead_code)] Silent),
}

/// Rate of the silent output.
const SILENT_RATE: u32 = 48_000;

static SILENT_ALLOWED: AtomicBool = AtomicBool::new(false);

/// From now on a deck opened on a machine without an output device plays
/// into nothing, in real time, instead of failing. For the self-check
/// pictures, which must show the karaoke page on machines whose sound
/// device is missing or disabled; a present device is still used.
pub fn allow_silent_output() {
    SILENT_ALLOWED.store(true, Relaxed);
}

fn silent_allowed() -> bool {
    SILENT_ALLOWED.load(Relaxed)
}

static SILENT_ONLY: AtomicBool = AtomicBool::new(false);

/// From now on every deck plays into nothing, whatever devices the machine
/// has: for tests, which must neither depend on a sound device nor be heard.
pub fn silent_output_only() {
    SILENT_ONLY.store(true, Relaxed);
    SILENT_ALLOWED.store(true, Relaxed);
}

/// The output device to use, unless decks play into nothing.
fn output_device() -> Result<cpal::Device> {
    if SILENT_ONLY.load(Relaxed) {
        return Err(Error::Device("decks play into nothing".into()));
    }
    chosen_output()
}

/// The output callback, run every 10 ms by a thread of its own.
struct Silent {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Silent {
    fn start(shared: Arc<Shared>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let done = stop.clone();
        let thread = std::thread::spawn(move || {
            let block = (shared.rate / 100) as usize;
            let mut out = vec![0.0f32; block * 2];
            let mut monitor = MonitorOut::new(shared.rate);
            let start = std::time::Instant::now();
            let mut blocks = 0u32;
            while !done.load(Relaxed) {
                shared.render(&mut out, 2, &mut monitor);
                blocks += 1;
                let due = start + std::time::Duration::from_millis(10) * blocks;
                std::thread::sleep(due.saturating_duration_since(std::time::Instant::now()));
            }
        });
        Silent { stop, thread: Some(thread) }
    }
}

impl Drop for Silent {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn chosen_output() -> Result<cpal::Device> {
    let host = cpal::default_host();
    let wanted = CHOSEN.lock().unwrap().0.clone();
    if let Some(name) = wanted {
        if let Some(device) = host.output_devices().ok().and_then(|mut all| all.find(|d| d.name().ok().as_deref() == Some(name.as_str()))) {
            return Ok(device);
        }
    }
    host.default_output_device().ok_or_else(|| Error::Device("no default output device".into()))
}

fn is_playback_input(name: &str) -> bool {
    let name = name.to_lowercase();
    ["stereo mix","stereomix","立体声混音","立體聲混音","what u hear","what you hear",
     "wave out mix","waveout mix","loopback","ステレオ ミキサー","ステレオミキサー",
     "스테레오 믹스","mezcla estéreo","mixage stéréo","mixagem estéreo"]
        .iter().any(|label| name.contains(label))
}

fn chosen_input() -> Result<cpal::Device> {
    let host = cpal::default_host();
    let wanted = CHOSEN.lock().unwrap().1.clone();
    if let Some(name) = wanted {
        if let Some(device) = host.input_devices().ok().and_then(|mut all| all.find(|d| d.name().ok().as_deref() == Some(name.as_str()))) {
            return Ok(device);
        }
    }
    host.default_input_device().ok_or_else(|| Error::Device("no default input device (microphone)".into()))
}

pub struct Deck {
    shared: Arc<Shared>,
    // Drop the input subscription before releasing its ASIO bus.
    input: Option<InputSide>,
    _output: Output,
    output_device: String,
    fallback: Option<String>,
    notified: AtomicBool,
    #[cfg(windows)] check: Option<check::Running>,
    #[cfg(windows)] checked: CheckState,
}

#[cfg(windows)]
fn release_first(old: &AudioConfig, new: &AudioConfig, same_endpoint: bool, same_rate: bool) -> bool {
    // An identical native route reuses the already open bus. ASIO drivers
    // are single-client and can represent the same hardware under an alias.
    if same_endpoint && same_rate && old == new { return false; }
    old.driver == 3 || new.driver == 3
        || (same_endpoint && (old.driver == 2 || new.driver == 2 || old.frames != new.frames))
}

#[cfg(windows)]
fn swap_endpoint<T, V>(active: &mut T, vacant: T, open: impl FnOnce() -> Result<V>, restore: impl FnOnce() -> Result<T>) -> Result<V> {
    drop(std::mem::replace(active, vacant));
    match open() {
        Ok(next) => Ok(next),
        Err(error) => {
            *active = restore().map_err(|other| Error::Device(format!("{error}; previous device: {other}")))?;
            Err(error)
        }
    }
}

impl Deck {
    /// Sample rate and name of the output device in use. Tracks handed to
    /// [`Deck::open`] must already be at this rate.
    pub fn output_format() -> Result<(u32, String)> {
        let device = match output_device() {
            Err(_) if silent_allowed() => return Ok((SILENT_RATE, String::new())),
            device => device?,
        };
        let config = device.default_output_config().map_err(dev_err)?;
        Ok((config.sample_rate().0, device.name().unwrap_or_default()))
    }

    pub fn open(tracks: Vec<DeckTrack>, rate: u32) -> Result<Self> {
        Self::open_with_clips(tracks, Vec::new(), rate)
    }

    /// [`Deck::open`], with recordings laid over the tracks (see [`DeckClip`]).
    pub fn open_with_clips(tracks: Vec<DeckTrack>, clips: Vec<DeckClip>, rate: u32) -> Result<Self> {
        Self::open_shared(Shared::new(tracks,rate),clips,rate)
    }

    /// [`Deck::open`] with 16-bit tracks, for devices with little memory.
    pub fn open_small(tracks: Vec<SmallTrack>, rate: u32) -> Result<Self> {
        let tracks = tracks.into_iter().map(|t| (Samples::Small(t.samples, t.scale / 32_767.0), t.gain)).collect();
        Self::open_shared(Shared::from_tracks(tracks, rate), Vec::new(), rate)
    }

    /// Treat the singer's voice as a phone has to, whose devices take longer
    /// than a computer's and whose microphone is fainter: ear monitoring
    /// starts at the right place at once, live tuning reads the voice about
    /// 1 ms behind instead of 10, a quiet voice is made louder in the
    /// headphones by itself, and the reverb steps back while somebody sings.
    /// Take, pitch and score stay those of the untouched voice. To be said
    /// before the microphone is opened.
    pub fn hand_held(&self) {
        self.shared.hand_held.store(true, Relaxed);
    }

    /// Interleaved stereo renders can be shared with the export/A-B cache.
    pub fn open_audio(tracks: Vec<(Arc<AudioBuffer>, f32)>, rate: u32) -> Result<Self> {
        let mut shared=Shared::new(Vec::new(),rate);
        let q=preview::Queue::default();
        q.post(tracks,rate)?;
        shared.preview=Some(q);
        Self::open_shared(shared,Vec::new(),rate)
    }

    fn open_shared(mut shared: Shared, clips: Vec<DeckClip>, rate: u32) -> Result<Self> {
        if shared.tracks.len() > MAX_TRACKS {
            return Err(Error::Invalid(format!("a deck mixes at most {MAX_TRACKS} tracks")));
        }
        let device = match output_device() {
            Err(_) if silent_allowed() => {
                shared.practice.set_clips(clips)?;
                let shared = Arc::new(shared);
                let output = Output::Silent(Silent::start(shared.clone()));
                return Ok(Deck { shared, _output: output, output_device: String::new(), input: None, fallback:None, notified:AtomicBool::new(false), #[cfg(windows)] check:None, #[cfg(windows)] checked:CheckState::Idle });
            }
            device => device?,
        };
        let supported = device.default_output_config().map_err(dev_err)?;
        if supported.sample_rate().0 != rate {
            return Err(Error::Device(format!(
                "tracks are at {rate} Hz but the output device runs at {} Hz",
                supported.sample_rate().0
            )));
        }
        let format = supported.sample_format();
        let config: cpal::StreamConfig = supported.into();
        shared.practice.set_clips(clips)?;
        let shared = Arc::new(shared);
        #[cfg(windows)] let cfg=route();
        #[cfg(not(windows))] let fallback:Option<String>=None;
        #[cfg(windows)]
        let fallback=if cfg.driver==4 {None} else {
            let name=if cfg.driver==3 {cfg.asio.clone()} else {device.name().unwrap_or_default()};
            match native::connect(shared.clone(),name.clone(),cfg.clone()) {
                Ok(port)=>{
                    shared.synchronous.store(cfg.driver==3,Relaxed);
                    return Ok(Deck{shared,_output:Output::Native(port),output_device:name,input:None,
                        fallback:None,notified:AtomicBool::new(false), #[cfg(windows)] check:None, #[cfg(windows)] checked:CheckState::Idle})
                }
                Err(reason)=>Some(reason),
            }
        };
        let stream = Self::device_stream(&device, &config, format, &shared)?;
        Ok(Deck { shared, _output: Output::Device(stream), output_device: device.name().unwrap_or_default(), input: None, fallback, notified:AtomicBool::new(false), #[cfg(windows)] check:None, #[cfg(windows)] checked:CheckState::Idle })
    }

    fn device_stream(device: &cpal::Device, config: &cpal::StreamConfig, format: cpal::SampleFormat, shared: &Arc<Shared>) -> Result<cpal::Stream> {
        let stream = match format {
            cpal::SampleFormat::F32 => build_output::<f32>(device, config, shared.clone()),
            cpal::SampleFormat::I16 => build_output::<i16>(device, config, shared.clone()),
            cpal::SampleFormat::U16 => build_output::<u16>(device, config, shared.clone()),
            cpal::SampleFormat::I32 => build_output::<i32>(device, config, shared.clone()),
            other => Err(Error::Device(format!("unsupported output sample format {other:?}"))),
        }?;
        stream.play().map_err(dev_err)?;
        Ok(stream)
    }

    /// Change the physical output of a stopped or playing deck. Keep the
    /// previous driver running unless the new route requires sole access.
    /// On rollback reattach the *same* shared state, including playback,
    /// position, clip selection and loop. Never switch to a different device
    /// in an attempt to restore the previous one.
    pub fn replacement_output(&mut self, tracks: Vec<DeckTrack>, clips: Vec<DeckClip>, rate: u32) -> Result<Self> {
        if self.is_recording() { return Err(Error::Device("recording in progress".into())); }
        #[cfg(not(windows))]
        { Self::open_with_clips(tracks, clips, rate) }
        #[cfg(windows)]
        {
            let new = route();
            let open = || {
                let next = Self::open_with_clips(tracks, clips, rate)?;
                if matches!(new.driver, 2 | 3) {
                    if let Some(reason) = next.fallback.as_ref() {
                        return Err(Error::Device(reason.clone()));
                    }
                }
                Ok(next)
            };
            let old = match &self._output {
                Output::Native(port) => port.config().clone(),
                Output::Device(_) => AudioConfig { driver: 4, ..Default::default() },
                _ => return open(),
            };
            let name = self.output_device.clone();
            let next_name = if new.driver == 3 { new.asio.clone() } else { output_device()?.name().map_err(dev_err)? };
            if !release_first(&old, &new, name == next_name, self.shared.rate == rate) { return open(); }
            let shared = self.shared.clone();
            // Nobody else may hold a device that is to be used alone.
            if let Some(input) = &self.input { *input.voice.borrow_mut() = None; }
            wasapi::voice::wait_for_the_last();
            // The input subscription must be detached before the ASIO bus.
            if old.driver == 3 || new.driver == 3 { self.close_input(); }
            let result = swap_endpoint(&mut self._output, Output::Detached, open, || {
                Self::reattach(&shared, &name, &old)
            });
            if result.is_err() && matches!(self._output, Output::Detached) {
                self.pause();
                self.close_input();
            }
            self.keep_voice();
            result
        }
    }

    /// Open this very device again for `shared`.
    #[cfg(windows)]
    fn reattach(shared: &Arc<Shared>, name: &str, config: &AudioConfig) -> Result<Output> {
        if config.driver != 4 {
            return native::connect(shared.clone(), name.into(), config.clone()).map(Output::Native).map_err(Error::Device);
        }
        let device = cpal::default_host().output_devices().map_err(dev_err)?
            .find(|d| d.name().ok().as_deref() == Some(name))
            .ok_or_else(|| Error::Device(name.into()))?;
        let supported = device.default_output_config().map_err(dev_err)?;
        if supported.sample_rate().0 != shared.rate { return Err(Error::Device(name.into())); }
        let format = supported.sample_format();
        Self::device_stream(&device, &supported.into(), format, shared).map(Output::Device)
    }

    /// Active driver id, output and input periods. Zero means unknown.
    pub fn audio_status(&self) -> (u8,u32,u32) {
        #[cfg(windows)]
        if let Output::Native(port)=&self._output {
            let input=match self.input.as_ref().map(|i|&i._stream) {
                Some(InputStream::Windows(s))=>s.frames,
                #[cfg(all(target_arch="x86_64",feature="native-asio"))]
                Some(InputStream::Asio(_))=>port.frames(),
                _=>0,
            };
            return (port.config().driver.max(1),port.frames(),input)
        }
        (4,0,0)
    }
    /// The [`AudioConfig::way`] in use, once the microphone is open: 0 if the
    /// one asked for was refused, and less than asked for if half of it was.
    pub fn audio_way(&self) -> u8 {
        #[cfg(windows)]
        if let (Some(input), Output::Native(port)) = (&self.input, &self._output) {
            let raw = input.voice.borrow().as_ref().map_or(port.config().modes().2, |v| v.raw());
            return match input.way { 2 | 4 if !raw => input.way - 1, way => way };
        }
        0
    }
    pub fn audio_fallback(&self)->Option<&str>{
        self.fallback.as_deref().or_else(||self.input.as_ref()?.fallback.as_deref())
    }
    pub fn output_device(&self) -> &str {
        &self.output_device
    }

    pub fn sample_rate(&self) -> u32 {
        self.shared.rate
    }

    pub fn play(&self) {
        self.cancel_probe();
        if self.shared.position.load(Relaxed) >= self.shared.len_frames() {
            self.seek(0.0);
        }
        self.shared.ended.store(false, Relaxed);
        // A pause is no stall.
        self.shared.last_render_us.store(self.shared.now_us(), Relaxed);
        self.shared.playing.store(true, Relaxed);
    }

    pub fn pause(&self) {
        self.shared.playing.store(false, Relaxed);
    }

    pub fn is_playing(&self) -> bool {
        self.shared.playing.load(Relaxed)
    }

    /// True once playback has run off the end (until the next play/seek).
    pub fn ended(&self) -> bool {
        self.shared.ended.load(Relaxed)
    }

    pub fn take_interrupted(&self) -> bool {
        #[cfg(windows)]
        if matches!(&self._output, Output::Native(port) if port.failed()) { return true; }
        #[cfg(target_os = "android")]
        if self.sound_lost() { return true; }
        self.input_failed() || self.shared.capture_until_us.load(SeqCst) == 0
    }

    /// Natural end of a take including device latency. A manual stop is immediate.
    pub fn take_ended(&self) -> bool {
        self.shared.ended.load(std::sync::atomic::Ordering::Acquire)
            && (self.shared.capture_until_us.load(SeqCst) == NONE || self.shared.tail_complete())
    }

    pub fn seek(&self, secs: f64) {
        self.shared.seek_to.store((secs.max(0.0) / self.tempo() * self.shared.rate as f64) as u64, Relaxed);
    }

    /// Position of the mix, in seconds: what has been handed to the device.
    pub fn position_secs(&self) -> f64 {
        let pending = self.shared.seek_to.load(Relaxed);
        let frame = if pending != NONE { pending.min(self.shared.len_frames()) } else { self.shared.position.load(Relaxed) };
        frame as f64 / self.shared.rate as f64 * self.tempo()
    }

    pub fn duration_secs(&self) -> f64 {
        self.shared.len_frames() as f64 / self.shared.rate as f64 * self.tempo()
    }

    /// Loudest sample `track` sent to the output since the last call, after
    /// its gain (linear; 1.0 is full scale). For level meters.
    pub fn track_level(&self, track: usize) -> f32 {
        self.shared.track_peaks.get(track).map_or(0.0, |p| f32::from_bits(p.swap(0, Relaxed)))
    }

    /// The same for the voice sent to the headphones by ear monitoring.
    pub fn monitor_level(&self) -> f32 {
        f32::from_bits(self.shared.monitor_peak.swap(0, Relaxed))
    }

    pub fn set_gain(&self, track: usize, gain: f32) {
        if let Some(q)=&self.shared.preview {q.gain(track,gain);return;}
        if let Some((_, g)) = self.shared.tracks.get(track) {
            g.store(gain.max(0.0).to_bits(), Relaxed);
        }
    }

    /// Open the chosen microphone (see [`choose_devices`]). From then on the
    /// input level is live; nothing is kept until a take is started.
    pub fn open_input(&mut self) -> Result<()> {
        self.open_input_route(None,false)
    }
    /// `usual`: not by [`AudioConfig::way`], which has been refused.
    fn open_input_route(&mut self, fallback:Option<String>, usual:bool) -> Result<()> {
        #[cfg(windows)] let mut way=0;
        #[cfg(windows)]
        if matches!(self._output, Output::Detached) {
            return Err(Error::Device("output unavailable".into()));
        }
        if self.input_failed() {
            // The microphone's stream has stopped: open it again rather
            // than report an open microphone that hears nothing.
            self.close_input();
            self.notified.store(false, Relaxed);
        }
        if self.input.is_some() {
            return Ok(());
        }
        if SILENT_ONLY.load(Relaxed) {
            return Err(Error::Device("decks play into nothing and listen to nothing".into()));
        }
        let sync=self.shared.synchronous.load(Relaxed);
        let source=if sync {None} else {
            if self.fallback.is_some() && route().driver==3 {
                // Don't silently switch a hardware mic to a laptop mic.
                return Err(Error::Device(self.fallback.clone().unwrap()));
            }
            let device=chosen_input()?;
            if is_playback_input(&device.name().unwrap_or_default()) {
                return Err(Error::Device("Stereo Mix / Loopback → Microphone".into()));
            }
            let supported=device.default_input_config().map_err(dev_err)?;
            let format=supported.sample_format();
            let config:cpal::StreamConfig=supported.into();
            Some((device,format,config))
        };
        let rate=source.as_ref().map_or(self.shared.rate,|s|s.2.sample_rate.0);
        let name=source.as_ref().map_or_else(||self.output_device.clone(),|s|s.0.name().unwrap_or_default());
        // Four seconds of headroom between the callback and the worker.
        let (producer, consumer) = RingBuffer::<f32>::new(rate as usize * 4);
        // Preview goes to a different ring; opening the microphone must
        // never prepend any pre-record samples to the saved take.
        let (preview, listen) = RingBuffer::<f32>::new(rate as usize / 2);
        // Ear monitoring: half a second at most can wait to be heard.
        let (voice, heard) = RingBuffer::<f32>::new(rate as usize / 2);
        let wake = Wake::default();
        let stream=match &self._output {
            #[cfg(all(windows,target_arch="x86_64",feature="native-asio"))]
            Output::Native(port) if sync => InputStream::Asio(port.input(
                native_capture(Microphone::new(self.shared.clone(),producer,voice,preview,wake.clone(),rate))).map_err(Error::Device)?),
            #[cfg(windows)]
            Output::Native(port) if fallback.is_none() => {
                let mode=if usual {wasapi::Mode::Shared} else {port.config().modes().1};
                match wasapi::open(&name,true,rate,port.config().frames,mode,None,
                    native_capture(Microphone::new(self.shared.clone(),producer,voice,preview,wake.clone(),rate))) {
                    Ok(s)=>{way=if usual {0} else {port.config().way};InputStream::Windows(s)}
                    // Refused: then as if it had never been asked for.
                    Err(_) if mode!=wasapi::Mode::Shared && port.config().driver<2 => return self.open_input_route(None,true),
                    Err(reason)=>return self.open_input_route(Some(reason),true),
                }
            }
            _=>{
                let (device,format,config)=source.ok_or_else(||Error::Device("No input driver".into()))?;
                #[cfg(target_os = "android")]
                let tap = { let errors = self.shared.clone(); device.open_tap(move |e| report(&errors, e)).ok() };
                let microphone=Microphone::new(self.shared.clone(),producer,voice,preview,wake.clone(),rate);
                let usual = |microphone| -> Result<InputStream> {
                    let stream = match format {
                        cpal::SampleFormat::F32 => build_input::<f32>(&device, &config, microphone),
                        cpal::SampleFormat::I16 => build_input::<i16>(&device, &config, microphone),
                        cpal::SampleFormat::U16 => build_input::<u16>(&device, &config, microphone),
                        cpal::SampleFormat::I32 => build_input::<i32>(&device, &config, microphone),
                        other => Err(Error::Device(format!("unsupported input sample format {other:?}"))),
                    }?;
                    stream.play().map_err(dev_err)?;
                    Ok(InputStream::Default(stream))
                };
                #[cfg(target_os = "android")]
                { match tap { Some(tap) => InputStream::InStep(InStep::begin(self.shared.clone(), tap, microphone)), None => usual(microphone)? } }
                #[cfg(not(target_os = "android"))]
                usual(microphone)?
            }
        };
        self.shared.monitor_block.store(0, Relaxed);
        self.shared.monitor_gaps.store(0, Relaxed);
        self.shared.guard_frames.store(0,Relaxed);
        self.shared.queue_us.store(0,Relaxed);
        self.shared.tell(MicSignal::Unknown);
        self.shared.offer_ring(Some((heard, rate)));
        let take = Arc::new(Mutex::new(Vec::new()));
        let (tx, rx) = channel();
        let mut capture = Capture::new(self.shared.clone(), consumer, rate, take.clone(), tx)?;
        let reference = capture.reference.clone();
        let lately = capture.lately.clone();
        let cues=capture.cues.clone();
        let latest = Arc::new(Mutex::new(None));
        capture.preview = Some(Preview {
            ring: listen, stream: PitchStream::new(rate, HOP_SECS)?, latest: latest.clone(),
            echo: echo::Guard::default(), reset: false,
        });
        let worker = CaptureWorker::start(capture, wake);
        self.input = Some(InputSide {
            _stream: stream,
            #[cfg(windows)] voice: Default::default(),
            #[cfg(windows)] way,
            fallback,
            device: name,
            rate,
            worker,
            finalizing: false,
            take,
            pitches: rx,
            reference,
            lately,
            cues,
            latest,
        });
        self.keep_voice();
        Ok(())
    }

    /// While the voice is to be heard, give it a stream of its own beside the
    /// music's. Only the drivers "automatic" and "shared" can: exclusive
    /// devices and ASIO have one stream, and the compatibility mode stays as
    /// it was. Whatever fails leaves the voice where it is, in the music's.
    fn keep_voice(&self) {
        #[cfg(windows)]
        if let (Some(input), Output::Native(port)) = (&self.input, &self._output) {
            let wanted = self.shared.monitor_on.load(Relaxed) && port.config().driver < 2 && !port.failed();
            let mut voice = input.voice.borrow_mut();
            if !wanted {
                *voice = None;
            } else if let (None, Some(behind)) = (voice.as_ref(), port.behind()) {
                *voice = wasapi::voice::Voice::start(self.shared.clone(), self.output_device.clone(), port.frames(), port.config().modes().2, None, behind.clone());
            }
        }
    }

    /// Latest preview only. These estimates have no path to the scorer.
    pub fn preview_pitch(&self) -> Option<PitchFrame> {
        if self.is_recording() { return None; }
        self.input.as_ref()?.latest.lock().ok()?.take()
    }

    pub fn close_input(&mut self) {
        self.cancel_probe();
        self.shared.recording.store(false, Relaxed);
        let muted = self.shared.preview_muted.load(Relaxed);
        if self.input.is_some() { self.fade_voice(); }
        self.input = None;
        self.shared.offer_ring(None);
        self.shared.preview_muted.store(muted, Relaxed);
    }

    /// Hand-held: have the voice fade out, and its reverb with it, before
    /// the microphone is closed. An output that has stopped is not waited for.
    fn fade_voice(&self) {
        self.shared.preview_muted.store(true, Relaxed);
        for _ in 0..16 {
            if !self.shared.voice_sounds.load(Relaxed) { return; }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Ear monitoring: mix the microphone into the output while it is open.
    /// `gain` is the level of the voice (1 = as picked up, 4 at most), `reverb` how
    /// much of the monitor preset's space is added to it (0..1; see
    /// [`crate::choose_monitor_preset`]). For headphones: through speakers
    /// the microphone hears itself and howls.
    pub fn set_monitor(&self, on: bool, gain: f32, reverb: f32) {
        if on && self.probe_state()==ProbeState::Running {self.cancel_probe();}
        self.shared.monitor_gain.store(gain.clamp(0.0, 4.0).to_bits(), Relaxed);
        self.shared.monitor_reverb.store(reverb.clamp(0.0, 1.0).to_bits(), Relaxed);
        self.shared.monitor_on.store(on, Relaxed);
        self.keep_voice();
    }

    /// Install once per deck on the control thread, before microphone input.
    pub fn install_monitor_guide(&self, track:&ams_dsp::pitch::PitchTrack, key:i32) {
        self.shared.monitor_guide.get_or_init(||live_tune::Guide::from_track(track,key));
    }

    /// Keys and tuning of what this deck plays, once, before microphone
    /// input: what the live correction goes by where no guide is followed.
    pub fn install_monitor_keys(&self, keys:MonitorKeys) {
        self.shared.monitor_key.get_or_init(||keys);
    }

    /// Does not change the take, guide volume, or score inputs.
    pub fn set_monitor_style(&self, style:MonitorStyle, trim_ms:f32) {
        self.shared.monitor_trim_ms.store(trim_ms.to_bits(), Relaxed);
        self.shared.monitor_style.store(style as u32,Relaxed);
    }

    /// Correction on the headphone bus only. Never opens a device.
    pub fn set_monitor_tuning(&self, enabled: bool, strength: f32) {
        let amount = if enabled && strength.is_finite() { strength.clamp(0.0, 1.0) } else { 0.0 };
        self.shared.monitor_tune.store(amount.to_bits(), Relaxed);
    }

    pub fn set_monitor_options(&self, options:MonitorOptions) {
        self.shared.options.store(options.pack(),Relaxed);
    }

    pub fn monitoring(&self) -> bool {
        self.shared.monitor_on.load(Relaxed) && !self.shared.preview_muted.load(Relaxed) && self.input.is_some()
    }

    /// Keep a live mic out of the finished mix without losing its settings.
    pub fn suspend_monitor_for_preview(&self, mute:bool){
        self.shared.preview_muted.store(mute,Relaxed);
    }

    /// How long after singing the voice is heard, as far as the program can
    /// tell: what both devices report buffering plus what waits in between.
    /// Converters and wireless headphones add delay nobody reports.
    pub fn monitor_latency_secs(&self) -> Option<f64> {
        self.monitor_latency_parts().map(|parts| parts.iter().sum())
    }

    /// Estimated seconds for input, monitor queue, tuning and output, the
    /// last until the sound is at the converter as far as the driver says.
    /// This is not [`Deck::latency_secs`], which places takes and against
    /// which people have set their correction: that one leaves out the wait
    /// for the engine and the driver. No stream is started by reading these.
    pub fn monitor_latency_parts(&self) -> Option<[f64;4]> {
        self.input.as_ref()?;
        self.monitoring().then(|| [
            self.shared.in_latency_us.load(Relaxed) as f64 / 1e6,
            if self.shared.synchronous.load(Relaxed){0.0} else { self.shared.queue_us.load(Relaxed) as f64 / 1e6 },
            if self.shared.monitor_tune.load(Relaxed) == 0 { 0.0 }
            else if self.shared.hand_held.load(Relaxed) { self.shared.tune_us.load(Relaxed) as f64 / 1e6 }
            else { MonitorOptions::unpack(self.shared.options.load(Relaxed)).delay() },
            self.monitor_out_secs(),
        ])
    }

    /// From handing the voice over until it is heard.
    fn monitor_out_secs(&self) -> f64 {
        if self.shared.voice_apart.load(Relaxed) { return self.shared.voice_out_us.load(Relaxed) as f64 / 1e6; }
        #[cfg(windows)]
        if let Some(behind) = match &self._output { Output::Native(port) => port.behind(), _ => None } {
            return self.output_latency_secs() + behind.load(Relaxed) as f64 / 1e6;
        }
        self.output_latency_secs()
    }

    /// Times the monitored voice broke up since the microphone opened.
    pub fn monitor_gaps(&self) -> u64 {
        self.shared.monitor_gaps.load(Relaxed)
    }

    /// Times the monitor was turned down because it fed back (headphones
    /// beside the microphone, or speakers). It stays a little lower for a while.
    pub fn monitor_howls(&self) -> u64 {
        self.shared.monitor_howls.load(Relaxed)
    }

    pub fn input_device(&self) -> Option<&str> {
        self.input.as_ref().map(|i| i.device.as_str())
    }

    /// Peak microphone level since the last call (linear, 0..1).
    pub fn input_level(&self) -> f32 {
        f32::from_bits(self.shared.input_peak.swap(0, Relaxed))
    }

    /// Whether the open microphone delivers a voice. Not "faint" or "nothing"
    /// for somebody who has not begun or simply pauses.
    pub fn mic_signal(&self) -> MicSignal {
        if self.input.is_none() { return MicSignal::Unknown; }
        // A stream that delivers no packets at all.
        if self.shared.now_us().saturating_sub(self.shared.signal_us.load(Relaxed)) > 5_000_000 { return MicSignal::Nothing; }
        MicSignal::from_id(self.shared.signal.load(Relaxed))
    }

    /// How long after [`Deck::position_secs`] the sound is actually heard:
    /// the output buffering the audio system reports.
    pub fn output_latency_secs(&self) -> f64 {
        self.shared.out_latency_us.load(Relaxed) as f64 / 1e6
    }

    /// Buffering delay reported by the audio system: output plus input. On a
    /// phone, whose buffers change under way, that of the take in progress or
    /// just finished as a whole: what it is to be placed by.
    pub fn latency_secs(&self) -> f64 {
        let take = self.shared.take_delay_us.load(Relaxed);
        if take > 0 { return take as f64 / 1e6; }
        (self.shared.out_latency_us.load(Relaxed) + self.shared.in_latency_us.load(Relaxed)) as f64 / 1e6
    }

    pub fn is_recording(&self) -> bool {
        self.shared.recording.load(Relaxed) || self.finalizing()
    }

    /// The microphone no longer adds samples but the last block is still in flight.
    pub fn finalizing(&self) -> bool {
        self.input.as_ref().is_some_and(|input| input.finalizing)
    }

    /// Begin keeping microphone audio. Requires [`Deck::open_input`].
    pub fn start_take(&mut self) -> Result<()> {
        self.begin_take(true)
    }

    /// The microphone is open but its stream has stopped (unplugged, its
    /// format changed, the computer slept).
    fn input_failed(&self) -> bool {
        #[cfg(windows)]
        if let Some(InputStream::Windows(s)) = self.input.as_ref().map(|i| &i._stream) {
            return s.failed();
        }
        #[cfg(target_os = "android")]
        match self.input.as_ref().map(|i| &i._stream) {
            Some(InputStream::Default(s)) => return s.failed(),
            Some(InputStream::InStep(s)) => return s.failed.load(Relaxed),
            None => {}
        }
        false
    }

    /// The output or the microphone is gone (a headset pulled out): the deck
    /// is to be opened again, which takes the device there is now.
    #[cfg(target_os = "android")]
    pub fn sound_lost(&self) -> bool {
        matches!(&self._output, Output::Device(s) if s.failed()) || self.input_failed()
    }

    /// Begin a take; `keep` says whether its audio is kept or only its
    /// pitch followed (see [`Deck::start_practice`]).
    fn begin_take(&mut self, keep: bool) -> Result<()> {
        self.cancel_probe();
        #[cfg(windows)]
        if matches!(self._output, Output::Detached) || matches!(&self._output, Output::Native(port) if port.failed()) {
            return Err(Error::Device("output unavailable".into()));
        }
        if self.input_failed() {
            // Without this a whole song could be sung into a stream that
            // delivers nothing, and end with no take and no word of why.
            return Err(Error::Device("the microphone has stopped; choose it again or reconnect it".into()));
        }
        if keep && self.loop_span().is_some() {
            return Err(Error::Invalid("a take is one pass through the song; round a loop, practise without keeping audio".into()));
        }
        if self.is_recording() {
            return Err(Error::Invalid("finish the current take before starting another".into()));
        }
        let input = self.input.as_mut().ok_or_else(|| Error::Device("the microphone is not open".into()))?;
        // A cancelled practice run can still own the ring. Never let a late
        // block spill into a subsequent take or read its new keep flag.
        if input.worker.pending.is_some() {
            input.worker.finish(Duration::from_millis(80))?;
        }
        if input.worker.worker.as_ref().is_none_or(|w| w.is_finished()) {
            return Err(Error::Device("capture worker is unavailable".into()));
        }
        self.shared.practice.keep.store(keep, Relaxed);
        input.take.lock().unwrap().clear();
        input.reference.lock().unwrap().clear();
        *input.lately.lock().unwrap() = Lately::default();
        input.cues.lock().unwrap().clear();
        while input.pitches.try_recv().is_ok() {}
        self.shared.dropped.store(0, Relaxed);
        self.shared.take_start_frame.store(NONE, Relaxed);
        self.shared.take_delay_us.store(0, Relaxed);
        self.shared.last_render_us.store(self.shared.now_us(), Relaxed);
        self.shared.capture_until_us.store(NONE, SeqCst);
        self.shared.take_generation.fetch_add(1, Relaxed);
        self.shared.recording.store(true, SeqCst);
        Ok(())
    }

    /// Stop the take and hand it over. `None` if nothing was recorded.
    /// On timeout the caller must retry. No buffers move until all are ready.
    pub fn stop_take(&mut self) -> Result<Option<Take>> {
        let was_recording = self.shared.recording.swap(false, SeqCst);
        let Some(input) = self.input.as_mut() else { return Ok(None) };
        if !was_recording && !input.finalizing {
            return Ok(None);
        }
        let wait = if input.finalizing { Duration::ZERO } else { Duration::from_millis(80) };
        let drained = input.worker.finish(wait);
        input.finalizing = input.worker.pending.is_some();
        drained?;
        let samples = std::mem::take(&mut *input.take.lock().unwrap());
        let start = self.shared.take_start_frame.load(Relaxed);
        if samples.is_empty() || start == NONE {
            return Ok(None);
        }
        let reference = std::mem::take(&mut *input.reference.lock().unwrap());
        let cues = std::mem::take(&mut *input.cues.lock().unwrap());
        Ok(Some(Take {
            sample_rate: input.rate,
            samples,
            reference,
            cues,
            song_start_secs: start as f64 / self.shared.rate as f64 * self.tempo(),
            latency_secs: self.latency_secs(),
            dropped_samples: self.shared.dropped.load(Relaxed),
        }))
    }

    /// Only for an explicitly cancelled take or pitch-only practice.
    pub fn discard_take(&mut self) {
        let _ = self.stop_take();
        if let Some(input) = self.input.as_mut() {
            input.finalizing = false;
            *input.lately.lock().unwrap() = Lately::default();
        }
    }

    /// Song position (seconds) at which the take in progress began, once the
    /// first audio has arrived.
    pub fn take_song_start_secs(&self) -> Option<f64> {
        let start = self.shared.take_start_frame.load(Relaxed);
        (start != NONE).then(|| start as f64 / self.shared.rate as f64 * self.tempo())
    }

    /// The take in progress from `from_secs` into it on, and what the
    /// speakers played then, both mono at the returned rate. `None` in
    /// practice, which keeps no audio, and before anything has arrived.
    pub fn take_since(&self, from_secs: f64) -> Option<(u32, Vec<f32>, Vec<f32>)> {
        let input = self.input.as_ref().filter(|_| self.shared.practice.keep.load(Relaxed))?;
        let (mic, played) = both_since(&input.take, &input.reference, (from_secs.max(0.0) * input.rate as f64).round() as usize)?;
        Some((input.rate, mic, played))
    }

    /// At most the last `secs` of the practice in progress. `None` in a take
    /// (see [`Deck::take_since`]) and before anything has arrived.
    pub fn heard_lately(&self, secs: f64) -> Option<Heard> {
        let input = self.input.as_ref().filter(|_| !self.shared.practice.keep.load(Relaxed))?;
        let lately = input.lately.lock().unwrap();
        lately.last(secs, input.rate)
    }

    /// Pitch estimates of the take in progress that arrived since last call.
    pub fn poll_pitch(&self, out: &mut Vec<LivePitch>) {
        if let Some(input) = &self.input {
            out.extend(input.pitches.try_iter());
        }
    }

    /// A device error reported by either stream, if any (cleared on read).
    pub fn take_error(&self) -> Option<String> {
        #[cfg(windows)]
        if let Output::Native(p)=&self._output {
            let lost=p.failed() || matches!(self.input.as_ref().map(|i|&i._stream),Some(InputStream::Windows(s)) if s.failed());
            if lost && !self.notified.swap(true,Relaxed){return Some("Audio device disconnected".into())}
        }
        self.shared.error.lock().unwrap().take()
    }
}

fn report(shared: &Shared, e: impl std::fmt::Display) {
    if let Ok(mut slot) = shared.error.try_lock() {
        *slot = Some(e.to_string());
    }
}

fn build_output<T>(device: &cpal::Device, config: &cpal::StreamConfig, shared: Arc<Shared>) -> Result<cpal::Stream>
where
    T: SizedSample + FromSample<f32>,
{
    let channels = config.channels as usize;
    let errors = shared.clone();
    let mut seat = Seat::new(shared);
    device
        .build_output_stream(
            config,
            move |data: &mut [T], info: &cpal::OutputCallbackInfo| {
                let ts = info.timestamp();
                if let Some(ahead) = ts.playback.duration_since(&ts.callback) {
                    seat.shared.out_latency_us.store(ahead.as_micros() as u64, Relaxed);
                }
                #[cfg(target_os = "android")]
                seat.shared.hear_in_step();
                seat.render(data, channels);
            },
            move |e| report(&errors, e),
            None,
        )
        .map_err(dev_err)
}

fn build_input<T>(device: &cpal::Device, config: &cpal::StreamConfig, mut microphone: Microphone) -> Result<cpal::Stream>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let channels = config.channels as usize;
    let errors = microphone.shared.clone();
    // Usual blocks go through in one piece.
    let mut samples = vec![0.0f32; channels.max(1) * 16384];
    device
        .build_input_stream(
            config,
            move |data: &[T], info: &cpal::InputCallbackInfo| {
                let ts = info.timestamp();
                if let Some(behind) = ts.callback.duration_since(&ts.capture) {
                    microphone.shared.in_latency_us.store(behind.as_micros() as u64, Relaxed);
                }
                for part in data.chunks(samples.len()) {
                    let heard = &mut samples[..part.len()];
                    for (y, x) in heard.iter_mut().zip(part) { *y = f32::from_sample(*x); }
                    microphone.hear(heard, channels);
                }
            },
            move |e| report(&errors, e),
            None,
        )
        .map_err(dev_err)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn take_headphones_and_pitch_get_the_same_voice_from_an_upside_down_channel() {
        let s = Arc::new(Shared::new(vec![], 48_000));
        s.monitor_on.store(true, Relaxed);
        let ((ring, mut take), (voice, mut ears), (preview, mut pitch)) = (RingBuffer::new(48_000), RingBuffer::new(48_000), RingBuffer::new(48_000));
        let mut mic = Microphone::new(s.clone(), ring, voice, preview, Wake::default(), 48_000);
        let sung = sine(48_000, 220., 0, 24_000);
        for (i, block) in sung.chunks(480).enumerate() {
            if i == 20 { s.recording.store(true, SeqCst); }
            let mut both: Vec<f32> = block.iter().flat_map(|v| [*v, -*v]).collect();
            mic.hear(&mut both, 2);
        }
        let all = |c: &mut Consumer<f32>| std::iter::from_fn(|| c.pop().ok()).collect::<Vec<f32>>();
        let (take, ears, pitch) = (all(&mut take), all(&mut ears), all(&mut pitch));
        assert_eq!((take.len(), ears.len(), pitch.len()), (30 * 480, 50 * 480, 20 * 480));
        assert_eq!(take, ears[20 * 480..]);
        assert_eq!(pitch, ears[..20 * 480]);
        for (a, b) in take.iter().zip(&sung[20 * 480..]) { assert!((a - b).abs() < 1e-5, "{a} {b}"); }
        assert!(f32::from_bits(s.input_peak.load(Relaxed)) > 0.1);
    }

    #[cfg(windows)]
    #[test]
    fn the_unprocessed_ways_are_off_by_default_and_only_for_shared_drivers() {
        use wasapi::Mode::*;
        let modes = |driver, way| AudioConfig { driver, way, ..Default::default() }.modes();
        assert_eq!(AudioConfig::default().modes(), (Shared, Shared, false));
        assert_eq!([1, 2, 3, 4].map(|way| modes(0, way)), [(Shared, Raw, false), (Shared, Raw, true), (Shared, Exclusive, false), (Shared, Exclusive, true)]);
        assert_eq!((modes(2, 2), modes(4, 2)), ((Exclusive, Exclusive, false), (Shared, Shared, false)));
        assert_eq!(modes(1, 9), (Shared, Shared, false));
    }

    #[cfg(windows)]
    #[test]
    fn exclusive_output_swap_releases_before_open_and_rolls_back() {
        let config = |driver, frames| AudioConfig { driver, frames, ..Default::default() };
        let exclusive = config(2, 128);
        assert!(release_first(&exclusive, &config(1, 128), true, true));
        assert!(release_first(&config(4, 0), &exclusive, true, true));
        assert!(release_first(&exclusive, &config(2, 256), true, true));
        assert!(release_first(&config(3, 64), &config(3, 128), false, true));
        assert!(!release_first(&exclusive, &exclusive, true, true));
        assert!(!release_first(&exclusive, &config(1, 128), false, true));
        let mut slot = Some(Arc::new(1));
        let old = Arc::downgrade(slot.as_ref().unwrap());
        let failed = swap_endpoint(&mut slot, None, || {
            assert!(old.upgrade().is_none());
            Err::<(), _>(Error::Device("busy".into()))
        }, || Ok(Some(Arc::new(1))));
        assert!(failed.is_err());
        assert_eq!(slot.as_deref(), Some(&1));
        assert_eq!(swap_endpoint(&mut slot, None, || Ok(2), || panic!("unexpected rollback")).unwrap(), 2);
        assert!(slot.is_none());
    }
    use ams_dsp::pitch::hz_to_midi;

    /// A monitoring ring nobody listens to, for tests about recording.
    fn unheard() -> Producer<f32> {
        RingBuffer::<f32>::new(16).0
    }

    /// A deck with a microphone at `in_rate` being monitored, driven by
    /// hand: the shared state, both ends of the ring and the output's half.
    fn monitored(tracks: Vec<DeckTrack>, out_rate: u32, in_rate: u32) -> (Shared, Producer<f32>, MonitorOut) {
        let shared = Shared::new(tracks, out_rate);
        let (voice, heard) = RingBuffer::<f32>::new(in_rate as usize / 2);
        *shared.monitor_feed.lock().unwrap() = Some((heard, in_rate));
        shared.monitor_generation.fetch_add(1, Relaxed);
        shared.monitor_on.store(true, Relaxed);
        // Dry, whatever another test chooses for the program meanwhile.
        shared.monitor_preset.store(0, Relaxed);
        (shared, voice, MonitorOut::new(out_rate))
    }

    fn sine(rate: u32, hz: f32, from: usize, n: usize) -> Vec<f32> {
        (from..from + n).map(|i| 0.5 * (std::f32::consts::TAU * hz * i as f32 / rate as f32).sin()).collect()
    }

    fn level(x: &[f32]) -> f32 {
        (x.iter().map(|s| s * s).sum::<f32>() / x.len().max(1) as f32).sqrt()
    }

    #[test]
    fn professional_audition_does_not_mix_live_mic_or_replay_its_tail() {
        let (shared,mut voice,mut monitor)=monitored(vec![],48000,48000);
        let mut ring=unheard();
        let mut out=[0f32;960];
        for block in 0..15 {
            shared.preview_muted.store((5..10).contains(&block),Relaxed);
            shared.capture(&[if block<10 {0.3f32}else{0.};480],1,&mut ring,&mut voice);
            shared.render(&mut out,2,&mut monitor);
            if block==4 {assert!(level(&out)>0.20);}
            if block>=5 {assert_eq!(level(&out),0.);}
        }
        assert!(shared.monitor_on.load(Relaxed));
    }

    #[test]
    fn the_voice_is_heard_in_both_ears_while_paused_and_over_the_music() {
        let (shared, mut voice, mut monitor) = monitored(vec![track(48_000, 0.0, 0.0, 0.0)], 48_000, 48_000);
        let mut ring = unheard();
        let mut heard = Vec::new();
        // Ten milliseconds at a time, as devices deliver: in, then out.
        for block in 0..100 {
            shared.capture(&sine(48_000, 440.0, block * 480, 480), 1, &mut ring, &mut voice);
            let mut out = [0.0f32; 960];
            shared.render(&mut out, 2, &mut monitor);
            heard.extend_from_slice(&out);
        }
        let left: Vec<f32> = heard.chunks(2).map(|f| f[0]).collect();
        assert!(heard.chunks(2).all(|f| f[0] == f[1]), "the voice sits in the middle");
        // After it settles: the tone at the level it was sung, unbroken.
        let settled = &left[24_000..];
        assert!((level(settled) - 0.5 / 2f32.sqrt()).abs() < 0.01, "level {}", level(settled));
        assert_eq!(shared.monitor_gaps.load(Relaxed), 0);
        let jumps = settled.windows(2).filter(|w| (w[1] - w[0]).abs() > 0.05).count();
        assert_eq!(jumps, 0, "no clicks: a 440 Hz tone moves 0.03 a sample at most");
        // Paused all along: the song did not move.
        assert_eq!(shared.position.load(Relaxed), 0);
        // What waits to be heard: about one input block plus the margin.
        let waiting = shared.monitor_fill.load(Relaxed) as f32 / 16.0;
        assert!((200.0..1200.0).contains(&waiting), "{waiting} samples waiting");

        // Volume and off.
        shared.monitor_gain.store(0.5f32.to_bits(), Relaxed);
        let mut quiet = Vec::new();
        for block in 100..120 {
            shared.capture(&sine(48_000, 440.0, block * 480, 480), 1, &mut ring, &mut voice);
            let mut out = [0.0f32; 960];
            shared.render(&mut out, 2, &mut monitor);
            quiet.extend(out.chunks(2).map(|f| f[0]));
        }
        assert!((level(&quiet) - 0.25 / 2f32.sqrt()).abs() < 0.01);
        shared.monitor_on.store(false, Relaxed);
        shared.capture(&sine(48_000, 440.0, 0, 480), 1, &mut ring, &mut voice);
        let mut out = [1.0f32; 960];
        shared.render(&mut out, 2, &mut monitor);
        assert_eq!(out, [0.0; 960], "off and paused: silence");
    }

    #[test]
    fn the_voice_keeps_its_pitch_between_devices_at_different_rates() {
        // Microphone at 44.1 kHz, headphones at 48 kHz.
        let (shared, mut voice, mut monitor) = monitored(vec![], 48_000, 44_100);
        let mut ring = unheard();
        let mut heard = Vec::new();
        for block in 0..200 {
            shared.capture(&sine(44_100, 440.0, block * 441, 441), 1, &mut ring, &mut voice);
            let mut out = [0.0f32; 960];
            shared.render(&mut out, 2, &mut monitor);
            heard.extend(out.chunks(2).map(|f| f[0]));
        }
        let settled = &heard[48_000..];
        let track = ams_dsp::pitch::track_pitch(settled, 48_000, HOP_SECS).unwrap();
        let voiced: Vec<f32> = track.midi.iter().copied().filter(|m| *m > 0.0).collect();
        let mean = voiced.iter().sum::<f32>() / voiced.len() as f32;
        assert!((mean - hz_to_midi(440.0)).abs() < 0.1, "heard at midi {mean}");
        assert_eq!(shared.monitor_gaps.load(Relaxed), 0);
    }

    #[test]
    fn asymmetric_monitor_periods_are_continuous() {
        let mut failures = 0;
        for (rate, input, output) in [
            (48_000u32, 480usize, 480usize), (48_000, 480, 128),
            (48_000, 384, 480), (48_000, 480, 384),
            (48_000, 256, 480), (48_000, 480, 441),
            (44_100, 256, 480), (44_100, 441, 128),
            (48_000, 128, 480), (48_000, 96, 96),
        ] {
            let (s, mut tx, mut mon) = monitored(vec![], 48_000, rate);
            let mut ring = unheard();
            let mut out = vec![0.0f32; output * 2];
            let mut sent = 0;
            let mut silent = 0;
            // Deliver at the end of each input packet, including different
            // phases of two clocks with incommensurate callback periods.
            for tick in (0..48_000 * 8).step_by(output) {
                s.set_test_clock(tick as f64 / 48_000.);
                while (sent + input) * 48_000 <= tick * rate as usize {
                    s.capture(&sine(rate, 220., sent, input), 1, &mut ring, &mut tx);
                    sent += input;
                }
                s.render(&mut out, 2, &mut mon);
                if tick >= 4800 && level(&out) < 0.02 { silent += 1; }
            }
            let gaps = s.monitor_gaps.load(Relaxed);
            let fill = s.monitor_fill.load(Relaxed) as f32 / 16.;
            eprintln!("duplex {rate} {input}/{output} gaps={gaps} silent={silent} fill={fill:.1}");
            if gaps != 0 || silent != 0 || fill > rate as f32 * 0.025 { failures += 1; }
        }
        assert_eq!(failures, 0);
    }

    #[test]
    fn monitor_backlog_recovers_after_large_callback_and_guards_against_dropouts() {
        let s = Shared::new(vec![], 48_000);
        s.observe_input_block(480);
        assert_eq!(s.monitor_target(48_000, 480), 552);
        s.observe_input_block(2400);
        for _ in 0..64 { s.observe_input_block(480); }
        assert_eq!(s.monitor_target(48_000, 480), 552);
        s.monitor_gaps.store(1, Relaxed);
        s.guard_frames.store(48_000 * 6, Relaxed);
        assert_eq!(s.monitor_target(48_000, 480), 672);
        assert_eq!(s.monitor_target(48_000, 960), 1152);
        s.guard_frames.store(72_000,Relaxed);
        assert_eq!(s.monitor_target(48_000,480),612);
        s.guard_frames.store(0,Relaxed);
        assert_eq!(s.monitor_target(48_000,480),552);
        assert_eq!(s.monitor_gaps.load(Relaxed),1);
    }

    #[test]
    fn capture_packet_is_not_charged_twice_and_callback_phase_counts() {
        assert_eq!(Shared::extra_queue_us(480,480,0,48_000),0);
        assert_eq!(Shared::extra_queue_us(552,480,3700,48_000),5200);
        assert_eq!(Shared::extra_queue_us(240,480,8000,48_000),3000);
        assert_eq!(Shared::extra_queue_us(882,441,200,44_100),10200);
    }

    #[test]
    fn clocks_that_drift_apart_do_not_pile_up_delay_or_break_the_voice() {
        // The microphone runs 0.3% fast: 4,814 samples for every 4,800 the
        // output plays. Without steering, the backlog would grow by 140
        // samples a second.
        let (shared, mut voice, mut monitor) = monitored(vec![], 48_000, 48_000);
        let mut ring = unheard();
        let mut sent = 0usize;
        for block in 0..3_000 {
            let n = if block % 10 < 7 { 481 } else { 482 };
            shared.set_test_clock(block as f64 * 0.01);
            shared.capture(&sine(48_000, 220.0, sent, n), 1, &mut ring, &mut voice);
            sent += n;
            let mut out = [0.0f32; 960];
            shared.render(&mut out, 2, &mut monitor);
        }
        let waiting = shared.monitor_fill.load(Relaxed) as f32 / 16.0;
        assert!(waiting < 2_000.0, "{waiting} samples waiting after 30 s");
        assert_eq!(shared.monitor_gaps.load(Relaxed), 0);
    }

    #[test]
    fn a_stalled_output_skips_to_the_newest_voice_and_a_dry_ring_recovers() {
        let (shared, mut voice, mut monitor) = monitored(vec![], 48_000, 48_000);
        let mut ring = unheard();
        // Ten milliseconds a block, whichever of the two is there.
        let time = std::cell::Cell::new(0.0);
        let pass = |shared: &Shared| { time.set(time.get() + 0.01); shared.set_test_clock(time.get()); };
        let run = |shared: &Shared, voice: &mut Producer<f32>, monitor: &mut MonitorOut, ring: &mut Producer<f32>, blocks: usize| {
            for block in 0..blocks {
                pass(shared);
                shared.capture(&sine(48_000, 330.0, block * 480, 480), 1, ring, voice);
                let mut out = [0.0f32; 960];
                shared.render(&mut out, 2, monitor);
            }
        };
        run(&shared, &mut voice, &mut monitor, &mut ring, 50);
        // The output stalls for 300 ms while the microphone keeps going.
        for block in 0..30 {
            pass(&shared);
            shared.capture(&sine(48_000, 330.0, block * 480, 480), 1, &mut ring, &mut voice);
        }
        let mut out = [0.0f32; 960];
        shared.render(&mut out, 2, &mut monitor);
        let waiting = monitor.feed.as_ref().unwrap().slots();
        assert!(waiting < 1_500, "the backlog was dropped, {waiting} left");
        // The microphone stalls: the voice stops, counts one gap, and comes
        // back once audio arrives again.
        for _ in 0..5 {
            pass(&shared);
            shared.render(&mut out, 2, &mut monitor);
        }
        assert_eq!(shared.monitor_gaps.load(Relaxed), 1);
        assert_eq!(out, [0.0; 960]);
        assert_eq!(shared.monitor_target(48_000,480),672);
        run(&shared, &mut voice, &mut monitor, &mut ring, 20);
        let mut out = [0.0f32; 960];
        shared.capture(&sine(48_000, 330.0, 0, 480), 1, &mut ring, &mut voice);
        shared.render(&mut out, 2, &mut monitor);
        assert!(level(&out) > 0.2, "the voice is back");
        assert_eq!(shared.monitor_gaps.load(Relaxed), 1);
    }

    #[test]
    fn reverb_adds_a_tail_that_dies_away_and_monitoring_does_not_touch_the_take() {
        let (shared, mut voice, mut monitor) = monitored(vec![], 48_000, 48_000);
        shared.monitor_reverb.store(0.6f32.to_bits(), Relaxed);
        shared.recording.store(true, Relaxed);
        let (mut ring, mut taken) = RingBuffer::<f32>::new(48_000);
        let mut heard = Vec::new();
        for block in 0..150 {
            // A quarter of a second of tone, then silence.
            let input = if block < 25 { sine(48_000, 440.0, block * 480, 480) } else { vec![0.0; 480] };
            shared.capture(&input, 1, &mut ring, &mut voice);
            let mut out = [0.0f32; 960];
            shared.render(&mut out, 2, &mut monitor);
            heard.extend(out.chunks(2).map(|f| f[0]));
        }
        let just_after = level(&heard[14_400..16_800]);
        let later = level(&heard[40_000..48_000]);
        let end = level(&heard[66_000..]);
        assert!(just_after > 0.01, "a tail right after the tone stops: {just_after}");
        assert!(later < just_after * 0.2 && end < 1e-3, "and it dies away: {later}, {end}");
        // The take holds the dry voice, sample for sample.
        let mut recorded = Vec::new();
        while let Ok(s) = taken.pop() {
            recorded.push(s);
        }
        assert_eq!(recorded[..12_000], sine(48_000, 440.0, 0, 12_000)[..]);
    }

    #[test]
    fn switching_monitor_presets_while_singing_does_not_click() {
        // A steady low note, heard with plenty of ambience. Every half
        // second the preset changes, through all of them and back to dry;
        // then it changes every block (10 ms) for a while, so that switches
        // come while earlier ones are still fading and ringing out.
        let (shared, mut voice, mut monitor) = monitored(vec![], 48_000, 48_000);
        shared.monitor_reverb.store(0.8f32.to_bits(), Relaxed);
        let mut ring = unheard();
        let order = [1usize, 2, 3, 4, 0, 3, 1, 4, 2, 0];
        let (settle, rapid) = (50usize, 40usize);
        let mut left = Vec::new();
        let mut right = Vec::new();
        let mut switches = Vec::new();
        let blocks = settle * (order.len() + 1) + rapid + settle;
        for block in 0..blocks {
            let at = block / settle;
            if block % settle == 0 && (1..=order.len()).contains(&at) {
                shared.monitor_preset.store(order[at - 1] as u32, Relaxed);
                switches.push(left.len());
            }
            let rapid_from = settle * (order.len() + 1);
            if (rapid_from..rapid_from + rapid).contains(&block) {
                shared.monitor_preset.store(((block * 3) % monitor_fx::MONITOR_PRESETS.len()) as u32, Relaxed);
            }
            shared.capture(&sine(48_000, 110.0, block * 480, 480), 1, &mut ring, &mut voice);
            let mut out = [0.0f32; 960];
            shared.render(&mut out, 2, &mut monitor);
            left.extend(out.chunks(2).map(|f| f[0]));
            right.extend(out.chunks(2).map(|f| f[1]));
        }
        assert_eq!(shared.monitor_gaps.load(Relaxed), 0);
        // The largest step from one sample to the next in either ear.
        let jump = |from: usize, to: usize| {
            [&left, &right].iter().flat_map(|x| x[from..to].windows(2).map(|w| (w[1] - w[0]).abs())).fold(0.0f32, f32::max)
        };
        let window = 9_600; // 200 ms
        let mut steadiest = 0.0f32;
        for (i, at) in switches.iter().enumerate() {
            let next = switches.get(i + 1).copied().unwrap_or(at + settle * 480);
            let before = jump(at - window, *at);
            let after = jump(next - window, next);
            let switching = jump(*at - 1, at + window);
            steadiest = steadiest.max(before).max(after);
            println!("switch to {}: largest step {switching:.5}, steady {before:.5} before, {after:.5} after", order[i]);
            assert!(switching <= 1.5 * before.max(after), "a click switching to preset {}: {switching} against {before} / {after}", order[i]);
        }
        let rapid_at = settle * (order.len() + 1) * 480;
        let busy = jump(rapid_at - 1, rapid_at + (rapid + settle / 2) * 480);
        println!("switching every 10 ms: largest step {busy:.5}, steady at most {steadiest:.5}");
        assert!(busy <= 1.5 * steadiest, "a click switching quickly: {busy} against {steadiest}");
        // A hard cut from one preset to another would step by about the
        // note's whole size; the steady note's own steps are far smaller.
        assert!(steadiest < 0.03, "{steadiest}");
    }

    fn track(frames: usize, left: f32, right: f32, gain: f32) -> DeckTrack {
        let samples = (0..frames).flat_map(|i| [left + i as f32, right - i as f32]).collect();
        DeckTrack { name: String::new(), samples: Arc::new(samples), gain }
    }

    #[test]
    fn switching_guide_during_a_take_never_prints_the_guide_to_the_take() {
        let stem = |v| DeckTrack { name: String::new(), samples: Arc::new(vec![v; 3840]), gain: 1.0 };
        let shared = Shared::new(vec![stem(0.125), stem(0.5)], 48_000);
        shared.playing.store(true, Relaxed);
        shared.recording.store(true, Relaxed);
        let (mut ring, mut recorded) = RingBuffer::<f32>::new(2048);
        let mut monitor = MonitorOut::new(48_000);
        for (i, volume) in [0.0f32, 0.5, 1.0, 0.0].into_iter().enumerate() {
            shared.tracks[1].1.store(volume.to_bits(), Relaxed);
            let mut out = [0.0f32; 960];
            shared.render(&mut out, 2, &mut monitor);
            assert!(out.iter().all(|v| *v == 0.125 + volume * 0.5));
            let mic = sine(48_000, 330.0, i * 480, 480);
            shared.capture(&mic, 1, &mut ring, &mut unheard());
            for sample in mic { assert_eq!(recorded.pop().ok(), Some(sample)); }
        }
    }

    #[test]
    fn mic_preview_is_never_saved_or_scored() {
        let rate = 48_000;
        let shared = Arc::new(Shared::new(vec![], rate));
        let (_tx, ring) = RingBuffer::new(1024);
        let (mut preview, listen) = RingBuffer::new(8192);
        let take = Arc::new(Mutex::new(Vec::new()));
        let latest = Arc::new(Mutex::new(None));
        let (tx, rx) = channel();
        let mut capture = Capture::new(shared, ring, rate, take.clone(), tx).unwrap();
        capture.preview = Some(Preview { ring: listen, stream: PitchStream::new(rate, HOP_SECS).unwrap(),
            latest: latest.clone(), echo: echo::Guard::default(), reset: false });
        for x in sine(rate, 330., 0, 8000) { preview.push(x).unwrap(); }
        assert!(capture.step());
        let hz = latest.lock().unwrap().unwrap().f0;
        assert!((hz-330.).abs() < 1., "got {hz}");
        assert!(take.lock().unwrap().is_empty() && rx.try_recv().is_err());
        assert!(is_playback_input("Stereo Mix (Realtek)"));
        assert!(is_playback_input("立体声混音"));
        assert!(!is_playback_input("Microphone Array (Realtek)"));
    }

    #[test]
    fn echo_only_never_replaces_a_take_and_voice_survives_guide_switches() {
        let rate = 16_000u32;
        let n = rate as usize * 6;
        let create = |hz: f32, step: f32| {
            let samples = (0..n).flat_map(|i| {
                let t = i as f32 / rate as f32;
                let freq = hz + (t*3.).floor().rem_euclid(5.) * step;
                let x = 0.18 * (std::f32::consts::TAU * freq * t).sin() +
                    0.08 * (std::f32::consts::TAU * (freq*1.67) * t).sin();
                [x,x]
            }).collect();
            DeckTrack { name: String::new(), samples: Arc::new(samples), gain: 1. }
        };
        for singer in [false,true] {
            let shared = Arc::new(Shared::new(vec![create(158.,11.),create(271.,13.)],rate));
            let (mut tx, ring) = RingBuffer::new(8192);
            let take = Arc::new(Mutex::new(Vec::new()));
            let (pitch, rx) = channel();
            let mut capture = Capture::new(shared.clone(),ring,rate,take.clone(),pitch).unwrap();
            let mut monitor = MonitorOut::new(rate);
            let mut ear = unheard();
            shared.recording.store(true,Relaxed);
            shared.playing.store(true,Relaxed);
            let mut played = vec![0.; rate as usize * 55/1000];
            let mut vocal = Vec::new();
            for frame in 0..600 {
                shared.tracks[1].1.store(if (150..450).contains(&frame) { 0.6f32 } else { 0. }.to_bits(), Relaxed);
                let mut out = [0.0f32;320];
                shared.render(&mut out,2,&mut monitor);
                played.extend(out.iter().step_by(2).copied());
                let mic: Vec<f32> = (frame*160..(frame+1)*160).map(|i|{
                    let t = i as f32 / rate as f32;
                    let voice = if singer { 0.24*(std::f32::consts::TAU*382.*t + 0.6*(t*20.).sin()).sin() } else { 0. };
                    vocal.push(voice);
                    voice + played[i]*0.55
                }).collect();
                shared.capture(&mic,1,&mut tx,&mut ear);
                while capture.step() {}
            }
            let mut take = Take { cues:vec![], samples: take.lock().unwrap().clone(), reference: capture.reference.lock().unwrap().clone(),
                sample_rate: rate, song_start_secs: 0., latency_secs: 0., dropped_samples: 0 };
            let voiced = rx.try_iter().filter(|x| x.take_secs > 0.3 && x.frame.f0 > 0. && x.frame.confidence >= 0.75 && x.frame.rms >= 0.0015).count();
            let power = |data: &[f32]| data.iter().zip(&vocal).map(|(a,b)| (a-b)*(a-b)).sum::<f32>();
            let before = power(&take.samples);
            let kept = take.isolate();
            let ratio = power(&take.samples)/before;
            eprintln!("singer={singer} voiced={voiced} kept={kept} residual ratio={ratio}");
            assert_eq!(kept,singer);
            if singer { assert!(voiced > 300 && ratio < 0.15); }
            else { assert!(voiced < 25 && ratio < 1e-5); }
        }
    }

    #[test]
    fn mixes_tracks_with_gains_and_keeps_position() {
        // Left channel of track A counts 0,1,2..; of track B 1000,1001,..
        let shared = Shared::new(vec![track(10, 0.0, 0.0, 1.0), track(6, 1000.0, 0.0, 0.5)], 48_000);
        assert_eq!(shared.frames, 10);
        let mut out = [9.0f32; 8];
        shared.render(&mut out, 2, &mut MonitorOut::new(48_000));
        assert_eq!(out, [0.0; 8], "paused: silence, and the position does not move");
        assert_eq!(shared.position.load(Relaxed), 0);

        shared.playing.store(true, Relaxed);
        shared.render(&mut out, 2, &mut MonitorOut::new(48_000));
        assert_eq!(out, [500.0, -0.0, 501.5, -1.5, 503.0, -3.0, 504.5, -4.5]);
        // Next block continues; track B ends after frame 5.
        shared.render(&mut out, 2, &mut MonitorOut::new(48_000));
        assert_eq!(out, [506.0, -6.0, 507.5, -7.5, 6.0, -6.0, 7.0, -7.0]);
        // Runs off the end: remaining frames, then silence, and it stops.
        shared.render(&mut out, 2, &mut MonitorOut::new(48_000));
        assert_eq!(out, [8.0, -8.0, 9.0, -9.0, 0.0, 0.0, 0.0, 0.0]);
        assert!(shared.ended.load(Relaxed) && !shared.playing.load(Relaxed));
    }

    #[test]
    fn each_track_reports_the_level_it_sent_out() {
        let tone = |amp: f32, gain: f32| DeckTrack { name: String::new(), samples: Arc::new((0..96).map(|i| if i % 4 < 2 { amp } else { -amp }).collect()), gain };
        let shared = Shared::new(vec![tone(0.8, 0.5), tone(0.25, 1.0)], 48_000);
        let read = |i: usize| f32::from_bits(shared.track_peaks[i].swap(0, Relaxed));
        let mut out = [0.0f32; 32];
        shared.render(&mut out, 2, &mut MonitorOut::new(48_000));
        assert_eq!((read(0), read(1)), (0.0, 0.0), "paused: nothing is sent");
        shared.playing.store(true, Relaxed);
        shared.render(&mut out, 2, &mut MonitorOut::new(48_000));
        assert!((read(0) - 0.4).abs() < 1e-6 && (read(1) - 0.25).abs() < 1e-6, "after the gain");
        assert_eq!(read(0), 0.0, "reading starts the next measurement");
        // The gain moves: so does the level.
        shared.tracks[0].1.store(0.0f32.to_bits(), Relaxed);
        shared.render(&mut out, 2, &mut MonitorOut::new(48_000));
        assert_eq!(read(0), 0.0);
        assert!((read(1) - 0.25).abs() < 1e-6);
    }

    #[test]
    fn seeking_changing_gain_and_other_channel_counts() {
        let shared = Shared::new(vec![track(100, 0.0, 0.0, 1.0)], 48_000);
        shared.playing.store(true, Relaxed);
        shared.seek_to.store(50, Relaxed);
        shared.tracks[0].1.store(2.0f32.to_bits(), Relaxed);
        let mut mono = [0.0f32; 2];
        shared.render(&mut mono, 1, &mut MonitorOut::new(48_000));
        assert_eq!(mono, [0.0, 0.0], "L = 2*50, R = -2*50 -> mono mix 0");
        let mut surround = [7.0f32; 12];
        shared.render(&mut surround, 6, &mut MonitorOut::new(48_000));
        assert_eq!(surround, [104.0, -104.0, 0.0, 0.0, 0.0, 0.0, 106.0, -106.0, 0.0, 0.0, 0.0, 0.0]);
        let mut ints = [0i16; 2];
        shared.seek_to.store(0, Relaxed);
        shared.tracks[0].1.store(0.0f32.to_bits(), Relaxed);
        shared.render(&mut ints, 2, &mut MonitorOut::new(48_000));
        assert_eq!(ints, [0, 0]);
    }

    #[test]
    fn live_tuning_changes_only_headphones_not_the_take_or_score() {
        check_headphone_pitch(451., MonitorStyle::Natural, false, 440.);
        check_headphone_pitch(451., MonitorStyle::Tight, false, 440.);
        check_headphone_pitch(455.5, MonitorStyle::Guide, true, 440.);
        check_headphone_pitch(455.5, MonitorStyle::Guide, false, 455.5);
    }

    fn check_headphone_pitch(hz:f32, style:MonitorStyle, playing:bool, expected:f32) {
        let rate=48000;
        let (shared,mut voice,mut monitor)=monitored(vec![track(144000,0.,0.,0.)],rate,rate);
        let shared=Arc::new(shared);
        let (mut ring,reader)=RingBuffer::<f32>::new(8192);
        let take=Arc::new(Mutex::new(Vec::new()));
        let (tx,rx)=channel();
        let mut capture=Capture::new(shared.clone(),reader,rate,take.clone(),tx).unwrap();
        let input=sine(rate,hz,0,96000);
        // Original A-flat shifted up once, sung one octave higher. No guide audio in the mix.
        let reference=ams_dsp::pitch::PitchTrack {
            hop_secs: 0.01, offset_secs: 0., midi: vec![56.;301], confidence: vec![1.;301],
        };
        shared.monitor_guide.get_or_init(||live_tune::Guide::from_track(&reference,1));
        shared.monitor_style.store(style as u32,Relaxed);
        shared.options.store(MonitorOptions{dual:true,..Default::default()}.pack(),Relaxed);
        shared.playing.store(playing,Relaxed);
        shared.monitor_tune.store(1f32.to_bits(),Relaxed);
        shared.take_generation.fetch_add(1,Relaxed);
        shared.recording.store(true,Relaxed);
        let mut heard=Vec::new();
        for (n,block) in input.chunks(480).enumerate() {
            shared.set_test_clock(n as f64*0.01);
            shared.capture(block,1,&mut ring,&mut voice);
            if !playing {shared.position.fetch_add(480,Relaxed);}
            while capture.step() {}
            let mut out=[0f32;960];
            shared.set_test_clock(n as f64*0.01+0.005);
            shared.render(&mut out,2,&mut monitor);
            heard.extend(out.into_iter().step_by(2));
        }
        let score=rx.try_iter().last().unwrap().frame.f0;
        let audio=ams_dsp::pitch::track_pitch(&heard[48000..],rate,HOP_SECS).unwrap();
        let mut notes=audio.midi.into_iter().filter(|n|n.is_finite() && *n>0.).collect::<Vec<_>>();
        notes.sort_by(f32::total_cmp);
        let pitch=ams_dsp::pitch::midi_to_hz(notes[notes.len()/2]);
        println!("{style:?} playing={playing} input={hz} Hz, score={score:.3} Hz, monitor={pitch:.3} Hz, gaps={}",shared.monitor_gaps.load(Relaxed));
        assert_eq!(shared.monitor_gaps.load(Relaxed),0);
        assert!((score-hz).abs()<1.);
        assert!((pitch-expected).abs()<1.);
        let printed=print_voice(rate,&take.lock().unwrap(),&capture.cues.lock().unwrap()).unwrap();
        assert_eq!(printed.len(),input.len());
        let mut notes=ams_dsp::pitch::track_pitch(&printed[48000..],rate,HOP_SECS).unwrap()
            .midi.into_iter().filter(|n|n.is_finite() && *n>0.).collect::<Vec<_>>();
        notes.sort_by(f32::total_cmp);
        let wet=ams_dsp::pitch::midi_to_hz(notes[notes.len()/2]);
        println!("aligned track {wet:.3} Hz");
        assert!((wet-expected).abs()<1.,"{style:?} playing={playing} rendered {wet} Hz, expected {expected}");
        assert_eq!(take.lock().unwrap().as_slice(),input.as_slice());
    }

    #[test]
    fn render_watchdog_bounds_a_stalled_recording_but_not_mic_only_use() {
        let s = Shared::new(vec![], 48_000);
        s.recording.store(true, SeqCst);
        assert!(!s.playback_stalled(10_000_000));
        s.playing.store(true, Relaxed);
        s.last_render_us.store(500_000, Relaxed);
        assert!(!s.playback_stalled(2_500_000));
        assert!(s.playback_stalled(2_500_001));
        let (mut ring, rx) = RingBuffer::new(480);
        s.capture(&[0.2;480], 1, &mut ring, &mut unheard());
        assert_eq!(rx.slots(), 0);
        assert!(s.tail_complete() && s.capture_until_us.load(SeqCst) == 0);
    }

    #[test]
    fn hidden_window_cannot_record_indefinitely_after_playback_ends() {
        let s = Shared::new(vec![track(480, 0.0, 0.0, 1.0)], 48_000);
        let (mut ring, rx) = RingBuffer::new(4096);
        let mut voice = unheard();
        let mut mon = MonitorOut::new(48_000);
        s.recording.store(true, SeqCst);
        s.playing.store(true, Relaxed);
        s.render(&mut [0f32; 960], 2, &mut mon);
        let deadline = s.capture_until_us.load(SeqCst);
        assert!(s.ended.load(Relaxed) && deadline >= 10_000 && deadline != NONE);
        // Set deterministic times instead of depending on scheduler jitter.
        s.capture_until_us.store(u64::MAX - 1, SeqCst);
        s.capture(&[0.2; 480], 1, &mut ring, &mut voice);
        assert_eq!(rx.slots(), 480);
        s.capture_until_us.store(0, SeqCst);
        for _ in 0..100 { s.capture(&[0.3; 480], 1, &mut ring, &mut voice); }
        assert_eq!(rx.slots(), 480);
        assert_eq!(s.dropped.load(Relaxed), 0);
        assert!(s.recording.load(SeqCst), "take is still available for the UI to finalize");
    }

    #[test]
    fn finishing_a_take_waits_for_the_last_callback_and_drains_all_chunks() {
        let s = Arc::new(Shared::new(vec![], 48_000));
        let (mut tx, rx) = RingBuffer::new(48_000);
        let (pitch, _rx) = channel();
        let take = Arc::new(Mutex::new(Vec::new()));
        let capture = Capture::new(s.clone(), rx, 48_000, take.clone(), pitch).unwrap();
        let mut worker = CaptureWorker::start(capture, Wake::default());
        let mut voice = unheard();
        let mut times = Vec::new();
        for n in [19_207, 32, 481, 240, 16_387, 512, 96] {
            s.take_generation.fetch_add(1, Relaxed);
            s.recording.store(true, SeqCst);
            let audio = sine(48_000, 330., 0, n);
            s.capture(&audio, 1, &mut tx, &mut voice);
            worker.wake.notify();
            s.recording.store(false, SeqCst);
            let start = std::time::Instant::now();
            worker.finish(Duration::from_secs(2)).unwrap();
            times.push(start.elapsed().as_micros());
            assert_eq!(std::mem::take(&mut *take.lock().unwrap()), audio);
        }
        eprintln!("take flush us={times:?}");
        s.capture_busy.store(true, SeqCst);
        assert!(worker.finish(Duration::from_millis(5)).is_err());
        for _ in 0..10 { assert!(worker.finish(Duration::ZERO).is_err()); }
        assert!(worker.pending.is_some());
        tx.push(0.25).unwrap();
        s.capture_busy.store(false, SeqCst);
        worker.wake.notify();
        worker.finish(Duration::from_secs(2)).unwrap();
        assert!(worker.pending.is_none());
        assert_eq!(*take.lock().unwrap(), vec![0.25]);
    }

    #[test]
    fn a_dead_capture_worker_cannot_acknowledge_a_take() {
        let (flush, requests) = channel();
        drop(requests);
        let mut worker = CaptureWorker { stop: Arc::default(), worker: None, flush, pending: None, wake: Wake::default() };
        assert!(worker.finish(Duration::ZERO).is_err());
        assert!(worker.pending.is_none());
    }

    #[test]
    fn capture_keeps_audio_only_during_a_take_and_tracks_pitch() {
        let rate = 48_000u32;
        let shared = Arc::new(Shared::new(vec![track(480_000, 0.0, 0.0, 1.0)], rate));
        let (mut producer, consumer) = RingBuffer::<f32>::new(rate as usize * 4);
        let take = Arc::new(Mutex::new(Vec::new()));
        let (tx, rx) = channel();
        let mut capture = Capture::new(shared.clone(), consumer, rate, take.clone(), tx).unwrap();

        // A stereo microphone signal: 330 Hz on both channels.
        let tone: Vec<f32> = (0..rate as usize)
            .flat_map(|i| {
                let s = 0.3 * (std::f32::consts::TAU * 330.0 * i as f32 / rate as f32).sin();
                [s, s]
            })
            .collect();

        // Not recording: level is metered, nothing is kept.
        shared.capture(&tone[..960], 2, &mut producer, &mut unheard());
        assert!(!capture.step());
        assert!(take.lock().unwrap().is_empty());
        let level = f32::from_bits(shared.input_peak.swap(0, Relaxed));
        assert!((level - 0.3).abs() < 0.01, "level {level}");

        // Start a take while playback is at frame 12345.
        shared.position.store(12_345, Relaxed);
        shared.take_generation.fetch_add(1, Relaxed);
        shared.recording.store(true, Relaxed);
        for block in tone.chunks(960) {
            shared.capture(block, 2, &mut producer, &mut unheard());
            shared.position.fetch_add(480, Relaxed);
            while capture.step() {}
        }
        assert_eq!(shared.take_start_frame.load(Relaxed), 12_345, "stamped once, at the first block");
        let recorded = take.lock().unwrap().clone();
        assert_eq!(recorded.len(), rate as usize);
        assert_eq!(recorded[100], tone[200], "mono mix of identical channels is the channel");
        assert_eq!(shared.dropped.load(Relaxed), 0);

        let pitches: Vec<LivePitch> = rx.try_iter().collect();
        assert!(pitches.len() > 90, "{} estimates for one second", pitches.len());
        assert!(pitches.windows(2).all(|w| (w[1].take_secs - w[0].take_secs - 0.01).abs() < 1e-6));
        let mid = pitches[pitches.len() / 2];
        assert!((hz_to_midi(mid.frame.f0) - hz_to_midi(330.0)).abs() < 0.05);
        assert!(mid.frame.confidence > 0.9);

        // A second take starts clean.
        shared.recording.store(false, Relaxed);
        take.lock().unwrap().clear();
        shared.take_start_frame.store(NONE, Relaxed);
        shared.take_generation.fetch_add(1, Relaxed);
        shared.recording.store(true, Relaxed);
        shared.capture(&tone[..9600], 2, &mut producer, &mut unheard());
        while capture.step() {}
        let first = rx.try_iter().next().expect("estimates for the new take");
        assert!(first.take_secs < 0.03, "time restarts with the take: {}", first.take_secs);
    }

    #[test]
    fn the_take_in_progress_comes_with_what_was_played_then() {
        let count = |n: usize| Mutex::new((0..n).map(|i| i as f32).collect::<Vec<_>>());
        // The newest block of the take has no playback beside it yet.
        let (mic, played) = both_since(&count(500), &count(400), 100).unwrap();
        assert_eq!((mic.len(), played.len(), mic[0], played[0]), (300, 300, 100.0, 100.0));
        // Nor the other way round.
        let (mic, played) = both_since(&count(400), &count(500), 100).unwrap();
        assert_eq!((mic.len(), played.len(), mic[0], played[0]), (300, 300, 100.0, 100.0));
        assert!(both_since(&count(500), &count(400), 400).is_none());
        assert!(both_since(&count(500), &count(400), 600).is_none());
    }

    #[test]
    fn a_full_ring_counts_dropped_samples_instead_of_blocking() {
        let shared = Arc::new(Shared::new(vec![], 48_000));
        let (mut producer, _consumer) = RingBuffer::<f32>::new(100);
        shared.recording.store(true, Relaxed);
        shared.capture(&[0.1f32; 250], 1, &mut producer, &mut unheard());
        assert_eq!(shared.dropped.load(Relaxed), 150);
    }
}

#[cfg(test)]
mod print_tests {
    use super::*;
    #[test]
    fn print_keeps_dry_and_removes_latency() {
        for quality in [false,true] {
            let dry:Vec<_>=(0..48000).map(|i|0.31*(i as f32*std::f32::consts::TAU*451./48000.).sin()).collect();
            let options=MonitorOptions{dual:true,quality,formant:true,..Default::default()};
            let mut cues:Vec<_>=(1..=100).map(|i|Cue{end:i*480,pitch:0,strength:1.,options,
                style:MonitorStyle::Natural,guide:None}).collect();
            let bypass=print_voice(48000,&dry,&cues).unwrap();
            assert!(bypass.iter().zip(&dry).all(|(a,b)|(a-b).abs()<1e-6));
            for (i,c) in cues.iter_mut().enumerate() {c.pitch=((i as u64+1)<<32)|451f32.to_bits() as u64;}
            let wet=print_voice(48000,&dry,&cues).unwrap();
            assert_eq!(dry.len(),wet.len());
            assert!(wet.iter().all(|v|v.is_finite() && v.abs()<0.65));
            let crossings=|x:&[f32]|x[24000..].windows(2).filter(|p|p[0]<0. && p[1]>=0.).count() as i32;
            println!("HQ={quality} crossings dry={} wet={} body={} tail={}",crossings(&dry),crossings(&wet),
                crossings(&wet[..46000]),wet[47904..].iter().map(|x|x.abs()).fold(0.,f32::max));
            assert!((crossings(&dry)-225).abs()<=1 && (crossings(&wet)-220).abs()<=1);
            cues[0].options.dual=false;
            assert!(print_voice(48000,&dry,&cues).is_none());
        }
    }
}
