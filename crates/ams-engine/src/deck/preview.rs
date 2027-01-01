//! Hot-swapping a rendered mix must not reset either the driver or the
//! playback clock. Only the producer releases large audio allocations.
use super::*;

pub(super) type Layers = Vec<(Arc<AudioBuffer>, f32)>;
#[derive(Default)]
struct Exchange {
    next: Option<Layers>,
    retired: Option<Layers>,
    target: [f32; MAX_TRACKS],
}
#[derive(Default)]
pub(super) struct Queue {
    messages: Mutex<Exchange>,
    pub(super) frames: AtomicU64,
}

impl Queue {
    pub(super) fn post(&self, layers:Layers, rate:u32)->Result<()> {
        if rate==0 || layers.is_empty() || layers.len()>MAX_TRACKS || layers.iter().any(|(a,g)|
            a.sample_rate!=rate || a.channels!=2 || a.samples.len()%2!=0 || !g.is_finite()) {
            return Err(Error::Invalid("Invalid stereo preview".into()));
        }
        let frames=layers.iter().map(|(a,_)|a.samples.len()/2).max().unwrap_or(0);
        let mut m=self.messages.lock().unwrap();
        for (g,(_,v)) in m.target.iter_mut().zip(&layers){*g=*v;}
        let stale=m.next.replace(layers);
        let old=m.retired.take();
        self.frames.store(frames as u64,Relaxed);
        drop(m);
        drop((stale,old));
        Ok(())
    }
    pub(super) fn gain(&self,i:usize,value:f32){
        if i<MAX_TRACKS {self.messages.lock().unwrap().target[i]=value.max(0.);}
    }
}

impl Deck {
    /// Run on the preview worker. CPAL streams must stay on the creating
    /// thread. Send a constructor for their controls only; no stream or
    /// driver handle crosses threads. Dropping an unclaimed constructor
    /// (cancelled preview) releases the driver exactly like dropping a deck.
    pub fn serve_preview(
        layers: Layers, rate: u32,
        ready: impl FnOnce(Result<Box<dyn FnOnce() -> Deck + Send>>),
    ) {
        let owner = match Self::open_audio(layers, rate) {
            Ok(deck) => deck,
            Err(e) => { ready(Err(e)); return; }
        };
        let shared = owner.shared.clone();
        let output_device = owner.output_device.clone();
        let fallback = owner.fallback.clone();
        let (lease, released) = std::sync::mpsc::channel();
        ready(Ok(Box::new(move || Deck {
            shared, output_device, fallback, input: None,
            _output: Output::PreviewOwner(lease), notified: AtomicBool::new(false),
            #[cfg(windows)] check: None, #[cfg(windows)] checked: Default::default(),
        })));
        let _ = released.recv();
        owner.pause();
    }

    /// Replace the mix at the next block boundary without seeking.
    pub fn replace_preview(&self,layers: Layers)->Result<()>{
        self.shared.preview.as_ref().ok_or_else(||Error::Invalid("Not a preview".into()))?
            .post(layers,self.shared.rate)
    }
    /// Update both A/B gains as one transaction, including during a rebuild.
    pub fn preview_balance(&self, wet:f32, dry:f32) {
        if let Some(q)=&self.shared.preview {
            let mut m=q.messages.lock().unwrap();
            m.target[0]=wet.max(0.);
            m.target[1]=dry.max(0.);
        }
    }

    /// Called by the control thread, also when the preview is paused.
    pub fn collect_preview(&self){
        if let Some(q)=&self.shared.preview {
            let retired=q.messages.lock().unwrap().retired.take();
            drop(retired);
        }
    }
}

#[derive(Default)]
pub(super) struct Player {
    current: Layers,
    prior: Option<Layers>,
    target: [f32;MAX_TRACKS],
    fade: u32,
    duration: u32,
    ramp: u32,
    pub(super) frames: u64,
}

