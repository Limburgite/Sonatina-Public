//! Android: AAudio through Oboe, in the shape of the parts of `cpal` this
//! crate uses.
//!
//! * Every stream asks for low latency and for the device alone; the system
//!   gives less where the phone cannot do it (see [`status`]).
//! * The mix is always 48 kHz stereo and the microphone 48 kHz mono, in
//!   floating point; Oboe converts where the device differs.
//! * The microphone starts two bursts ahead. A protected adaptive buffer
//!   accounts for the actual Android route (see [`Cushion`]).
//! * The microphone is read by the output's callback, right before it mixes
//!   ([`Tap`]): with a callback of its own the voice would wait up to a burst
//!   for the output's next one, and a little more to be sure.
//!
//! The callbacks allocate nothing and take no lock of ours.

pub(crate) use ::cpal::{FromSample, Sample, SampleFormat, SampleRate, SizedSample, StreamConfig, SupportedBufferSize, SupportedStreamConfig};
use super::cushion::Cushion;
use oboe::{
    AudioInputCallback, AudioInputStreamSafe, AudioInputStreamSync, AudioOutputCallback, AudioOutputStreamSafe, AudioStream, AudioStreamBase, AudioStreamBuilder,
    AudioStreamSafe, AudioStreamSync, ContentType, DataCallbackResult, Input, InputPreset, Mono, Output, PerformanceMode, SampleRateConversionQuality, SharingMode, Stereo, Usage,
};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU8, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The other half of the C++ library Oboe is written in: `oboe-sys` names only
/// `c++_static`, and the finished library would then not load on the phone.
#[link(name = "c++abi")]
extern "C" {}

const RATE: u32 = 48_000;
/// The delay is asked for again after this many frames.
const LOOK_FRAMES: usize = RATE as usize / 10;

/// A sound device as Android's `AudioManager` lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PhoneDevice {
    /// `AudioDeviceInfo.getId()`.
    pub id: i32,
    /// What the user calls it; what `choose_devices` takes.
    pub name: String,
    pub input: bool,
}

static DEVICES: Mutex<Vec<PhoneDevice>> = Mutex::new(Vec::new());
static PRESET: AtomicU8 = AtomicU8::new(0);

/// The devices there are now. The app says so, at its start and whenever
/// one comes or goes: only Java can list them. Without this there is only
/// the system's own choice.
pub fn set_phone_devices(devices: Vec<PhoneDevice>) {
    *DEVICES.lock().unwrap_or_else(|p| p.into_inner()) = devices;
}

/// How the phone treats the microphone before we hear it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VoiceInput {
    /// For singing with ear monitoring: shortest path (Android 10; before
    /// that the next one is taken).
    Performance,
    /// No automatic gain; every phone has it.
    Recognition,
    /// Nothing done to it at all, where the phone offers that. May be slower.
    Unprocessed,
}

/// For microphones opened from now on.
pub fn choose_voice_input(kind: VoiceInput) {
    PRESET.store(kind as u8, Relaxed);
}

/// What the system really gave a stream.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct StreamStatus {
    pub open: bool,
    /// AAudio, not the older OpenSL ES.
    pub aaudio: bool,
    pub low_latency: bool,
    pub exclusive: bool,
    /// Rate of the stream as opened; with another device rate Oboe converts.
    pub rate: i32,
    pub burst_frames: i32,
    pub buffer_frames: i32,
    pub dropouts: i32,
    /// Measured by the system's own time stamps; negative while unknown.
    pub latency_ms: f32,
}

