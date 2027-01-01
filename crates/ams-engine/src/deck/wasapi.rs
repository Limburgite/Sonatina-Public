//! Event-driven WASAPI. Each stream has a dedicated COM apartment. All its
//! interfaces (including capture/render services) stay on that thread and are
//! released before CoUninitialize. The setup path may fail; the caller can then
//! construct the regular CPAL path. No stream is opened by the limits query.

use std::{
    ptr,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc, Arc,
    },
    thread,
    time::{Duration, Instant},
};
use windows::{
    core::{w, BSTR, GUID, Interface, Result as WinResult},
    Win32::{
        Foundation::{CloseHandle, HANDLE, S_OK, WAIT_OBJECT_0, WAIT_TIMEOUT},
        Media::Audio::*,
        System::{
            Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED, STGM_READ},
            Performance::{QueryPerformanceCounter, QueryPerformanceFrequency},
            Threading::{AvRevertMmThreadCharacteristics, AvSetMmThreadCharacteristicsW, CreateEventW, GetCurrentThread, SetThreadPriority, WaitForSingleObject, THREAD_PRIORITY_TIME_CRITICAL},
        },
        UI::Shell::PropertiesSystem::PROPERTYKEY,
    },
};

const NAME: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0),
    pid: 14,
};
const EXTENSIBLE: u16 = 0xfffe;
const PCM: GUID = GUID::from_u128(0x00000001_0000_0010_8000_00aa00389b71);
const FLOAT: GUID = GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);
const SILENT: u32 = AUDCLNT_BUFFERFLAGS_SILENT.0 as u32;

type Failure = Box<dyn std::error::Error>;
type Fallible<T> = Result<T, Failure>;
type Limits = (u32, u32, u32, u32, u32);

/// How a stream gets to its device.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Mode {
    #[default]
    Shared,
    /// Shared, past every effect the driver lets a program go past.
    Raw,
    Exclusive,
}

/// Before anything else is asked of a client: the raw path may have a format
/// of its own.
fn unprocessed(client:&IAudioClient) -> WinResult<()> {
    unsafe { client.cast::<IAudioClient2>()?.SetClientProperties(&AudioClientProperties {
        cbSize: std::mem::size_of::<AudioClientProperties>() as u32,
        bIsOffload: false.into(),
        eCategory: AudioCategory_Other,
        Options: AUDCLNT_STREAMOPTIONS_RAW,
    }) }
}

struct Apartment;
impl Apartment {
    fn start() -> WinResult<Self> {
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok()? };
        Ok(Self)
    }
}
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

struct Event(HANDLE);
impl Drop for Event {
    fn drop(&mut self) { unsafe { let _ = CloseHandle(self.0); } }
}

struct AudioPriority(HANDLE);
impl Drop for AudioPriority {
    fn drop(&mut self) { unsafe { let _ = AvRevertMmThreadCharacteristics(self.0); } }
}

struct Running<'a>(&'a IAudioClient);
impl Drop for Running<'_> {
    fn drop(&mut self) { unsafe { let _ = self.0.Stop(); } }
}

struct Mix(*mut WAVEFORMATEX);
impl Drop for Mix {
    fn drop(&mut self) { unsafe { CoTaskMemFree(Some(self.0.cast())); } }
}

fn friendly_name(endpoint: &IMMDevice) -> WinResult<String> {
    let v = unsafe { endpoint.OpenPropertyStore(STGM_READ)?.GetValue(&NAME)? };
    Ok(BSTR::try_from(&v)?.to_string())
}

fn endpoint(name: &str, input: bool) -> Fallible<IMMDevice> {
    let enumerator: IMMDeviceEnumerator = unsafe {
        CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?
    };
    let flow = if input { eCapture } else { eRender };
    if name.is_empty() {
        return Ok(unsafe { enumerator.GetDefaultAudioEndpoint(flow, eConsole)? });
    }
    let devices = unsafe { enumerator.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE)? };
    let mut matched = None;
    for i in 0..unsafe { devices.GetCount()? } {
        let device = unsafe { devices.Item(i)? };
        if friendly_name(&device).ok().as_deref() == Some(name) && matched.replace(device).is_some() {
            return Err("duplicate WASAPI endpoint name".into());
        }
    }
    matched.ok_or_else(|| "WASAPI endpoint unavailable".into())
}

fn periods(client: &IAudioClient3, mix: &Mix) -> WinResult<Limits> {
    let (mut default, mut step, mut min, mut max) = (0,0,0,0);
    unsafe {
        client.GetSharedModeEnginePeriod(mix.0, &mut default, &mut step, &mut min, &mut max)?;
        Ok(((*mix.0).nSamplesPerSec, default, step, min, max))
    }
}

/// Read-only: never calls Initialize, Start, or the user's callback.
pub(super) fn limits(name:&str, input:bool) -> Result<Limits, String> {
    let name = name.to_owned();
    thread::Builder::new().name("WASAPI probe".into()).spawn(move || {
        let probe = || -> Fallible<Limits> {
            let _com = Apartment::start()?;
            let device = endpoint(&name, input)?;
            let client: IAudioClient3 = unsafe { device.Activate(CLSCTX_ALL, None)? };
            let mix = Mix(unsafe { client.GetMixFormat()? });
            Ok(periods(&client, &mix)?)
        };
        probe().map_err(|e|e.to_string())
    }).map_err(|e|e.to_string())?.join().map_err(|_|"WASAPI probe failed".to_owned())?
}

