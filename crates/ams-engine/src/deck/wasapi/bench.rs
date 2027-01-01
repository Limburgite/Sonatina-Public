//! Raw device access for `monitor_bench`: capability queries that open
//! nothing, and a shared playback stream of zeros with exact timestamps.
use super::*;
use windows::core::PCWSTR;
use windows::Win32::System::Threading::{CreateWaitableTimerExW, SetWaitableTimer, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS};

const RAW_SUPPORTED: PROPERTYKEY = PROPERTYKEY { fmtid: GUID::from_u128(0x8943b373_388c_4395_b557_bc6dbaffafdb), pid: 2 };
const FORM_FACTOR: PROPERTYKEY = PROPERTYKEY { fmtid: GUID::from_u128(0x1da5d803_d492_4edd_8c23_e0c0ffee7f0e), pid: 0 };

fn properties(raw: bool) -> AudioClientProperties {
    AudioClientProperties {
        cbSize: std::mem::size_of::<AudioClientProperties>() as u32,
        bIsOffload: false.into(),
        eCategory: AudioCategory_Media,
        Options: if raw { AUDCLNT_STREAMOPTIONS_RAW } else { AUDCLNT_STREAMOPTIONS_NONE },
    }
}

pub(in crate::deck) fn capabilities() -> Vec<String> {
    let mut lines = Vec::new();
    let _com = Apartment::start().unwrap();
    let all: IMMDeviceEnumerator = unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).unwrap() };
    for input in [false, true] {
        let list = unsafe { all.EnumAudioEndpoints(if input { eCapture } else { eRender }, DEVICE_STATE_ACTIVE).unwrap() };
        let default = endpoint("", input).ok().and_then(|d| friendly_name(&d).ok());
        for i in 0..unsafe { list.GetCount().unwrap() } {
            let device = unsafe { list.Item(i).unwrap() };
            let name = friendly_name(&device).unwrap_or_default();
            let store = unsafe { device.OpenPropertyStore(STGM_READ).unwrap() };
            let raw = unsafe { store.GetValue(&RAW_SUPPORTED) }.ok().and_then(|v| bool::try_from(&v).ok());
            let form = unsafe { store.GetValue(&FORM_FACTOR) }.ok().and_then(|v| u32::try_from(&v).ok());
            lines.push(format!("input={input} default={} form={form:?} raw_supported={raw:?} name_len={}", default.as_deref() == Some(&name), name.len()));
            for (mode, props) in [("as today", None), ("media", Some(false)), ("media+raw", Some(true))] {
                let found = || -> Fallible<String> {
                    let client: IAudioClient3 = unsafe { device.Activate(CLSCTX_ALL, None)? };
                    if let Some(raw) = props { unsafe { client.SetClientProperties(&properties(raw))? }; }
                    let mix = Mix(unsafe { client.GetMixFormat()? });
                    let f = mix_description(&mix)?;
                    let (mut usual, mut least) = (0, 0);
                    unsafe { client.GetDevicePeriod(Some(&mut usual), Some(&mut least))? };
                    let shared = periods(&client, &mix)?;
                    Ok(format!("(rate,default,step,min,max)={shared:?} ch={} bits={} exclusive: default={} ms min={} ms",
                        { f.Format.nChannels }, { f.Format.wBitsPerSample }, usual as f64 / 1e4, least as f64 / 1e4))
                };
                lines.push(format!("  {mode:<9} {}", found().unwrap_or_else(|e| format!("error {e}"))));
            }
        }
    }
    lines
}

/// One playback event. Times are in 100 ns units of the performance counter.
#[derive(Clone, Copy, Default)]
pub(in crate::deck) struct Shot {
    pub event: u64,
    pub padding: u32,
    /// Frames written before this event.
    pub before: u64,
    /// When the engine was seen to take its period (0: not watched).
    pub read: u64,
    pub written: u64,
    /// The endpoint clock: frames at the converter, and when.
    pub position: f64,
    pub clock: u64,
}
pub(in crate::deck) struct Run { pub rate: u32, pub period: u32, pub capacity: u32, pub latency: i64, pub note: String, pub shots: Vec<Shot> }