impl Player {
    pub(super) fn sync(&mut self, q:&Queue, rate:u32, playing:bool){
        // No samples advance while paused. Do not retain an unfinished
        // crossfade and play stale effects when audition resumes.
        if !playing { self.fade=0; }
        let Ok(mut m)=q.messages.try_lock() else{return};
        if self.fade==0 && m.retired.is_none(){m.retired=self.prior.take();}
        // Let any in-flight crossfade finish before accepting the latest
        // change. Swaps are O(1), with no allocation or destruction here.
        if self.prior.is_none() {
            if let Some(mut next)=m.next.take(){
                self.duration=(rate/125).max(1); // eight milliseconds
                std::mem::swap(&mut self.current,&mut next);
                if !next.is_empty(){self.prior=Some(next);self.fade=if playing {self.duration} else {0};}
                self.frames=q.frames.load(Relaxed);
                self.target=m.target;
                for ((_,g),t) in self.current.iter_mut().zip(self.target){*g=t;}
                self.ramp=0;
            }else if self.target!=m.target {
                self.target=m.target;
                self.ramp=(rate/200).max(1);
            }
            if !playing && self.ramp!=0 {
                for ((_,g),t) in self.current.iter_mut().zip(self.target){*g=t;}
                self.ramp=0;
            }
        }
    }
    fn layer_sample(layers:&Layers, i:usize)->(f32,f32){
        let mut pair=(0.,0.);
        for (a,g) in layers {
            if *g!=0. && i+1<a.samples.len() {
                pair.0+=a.samples[i]*g;
                pair.1+=a.samples[i+1]*g;
            }
        }
        pair
    }
    pub(super) fn at(&self, pos:i64)->(f32,f32) {
        if pos<0 {return (0.,0.)}
        let i=pos as usize*2;
        let (l,r)=Self::layer_sample(&self.current,i);
        if self.fade!=0 {
            if let Some(old)=&self.prior {
                let (a,b)=Self::layer_sample(old,i);
                let w=self.fade as f32/self.duration as f32;
                return (l+(a-l)*w,r+(b-r)*w)
            }
        }
        (l,r)
    }
    pub(super) fn advance(&mut self) {
        self.fade=self.fade.saturating_sub(1);
        if self.ramp!=0 {
            for ((_,g),t) in self.current.iter_mut().zip(self.target){
                *g+=(t-*g)/self.ramp as f32;
            }
            self.ramp-=1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn render_layer(offset:f32, gain:f32)->(Arc<AudioBuffer>,f32) {
        let samples=(0..48000).flat_map(|i|[offset,i as f32/48000.]).collect();
        (Arc::new(AudioBuffer{samples,channels:2,sample_rate:48000}),gain)
    }
    #[test]
    fn paused_rebuilds_and_ab_resume_on_latest_mix_without_old_samples() {
        let mut s=Shared::new(vec![],48000);
        s.preview=Some(Queue::default());
        let q=s.preview.as_ref().unwrap();
        let mut state=MonitorOut::new(48000);
        let mut out=[0f32;128];
        s.playing.store(true,Relaxed);
        for x in [-0.5, 0.7] {
            q.post(vec![render_layer(x,1.)],48000).unwrap();
            s.render(&mut out,2,&mut state);
        }
        s.playing.store(false,Relaxed);
        for x in [0.2, 0.4, 0.6] {
            q.post(vec![render_layer(-0.2,1.),render_layer(x,0.)],48000).unwrap();
            s.render(&mut out,2,&mut state);
            assert_eq!(out,[0.;128]);
        }
        q.gain(0,0.);
        q.gain(1,1.);
        q.messages.lock().unwrap().retired.take();
        s.render(&mut out,2,&mut state);
        s.playing.store(true,Relaxed);
        s.render(&mut out,2,&mut state);
        assert!(out.chunks_exact(2).all(|p| p[0]==0.6));
        assert_eq!(s.position.load(Relaxed),192);
    }

    #[test]
    fn new_mix_and_ab_preserve_every_sample_of_the_playback_clock(){
        let mut s=Shared::new(vec![],48000);
        let q=Queue::default();
        q.post(vec![render_layer(-0.7,1.)],48000).unwrap();
        s.preview=Some(q);
        let q=s.preview.as_ref().unwrap();
        s.playing.store(true,Relaxed);
        let mut state=MonitorOut::new(48000);
        let mut last=-0.7;
        for block in 0..50 {
            if block==4 {q.post(vec![render_layer(0.7,1.),render_layer(-0.2,0.)],48000).unwrap();}
            if block==19 {q.gain(0,0.);q.gain(1,1.);}
            let held=(block==5).then(||q.messages.lock().unwrap());
            let mut out=[0f32;128];
            s.render(&mut out,2,&mut state);
            drop(held);
            for (i,pair) in out.chunks_exact(2).enumerate(){
                assert!((pair[0]-last).abs()<0.004,"jump block {block} {last} -> {}",pair[0]);
                assert!((pair[1]-(block*64+i) as f32/48000.).abs()<1e-6);
                last=pair[0];
            }
            if block==15 {assert!((last-0.7).abs()<1e-6);}
        }
        assert!((last+0.2).abs()<1e-6);
        assert!(q.messages.lock().unwrap().retired.is_some());
        assert_eq!(s.position.load(Relaxed),3200);
    }
}