/// In shared mode the interval must be a whole multiple of the fundamental
/// period. Round a manual choice up for safety within the legal range.
fn choose_period(request:u32, (_, _, step, min, max):Limits) -> Option<u32> {
    if min == 0 || step == 0 || min > max { return None; }
    let upper = max / step * step;
    if upper < min { return None; }
    Some(request.clamp(min,upper).div_ceil(step)*step)
}

// 100 ns units. Integer rounding avoids a one-frame error at e.g. 44.1 kHz.
fn ticks(frames:u32, rate:u32) -> i64 {
    (frames as i64 * 10_000_000 + rate as i64/2) / rate as i64
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Encoding { Float, Pcm { bytes:usize, bits:u16 } }
impl Encoding {
    fn bytes(self) -> usize {
        match self { Self::Float => 4, Self::Pcm{bytes,..} => bytes }
    }

    fn from_format(format: &WAVEFORMATEXTENSIBLE) -> Fallible<Self> {
        let f = format.Format;
        let (kind, valid) = match f.wFormatTag {
            EXTENSIBLE if f.cbSize >= 22 => (format.SubFormat, unsafe { format.Samples.wValidBitsPerSample }),
            1 => (PCM, f.wBitsPerSample),
            3 => (FLOAT, f.wBitsPerSample),
            _ => return Err("unsupported WASAPI format tag".into()),
        };
        let bits = f.wBitsPerSample;
        let bytes = (bits / 8) as usize;
        let channels = f.nChannels;
        if !(1..=32).contains(&channels) || bytes * channels as usize != f.nBlockAlign as usize {
            return Err("invalid WASAPI frame stride".into());
        }
        if kind == FLOAT && bits == 32 {
            Ok(Self::Float)
        } else if kind == PCM && matches!(bits,16|24|32) && valid <= bits {
            Ok(Self::Pcm{bytes,bits:if valid == 0 { bits } else { valid }})
        } else {
            Err("only float32 and signed PCM16/24/32 are supported".into())
        }
    }

    fn decode(self, src:&[u8], dst:&mut [f32]) {
        for (in_sample, out) in src.chunks_exact(self.bytes()).zip(dst) {
            let mut word = [0;4];
            // PCM valid bits are left-aligned even when padded.
            word[4-self.bytes()..].copy_from_slice(in_sample);
            let f = match self {
                Self::Float => f32::from_le_bytes(word),
                Self::Pcm{..} => i32::from_le_bytes(word) as f32 / 2147483648.,
            };
            *out = if f.is_finite() { f } else { 0. };
        }
    }

    fn encode(self, src:&[f32], dst:&mut [u8]) {
        for (&x, out) in src.iter().zip(dst.chunks_exact_mut(self.bytes())) {
            let x = if x.is_finite() { x.clamp(-1.,1.) } else { 0. };
            let word = match self {
                Self::Float => x.to_le_bytes(),
                Self::Pcm{bits,..} => {
                    let step = (1_i64 << (bits-1)) as f64;
                    let int = ((x as f64 * step).round().clamp(-step,step-1.)) as i32;
                    (int << (32-bits)).to_le_bytes()
                }
            };
            out.copy_from_slice(&word[4-self.bytes()..]);
        }
    }
}

// Mix formats returned by GetMixFormat are COM-allocated. Copy only fields
// declared in their cbSize, and never pass a truncated format back to a driver.
fn mix_description(mix:&Mix) -> Fallible<WAVEFORMATEXTENSIBLE> {
    let f = unsafe { mix.0.read_unaligned() };
    if f.wFormatTag == EXTENSIBLE {
        if f.cbSize < 22 { return Err("truncated WASAPI format".into()); }
        Ok(unsafe { mix.0.cast::<WAVEFORMATEXTENSIBLE>().read_unaligned() })
    } else {
        Ok(WAVEFORMATEXTENSIBLE { Format:f, ..Default::default() })
    }
}

fn pcm_format(rate:u32, channels:u16, bits:u16, valid:u16, extended:bool) -> WAVEFORMATEXTENSIBLE {
    let align = channels * (bits / 8);
    WAVEFORMATEXTENSIBLE {
        Format: WAVEFORMATEX {
            wFormatTag: if extended { EXTENSIBLE } else { 1 },
            nChannels: channels, nSamplesPerSec: rate,
            nAvgBytesPerSec: rate * align as u32, nBlockAlign:align,
            wBitsPerSample:bits, cbSize:if extended { 22 } else { 0 },
        },
        Samples: WAVEFORMATEXTENSIBLE_0 { wValidBitsPerSample:valid },
        dwChannelMask: match channels { 1=>4,2=>3,_=>0 },
        SubFormat: PCM,
    }
}

fn choose_exclusive(client:&IAudioClient, mut format:WAVEFORMATEXTENSIBLE, rate:u32) -> Fallible<WAVEFORMATEXTENSIBLE> {
    let channels = format.Format.nChannels;
    if !(1..=32).contains(&channels) { return Err("invalid channel count".into()); }
    let supported = |f:&WAVEFORMATEXTENSIBLE| {
        let ptr = ptr::addr_of!(f.Format);
        Encoding::from_format(f).is_ok() &&
            unsafe { client.IsFormatSupported(AUDCLNT_SHAREMODE_EXCLUSIVE, ptr, None) } == S_OK
    };
    format.Format.cbSize = if format.Format.wFormatTag == EXTENSIBLE { 22 } else { 0 };
    if format.Format.nSamplesPerSec == rate && supported(&format) { return Ok(format); }
    // Shared float mixers frequently mask exclusive-only integer hardware.
    for ch in [channels, 2, 1] {
        for (bits, valid, extended) in [(32,24,true),(24,24,true),(32,32,true),(16,16,true),(16,16,false),(24,24,false)] {
            if ch > 2 && !extended { continue; }
            let mut f = pcm_format(rate,ch,bits,valid,extended);
            if ch > 2 { f.dwChannelMask = format.dwChannelMask; }
            if supported(&f) { return Ok(f); }
        }
    }
    Err("exclusive mode does not support this sample rate or PCM format".into())
}

fn initialize(device:&IMMDevice, rate:u32, request:u32, mode:Mode) -> Fallible<(IAudioClient,u32,Encoding,usize)> {
    if !(8000..=768000).contains(&rate) || request > rate {
        return Err("unsupported WASAPI rate or callback size".into());
    }
    let activate = || -> WinResult<IAudioClient> { unsafe { device.Activate(CLSCTX_ALL,None) } };
    let exclusive = mode==Mode::Exclusive;
    let mut client = activate()?;
    if mode==Mode::Raw { unprocessed(&client)?; }
    let mix = Mix(unsafe { client.GetMixFormat()? });
    let mut format = mix_description(&mix)?;
    let flags = AUDCLNT_STREAMFLAGS_EVENTCALLBACK;
    let frames;
    if exclusive {
        format = choose_exclusive(&client, format,rate)?;
        let mut min_ticks = 0;
        unsafe { client.GetDevicePeriod(None, Some(&mut min_ticks))?; }
        if !(1..=10_000_000).contains(&min_ticks) { return Err("invalid device period".into()); }
        let duration = ticks(request,rate).max(min_ticks);
        let start = |c:&IAudioClient, time| unsafe {
            c.Initialize(AUDCLNT_SHAREMODE_EXCLUSIVE, flags, time, time, ptr::addr_of!(format.Format), None)
        };
        if let Err(e) = start(&client,duration) {
            if e.code() != AUDCLNT_E_BUFFER_SIZE_NOT_ALIGNED { return Err(e.into()); }
            // An unaligned exclusive open leaves the IAudioClient unusable.
            let aligned = unsafe { client.GetBufferSize()? };
            if aligned == 0 || aligned > rate { return Err(e.into()); }
            drop(client);
            client = activate()?;
            start(&client, ticks(aligned,rate))?;
        }
        frames = unsafe { client.GetBufferSize()? };
    } else {
        if format.Format.nSamplesPerSec != rate {
            return Err("shared mix rate changed".into());
        }
        let shared:IAudioClient3 = client.cast()?;
        frames = choose_period(request,periods(&shared,&mix)?).ok_or("no valid shared period")?;
        unsafe { shared.InitializeSharedAudioStream(flags,frames,mix.0,None)?; }
    }
    Ok((client,frames,Encoding::from_format(&format)?,format.Format.nChannels as usize))
}

fn qpc_ticks(frequency:i64) -> Option<u64> {
    let mut now = 0;
    unsafe { QueryPerformanceCounter(&mut now).ok()? };
    if now < 0 || frequency <= 0 {return None;}
    Some(((now as u128 * 10_000_000)/frequency as u128) as u64)
}

fn capture_age(now:Option<u64>, timestamp:u64, flags:u32, fallback:u64) -> u64 {
    // Capture timestamps are in 100 ns units, not raw QPC counts.
    if timestamp == 0 || (flags & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32) != 0 { return fallback; }
    now.and_then(|n|n.checked_sub(timestamp)).filter(|&t|t<=10_000_000).map_or(fallback,|t|t/10)
}

/// Keep one wake-up plus a short safety margin on long shared periods.
/// After a gap temporarily restore the full guard, then try the short margin again.
/// Exclusive events always require one complete device buffer.
#[derive(Default)]
pub(super) struct RenderQueue {
    active: bool,
    conservative: bool,
    /// Whole periods kept on top of the two-period guard: one more each
    /// time the queue runs dry although the guard is already in force, so a
    /// computer that cannot keep up with a short period stops clicking
    /// instead of clicking for ever. Given back one at a time after
    /// [`CALM_SECS`] without a gap.
    extra: u32,
    /// Frames asked for since the queue last ran dry.
    calm: u64,
}

/// The most periods the guard grows by.
const EXTRA_PERIODS: u32 = 4;
/// How long the queue must stay fed before one extra period is given back.
const CALM_SECS: u64 = 30;

impl RenderQueue {
    pub(super) fn request(&mut self, rate: u32, period: u32, capacity: u32, padding: Option<u32>) -> (u32, u32) {
        let Some(queued) = padding else { return (capacity, capacity); };
        let short = period <= rate / 300;
        if self.active && queued == 0 && capacity > period {
            if self.conservative || short {
                // Don't accrue hidden periods that never fitted in this endpoint.
                let available = capacity.div_ceil(period.max(1)).saturating_sub(2);
                self.extra = (self.extra + 1).min(EXTRA_PERIODS.min(available));
            }
            self.conservative = !short;
            self.calm = 0;
        } else if self.extra > 0 || self.conservative {
            self.calm += period as u64;
            if self.calm >= rate as u64 * CALM_SECS {
                if self.extra > 0 {
                    self.extra -= 1;
                } else {
                    self.conservative = false;
                }
                self.calm = 0;
            }
        }
        let reserve = if self.conservative || short {
            period
        } else {
            rate.div_ceil(500).max(period.div_ceil(5)).min(period)
        };
        let target = period.saturating_add(reserve).saturating_add(period.saturating_mul(self.extra)).min(capacity);
        self.active |= queued < target;
        (target.saturating_sub(queued), queued)
    }
}

struct Transfer<F> {
    channels:usize,
    rate:u32,
    encoding:Encoding,
    work:Vec<f32>,
    callback:F,
}
impl<F:FnMut(&mut[f32],usize,u64)> Transfer<F> {
    fn capture(&mut self, capture:&IAudioCaptureClient, frequency:i64) -> Fallible<bool> {
        let mut data = ptr::null_mut();
        let (mut frames, mut flags, mut timestamp) = (0,0,0);
        unsafe { capture.GetBuffer(&mut data,&mut frames,&mut flags,None,Some(&mut timestamp))?; }
        if frames == 0 { return Ok(false); }
        let count = frames as usize * self.channels;
        if count > self.work.len() || (flags & SILENT == 0 && data.is_null()) {
            unsafe { capture.ReleaseBuffer(frames)?; }
            return Err("invalid capture packet".into());
        }
        let samples = &mut self.work[..count];
        if flags & SILENT != 0 {
            samples.fill(0.);
        } else {
            // SAFETY: WASAPI owns frames * nBlockAlign bytes until ReleaseBuffer.
            // Count is bounded by the validated capacity and byte stride.
            let src = unsafe { std::slice::from_raw_parts(data,count*self.encoding.bytes()) };
            self.encoding.decode(src, samples);
        }
        unsafe { capture.ReleaseBuffer(frames)?; }
        let us = capture_age(qpc_ticks(frequency),timestamp,flags,(ticks(frames,self.rate)/10) as u64);
        (self.callback)(samples,self.channels,us);
        Ok(true)
    }

    fn render(&mut self, render:&IAudioRenderClient, frames:u32, queued:u32) -> Fallible<()> {
        if frames==0 {return Ok(());}
        let count = frames as usize * self.channels;
        let samples = &mut self.work[..count];
        samples.fill(0.);
        (self.callback)(samples,self.channels,(ticks(queued,self.rate)/10) as u64);
        // Keep driver buffers out of callback code, including unwinding callbacks.
        hand_over(render,self.encoding,samples,frames)
    }
}

fn hand_over(render:&IAudioRenderClient, encoding:Encoding, samples:&[f32], frames:u32) -> Fallible<()> {
    let data = unsafe { render.GetBuffer(frames)? };
    if data.is_null() {
        unsafe { render.ReleaseBuffer(frames,SILENT)?; }
        return Err("null render buffer".into());
    }
    // SAFETY: frames is positive and at most GetBufferSize. Do not retain
    // this exclusive mutable slice after release.
    let bytes = samples.len() * encoding.bytes();
    let dst = unsafe {
        // The renderer leases writable memory, not initialized Rust u8s.
        data.write_bytes(0, bytes);
        std::slice::from_raw_parts_mut(data, bytes)
    };
    encoding.encode(samples,dst);
    unsafe { render.ReleaseBuffer(frames,0)?; }
    Ok(())
}

/// How long a frame waits behind the engine, in the driver and on its way to
/// the converter, by the endpoint's own clock. Only for the delay on screen.
struct Behind {
    clock:Option<(IAudioClock,f64)>,
    rate:u32,
    next:u64,
    last:Option<f64>,
    held:f64,
}
impl Behind {
    fn new(client:&IAudioClient, rate:u32) -> Self {
        let clock = (|| -> WinResult<(IAudioClock,f64)> { unsafe {
            let clock = client.GetService::<IAudioClock>()?;
            let hz = clock.GetFrequency()? as f64;
            Ok((clock,hz))
        }})().ok().filter(|c|c.1>0.);
        Behind{clock,rate,next:0,last:None,held:0.}
    }

    /// The engine takes frame number `first` of the stream at `pass` (100 ns
    /// ticks). Microseconds until it is heard after that.
    fn look(&mut self, first:u64, pass:u64) -> u64 {
        if let Some((clock,hz)) = self.clock.as_ref().filter(|_|pass>=self.next) {
            self.next = pass + 2_500_000;
            let (mut at,mut stamp) = (0,0);
            if unsafe { clock.GetPosition(&mut at,Some(&mut stamp)) }.is_ok() && at>0 {
                let ahead = first as f64/self.rate as f64 - at as f64/hz;
                self.settle(stamp as f64 + ahead*1e7 - pass as f64);
            }
        }
        (self.held/10.) as u64
    }

    /// The clock also counts what the engine wanted and did not get, so after
    /// a gap the difference is too small for good, and never too large. The
    /// largest that two looks in a row agree on is the true one.
    fn settle(&mut self, hold:f64) {
        let both = self.last.replace(hold).map_or(0.,|last|last.min(hold));
        if both<=1e7 { self.held = self.held.max(both); }
    }
}

/// Every audio thread must run on time. Where the multimedia scheduler does
/// not take it (its service can be switched off), raise it by hand.
fn hurry() -> Option<AudioPriority> {
    let mut task=0;
    let raised = unsafe { AvSetMmThreadCharacteristicsW(w!("Pro Audio"),&mut task) }.ok().map(AudioPriority);
    if raised.is_none() { raise_by_hand(); }
    raised
}
fn raise_by_hand() { unsafe { let _ = SetThreadPriority(GetCurrentThread(),THREAD_PRIORITY_TIME_CRITICAL); } }

/// A running shared endpoint may have negotiated a different period.
fn running_period(client:&IAudioClient, capacity:u32) -> Option<u32> {
    let shared:IAudioClient3 = client.cast().ok()?;
    let (mut current,mut n) = (ptr::null_mut(),0);
    unsafe { shared.GetCurrentSharedModeEnginePeriod(&mut current,&mut n) }.ok()?;
    let _current=Mix(current);
    (n>0 && n<=capacity).then_some(n)
}

struct Request {
    name:String,
    input:bool,
    rate:u32,
    frames:u32,
    mode:Mode,
    effects:Option<effects::Found>,
    behind:Arc<AtomicU64>,
}

/// Frames of a microphone against the clock. Some drivers deliver another
/// rate than they name when asked for less than their usual period (Firefox
/// gave the short periods up for that): every note would be off.
#[derive(Default)]
struct Tally { packets:u32, start:Option<([u64;2],u32)>, frames:u64 }
impl Tally {
    /// The most the count may differ from the clock.
    const SLACK:f64=0.04;

    /// A packet of `frames`: its first frame's time by the driver (0 when not
    /// known) and its arrival, in 100 ns ticks. Says whether the rate is
    /// right, once that is certain. Either clock is good enough to clear it.
    fn add(&mut self, frames:u32, stamp:u64, arrival:u64, rate:u32) -> Option<bool> {
        self.packets+=1;
        // What had piled up before the start comes in a rush.
        if self.packets<=4 {return None;}
        self.frames+=frames as u64;
        let (start,first)=*self.start.get_or_insert(([stamp,arrival],frames));
        // Between the two first frames lie all packets but this one; between
        // the two arrivals all but the first.
        let counts=[self.frames-frames as u64,self.frames-first as u64];
        let span=arrival.saturating_sub(start[1]);
        if span<1_500_000 {return None;}
        let near=|from:u64,to:u64,count:u64|{
            from!=0 && to>from && ((count as f64*1e7/((to-from) as f64*rate as f64))-1.).abs()<=Self::SLACK
        };
        if near(start[0],stamp,counts[0]) || near(start[1],arrival,counts[1]) {return Some(true);}
        (span>=4_000_000).then_some(false)
    }
}

/// Listen to a microphone for a moment, before anyone is told it is open,
/// and refuse it if it runs at another rate than its format says.
fn check_rate(event:&Event, capture:&IAudioCaptureClient, frequency:i64, rate:u32, stop:&AtomicBool) -> Fallible<()> {
    let mut tally=Tally::default();
    let begun=Instant::now();
    while begun.elapsed()<Duration::from_secs(1) && !stop.load(Ordering::Acquire) {
        unsafe { WaitForSingleObject(event.0,20) };
        loop {
            let (mut data,mut frames,mut flags,mut stamp)=(ptr::null_mut(),0,0,0);
            unsafe {
                capture.GetBuffer(&mut data,&mut frames,&mut flags,None,Some(&mut stamp))?;
                if frames==0 {break;}
                capture.ReleaseBuffer(frames)?;
            }
            if flags & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32!=0 {stamp=0;}
            match tally.add(frames,stamp,qpc_ticks(frequency).unwrap_or(0),rate) {
                Some(true)=>return Ok(()),
                Some(false)=>return Err("the microphone does not keep the rate it names".into()),
                None=>{}
            }
        }
    }
    Ok(())
}

fn run(
    request:Request,
    callback:impl FnMut(&mut[f32],usize,u64),
    stop:&AtomicBool,
    ready:&mpsc::Sender<Result<u32,String>>,
) -> Fallible<()> {
    let Request{name,input,rate,frames,mode,effects,behind}=request;
    let exclusive=mode==Mode::Exclusive;
    let _com = Apartment::start()?;
    let device=endpoint(&name,input)?;
    // Declare the event before the client so it outlives the event registration.
    let event=Event(unsafe { CreateEventW(None,false,false,None)? });
    let mut queue = RenderQueue::default();
    let (client,period,encoding,channels)=initialize(&device,rate,frames,mode)?;
    effects::note(&client,effects.as_ref());
    let capacity = unsafe { client.GetBufferSize()? };
    if period == 0 || period > capacity || capacity > rate {
        return Err("invalid endpoint buffer capacity".into());
    }
    unsafe { client.SetEventHandle(event.0)?; }
    let mut transfer=Transfer{
        channels,rate,encoding,
        work:vec![0.;capacity as usize*channels],
        callback,
    };
    let mut frequency=0;
    unsafe { QueryPerformanceFrequency(&mut frequency)?; }
    let mut prime=0;
    let (capture,render) = if input {
        (Some(unsafe { client.GetService::<IAudioCaptureClient>()? }),None)
    } else {
        let render=unsafe { client.GetService::<IAudioRenderClient>()? };
        // Prime with silence. Shared buffers can exceed a single callback.
        // The engine may consume the entire silent pre-roll on Start.
        // Arm underrun fallback only after a real render request.
        prime = RenderQueue::default().request(rate, period, capacity, (!exclusive).then_some(0)).0;
        unsafe {
            render.GetBuffer(prime)?;
            render.ReleaseBuffer(prime,SILENT)?;
        }
        (None,Some(render))
    };
    if stop.load(Ordering::Acquire) {return Ok(());}
    let _priority=hurry();
    unsafe { client.Start()?; }
    let _running=Running(&client);
    let actual=if exclusive {period} else {running_period(&client,capacity).unwrap_or(period)};
    if let Some(capture)=capture.as_ref().filter(|_|!exclusive) {
        let mut usual=0;
        let known=unsafe { client.GetDevicePeriod(Some(&mut usual),None) }.is_ok();
        // A tenth less than the usual period is another period, not rounding.
        if known && ticks(actual,rate)*10 < usual*9 { check_rate(&event,capture,frequency,rate,stop)?; }
    }
    if ready.send(Ok(actual)).is_err() {return Ok(());}
    let mut gauge=(!input && !exclusive).then(||Behind::new(&client,rate));
    let mut written=prime as u64;
    let mut last_signal=Instant::now();
    while !stop.load(Ordering::Acquire) {
        match unsafe { WaitForSingleObject(event.0,20) } {
            WAIT_OBJECT_0 => last_signal=Instant::now(),
            WAIT_TIMEOUT if last_signal.elapsed()<Duration::from_secs(2) => continue,
            _ => return Err("WASAPI event stream stopped".into()),
        }
        if stop.load(Ordering::Acquire) {break;}
        if let Some(capture)=&capture {
            // Shared capture can have several outstanding packets. Exclusive
            // event mode only grants one full buffer per event.
            while transfer.capture(capture,frequency)? && !exclusive && !stop.load(Ordering::Acquire) {}
        } else if let Some(render)=&render {
            let padding = if exclusive {
                None
            } else {
                Some(unsafe { client.GetCurrentPadding()? })
            };
            let woken=qpc_ticks(frequency);
            let (n, queued) = queue.request(rate, actual, capacity, padding);
            transfer.render(render,n,queued)?;
            // For the display only, after the work is done: the engine comes
            // for this block one period after it woke this thread.
            if let (Some(gauge),Some(woken),true)=(&mut gauge,woken,n>0) {
                let wait=ticks(actual,rate) as u64;
                let held=gauge.look(written,woken+wait+ticks(queued,rate) as u64);
                behind.store(wait/10+held,Ordering::Relaxed);
            }
            written+=n as u64;
        }
    }
    Ok(())
}

pub(super) struct Stream {
    pub(super) frames:u32,
    stop:Arc<AtomicBool>,
    worker:Option<thread::JoinHandle<()>>,
    /// Microseconds from handing over a block until it is heard, beyond what
    /// was still queued before it: the engine's period and the driver.
    pub(super) behind:Arc<AtomicU64>,
}
impl Stream {
    pub(super) fn failed(&self)->bool {
        self.worker.as_ref().is_some_and(|t|t.is_finished())
    }
}
impl Drop for Stream {
    fn drop(&mut self){
        self.stop.store(true,Ordering::Release);
        if let Some(thread)=self.worker.take() { let _=thread.join(); }
    }
}

pub(super) fn open(
    name:&str,input:bool,rate:u32,frames:u32,mode:Mode,effects:Option<effects::Found>,
    callback:impl FnMut(&mut[f32],usize,u64)+Send+'static,
)->Result<Stream,String> {
    let behind=Arc::new(AtomicU64::new(0));
    let req=Request{name:name.to_owned(),input,rate,frames,mode,effects,behind:behind.clone()};
    let stop=Arc::new(AtomicBool::new(false));
    let quit=stop.clone();
    let (ready,rx)=mpsc::channel();
    let worker=thread::Builder::new().name(if input {"WASAPI mic"} else {"WASAPI playback"}.into()).spawn(move||{
        if let Err(err)=run(req,callback,&quit,&ready) {
            let _=ready.send(Err(format!("WASAPI: {err}")));
        }
    }).map_err(|e|e.to_string())?;
    match rx.recv_timeout(Duration::from_secs(6)) {
        Ok(Ok(actual))=>Ok(Stream{frames:actual,stop,worker:Some(worker),behind}),
        Ok(Err(message))=>{let _=worker.join();Err(message)}
        Err(e)=>{
            // Prevent a late driver start from ever touching the audio callback.
            stop.store(true,Ordering::Release);
            Err(format!("WASAPI: {e}"))
        }
    }
}

pub(super) mod voice;
pub(super) mod effects;
#[cfg(test)]
pub(super) mod bench;
#[cfg(test)]
mod rig;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_first_event_after_silent_prefill_is_not_a_runtime_underrun() {
        let mut q = RenderQueue::default();
        assert_eq!(q.request(48_000, 480, 1920, Some(576)), (0, 576));
        assert_eq!(q.request(48_000, 480, 1920, Some(0)), (576, 0));
        for _ in 0..500 {
            assert_eq!(q.request(48_000, 480, 1920, Some(96)), (480, 96));
        }
        assert_eq!(q.request(48_000, 480, 1920, Some(0)), (960, 0));
        assert_eq!(q.request(48_000, 480, 1920, Some(480)), (480, 480));
    }

    #[test]
    fn a_queue_that_keeps_running_dry_grows_and_later_shrinks_back() {
        // A 2.7 ms period: two periods from the start, which the old guard
        // could not raise however often the queue ran dry.
        let mut q = RenderQueue::default();
        assert_eq!(q.request(48_000, 128, 2048, Some(0)), (256, 0));
        assert_eq!(q.request(48_000, 128, 2048, Some(128)), (128, 128));
        // Dry again and again: one more period each time, up to four more.
        for extra in 1..=6u32 {
            let (frames, queued) = q.request(48_000, 128, 2048, Some(0));
            assert_eq!((frames, queued), (128 * (2 + extra.min(EXTRA_PERIODS)), 0));
        }
        // Fed for 30 s at a time, it gives them back one by one.
        let period_count = 48_000 * CALM_SECS as u32 / 128 + 1;
        for left in (0..EXTRA_PERIODS).rev() {
            for _ in 0..period_count {
                q.request(48_000, 128, 2048, Some(128));
            }
            assert_eq!(q.request(48_000, 128, 2048, Some(128)).0, 128 * (1 + left), "{left} extra periods left");
        }
        // Never more than the endpoint holds.
        let mut small = RenderQueue::default();
        small.request(48_000, 128, 300, Some(0));
        for _ in 0..8 {
            assert!(small.request(48_000, 128, 300, Some(0)).0 <= 300);
        }
        // A long period: the first gap brings the two-period guard, the next ones grow it.
        let mut long = RenderQueue::default();
        long.request(48_000, 480, 4800, Some(0));
        assert_eq!(long.request(48_000, 480, 4800, Some(0)), (960, 0));
        assert_eq!(long.request(48_000, 480, 4800, Some(0)), (1440, 0));
    }

    #[test]
    fn long_period_recovers_low_latency_only_after_uninterrupted_playback() {
        for (rate, period, reserve) in [(48_000u32, 480, 96), (44_100, 441, 89)] {
            let mut q = RenderQueue::default();
            let mut next = |queued| q.request(rate, period, period * 2, Some(queued)).0;
            assert_eq!(next(0), period + reserve);
            let calm = rate * CALM_SECS as u32 / period;
            for _ in 0..3 {
                assert_eq!(next(0), 2 * period);
                for _ in 1..calm { assert_eq!(next(period), period); }
            }
            // No stream restart. Let the old padding play out without skipping audio.
            assert_eq!(next(period), reserve);
            assert_eq!(next(reserve), period);
            assert_eq!(next(0), period * 2);
        }
    }

    #[test]
    fn realtek_shared_queue_budget() {
        let mut q = RenderQueue::default();
        let prime = q.request(48_000, 480, 1920, Some(0)).0;
        let (frames, queued) = q.request(48_000, 480, 1920, Some(prime - 480));
        eprintln!("shared 48k prime={prime} next={frames} queued={queued} frames");
        assert_eq!((frames, queued), (480, 96));
        assert_eq!(q.request(48_000, 480, 1920, Some(0)), (960, 0));
        assert_eq!(q.request(48_000, 480, 1920, Some(480)), (480, 480));
        let mut cd = RenderQueue::default();
        assert_eq!(cd.request(44_100, 441, 1024, Some(0)), (530, 0));
        assert_eq!(cd.request(44_100, 441, 500, Some(60)), (440, 60));
    }

    #[test]
    fn shared_period_is_legal_and_never_rounded_to_zero() {
        let limits=(48000,480,48,96,488);
        assert_eq!(choose_period(0,limits),Some(96));
        assert_eq!(choose_period(32,limits),Some(96));
        assert_eq!(choose_period(128,limits),Some(144));
        assert_eq!(choose_period(1024,limits),Some(480));
        assert_eq!(choose_period(64,(48000,480,480,480,480)),Some(480));
        assert_eq!(choose_period(0,(48000,480,0,96,480)),None);
        assert_eq!(choose_period(0,(48000,480,48,49,60)),None);
        assert_eq!(ticks(480,48000),100000);
        assert_eq!(ticks(128,44100),29025);
    }

    #[test]
    fn shared_render_does_not_fill_an_oversized_endpoint_queue() {
        assert_eq!(RenderQueue::default().request(48_000, 128, 2048, Some(0)), (256, 0));
        assert_eq!(RenderQueue::default().request(48_000, 128, 2048, Some(128)), (128, 128));
        assert_eq!(RenderQueue::default().request(48_000, 128, 192, Some(64)), (128, 64));
        assert_eq!(RenderQueue::default().request(48_000, 128, 2048, Some(384)), (0, 384));
        assert_eq!(RenderQueue::default().request(48_000, 128, 128, None), (128, 128));
    }

    /// Packets of `size` frames from a driver that says 48 kHz and delivers
    /// `real`: the verdict and the packets it took. Every packet but the
    /// first is up to `late` ms late; without `stamps` only that is known.
    fn listen(size: u32, real: f64, late: f64, stamps: bool) -> (Option<bool>, u32) {
        let (mut tally, mut seed) = (Tally::default(), 0x2545_f491_4f6c_dd1du64);
        for n in 1..=400u32 {
            seed ^= seed << 13; seed ^= seed >> 7; seed ^= seed << 17;
            let start = 5e7 + (n - 1) as f64 * size as f64 / real * 1e7;
            let arrival = start + size as f64 / real * 1e7 + (seed >> 40) as f64 / (1u64 << 24) as f64 * late * 1e4;
            // The first four arrive together, as after a slow start.
            let arrival = if n <= 4 { 5e7 + 4. * size as f64 / real * 1e7 } else { arrival };
            let verdict = tally.add(size, if stamps { start as u64 } else { 0 }, arrival as u64, 48_000);
            if verdict.is_some() { return (verdict, n); }
        }
        (None, 400)
    }

    #[test]
    fn a_microphone_that_runs_at_another_rate_than_it_says_is_noticed() {
        for size in [128, 144, 256, 240] {
            for stamps in [true, false] {
                for real in [48_000., 47_990., 48_100.] {
                    let (verdict, packets) = listen(size, real, 4., stamps);
                    assert_eq!(verdict, Some(true), "{size} at {real}");
                    let secs = (packets * size) as f64 / real;
                    assert!(secs < 0.25, "a sound microphone waits {secs} s");
                }
                // 44.1 for 48 kHz: 1.5 semitones; the half, the double.
                for real in [44_100., 24_000., 96_000.] {
                    assert_eq!(listen(size, real, 4., stamps).0, Some(false), "{size} at {real}");
                }
            }
        }
        // A thread that wakes up late does not condemn a driver with stamps.
        assert_eq!(listen(128, 48_000., 20., true).0, Some(true));
    }

    #[test]
    fn what_waits_behind_the_engine_is_not_underrated_after_a_gap() {
        let mut b = Behind { clock: None, rate: 48_000, next: 0, last: None, held: 0. };
        let mut at = |ms: f64| { b.settle(ms * 1e4); b.held / 1e4 };
        assert_eq!(at(3.), 0.);          // still starting
        assert_eq!(at(15.8), 3.);
        assert_eq!(at(15.7), 15.7);
        assert_eq!(at(7.8), 15.7);       // 384 frames were missing: no news
        assert_eq!(at(7.8), 15.7);
        assert_eq!(at(400.), 15.7);      // one odd reading
        assert_eq!(at(15.7), 15.7);
        assert_eq!(at(5000.), 15.7);     // nonsense
        assert_eq!(at(5000.), 15.7);
    }

    #[test]
    fn an_audio_thread_is_urgent_with_or_without_the_multimedia_scheduler() {
        use windows::Win32::System::Threading::GetThreadPriority;
        thread::spawn(|| {
            let held = hurry();
            let level = unsafe { GetThreadPriority(GetCurrentThread()) };
            assert!(held.is_some() || level == THREAD_PRIORITY_TIME_CRITICAL.0, "{level}");
            drop(held);
            raise_by_hand();
            assert_eq!(unsafe { GetThreadPriority(GetCurrentThread()) }, THREAD_PRIORITY_TIME_CRITICAL.0);
        }).join().unwrap();
    }

    #[test]
    fn capture_latency_uses_the_driver_clock_or_packet_estimate() {
        assert_eq!(capture_age(Some(1_123_450),1_000_000,0,10000),12345);
        assert_eq!(capture_age(Some(2000),3000,0,200),200);
        assert_eq!(capture_age(Some(2000),1,AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32,120),120);
        assert_eq!(capture_age(None,0,0,100),100);
    }

    #[test]
    fn multichannel_pcm_float_valid_bits_and_clipping() {
        let input=[-1.0,1.0,-0.5,0.5,0.0,1.1,f32::INFINITY,f32::NAN];
        for (bits,valid,extended) in [(16,16,false),(24,24,true),(32,24,true),(32,32,true),(32,32,false)] {
            let mut format=pcm_format(48000,2,bits,valid,extended);
            if bits==32 && !extended { format.Format.wFormatTag=3; }
            let encoding=Encoding::from_format(&format).unwrap();
            let mut bytes=vec![0;encoding.bytes()*input.len()];
            let mut out=[0.;8];
            encoding.encode(&input,&mut bytes);
            if bits==32 && valid==24 { assert!(bytes.chunks(4).all(|x|x[0]==0)); }
            encoding.decode(&bytes,&mut out);
            for (have,want) in out.into_iter().zip([-1.,1.,-0.5,0.5,0.,1.,0.,0.]) {
                assert!((have-want).abs()<=1./32768.);
            }
            format.Format.nBlockAlign=1;
            assert!(Encoding::from_format(&format).is_err());
        }
    }

    #[test]
    #[ignore="read default endpoint period capabilities only; opens no stream"]
    fn read_default_endpoint_limits() {
        for input in [false,true] {
            let name = {
                let _com = Apartment::start().unwrap();
                friendly_name(&endpoint("",input).unwrap()).unwrap()
            };
            let result=limits("",input).unwrap();
            assert_eq!(limits(&name,input).unwrap(),result);
            eprintln!("WASAPI input={input} (rate,default,step,min,max)={result:?}");
            assert!(choose_period(0,result).is_some());
        }
    }
}