/// At most this many seconds of silent stream over the whole job.
const ALLOWED_SECS: f64 = 20.;

fn spend(secs: f64) {
    let path = std::env::var("MONITOR_BENCH_LEDGER").expect("MONITOR_BENCH_LEDGER names the file that counts stream seconds");
    let used: f64 = std::fs::read_to_string(&path).unwrap_or_default().lines().filter_map(|l| l.parse::<f64>().ok()).sum();
    assert!(used + secs <= ALLOWED_SECS, "{used} s of {ALLOWED_SECS} s already used");
    use std::io::Write;
    writeln!(std::fs::OpenOptions::new().create(true).append(true).open(path).unwrap(), "{secs}").unwrap();
}

pub(in crate::deck) fn silent(secs: f64, late_ms: f64, raw: bool, watch: bool) -> Fallible<Run> {
    spend(secs);
    let _com = Apartment::start()?;
    let device = endpoint("", false)?;
    let event = Event(unsafe { CreateEventW(None, false, false, None)? });
    let timer = Event(unsafe { CreateWaitableTimerExW(None, PCWSTR::null(), CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS.0)? });
    let client: IAudioClient3 = unsafe { device.Activate(CLSCTX_ALL, None)? };
    if raw { unsafe { client.SetClientProperties(&properties(true))? }; }
    let mix = Mix(unsafe { client.GetMixFormat()? });
    let limits = periods(&client, &mix)?;
    let (rate, period) = (limits.0, choose_period(0, limits).ok_or("period")?);
    let mut note = String::new();
    unsafe {
        client.InitializeSharedAudioStream(AUDCLNT_STREAMFLAGS_EVENTCALLBACK, period, mix.0, None)?;
        client.SetEventHandle(event.0)?;
        let capacity = client.GetBufferSize()?;
        let latency = client.GetStreamLatency()?;
        let render = client.GetService::<IAudioRenderClient>()?;
        let clock = client.GetService::<IAudioClock>()?;
        let hz = clock.GetFrequency()? as f64;
        let mut frequency = 0;
        QueryPerformanceFrequency(&mut frequency)?;
        let now = || qpc_ticks(frequency).unwrap_or(0);
        let mut task = 0;
        let priority = AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &mut task);
        note += &format!("mmcss={}", priority.is_ok());
        let _priority = priority.ok().map(AudioPriority);
        let mut queue = RenderQueue::default();
        let prime = RenderQueue::default().request(rate, period, capacity, Some(0)).0;
        render.GetBuffer(prime)?;
        render.ReleaseBuffer(prime, SILENT)?;
        let mut before = prime as u64;
        let mut shots = Vec::with_capacity((secs * rate as f64 / period as f64) as usize + 64);
        let end = Instant::now() + Duration::from_secs_f64(secs);
        client.Start()?;
        let _running = Running(&client);
        while Instant::now() < end {
            if WaitForSingleObject(event.0, 200) != WAIT_OBJECT_0 { note += " timeout"; break; }
            let mut s = Shot { event: now(), before, padding: client.GetCurrentPadding()?, ..Default::default() };
            let (mut at, mut stamp) = (0, 0);
            if clock.GetPosition(&mut at, Some(&mut stamp)).is_ok() { s.position = at as f64 / hz * rate as f64; s.clock = stamp; }
            if late_ms > 0. {
                let due = s.event + (late_ms * 1e4) as u64;
                let wait = -(due.saturating_sub(now()) as i64);
                if wait < 0 { SetWaitableTimer(timer.0, &wait, 0, None, None, false)?; WaitForSingleObject(timer.0, 50); }
            }
            let padding = client.GetCurrentPadding()?;
            let n = queue.request(rate, period, capacity, Some(padding)).0;
            if n > 0 { render.GetBuffer(n)?; render.ReleaseBuffer(n, SILENT)?; before += n as u64; }
            s.written = now();
            if watch {
                // See when the engine takes the next period.
                let full = client.GetCurrentPadding()?;
                let give_up = s.event + ticks(period, rate) as u64 * 2;
                while now() < give_up {
                    if client.GetCurrentPadding()? < full { s.read = now(); break; }
                    for _ in 0..400 { std::hint::spin_loop(); }
                }
            }
            shots.push(s);
        }
        Ok(Run { rate, period, capacity, latency, note, shots })
    }
}