struct Live {
    open: AtomicBool, aaudio: AtomicBool, low: AtomicBool, alone: AtomicBool,
    rate: AtomicI32, burst: AtomicI32, bursts: AtomicI32, buffer: AtomicI32, dropouts: AtomicI32, latency_us: AtomicI32,
}
impl Live {
    const fn new() -> Self {
        Live {
            open: AtomicBool::new(false), aaudio: AtomicBool::new(false), low: AtomicBool::new(false), alone: AtomicBool::new(false),
            rate: AtomicI32::new(0), burst: AtomicI32::new(0), bursts: AtomicI32::new(0), buffer: AtomicI32::new(0), dropouts: AtomicI32::new(0), latency_us: AtomicI32::new(-1),
        }
    }
    fn opened(&self, stream: &mut dyn AudioStream, burst: i32, buffer: i32) {
        self.aaudio.store(stream.uses_aaudio(), Relaxed);
        self.low.store(stream.get_performance_mode() == PerformanceMode::LowLatency, Relaxed);
        self.alone.store(stream.get_sharing_mode() == SharingMode::Exclusive, Relaxed);
        self.rate.store(stream.get_sample_rate(), Relaxed);
        self.burst.store(burst, Relaxed);
        self.bursts.store(0, Relaxed);
        self.buffer.store(buffer, Relaxed);
        self.dropouts.store(0, Relaxed);
        self.latency_us.store(-1, Relaxed);
        self.open.store(true, Relaxed);
    }
    fn status(&self) -> StreamStatus {
        StreamStatus {
            open: self.open.load(Relaxed),
            aaudio: self.aaudio.load(Relaxed),
            low_latency: self.low.load(Relaxed),
            exclusive: self.alone.load(Relaxed),
            rate: self.rate.load(Relaxed),
            burst_frames: self.burst.load(Relaxed),
            buffer_frames: self.buffer.load(Relaxed),
            dropouts: self.dropouts.load(Relaxed),
            latency_ms: self.latency_us.load(Relaxed) as f32 / 1000.,
        }
    }
}
static OUT: Live = Live::new();
static IN: Live = Live::new();

