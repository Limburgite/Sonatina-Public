//! Windows low-latency output. A song and its A/B previews share the same
//! hardware stream, which matters for exclusive and single-client drivers.
use super::{Shared, Seat, AudioConfig, wasapi};
use std::cell::RefCell;
use std::rc::{Rc,Weak};
use std::sync::{Arc,Mutex};
use std::sync::atomic::{AtomicU64,Ordering::Relaxed};
#[cfg(all(target_arch="x86_64",feature="native-asio"))]
use super::asio;

type Slots = [Mutex<Option<Seat>>;8];
struct Bus {
    device:String, config:AudioConfig, rate:u32, slots:Arc<Slots>,
    driver:Driver,
}
enum Driver {
    Windows(wasapi::Stream),
    #[cfg(all(target_arch="x86_64",feature="native-asio"))]
    Asio(asio::Stream),
}
thread_local! { static BUSES: RefCell<Vec<Weak<Bus>>> = const { RefCell::new(Vec::new()) }; }

pub(super) struct Port { bus:Rc<Bus>, index:usize }
impl Drop for Port {
    fn drop(&mut self) {
        let retired = self.bus.slots[self.index].lock().unwrap_or_else(|e|e.into_inner()).take();
        drop(retired);
    }
}
impl Bus {
    fn failed(&self)->bool { match &self.driver {
        Driver::Windows(s)=>s.failed(),
        #[cfg(all(target_arch="x86_64",feature="native-asio"))]
        Driver::Asio(s)=>s.failed(),
    }}
}
impl Port {
    pub(super) fn failed(&self)->bool { self.bus.failed() }
    pub(super) fn frames(&self)->u32 { match &self.bus.driver {
        Driver::Windows(s)=>s.frames,
        #[cfg(all(target_arch="x86_64",feature="native-asio"))]
        Driver::Asio(s)=>s.frames,
    }}
    /// See [`wasapi::Stream::behind`]; an ASIO driver reports it all itself.
    pub(super) fn behind(&self)->Option<&Arc<AtomicU64>> { match &self.bus.driver {
        Driver::Windows(s)=>Some(&s.behind),
        #[cfg(all(target_arch="x86_64",feature="native-asio"))]
        Driver::Asio(_)=>None,
    }}
    pub(super) fn config(&self)->&AudioConfig {&self.bus.config}
    #[cfg(all(target_arch="x86_64",feature="native-asio"))]
    pub(super) fn input(&self, cb:impl FnMut(&mut [f32],usize,u64)+Send+'static)->Result<asio::Input,String> {
        if let Driver::Asio(a)=&self.bus.driver{return a.attach_input(cb)}
        Err("No ASIO stream".into())
    }
}

fn mixer(slots:Arc<Slots>) -> impl FnMut(&mut [f32],usize,u64)+Send {
    // All allocations precede stream creation. No waiting on a UI operation:
    // a slot can be unavailable only while it is being added or removed.
    let mut scratch=vec![0.0;65536];
    move |buffer,channels,delay| {
        buffer.fill(0.);
        if channels==0 || channels>scratch.len() {return}
        let stride=scratch.len()/channels*channels;
        for slot in slots.iter() {
            let Ok(mut guard)=slot.try_lock() else {continue};
            let Some(seat)=guard.as_mut() else {continue};
            seat.shared.out_latency_us.store(delay,Relaxed);
            for chunk in buffer.chunks_mut(stride) {
                let tmp=&mut scratch[..chunk.len()];
                seat.render(tmp,channels);
                for (y,x) in chunk.iter_mut().zip(tmp) {*y+=*x;}
            }
        }
        for y in buffer { *y=if y.is_finite(){y.clamp(-1.,1.)}else{0.}; }
    }
}

pub(super) fn connect(shared:Arc<Shared>,name:String,cfg:AudioConfig)->Result<Port,String>{
    let rate=shared.rate;
    let bus=BUSES.with(|all|->Result<Rc<Bus>,String>{
        let mut all=all.borrow_mut();
        all.retain(|b|b.strong_count()>0);
        // A stream that has stopped (device unplugged, format changed) is
        // not shared again: a deck joined to it would play nothing and its
        // position would stand still. A new one is opened beside it.
        if let Some(b)=all.iter().filter_map(Weak::upgrade).find(|b|b.device==name && b.rate==rate && b.config==cfg && !b.failed()) {
            return Ok(b);
        }
        let slots=Arc::new(std::array::from_fn(|_|Mutex::new(None)));
        let render=mixer(slots.clone());
        // These want the device for themselves.
        if cfg.driver>=2 {wasapi::voice::wait_for_the_last();}
        let driver=match cfg.driver {
            #[cfg(all(target_arch="x86_64",feature="native-asio"))]
            3=>Driver::Asio(asio::open(&name,rate,cfg.frames,render)?),
            #[cfg(not(all(target_arch="x86_64",feature="native-asio")))]
            3=>return Err("ASIO unavailable".into()),
            _=>Driver::Windows(wasapi::open(&name,false,rate,cfg.frames,cfg.modes().0,None,render)?),
        };
        let b=Rc::new(Bus{device:name,config:cfg,rate,slots,driver});
        all.push(Rc::downgrade(&b));
        Ok(b)
    })?;
    for index in 0..bus.slots.len(){
        let mut guard=bus.slots[index].lock().map_err(|_|"Audio stream interrupted")?;
        if guard.is_none() {
            *guard=Some(Seat::new(shared));
            drop(guard);
            return Ok(Port{bus,index});
        }
    }
    Err("Too many active audio streams".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn idle_bus_is_silent_and_does_not_wait_on_slot_handover() {
        let slots=Arc::new(std::array::from_fn(|_|Mutex::new(None)));
        let mut render=mixer(slots.clone());
        let _held=slots[0].lock().unwrap();
        let mut dst=[1.;128];
        render(&mut dst,2,1000);
        assert!(dst.iter().all(|v|*v==0.));
    }
}