/// How late a sleeping audio thread runs, in ms: after a timer that was set
/// for a moment inside the period, and after an event from another audio
/// thread. No sound device is involved. `Err` lists a missing privilege.
pub(in crate::deck) fn wake_lateness(secs: f64) -> Fallible<[Vec<f64>; 2]> {
    let timer = Event(unsafe { CreateWaitableTimerExW(None, PCWSTR::null(), CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS.0)? });
    let mut frequency = 0;
    unsafe { QueryPerformanceFrequency(&mut frequency)? };
    let now = move || qpc_ticks(frequency).unwrap_or(0);
    let pro = || { let mut task = 0; unsafe { AvSetMmThreadCharacteristicsW(w!("Pro Audio"), &mut task) }.ok().map(AudioPriority) };
    struct Shared(HANDLE);
    unsafe impl Send for Shared {}
    unsafe impl Sync for Shared {}
    let bell = Arc::new(Shared(unsafe { CreateEventW(None, false, false, None)? }));
    let rung = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let (far, sent) = (bell.clone(), rung.clone());
    let rounds = (secs * 100.) as usize;
    let ringer = thread::spawn(move || {
        let _pro = pro();
        let own = Event(unsafe { CreateWaitableTimerExW(None, PCWSTR::null(), CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS.0) }.unwrap());
        let start = now() + 200_000;
        for k in 0..rounds as u64 {
            let wait = -((start + k * 100_000 + 30_000).saturating_sub(now()) as i64);
            if wait < 0 { unsafe { let _ = SetWaitableTimer(own.0, &wait, 0, None, None, false); WaitForSingleObject(own.0, 100); } }
            sent.store(now(), Ordering::Release);
            unsafe { let _ = windows::Win32::System::Threading::SetEvent(far.0); }
        }
    });
    let _pro = pro();
    let mut late = [Vec::with_capacity(rounds), Vec::with_capacity(rounds)];
    for _ in 0..rounds {
        if unsafe { WaitForSingleObject(bell.0, 500) } != WAIT_OBJECT_0 { break; }
        let at = now();
        late[1].push((at - rung.load(Ordering::Acquire)) as f64 / 1e4);
        let due = at + 55_000;
        let wait = -((due - now()) as i64);
        unsafe { SetWaitableTimer(timer.0, &wait, 0, None, None, false)?; WaitForSingleObject(timer.0, 100); }
        late[0].push((now() as f64 - due as f64) / 1e4);
    }
    let _ = ringer.join();
    unsafe { let _ = CloseHandle(bell.0); }
    Ok(late)
}

