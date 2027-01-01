//! Explicit acoustic two-pulse measurement. No device is opened or gain
//! changed here. The short mono buffer lives only until analysis/cancellation.
use super::{Deck,Sample,FromSample,SizedSample};
use std::sync::{Mutex,Arc};
use std::sync::atomic::{AtomicU32,Ordering::{Acquire,Release}};
use std::time::{Instant,Duration};
use std::f64::consts::TAU;

const RUN:u32=1;
const FAIL:u32=2;
const START:f64=0.075;
const REPEAT:f64=0.410;
const LENGTH:f64=0.024;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum ProbeState { Idle, Running, Failed, Measured(f32) }

#[derive(Default)]
pub(super) struct Probe {
    state:AtomicU32,
    send:Mutex<Pulse>,
    receive:Mutex<Pulse>,
}
#[derive(Default)]
struct Pulse { data:Vec<f32>, pos:usize, first:Option<Instant> }

fn tone(t:f64)->f32{
    if !(0.0..LENGTH).contains(&t){return 0.;}
    let phase=TAU*(630.*t+0.5*2550./LENGTH*t*t);
    ((0.5-0.5*(TAU*t/LENGTH).cos())*phase.sin()) as f32
}
pub(super) fn signal(t:f64)->f32 {0.032*(tone(t-START)-tone(t-START-REPEAT))}

impl Probe {
    fn reset(&self){
        self.state.store(0,Release);
        *self.send.lock().unwrap()=Pulse::default();
        *self.receive.lock().unwrap()=Pulse::default();
    }
    pub(super) fn write<T:Sample+FromSample<f32>>(&self,dst:&mut[T],channels:usize)->bool{
        if channels==0 || self.state.load(Acquire)!=RUN {return false;}
        dst.fill(T::EQUILIBRIUM);
        let Ok(mut p)=self.send.try_lock() else{return true};
        if self.state.load(Acquire)!=RUN{return true;}
        p.first.get_or_insert_with(Instant::now);
        for frame in dst.chunks_exact_mut(channels) {
            let Some(&v)=p.data.get(p.pos) else {break};
            for x in frame.iter_mut().take(2) {*x=T::from_sample(v);}
            p.pos+=1;
        }
        true
    }
    pub(super) fn read<T:SizedSample>(&self,src:&[T],channels:usize) where f32:FromSample<T> {
        if self.state.load(Acquire)!=RUN || channels==0{return}
        let Ok(mut p)=self.receive.try_lock() else{return};
        if self.state.load(Acquire)!=RUN{return}
        p.first.get_or_insert_with(Instant::now);
        for frame in src.chunks_exact(channels){
            let i=p.pos;
            if i>=p.data.len(){break;}
            p.data[i]=frame.iter().map(|v|f32::from_sample(*v)).sum::<f32>()/channels as f32;
            p.pos+=1;
        }
    }

    fn result(&self)->ProbeState{
        match self.state.load(Acquire){
            0=>ProbeState::Idle, RUN=>ProbeState::Running, FAIL=>ProbeState::Failed,
            us=>ProbeState::Measured(us as f32/1000.),
        }
    }
}

pub(super) fn measure(data:&[f32],rate:u32,callback_delta:f64)->Option<f64>{
    // Normalised matched filters at ~16 kHz. Require both sweeps and the
    // same propagation delay. Reject quiet, clipped or ambiguous returns.
    let rate=rate as f64;
    let stride=((rate/16000.).floor() as usize).max(1);
    let wave:Vec<f32>=(0..(LENGTH*rate) as usize).step_by(stride).map(|i|tone(i as f64/rate)).collect();
    let energy=wave.iter().map(|v|v*v).sum::<f32>();
    let peak=|t:f64|->Option<f64>{
        let origin=t-callback_delta;
        let lo=(origin*rate).floor().max(0.) as usize;
        let hi=((origin+0.36)*rate).ceil() as usize;
        let mut best=(0.,0);
        let mut scores=Vec::new();
        let data_len=data.len().checked_sub(wave.len()*stride)?;
        for i in (lo..hi.min(data_len)).step_by(stride){
            let (mut dot,mut power)=(0f32,0f32);
            for (k,v) in wave.iter().enumerate(){
                let x=data[i+k*stride];
                power+=x*x;
                dot+=v*x;
            }
            if power<1e-8*wave.len() as f32{continue}
            let r=dot.abs()/(energy*power).sqrt();
            if r>best.0{best=(r,i);}
            scores.push((r,i));
        }
        if best.0<0.44 || scores.iter().any(|&(s,i)|i.abs_diff(best.1)>(0.010*rate) as usize && s>best.0*0.92){return None}
        Some(best.1 as f64/rate-origin)
    };
    if data.iter().any(|x|!x.is_finite() || x.abs()>=0.999){return None}
    let a=peak(START)?;
    let b=peak(START+REPEAT)?;
    if (a-b).abs()>0.004 || a<0.0001 || b<0.0001{return None}
    Some((a+b)*0.5)
}

