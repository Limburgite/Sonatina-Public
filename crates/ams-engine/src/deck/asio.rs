//! Host for a user-selected, installed Windows x64 ASIO driver.
//!
//! The ABI has no callback context. One live session owns the callback
//! slots in this process. A dedicated STA owns the COM object, creates
//! output-only buffers initially, and rebuilds them for capture on request.
//! Registry enumeration never loads drivers. No SDK, DLL, driver settings
//! changes, or system audio routing changes are required here.

use std::{
    ffi::c_void,
    ptr::{self, null_mut},
    sync::{
        atomic::{AtomicBool, AtomicPtr, AtomicU32, Ordering::SeqCst},
        mpsc::{channel, sync_channel, Receiver, RecvTimeoutError, Sender, SyncSender},
        Arc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

type Handle = *mut c_void;
type AudioFn = Box<dyn FnMut(&mut [f32], usize, u64) + Send + 'static>;
type Outcome<T> = Result<T, String>;
type Reply<T> = SyncSender<Outcome<T>>;

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Guid(u32, u16, u16, [u8; 8]);

#[link(name = "advapi32")]
extern "system" {
    fn RegOpenKeyExW(root: Handle, path: *const u16, opt: u32, access: u32, key: *mut Handle) -> i32;
    fn RegCloseKey(key: Handle) -> i32;
    fn RegEnumKeyExW(key: Handle, index: u32, text: *mut u16, len: *mut u32, reserved: Handle, class: Handle, class_len: Handle, time: Handle) -> i32;
    fn RegGetValueW(key: Handle, path: *const u16, name: *const u16, flags: u32, ty: Handle, value: Handle, bytes: *mut u32) -> i32;
}

#[link(name = "ole32")]
extern "system" {
    fn CLSIDFromString(text: *const u16, id: *mut Guid) -> i32;
    fn CoInitializeEx(reserved: Handle, opt: u32) -> i32;
    fn CoUninitialize();
    fn CoCreateInstance(class: *const Guid, outer: Handle, context: u32, iid: *const Guid, obj: *mut Handle) -> i32;
}

#[repr(C)]
#[derive(Default)]
struct Message {
    window: Handle,
    code: u32,
    w: usize,
    l: isize,
    time: u32,
    x: i32,
    y: i32,
    private: u32,
}

#[link(name = "user32")]
extern "system" {
    fn GetActiveWindow() -> Handle;
    fn GetDesktopWindow() -> Handle;
    fn PeekMessageW(msg: *mut Message, hwnd: Handle, lo: u32, hi: u32, flags: u32) -> i32;
    fn TranslateMessage(msg: *const Message) -> i32;
    fn DispatchMessageW(msg: *const Message) -> isize;
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

fn installed() -> Vec<(String, Guid)> {
    let mut list = Vec::new();
    let mut key = null_mut();
    let hklm = 0x80000002u32 as i32 as isize as Handle;
    // Query only the machine-wide 64-bit driver list, never an arbitrary path
    // received from configuration or a project.
    unsafe {
        if RegOpenKeyExW(hklm, wide(r"SOFTWARE\ASIO").as_ptr(), 0, 0x109, &mut key) != 0 {
            return list;
        }
        let value = wide("CLSID");
        for i in 0..1024 {
            let mut name = [0u16; 257];
            let mut n = 256;
            if RegEnumKeyExW(key, i, name.as_mut_ptr(), &mut n, null_mut(), null_mut(), null_mut(), null_mut()) != 0 {
                break;
            }
            let mut text = [0u16; 64];
            let mut bytes = std::mem::size_of_val(&text) as u32;
            let mut id = Guid::default();
            if RegGetValueW(key, name.as_ptr(), value.as_ptr(), 2, null_mut(), text.as_mut_ptr().cast(), &mut bytes) == 0
                && text[0] == b'{' as u16 && text[37] == b'}' as u16 && text[38] == 0
                && CLSIDFromString(text.as_ptr(), &mut id) == 0
            {
                if let Ok(s) = String::from_utf16(&name[..n as usize]) {
                    list.push((s, id));
                }
            }
        }
        RegCloseKey(key);
    }
    list.sort_by(|x,y| x.0.cmp(&y.0));
    list
}

pub(super) fn drivers() -> Vec<String> {
    installed().into_iter().map(|(name, _)| name).collect()
}

// The x64 COM calling convention is also the x64 C++ member convention.
// Windows long remains signed 32-bit. Unused virtual slots are opaque.
type Call = unsafe extern "system" fn(Handle) -> i32;
#[repr(C)]
struct Methods {
    unknown: [usize; 2],
    release: unsafe extern "system" fn(Handle) -> u32,
    init: unsafe extern "system" fn(Handle, Handle) -> i32,
    identity: [usize; 3],
    start: Call,
    stop: Call,
    channels: unsafe extern "system" fn(Handle, *mut i32, *mut i32) -> i32,
    latencies: unsafe extern "system" fn(Handle, *mut i32, *mut i32) -> i32,
    sizes: unsafe extern "system" fn(Handle, *mut i32, *mut i32, *mut i32, *mut i32) -> i32,
    can_rate: usize,
    rate: unsafe extern "system" fn(Handle, *mut f64) -> i32,
    clocks: [usize; 4],
    describe: unsafe extern "system" fn(Handle, *mut Channel) -> i32,
    allocate: unsafe extern "system" fn(Handle, *mut Buffers, i32, i32, *const Hooks) -> i32,
    free: Call,
    optional: [usize; 2],
    ready: Call,
}

#[repr(C)]
#[derive(Default)]
struct Channel {
    index: i32,
    capture: i32,
    active: i32,
    group: i32,
    encoding: i32,
    name: [u8; 32],
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Buffers {
    capture: i32,
    index: i32,
    pages: [*mut u8; 2],
}

#[repr(C)]
struct Hooks {
    switch: extern "system" fn(i32, i32),
    rate_changed: extern "system" fn(f64),
    message: extern "system" fn(i32, i32, Handle, Handle) -> i32,
    timed: extern "system" fn(Handle, i32, i32) -> Handle,
}

const _: () = {
    assert!(std::mem::size_of::<Buffers>() == 24);
    assert!(std::mem::size_of::<Channel>() == 52);
    assert!(std::mem::size_of::<Message>() == 48);
    assert!(std::mem::size_of::<Methods>() == 24 * 8);
    assert!(std::mem::size_of::<Hooks>() == 32);
};

fn frame_count(request: u32, low: i32, high: i32, preferred: i32, step: i32) -> Outcome<u32> {
    if low <= 0 || high < low || !(low..=high).contains(&preferred) || step < -1 {
        return Err("ASIO: invalid buffer limits".into());
    }
    // A non-stepped driver may require its control panel for changes.
    let chosen = if request == 0 || step == 0 {
        preferred as u32
    } else {
        let target = request.clamp(low as u32, high as u32);
        if step == -1 {
            (0..31).map(|p| 1u32 << p)
                .filter(|&n| n >= low as u32 && n <= high as u32)
                .min_by_key(|n| n.abs_diff(target)).unwrap_or(preferred as u32)
        } else {
            let (low, high, step) = (low as u32, high as u32, step as u32);
            low + ((target - low + step / 2) / step).min((high - low) / step) * step
        }
    };
    if chosen > 32_768 {
        return Err("ASIO: buffer too large".into());
    }
    Ok(chosen)
}

#[derive(Clone, Copy, Debug)]
enum Format {
    Integer { bits: u32, bytes: usize },
    Float32,
    Float64,
}

impl Format {
    fn decode(tag: i32) -> Outcome<Self> {
        // Windows drivers generally expose little-endian PCM. Reject DSD
        // and unfamiliar layouts before any audio stream is started.
        Ok(match tag {
            16 => Self::Integer { bits:16, bytes:2 },
            17 => Self::Integer { bits:24, bytes:3 },
            18 => Self::Integer { bits:32, bytes:4 },
            19 => Self::Float32,
            20 => Self::Float64,
            24..=27 => Self::Integer { bits:[16,18,20,24][(tag - 24) as usize], bytes:4 },
            _ => return Err(format!("ASIO: unsupported sample format {tag}")),
        })
    }

    fn width(self) -> usize {
        match self {
            Self::Integer{bytes,..} => bytes,
            Self::Float32 => 4,
            Self::Float64 => 8,
        }
    }

    // SAFETY: the caller holds the page selected by the driver for the
    // complete block, with width() bytes available at each sample address.
    unsafe fn read(self, p: *const u8) -> f32 {
        let v = match self {
            Self::Integer{bits,bytes} => {
                let mut b=[0u8;4];
                ptr::copy_nonoverlapping(p,b.as_mut_ptr(),bytes);
                let shift=32-bits;
                ((i32::from_le_bytes(b) << shift) >> shift) as f32 / (1u32 << (bits-1)) as f32
            }
            Self::Float32 => p.cast::<f32>().read_unaligned(),
            Self::Float64 => p.cast::<f64>().read_unaligned() as f32,
        };
        if v.is_finite() { v } else { 0. }
    }

    unsafe fn write(self, p:*mut u8, sample:f32) {
        let v=if sample.is_finite() {sample.clamp(-1.,1.)} else {0.};
        match self {
            Self::Integer{bits,bytes} => {
                let full=1i64 << (bits-1);
                let q=((v as f64 * full as f64).round() as i64).clamp(-full,full-1) as i32;
                ptr::copy_nonoverlapping(q.to_le_bytes().as_ptr(),p,bytes);
            }
            Self::Float32 => p.cast::<f32>().write_unaligned(v),
            Self::Float64 => p.cast::<f64>().write_unaligned(v as f64),
        }
    }
}

// The render and capture closures, interleaved scratch buffers and native
// pages are prepared on the control thread before publication. A normal
// callback does no allocation, locking, registry access or COM activation.
struct Audio {
    render: AudioFn,
    capture: Option<AudioFn>,
    playback: Vec<f32>,
    microphone: Vec<f32>,
    outputs: usize,
    pages: [Buffers; 3],
    formats: [Format; 3],
    first_input: bool,
    input_us: u64,
    output_us: u64,
    notify: Option<(Call, Handle)>,
}

impl Audio {
    fn new(render: AudioFn, frames: usize, outputs: usize) -> Self {
        Self {
            render, capture: None, microphone: vec![0.; frames],
            playback: vec![0.; frames * outputs], outputs,
            pages: [Buffers::default(); 3], formats: [Format::Float32; 3],
            first_input: true, input_us: 0, output_us: 0, notify: None,
        }
    }

    fn silence(&self, index: usize) {
        for channel in 0..self.outputs {
            unsafe {
                ptr::write_bytes(self.pages[channel].pages[index], 0,
                    self.formats[channel].width() * self.microphone.len());
            }
        }
    }

    fn process(&mut self, index: usize) {
        if let Some(capture) = self.capture.as_mut() {
            if self.first_input {
                // Some drivers deliver an undefined first input page.
                self.microphone.fill(0.);
                self.first_input = false;
            } else {
                let p = self.pages[self.outputs].pages[index];
                let fmt = self.formats[self.outputs];
                for (i,s) in self.microphone.iter_mut().enumerate() {
                    *s = unsafe {fmt.read(p.add(i * fmt.width()))};
                }
            }
            capture(&mut self.microphone, 1, self.input_us);
        }

        self.playback.fill(0.);
        (self.render)(&mut self.playback, self.outputs, self.output_us);
        for channel in 0..self.outputs {
            let p = self.pages[channel].pages[index];
            let fmt = self.formats[channel];
            for (i,&sample) in self.playback[channel..].iter().step_by(self.outputs).enumerate() {
                unsafe { fmt.write(p.add(i * fmt.width()), sample); }
            }
        }
        // This is the one ASIO call explicitly made from the audio thread
        // when the driver advertises early output readiness.
        if let Some((ready, device)) = self.notify {
            unsafe { ready(device); }
        }
    }
}

static TAKEN: AtomicBool = AtomicBool::new(false);
static FAULT: AtomicBool = AtomicBool::new(false);
static RATE: AtomicU32 = AtomicU32::new(0);
static TICKS: AtomicU32 = AtomicU32::new(0);
static BUSY: AtomicBool = AtomicBool::new(false);
static LIVE: AtomicPtr<Audio> = AtomicPtr::new(null_mut());

extern "system" fn switch(index: i32, _direct: i32) {
    if !matches!(index, 0|1) || BUSY.swap(true, SeqCst) {
        FAULT.store(true, SeqCst);
        return;
    }
    let raw = LIVE.load(SeqCst);
    if !raw.is_null() {
        // Exclusive access between LIVE publication and withdrawal. BUSY
        // rejects overlapping calls and must be clear before reclamation.
        let audio=unsafe {&mut *raw};
        let index=index as usize;
        if FAULT.load(SeqCst) || std::panic::catch_unwind(std::panic::AssertUnwindSafe(
            || audio.process(index)
        )).is_err() {
            audio.silence(index);
            FAULT.store(true, SeqCst);
        }
        TICKS.fetch_add(1, SeqCst);
    }
    BUSY.store(false, SeqCst);
}

extern "system" fn rate_changed(rate: f64) {
    if !rate.is_finite() || (rate - RATE.load(SeqCst) as f64).abs() > 0.5 {
        FAULT.store(true, SeqCst);
    }
}

extern "system" fn message(selector: i32, value: i32, _: Handle, _: Handle) -> i32 {
    match selector {
        1 => i32::from(matches!(value, 2..=6)), // selector supported
        2 => 2,                                // engine version
        3..=6 => {                             // reset, resize, resync, latency change
            FAULT.store(true, SeqCst);
            1
        }
        _ => 0, // no timecode, transport, or host control support
    }
}
extern "system" fn timed(_: Handle, index: i32, direct: i32) -> Handle {
    switch(index,direct);
    null_mut()
}
static HOOKS: Hooks = Hooks { switch, rate_changed, message, timed };

fn check(code: i32, operation:&str) -> Outcome<()> {
    if code == 0 { Ok(()) } else { Err(format!("ASIO {operation}: {code}")) }
}

// Both the UI handle and the driver thread must be gone before a new
// driver can take the context-free callback slots. A hung vendor DLL must
// not block the UI indefinitely, nor let a fresh session claim its memory.
struct Lease;
impl Drop for Lease {
    fn drop(&mut self) { TAKEN.store(false, SeqCst); }
}

fn reply<T>(rx: Receiver<Outcome<T>>) -> Outcome<T> {
    match rx.recv_timeout(Duration::from_secs(8)) {
        Ok(result) => result,
        Err(RecvTimeoutError::Disconnected) => Err("ASIO: offline".into()),
        Err(RecvTimeoutError::Timeout) => {
            FAULT.store(true, SeqCst);
            Err("ASIO: driver timeout".into())
        }
    }
}

struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) { unsafe {CoUninitialize();} }
}
struct Device(Handle);
impl Device {
    fn methods(&self) -> &Methods {
        unsafe { &**self.0.cast::<*const Methods>() }
    }
    fn create(id:Guid, window:usize) -> Outcome<Self> {
        let mut p=null_mut();
        unsafe {
            // ASIO uses the registered class ID as its interface ID.
            check(CoCreateInstance(&id, null_mut(), 1, &id, &mut p), "COM")?;
            if p.is_null() { return Err("ASIO: null COM object".into()); }
            let dev=Self(p);
            let owner=if window==0 {GetDesktopWindow()} else {window as Handle};
            if (dev.methods().init)(p, owner) == 0 {
                return Err("ASIO: driver initialization failed".into());
            }
            Ok(dev)
        }
    }
    fn check_rate(&self, rate:u32) -> Outcome<()> {
        let mut current=0.;
        check(unsafe {(self.methods().rate)(self.0, &mut current)}, "rate")?;
        if !current.is_finite() || (current-rate as f64).abs()>0.5 {
            return Err(format!("ASIO: driver {current} Hz, project {rate} Hz"));
        }
        Ok(())
    }
}
impl Drop for Device {
    fn drop(&mut self) {
        unsafe {(self.methods().release)(self.0);}
    }
}

struct Session {
    device: Device,
    audio: *mut Audio,
    frames: u32,
    rate: u32,
    has_input: bool,
    allocated: bool,
    running: bool,
}
impl Session {
    fn new(id:Guid, window:usize, rate:u32, request:u32, render:AudioFn) -> Outcome<Self> {
        let device = Device::create(id,window)?;
        device.check_rate(rate)?;
        let v = device.methods();
        let p = device.0;
        let (mut inputs,mut outputs) = (0,0);
        let (mut low,mut high,mut preferred,mut step) = (0,0,0,0);
        unsafe {
            check((v.channels)(p,&mut inputs,&mut outputs),"channels")?;
            check((v.sizes)(p,&mut low,&mut high,&mut preferred,&mut step),"limits")?;
        }
        if outputs < 1 {return Err("ASIO: no output channels".into());}
        let frames=frame_count(request,low,high,preferred,step)?;
        let audio=Box::into_raw(Box::new(Audio::new(render,frames as usize,outputs.min(2) as usize)));
        Ok(Self {device, audio, frames, rate, has_input:inputs>0, allocated:false, running:false})
    }

    // Only the STA touches the following methods. Audio cannot be borrowed
    // while LIVE is non-null, including during synchronous driver.start().
    fn start(&mut self) -> Outcome<()> {
        debug_assert!(!self.allocated && !self.running && LIVE.load(SeqCst).is_null());
        if FAULT.load(SeqCst) { return Err("ASIO: stream unavailable".into()); }
        self.device.check_rate(self.rate)?;
        let p = self.device.0;
        let v = self.device.methods();
        let audio = unsafe { &mut *self.audio };
        let count = audio.outputs + usize::from(audio.capture.is_some());
        for i in 0..count {
            let mut channel = Channel {
                capture: i32::from(i == audio.outputs), index: if i == audio.outputs {0} else {i as i32},
                ..Default::default()
            };
            unsafe { check((v.describe)(p,&mut channel),"channelInfo")?; }
            if i == audio.outputs {
                let name = String::from_utf8_lossy(&channel.name);
                if super::is_playback_input(&name) {
                    return Err("ASIO: input 1 is loopback".into());
                }
            }
            audio.formats[i]=Format::decode(channel.encoding)?;
            audio.pages[i]=Buffers {
                capture: i32::from(i == audio.outputs), index:if i == audio.outputs {0} else {i as i32},
                ..Default::default()
            };
        }
        audio.first_input = true;
        unsafe {
            check((v.allocate)(p,audio.pages.as_mut_ptr(),count as i32,self.frames as i32,&HOOKS),"createBuffers")?;
            self.allocated=true;
            if audio.pages[..count].iter().any(|b| b.pages.iter().any(|p| p.is_null())) {
                return Err("ASIO: incomplete buffers".into());
            }
            audio.silence(0);
            audio.silence(1);
            audio.notify = ((v.ready)(p) == 0).then_some((v.ready,p));
            let (mut input, mut output)=(0,0);
            check((v.latencies)(p,&mut input,&mut output),"latencies")?;
            let micros=|n:i32| (n.max(0) as u64 * 1_000_000) / self.rate as u64;
            audio.input_us=micros(input);
            audio.output_us=micros(output);
            if FAULT.load(SeqCst) {return Err("ASIO: stream configuration changed".into());}
            LIVE.store(self.audio,SeqCst);
            let code=(v.start)(p);
            if code != 0 {
                Self::withdraw();
                return check(code,"start");
            }
        }
        self.running=true;
        Ok(())
    }

    fn withdraw() {
        LIVE.store(null_mut(),SeqCst);
        while BUSY.load(SeqCst) { thread::yield_now(); }
    }

    fn stop(&mut self) -> Outcome<()> {
        Self::withdraw();
        let mut result = Ok(());
        if self.running {
            self.running=false;
            result=check(unsafe {(self.device.methods().stop)(self.device.0)},"stop");
        }
        if self.allocated {
            self.allocated=false;
            let freed=check(unsafe {(self.device.methods().free)(self.device.0)},"disposeBuffers");
            result=result.and(freed);
        }
        if result.is_err() {FAULT.store(true,SeqCst);}
        result
    }

    fn input(&mut self, new:Option<AudioFn>) -> Outcome<()> {
        if new.is_some() && !self.has_input {return Err("ASIO: no input channels".into());}
        if FAULT.load(SeqCst) {return Err("ASIO: reopen the stream".into());}
        self.stop()?;
        let attaching=new.is_some();
        unsafe {(*self.audio).capture=new;}
        if let Err(error)=self.start() {
            self.stop()?;
            unsafe {(*self.audio).capture=None;}
            if !attaching || self.start().is_err() {
                FAULT.store(true,SeqCst);
            }
            return Err(error);
        }
        Ok(())
    }
}
impl Drop for Session {
    fn drop(&mut self) {
        let _=self.stop();
        unsafe {drop(Box::from_raw(self.audio));}
    }
}

enum Request {
    Attach(AudioFn, Reply<()>),
    Detach(Reply<()>),
    Exit,
}

fn serve(id:Guid, window:usize, rate:u32, request:u32, render:AudioFn,
         started:&Reply<u32>, rx:Receiver<Request>) -> Outcome<()> {
    // All COM calls (except the driver's optional output-ready signal)
    // and all message processing remain on this STA throughout its life.
    let hr=unsafe {CoInitializeEx(null_mut(),2)};
    if hr < 0 {return Err(format!("ASIO COM apartment: {hr:#x}"));}
    let _apartment=Apartment;
    let mut session=Session::new(id,window,rate,request,render)?;
    session.start()?;
    if started.send(Ok(session.frames)).is_err() {return Ok(());}
    let mut listening=false;
    let mut ticks=TICKS.load(SeqCst);
    let mut last=Instant::now();
    loop {
        if FAULT.load(SeqCst) {break;}
        let now=TICKS.load(SeqCst);
        if now != ticks {
            ticks=now;
            last=Instant::now();
        } else if last.elapsed() > Duration::from_secs(5) {
            FAULT.store(true,SeqCst);
            break;
        }
        let mut msg=Message::default();
        for _ in 0..32 {
            unsafe {
                if PeekMessageW(&mut msg, null_mut(), 0, 0, 1) == 0 {break;}
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        match rx.recv_timeout(Duration::from_millis(15)) {
            Ok(Request::Attach(capture, ack)) => {
                let result = if listening {Err("ASIO: input already open".into())}
                    else {session.input(Some(capture))};
                if result.is_ok() {listening=true;}
                let _=ack.send(result);
                last=Instant::now();
            }
            Ok(Request::Detach(ack)) => {
                let result=if listening {session.input(None)} else {Ok(())};
                listening=false;
                let _=ack.send(result);
                last=Instant::now();
            }
            Ok(Request::Exit) | Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => (),
        }
    }
    Ok(())
}

pub(super) struct Stream {
    pub(super) frames: u32,
    tx: Sender<Request>,
    thread: Option<JoinHandle<()>>,
    _lease: Arc<Lease>,
}

pub(super) struct Input(Sender<Request>);

impl Stream {
    pub(super) fn attach_input(&self, capture:impl FnMut(&mut [f32],usize,u64)+Send+'static) -> Outcome<Input> {
        let (send,rx)=sync_channel(1);
        self.tx.send(Request::Attach(Box::new(capture),send)).map_err(|_|"ASIO: closed")?;
        reply(rx)?;
        Ok(Input(self.tx.clone()))
    }
    pub(super) fn failed(&self) -> bool {
        FAULT.load(SeqCst) || self.thread.as_ref().is_none_or(JoinHandle::is_finished)
    }
}
impl Drop for Input {
    fn drop(&mut self) {
        let (send,rx)=sync_channel(1);
        if self.0.send(Request::Detach(send)).is_ok() {let _=reply(rx);}
    }
}
impl Drop for Stream {
    fn drop(&mut self) {
        let _=self.tx.send(Request::Exit);
        if let Some(worker)=self.thread.take() {
            let since = Instant::now();
            while !worker.is_finished() && since.elapsed() < Duration::from_secs(2) {
                thread::sleep(Duration::from_millis(1));
            }
            if worker.is_finished() { let _=worker.join(); }
            else { FAULT.store(true, SeqCst); }
        }
    }
}

pub(super) fn open(name:&str, rate:u32, frames:u32,
                   render:impl FnMut(&mut [f32],usize,u64)+Send+'static) -> Outcome<Stream> {
    if name.is_empty() || !(8000..=384000).contains(&rate) {
        return Err("ASIO: select a driver and a valid sample rate".into());
    }
    let (_,id)=installed().into_iter().find(|(n,_)|n==name).ok_or("ASIO: driver not installed")?;
    if TAKEN.swap(true,SeqCst) {return Err("ASIO: another session is open".into());}
    FAULT.store(false,SeqCst);
    RATE.store(rate,SeqCst);
    let (tx,rx)=channel();
    let (started,init)=sync_channel(1);
    let window=unsafe {GetActiveWindow()} as usize;
    let lease = Arc::new(Lease);
    let mut stream=Stream {frames:0,tx,thread:None,_lease:lease.clone()};
    let worker=thread::Builder::new().name("asio-control".into()).spawn(move || {
        let _retain=lease;
        if let Err(e)=serve(id,window,rate,frames,Box::new(render),&started,rx) {
            FAULT.store(true,SeqCst);
            let _=started.try_send(Err(e));
        }
    }).map_err(|e|e.to_string())?;
    stream.thread=Some(worker);
    stream.frames=reply(init)?;
    Ok(stream)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn driver_limits_and_nondefault_granularities() {
        assert_eq!(frame_count(0,64,2048,512,-1).unwrap(),512);
        assert_eq!(frame_count(128,64,2048,512,-1).unwrap(),128);
        assert_eq!(frame_count(64,128,1024,256,0).unwrap(),256);
        assert_eq!(frame_count(128,96,768,192,48).unwrap(),144);
        assert_eq!(frame_count(u32::MAX,32,2048,64,-1).unwrap(),2048);
        assert!(frame_count(0,0,256,0,1).is_err());
        assert!(frame_count(0,128,64,64,0).is_err());
        assert!(frame_count(0,1,1_000_000,99999,0).is_err());
    }
    #[test]
    fn little_endian_conversions_and_guards() {
        for tag in [16,17,18,19,20,24,25,26,27] {
            let f=Format::decode(tag).unwrap();
            let mut raw=[0xa5;12];
            let p=raw[1..].as_mut_ptr();
            for x in [-1.,-0.8,0.,0.4,1.] {
                unsafe {
                    f.write(p,x);
                    assert!((f.read(p)-x).abs()<0.00004);
                }
                assert_eq!(raw[0],0xa5);
                assert!(raw[(1+f.width())..].iter().all(|&b|b==0xa5));
            }
            unsafe {
                f.write(p,f32::NAN);
                assert_eq!(f.read(p),0.);
                f.write(p,-0.5);
            }
            if tag==17 {assert_eq!(raw[1..4],[0,0,0xc0]);}
            if tag==27 {assert_eq!(raw[1..5],[0,0,0xc0,0xff]);}
        }
        assert!(Format::decode(32).is_err());
        assert!(Format::decode(8_000).is_err());
    }
    #[test]
    fn planar_input_and_stereo_output_use_selected_page() {
        let mut left=[0f32;4];
        let mut right=[0f32;4];
        let mut mic=[0.1f32,0.2,0.3,0.4];
        let mut s=Audio::new(Box::new(|x,ch,_|{
            assert_eq!(ch,2);
            x.copy_from_slice(&[0.1,-0.1,0.2,-0.2,0.3,-0.3,0.4,-0.4]);
        }),4,2);
        s.pages[0].pages[1]=left.as_mut_ptr().cast();
        s.pages[1].pages[1]=right.as_mut_ptr().cast();
        s.pages[2].pages[1]=mic.as_mut_ptr().cast();
        let mut first=true;
        s.capture=Some(Box::new(move|x,ch,_| {
            assert_eq!(ch,1);
            if first {assert_eq!(x,[0.;4]); first=false;}
            else {assert_eq!(x,[0.1,0.2,0.3,0.4]);}
        }));
        s.process(1);
        s.process(1);
        assert_eq!(left,mic);
        assert_eq!(right,[-0.1,-0.2,-0.3,-0.4]);
    }

    // Exercise vtable layout, synchronous callbacks during start(), recovery
    // after a failed duplex request, and the complete buffer lifetime with
    // private memory. No COM activation or access to installed audio devices.
    #[test]
    fn simulated_driver_restarts_only_when_input_is_requested() {
        #[repr(C)]
        struct Mock {
            methods: *const Methods,
            streams: i32,
            released: bool,
            fail_duplex: bool,
            storage: [[[f32;8];2];3],
        }
        unsafe extern "system" fn release(dev: Handle) -> u32 {
            (*dev.cast::<Mock>()).released=true;
            0
        }
        unsafe extern "system" fn init(_:Handle,_:Handle) -> i32 {1}
        unsafe extern "system" fn start(_:Handle) -> i32 {
            switch(0,0);
            switch(1,0);
            0
        }
        unsafe extern "system" fn ok(_:Handle)->i32 {0}
        unsafe extern "system" fn free(dev:Handle)->i32 {
            (*dev.cast::<Mock>()).streams=0;
            0
        }
        unsafe extern "system" fn pair(_:Handle,a:*mut i32,b:*mut i32)->i32 {
            *a=8;
            *b=16;
            0
        }
        unsafe extern "system" fn sizes(_:Handle,_:*mut i32,_:*mut i32,_:*mut i32,_:*mut i32)->i32 {0}
        unsafe extern "system" fn rate(_:Handle,r:*mut f64)->i32 {
            *r=48_000.;
            0
        }
        unsafe extern "system" fn info(_:Handle,c:*mut Channel)->i32 {
            (*c).encoding=19;
            0
        }
        unsafe extern "system" fn allocate(dev:Handle,desc:*mut Buffers,n:i32,frames:i32,_:*const Hooks)->i32 {
            let mock=&mut *dev.cast::<Mock>();
            if mock.streams!=0 || !(2..=3).contains(&n) || frames!=8 {return -1;}
            if n==3 && mock.fail_duplex {return -2;}
            mock.streams=n;
            for k in 0..n as usize {
                let b=&mut *desc.add(k);
                if b.capture!=i32::from(k==2) {return -3;}
                for j in 0..2 {
                    b.pages[j]=mock.storage[k][j].as_mut_ptr().cast();
                }
            }
            0
        }
        let methods=Methods {
            unknown:[0;2],release,init,identity:[0;3],start,stop:ok,
            channels:pair,latencies:pair,sizes,can_rate:0,rate,clocks:[0;4],
            describe:info,allocate,free,optional:[0;2],ready:ok,
        };
        let mut dev=Mock{
            methods:&methods,streams:0,released:false,fail_duplex:true,
            storage:[[[0.25;8];2];3],
        };
        let raw=ptr::addr_of_mut!(dev);
        let mut session=Session {
            device:Device(raw.cast()),
            audio:Box::into_raw(Box::new(Audio::new(Box::new(|x,_,_| x.fill(0.5)),8,2))),
            frames:8,rate:48_000,has_input:true,allocated:false,running:false,
        };
        session.start().unwrap();
        assert_eq!(dev.streams,2);
        assert!(session.input(Some(Box::new(|_,_,_| {}))).is_err());
        assert_eq!(dev.streams,2);
        dev.fail_duplex=false;
        let calls=Arc::new(AtomicU32::new(0));
        let observed=calls.clone();
        session.input(Some(Box::new(move|x,n,delay| {
            assert_eq!(n,1);
            assert_eq!(delay,166);
            if observed.fetch_add(1,SeqCst)==0 {assert_eq!(x,[0.;8]);}
            else {assert_eq!(x,[0.25;8]);}
        }))).unwrap();
        assert_eq!(calls.load(SeqCst),2);
        assert_eq!(dev.streams,3);
        session.input(None).unwrap();
        assert_eq!(dev.streams,2);
        assert_eq!(dev.storage[1][1],[0.5;8]);
        assert_eq!(calls.load(SeqCst),2);
        drop(session);
        assert!(dev.released);
        assert_eq!(dev.streams,0);
        assert!(LIVE.load(SeqCst).is_null());
    }
}