/// The voice's stream, noting every pass.
struct Watched<'a, 'b> { line: &'a mut voice::Speaker<'b>, shared: &'a Arc<crate::deck::Shared>, clock: IAudioClock, hz: f64, rate: f64, shots: Vec<Shot>, told: Vec<f64>, begun: &'a std::sync::atomic::AtomicU64 }
impl voice::Line for Watched<'_, '_> {
    fn pass(&mut self) -> Fallible<bool> {
        let came = self.line.pass()?;
        if came {
            self.shots.push(Shot { event: rig::now(), ..Default::default() });
            // The very first passes are irregular.
            if self.shots.len() == 8 { self.begun.store(rig::now(), Ordering::SeqCst); }
        }
        Ok(came)
    }
    fn padding(&mut self) -> Fallible<u32> {
        let padding = self.line.padding()?;
        if let Some(s) = self.shots.last_mut() { s.padding = padding; }
        Ok(padding)
    }
    fn write(&mut self, samples: &[f32]) -> Fallible<()> {
        assert!(samples.iter().all(|x| *x == 0.), "only silence may be played");
        self.line.write(samples)?;
        let (mut at, mut stamp) = (0, 0);
        let known = unsafe { self.clock.GetPosition(&mut at, Some(&mut stamp)) }.is_ok();
        if let Some(s) = self.shots.last_mut() {
            (s.written, s.before) = (rig::now(), self.line.first);
            if known { (s.position, s.clock) = (at as f64 / self.hz * self.rate, stamp); }
        }
        self.told.push(self.shared.monitor_reported_ms());
        Ok(())
    }
    fn held_us(&mut self, pass: u64) -> u64 { self.line.held_us(pass) }
}

pub(in crate::deck) struct Pair { pub music: Run, pub voice: Vec<Shot>, pub told: Vec<f64>, pub gaps: u64, pub ended: Result<(), String>, pub apart: bool }

/// Silence in a music stream for `secs`, and beside it, half a second after it
/// starts until half a second before it ends, the voice's stream with a
/// pretend microphone that delivers zeros, at `phase` of the engine's period.
/// `alone`: without the music's.
pub(in crate::deck) fn two_streams(secs: f64, phase: f64, alone: bool) -> Fallible<Pair> {
    spend(secs - 1.);
    let music = thread::spawn(move || if alone { Ok(Run { rate: rig::RATE, period: 480, capacity: 0, latency: 0, note: String::new(), shots: vec![] }) } else { silent(secs, 0., false, false).map_err(|e| e.to_string()) });
    let (shared, feed) = rig::listening();
    let stop = Arc::new(AtomicBool::new(false));
    let begun = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let mic = { let (s, quit, begun) = (shared.clone(), stop.clone(), begun.clone()); thread::spawn(move || {
        while begun.load(Ordering::SeqCst) == 0 && !quit.load(Ordering::SeqCst) { thread::sleep(Duration::from_millis(1)); }
        let first = begun.load(Ordering::SeqCst) + 100_000 + (phase * 1e5) as u64;
        let _ = rig::microphone(s, quit, feed, 480, first, rig::Sound::Nothing).join();
    }) };
    thread::sleep(Duration::from_millis(500));
    let gate = Arc::new(voice::Gate::default());
    let (quit, s) = (gate.clone(), shared.clone());
    let speaker = thread::spawn(move || {
        let (mut shots, mut told) = (Vec::with_capacity(4096), Vec::with_capacity(4096));
        let ended = voice::beside("", rig::RATE, 480, false, None, None, &quit, |line, size| {
            let clock = unsafe { line.client.GetService::<IAudioClock>()? };
            let hz = unsafe { clock.GetFrequency()? } as f64;
            let rate = size.rate as f64;
            let mut w = Watched { line, shared: &s, clock, hz, rate, shots: std::mem::take(&mut shots), told: std::mem::take(&mut told), begun: &begun };
            let ended = voice::speak(&mut w, &s, size, &quit);
            (shots, told) = (w.shots, w.told);
            ended
        }).map_err(|e| e.to_string());
        (shots, told, ended)
    });
    thread::sleep(Duration::from_secs_f64(secs - 1.));
    let (gaps, apart) = (shared.monitor_gaps.load(Ordering::SeqCst), shared.voice_apart.load(Ordering::SeqCst));
    gate.close();
    stop.store(true, Ordering::Release);
    let (voice, told, ended) = speaker.join().map_err(|_| "voice thread")?;
    let _ = mic.join();
    Ok(Pair { music: music.join().map_err(|_| "music thread")??, voice, told, gaps, ended, apart })
}