impl Deck {
    pub fn probe_state(&self)->ProbeState{
        self.shared.probe.get().map_or(ProbeState::Idle,|p|p.result())
    }
    pub fn cancel_probe(&self){
        if let Some(p)=self.shared.probe.get(){p.reset();}
    }
    pub fn can_probe(&self)->bool{
        self.input.is_some() && !self.is_recording() && !self.is_playing() && !self.monitoring()
            && self.probe_state()!=ProbeState::Running
    }
    pub fn start_probe(&self)->bool{
        if !self.can_probe(){return false}
        let rate=self.input.as_ref().unwrap().rate;
        let output=self.shared.rate;
        if !(8000..=384000).contains(&rate) || !(8000..=384000).contains(&output){return false}
        let p=self.shared.probe.get_or_init(Probe::default);
        p.reset();
        let mut send=p.send.lock().unwrap();
        let mut capture=p.receive.lock().unwrap();
        send.data=(0..(output*6/10)).map(|i|signal(i as f64/output as f64)).collect();
        capture.data=vec![0.;rate as usize];
        let generation=self.shared.probe_id.fetch_add(1, std::sync::atomic::Ordering::AcqRel)+1;
        let weak=Arc::downgrade(&self.shared);
        let start=Instant::now();
        p.state.store(RUN,Release);
        drop(capture);
        drop(send);
        let launched=std::thread::Builder::new().name("sonatina-probe".into()).spawn(move||{
            // Sleep through the emission. There is never a lock held by this
            // worker during normal signal acquisition.
            std::thread::sleep(Duration::from_millis(1150));
            let Some(shared)=weak.upgrade() else{return};
            let Some(meter)=shared.probe.get() else{return};
            let valid=|| shared.probe_id.load(Acquire)==generation && meter.state.load(Acquire)==RUN;
            let mut s=meter.send.lock().unwrap();
            let mut c=meter.receive.lock().unwrap();
            if !valid(){return}
            let outgoing=std::mem::take(&mut *s);
            let captured=std::mem::take(&mut *c);
            drop(c);drop(s);
            let found=(||{
                if outgoing.pos!=outgoing.data.len() || captured.pos!=captured.data.len() {return None}
                let delta=captured.first?.duration_since(start).as_secs_f64()-outgoing.first?.duration_since(start).as_secs_f64();
                measure(&captured.data,rate,delta)
            })();
            let _guard=meter.send.lock().unwrap();
            if valid(){
                let _=meter.state.compare_exchange(RUN,found.map_or(FAIL,|sec|(sec*1e6).round() as u32),Release,Acquire);
            }
        });
        if launched.is_err(){p.reset();return false}
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn loop_measurement_recovers_known_delays_and_rejects_spurious_audio(){
        for rate in [44100,48000,96000]{
            let time=|i:usize| i as f64/rate as f64;
            let mut data:Vec<_>=(0..rate as usize).map(|i|signal(time(i)-0.055+0.007)).collect();
            let ms=measure(&data,rate,0.007).unwrap()*1000.;
            assert!((ms-55.).abs()<0.25,"{ms}");
            data[rate as usize/2..].fill(0.);
            assert!(measure(&data,rate,0.007).is_none());
        }
        assert!(measure(&vec![0.;48000],48000,0.).is_none());
        assert!(measure(&vec![0.4;48000],48000,0.).is_none());
    }
    #[test]
    fn idle_probe_never_emits_and_cancel_clears_audio(){
        let p=Probe::default();
        let mut block=[0.1f32;128];
        assert!(!p.write(&mut block,2));
        p.receive.lock().unwrap().data=vec![0.5;80];
        p.reset();
        assert!(p.receive.lock().unwrap().data.is_empty());
    }
}