/// The output and the microphone stream opened last.
pub fn phone_status() -> (StreamStatus, StreamStatus) {
    (OUT.status(), IN.status())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Moment(i64);
impl Moment {
    pub(crate) fn duration_since(&self, earlier: &Self) -> Option<Duration> {
        u64::try_from(self.0 - earlier.0).ok().map(Duration::from_micros)
    }
}
pub(crate) struct OutputStreamTimestamp { pub callback: Moment, pub playback: Moment }
pub(crate) struct InputStreamTimestamp { pub callback: Moment, pub capture: Moment }
/// Microseconds until the block is heard; negative while unknown.
pub(crate) struct OutputCallbackInfo(i64);
impl OutputCallbackInfo {
    pub(crate) fn timestamp(&self) -> OutputStreamTimestamp { OutputStreamTimestamp { callback: Moment(0), playback: Moment(self.0) } }
}
/// Microseconds since the block's first sample was sung; negative while unknown.
pub(crate) struct InputCallbackInfo(i64);
impl InputCallbackInfo {
    pub(crate) fn timestamp(&self) -> InputStreamTimestamp { InputStreamTimestamp { callback: Moment(self.0), capture: Moment(0) } }
}

/// What both callbacks keep an eye on.
struct Watch<E> {
    live: &'static Live,
    failed: Arc<AtomicBool>,
    tell: E,
    since: usize,
    largest: usize,
    stale: u8,
    latency_us: i64,
    /// For the output only.
    cushion: Option<Cushion>,
}
impl<E: FnMut(oboe::Error)> Watch<E> {
    /// Every tenth of a second: the delay, and how long the buffer is to be.
    /// Android documents both as safe in a callback.
    fn look(&mut self, stream: &mut (impl AudioStreamSafe + ?Sized), frames: usize) -> i64 {
        self.since += frames;
        self.largest = self.largest.max(frames);
        let singing = IN.open.load(Relaxed);
        let changed = self.cushion.as_ref().is_some_and(|c| c.changed(singing));
        if self.since >= LOOK_FRAMES || changed {
            let secs = self.since as f64 / RATE as f64;
            self.since = 0;
            let largest = std::mem::take(&mut self.largest);
            let fresh = stream.calculate_latency_millis().ok().filter(|ms| *ms > 0.0 && *ms < 2000.0);
            if let Some(ms) = fresh {
                self.stale = 0;
                self.latency_us = (ms * 1000.) as i64;
                self.live.latency_us.store(self.latency_us as i32, Relaxed);
            } else {
                self.stale = self.stale.saturating_add(1);
                if self.stale >= 10 {
                    self.latency_us = -1;
                    self.live.latency_us.store(-1, Relaxed);
                }
            }
            let dropouts = stream.get_xrun_count().ok().filter(|n| *n >= 0);
            let more = dropouts.is_some_and(|n| n > self.live.dropouts.swap(n, Relaxed));
            if let Some(cushion) = &mut self.cushion {
                let burst = self.live.burst.load(Relaxed);
                let eligible = self.live.aaudio.load(Relaxed) && self.live.alone.load(Relaxed)
                    && self.live.low.load(Relaxed) && fresh.is_some() && dropouts.is_some()
                    && (144..=480).contains(&burst) && largest <= burst as usize;
                let bursts = cushion.update(secs, singing, eligible, more);
                if bursts != self.live.bursts.load(Relaxed) {
                    // Never display the requested capacity as the measured delay.
                    // Retry a failed update on the next observation, not every callback.
                    match stream.set_buffer_size_in_frames(bursts * burst) {
                        Ok(now) => {
                            self.live.buffer.store(now, Relaxed);
                            if bursts == 1 && now != burst {
                                cushion.rejected_single();
                                self.live.bursts.store(0, Relaxed);
                            } else {
                                self.live.bursts.store(bursts, Relaxed);
                            }
                        }
                        Err(_) if bursts == 1 => cushion.rejected_single(),
                        Err(_) => {}
                    }
                }
            }
        }
        self.latency_us
    }
    fn lost(&mut self, error: oboe::Error) {
        self.failed.store(true, Relaxed);
        self.live.open.store(false, Relaxed);
        (self.tell)(error);
    }
}

struct Play<D, E> { fill: D, watch: Watch<E> }
impl<D: FnMut(&mut [f32], &OutputCallbackInfo), E: FnMut(oboe::Error)> AudioOutputCallback for Play<D, E> {
    type FrameType = (f32, Stereo);
    fn on_audio_ready(&mut self, stream: &mut dyn AudioOutputStreamSafe, frames: &mut [(f32, f32)]) -> DataCallbackResult {
        let ahead = self.watch.look(stream, frames.len());
        // SAFETY: what Android handed over is interleaved stereo; Oboe's
        // binding only shows it as pairs.
        let data = unsafe { std::slice::from_raw_parts_mut(frames.as_mut_ptr().cast::<f32>(), frames.len() * 2) };
        (self.fill)(data, &OutputCallbackInfo(ahead));
        DataCallbackResult::Continue
    }
    fn on_error_before_close(&mut self, _: &mut dyn AudioOutputStreamSafe, error: oboe::Error) { self.watch.lost(error); }
}

struct Hear<D, E> { take: D, watch: Watch<E> }
impl<D: FnMut(&[f32], &InputCallbackInfo), E: FnMut(oboe::Error)> AudioInputCallback for Hear<D, E> {
    type FrameType = (f32, Mono);
    fn on_audio_ready(&mut self, stream: &mut dyn AudioInputStreamSafe, frames: &[f32]) -> DataCallbackResult {
        // The system counts this block as read already: the delay it says is
        // that of the block's end.
        let behind = of_its_first(self.watch.look(stream, frames.len()), frames.len());
        (self.take)(frames, &InputCallbackInfo(behind));
        DataCallbackResult::Continue
    }
    fn on_error_before_close(&mut self, _: &mut dyn AudioInputStreamSafe, error: oboe::Error) { self.watch.lost(error); }
}

/// Microseconds since the first of `frames` just read was sung, from those
/// since the next one was; negative while unknown.
fn of_its_first(us: i64, frames: usize) -> i64 { if us < 0 { us } else { us + frames as i64 * 1_000_000 / RATE as i64 } }

/// A microphone without a callback, for the output's callback to read.
pub(crate) struct Tap {
    stream: AudioStreamSync<Input, (f32, Mono)>,
    watch: Watch<Box<dyn FnMut(oboe::Error) + Send>>,
    block: Box<[f32]>,
}
// SAFETY: AAudio lets any thread read a stream, one at a time; `&mut self`
// sees to that.
unsafe impl Send for Tap {}
impl Tap {
    pub(crate) fn failed(&self) -> Arc<AtomicBool> { self.watch.failed.clone() }

    /// Hand all there is to `take`, with the microseconds since its first
    /// sample was sung (negative while unknown). Waits for nothing.
    pub(crate) fn drain(&mut self, mut take: impl FnMut(&mut [f32], i64)) {
        if self.watch.failed.load(Relaxed) { return; }
        // A microphone that delivers faster than it can be read is broken.
        for _ in 0..8 {
            let got = match self.stream.read(&mut self.block, 0) {
                Ok(n) => n.max(0) as usize,
                Err(oboe::Error::WouldBlock | oboe::Error::Timeout) => 0,
                Err(e) => return self.watch.lost(e),
            };
            if got == 0 { return; }
            let behind = of_its_first(self.watch.look(&mut self.stream, got), got);
            take(&mut self.block[..got], behind);
            if got < self.block.len() { return; }
        }
    }
}
impl Drop for Tap {
    fn drop(&mut self) { self.watch.live.open.store(false, Relaxed); }
}

pub(crate) struct Host;
pub(crate) fn default_host() -> Host { Host }

/// `None` is the system's choice, which also follows a headset.
#[derive(Clone)]
pub(crate) struct Device(Option<PhoneDevice>);

pub(crate) struct Stream {
    inner: std::cell::RefCell<Box<dyn AudioStream>>,
    failed: Arc<AtomicBool>,
    live: &'static Live,
}
impl Stream {
    /// The device is gone (a headset pulled out, say); nothing comes any more.
    pub(crate) fn failed(&self) -> bool { self.failed.load(Relaxed) }
}
impl Drop for Stream {
    fn drop(&mut self) { self.live.open.store(false, Relaxed); }
}

pub(crate) mod traits {
    use super::*;

    pub(crate) trait HostTrait {
        fn output_devices(&self) -> Result<std::vec::IntoIter<Device>, String>;
        fn input_devices(&self) -> Result<std::vec::IntoIter<Device>, String>;
        fn default_output_device(&self) -> Option<Device> { Some(Device(None)) }
        fn default_input_device(&self) -> Option<Device> { Some(Device(None)) }
    }
    fn listed(input: bool) -> std::vec::IntoIter<Device> {
        let all = DEVICES.lock().unwrap_or_else(|p| p.into_inner());
        all.iter().filter(|d| d.input == input).map(|d| Device(Some(d.clone()))).collect::<Vec<_>>().into_iter()
    }
    impl HostTrait for Host {
        fn output_devices(&self) -> Result<std::vec::IntoIter<Device>, String> { Ok(listed(false)) }
        fn input_devices(&self) -> Result<std::vec::IntoIter<Device>, String> { Ok(listed(true)) }
    }

    pub(crate) trait DeviceTrait {
        fn name(&self) -> Result<String, String>;
        fn default_output_config(&self) -> Result<SupportedStreamConfig, String>;
        fn default_input_config(&self) -> Result<SupportedStreamConfig, String>;
        fn build_output_stream<T: SizedSample, D, E>(&self, config: &StreamConfig, fill: D, tell: E, timeout: Option<Duration>) -> Result<Stream, String>
        where D: FnMut(&mut [T], &OutputCallbackInfo) + Send + 'static, E: FnMut(oboe::Error) + Send + 'static;
        fn build_input_stream<T: SizedSample, D, E>(&self, config: &StreamConfig, take: D, tell: E, timeout: Option<Duration>) -> Result<Stream, String>
        where D: FnMut(&[T], &InputCallbackInfo) + Send + 'static, E: FnMut(oboe::Error) + Send + 'static;
    }
    fn format(channels: u16) -> Result<SupportedStreamConfig, String> {
        Ok(SupportedStreamConfig::new(channels, SampleRate(RATE), SupportedBufferSize::Unknown, SampleFormat::F32))
    }
    fn suits<T: SizedSample>(config: &StreamConfig, channels: u16) -> Result<(), String> {
        if T::FORMAT == SampleFormat::F32 && config.channels == channels && config.sample_rate.0 == RATE { return Ok(()); }
        Err(format!("the phone's streams are {RATE} Hz, {channels} channels, floating point"))
    }
    fn watch<E>(live: &'static Live, tell: E) -> (Watch<E>, Arc<AtomicBool>) {
        let failed = Arc::new(AtomicBool::new(false));
        (Watch { live, failed: failed.clone(), tell, since: LOOK_FRAMES, largest: 0, stale: 0, latency_us: -1, cushion: None }, failed)
    }
    fn common<D, C, T>(builder: AudioStreamBuilder<D, C, T>, device: &Device) -> AudioStreamBuilder<D, C, T> {
        let builder = builder.set_performance_mode(PerformanceMode::LowLatency).set_exclusive().set_sample_rate(RATE as i32)
            .set_sample_rate_conversion_quality(SampleRateConversionQuality::Medium)
            .set_format_conversion_allowed(true).set_channel_conversion_allowed(true);
        match &device.0 { Some(d) => builder.set_device_id(d.id), None => builder }
    }
    impl Device {
        fn voice(&self) -> AudioStreamBuilder<Input, Mono, f32> {
            let preset = match PRESET.load(Relaxed) {
                x if x == VoiceInput::Recognition as u8 => InputPreset::VoiceRecognition,
                x if x == VoiceInput::Unprocessed as u8 => InputPreset::Unprocessed,
                _ => InputPreset::VoicePerformance,
            };
            common(AudioStreamBuilder::default().set_direction::<Input>().set_format::<f32>().set_channel_count::<Mono>(), self).set_input_preset(preset)
        }

        /// Open and start the microphone for the output's callback to read.
        pub(crate) fn open_tap(&self, tell: impl FnMut(oboe::Error) + Send + 'static) -> Result<Tap, String> {
            let mut stream = self.voice().open_stream().map_err(|e| e.to_string())?;
            // The older OpenSL ES hands sound over in its own time.
            if !stream.uses_aaudio() { return Err("not AAudio".into()); }
            let (burst, buffer) = (stream.get_frames_per_burst().max(1), stream.get_buffer_size_in_frames());
            stream.start().map_err(|e| e.to_string())?;
            IN.opened(&mut stream, burst, buffer);
            let (watch, _) = watch::<Box<dyn FnMut(oboe::Error) + Send>>(&IN, Box::new(tell));
            Ok(Tap { stream, watch, block: vec![0.0; 1024].into() })
        }
    }
    impl DeviceTrait for Device {
        fn name(&self) -> Result<String, String> { Ok(self.0.as_ref().map_or_else(String::new, |d| d.name.clone())) }
        fn default_output_config(&self) -> Result<SupportedStreamConfig, String> { format(2) }
        fn default_input_config(&self) -> Result<SupportedStreamConfig, String> { format(1) }
        fn build_output_stream<T: SizedSample, D, E>(&self, config: &StreamConfig, mut fill: D, tell: E, _: Option<Duration>) -> Result<Stream, String>
        where D: FnMut(&mut [T], &OutputCallbackInfo) + Send + 'static, E: FnMut(oboe::Error) + Send + 'static {
            suits::<T>(config, 2)?;
            let (mut watch, failed) = watch(&OUT, tell);
            watch.cushion = Some(Cushion::new());
            let fill = move |data: &mut [f32], info: &OutputCallbackInfo| {
                // SAFETY: `suits` has made sure that `T` is `f32`.
                fill(unsafe { std::slice::from_raw_parts_mut(data.as_mut_ptr().cast::<T>(), data.len()) }, info);
            };
            let builder = common(AudioStreamBuilder::default().set_direction::<Output>().set_format::<f32>().set_channel_count::<Stereo>(), self)
                .set_usage(Usage::Media).set_content_type(ContentType::Music);
            let mut stream = builder.set_callback(Play { fill, watch }).open_stream().map_err(|e| e.to_string())?;
            let burst = stream.get_frames_per_burst().max(1);
            let buffer = stream.set_buffer_size_in_frames(burst * 2).unwrap_or(burst * 2);
            OUT.opened(&mut stream, burst, buffer);
            Ok(Stream { inner: std::cell::RefCell::new(Box::new(stream)), failed, live: &OUT })
        }
        fn build_input_stream<T: SizedSample, D, E>(&self, config: &StreamConfig, mut take: D, tell: E, _: Option<Duration>) -> Result<Stream, String>
        where D: FnMut(&[T], &InputCallbackInfo) + Send + 'static, E: FnMut(oboe::Error) + Send + 'static {
            suits::<T>(config, 1)?;
            let (watch, failed) = watch(&IN, tell);
            let take = move |data: &[f32], info: &InputCallbackInfo| {
                // SAFETY: as above.
                take(unsafe { std::slice::from_raw_parts(data.as_ptr().cast::<T>(), data.len()) }, info);
            };
            let mut stream = self.voice().set_callback(Hear { take, watch }).open_stream().map_err(|e| e.to_string())?;
            let (burst, buffer) = (stream.get_frames_per_burst().max(1), stream.get_buffer_size_in_frames());
            IN.opened(&mut stream, burst, buffer);
            Ok(Stream { inner: std::cell::RefCell::new(Box::new(stream)), failed, live: &IN })
        }
    }

    pub(crate) trait StreamTrait {
        fn play(&self) -> Result<(), String>;
    }
    impl StreamTrait for Stream {
        fn play(&self) -> Result<(), String> { self.inner.borrow_mut().start().map_err(|e| e.to_string()) }
    }
}
