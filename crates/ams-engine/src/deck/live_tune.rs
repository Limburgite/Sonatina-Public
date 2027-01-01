//! Headphone correction and optional post-isolation print. A pair of interpolated delay taps one glottal period
//! apart overlap with complementary raised-cosine weights. The dominant
//! tap returns to the centre at each wrap. All storage is allocated on open.
//!
//! What is meant to be sung is decided on the worker thread (`listen`);
//! this half runs in the output callback.
use ams_dsp::pitch::hz_to_midi;
use ear::Ear;
pub(super) use guide::Guide;
pub use listen::{MonitorKey, MonitorKeys};
pub(super) use listen::{Aim,Listener};

// Explicit paths: an example includes this file from elsewhere.
#[path="live_tune/ear.rs"]
mod ear;
#[path="live_tune/guide.rs"]
mod guide;
#[path="live_tune/listen.rs"]
mod listen;

/// Below this level (RMS) there is no voice.
pub(super) const QUIETEST:f32=0.0015;

// Fixed reference time for consonants and on-pitch material. The voiced
// heads move around this reference and always read real, past samples.
pub(super) const DELAY: f64 = 0.010;
const LIVE_DELAY: f64 = 0.005;
const HQ_DELAY: f64 = 0.018;
/// On a phone, whose devices alone take longer than one would like: a voice
/// that needs no correction is this late, one that does is read between here
/// and one of its own periods further back (see [`Tuner::keep_near`]).
pub(super) const NEAR_DELAY: f64 = 0.001;
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
#[repr(u32)]
pub enum MonitorStyle {
    #[default]
    Natural = 0,
    Tight = 1,
    Guide = 2,
}

impl MonitorStyle {
    pub(super) fn from_id(id:u32) -> Self {
        match id { 1=>Self::Tight, 2=>Self::Guide, _=>Self::Natural }
    }
}

/// One lock-free snapshot per audio block. Bit 0 in the scale mask is C.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct MonitorOptions {
    pub retune_ms:u8, pub humanize:u8, pub tolerance:u8, pub transition_ms:u8,
    pub mask:u16, pub formant:bool, pub quality:bool, pub dual:bool, pub live:bool,
}
impl Default for MonitorOptions {
    fn default() -> Self {
        Self { retune_ms:18, humanize:75, tolerance:0, transition_ms:18,
            mask:4095, formant:false, quality:false, dual:false, live:false }
    }
}
impl MonitorOptions {
    pub(super) fn pack(self)->u64 {
        u64::from_le_bytes([self.retune_ms.clamp(1,200),self.humanize.min(100),self.tolerance.min(50),
            self.transition_ms.min(150),self.mask as u8,(self.mask>>8) as u8,
            self.formant as u8 | ((self.quality as u8)<<1) | ((self.dual as u8)<<2) | ((self.live as u8)<<3),0])
    }
    pub(super) fn unpack(word:u64)->Self {
        let [retune_ms,humanize,tolerance,transition_ms,a,b,flags,_]=word.to_le_bytes();
        let mask=u16::from_le_bytes([a,b])&4095;
        Self {retune_ms,humanize,tolerance,transition_ms,mask:if mask==0 {4095} else {mask},
            formant:flags&1!=0,quality:flags&2!=0,dual:flags&4!=0,live:flags&8!=0}
    }
    pub(super) fn delay(self)->f64 {
        if self.live {LIVE_DELAY} else if self.quality {HQ_DELAY} else {DELAY}
    }
    fn nearest(self, midi:f32)->f32 {
        if self.mask==4095 {return midi.round();}
        let centre=midi.round() as i32;
        (centre-6..=centre+6).filter(|n|self.mask & (1<<n.rem_euclid(12)) != 0)
            .map(|n|n as f32).min_by(|a,b|(a-midi).abs().total_cmp(&(b-midi).abs())).unwrap_or(midi.round())
    }
}

// Short-time all-pole vocal tract. Whiten both pitch-synchronous source
// taps before crossfading, then reapply the unshifted envelope. The
// coefficients and history never allocate or lock in the audio callback.
#[derive(Default)]
struct Envelope {
    a:[f32;24], history:[f32;24], order:usize, wait:usize, mix:f32,
}
impl Envelope {
    fn analyse(&mut self, ring:&[f32], head:usize, rate:f32, quality:bool) {
        if self.wait>0 {self.wait-=1;return;}
        self.wait=(rate*0.010) as usize;
        let p=if quality {24} else {14};
        let count=((rate * if quality {0.036} else {0.022}) as usize).min(ring.len()-p);
        let mut r=[0f64;25];
        let mask=ring.len()-1;
        // A triangular window suppresses discontinuities at either end.
        for n in 0..count {
            let at=head.wrapping_sub(n);
            let weight=(n.min(count-n) as f64)/(count as f64);
            let x=ring[at&mask] as f64 * weight;
            for (lag,v) in r[..=p].iter_mut().enumerate() {
                *v+=x*ring[at.wrapping_sub(lag)&mask] as f64;
            }
        }
        let mut energy=r[0]*1.0005;
        self.order=0;
        if !energy.is_finite() || energy<1e-8 {return;}
        let mut a=[0f64;24];
        for i in 0..p {
            let mut cross=r[i+1];
            for j in 0..i {cross+=a[j]*r[i-j];}
            let k=(-cross/energy).clamp(-0.975,0.975);
            let prev=a;
            for j in 0..i {a[j]+=k*prev[i-1-j];}
            a[i]=k;
            energy*=1.-k*k;
            if energy<r[0]*1e-5 {break;}
            self.order=i+1;
        }
        // Bandwidth expansion reduces narrow resonances on pure tones.
        let mut decay=1.;
        for (c,v) in self.a.iter_mut().zip(a) {
            decay*=0.992;
            *c=(v*decay) as f32;
        }
    }
    fn synth(&mut self, pitched:f32, residual:f32, amount:f32)->f32 {
        let mut y=residual;
        for i in 0..self.order {y-=self.a[i]*self.history[i];}
        if !y.is_finite() || (y-pitched).abs()>1.5 {
            self.history.fill(0.);
            self.order=0;
            self.mix=0.;
            y=pitched;
        }
        self.history.copy_within(..23,1);
        self.history[0]=y;
        self.mix+=(amount-self.mix)*0.008;
        pitched+self.mix*(y-pitched).clamp(-0.4,0.4)
    }
}
/// Notes further than this from what the singer sings (what they are off in
/// general taken out) are not what the singer means.
const GUIDE_REACH:f32=1.7;
/// Time constant of the correction while the voice is between two notes.
const GLIDE_SECS:f32=0.03;

/// The correction `strength` leaves of an error, as a rate of the taps. Part
/// strength is there to leave some of the singer, not to stop half way to
/// the note: it applies up to half a semitone, the rest goes in full.
fn ratio(error:f32,strength:f32)->f32 {
    let strength=strength.min(1.);
    let left=if strength<0.5 {error} else {error.clamp(-0.5,0.5)}*(1.-strength);
    1.-((error-left)/12.).exp2()
}

pub(super) struct Tuner {
    options:MonitorOptions, envelope:Envelope,
    old_centre:f32, requested_centre:f32, switch:f32,
    rate: f32, ring: Vec<f32>, head: usize, centre: f32,
    phase: f32, period: f32, target_period: f32,
    delta: f32, target_delta: f32, smooth: f32, note: Option<f32>,
    voiced: f32, valid: bool, wet: f32, enabled: bool,
    last: u64, age: usize, missing: usize,
    style:MonitorStyle, ear:Ear, clock:u64, onset:u64,
    pending:Option<(f32,u64)>,
    /// Seconds to stay behind the microphone instead of what the options
    /// ask for (0: as they ask), and how late the voice was read lately,
    /// in samples.
    near:f32, lag:f32,
}

impl Tuner {
    pub fn new(rate: u32) -> Self {
        let rate = rate.max(1) as f32;
        let centre = (rate * DELAY as f32).ceil().max(3.);
        Self { options:MonitorOptions::default(), envelope:Envelope::default(),
            old_centre:centre,requested_centre:centre,switch:0.,rate, centre, ring: vec![0.; ((rate*0.05) as usize + 40).next_power_of_two()], head: 0,
            phase: 0., period: 0., target_period: 0., delta: 0., target_delta: 0.,
            smooth: 0., note: None, voiced: 0., valid: false, wet: 0., enabled: false,
            last:0, age:0, missing:0, style:MonitorStyle::Natural, ear:Ear::new(rate),
            clock:0, onset:0, pending:None, near:0., lag:0. }
    }
    /// Read the voice `secs` behind the microphone. The two heads then change
    /// over within a stretch of sound shorter than `secs`. That is still slow:
    /// they pass through it only as fast as the pitch is being moved.
    pub fn keep_near(&mut self, secs:f64) {self.near=secs as f32;}
    /// How late the voice has been on average lately, in seconds.
    pub fn lag(&self)->f64 {(self.lag/self.rate) as f64}
    /// The same for the sample being read now, in samples.
    fn lag_now(&self)->f32 {
        let offset=self.phase*self.period;
        let (remaining,overlap)=(self.period-offset,self.period.min(self.centre-2.));
        let weight=if remaining>=overlap {0.} else {0.5+0.5*(std::f32::consts::PI*remaining/overlap).cos()};
        self.wet*(self.centre+self.voiced*(offset-weight*self.period))
    }
    pub fn configure(&mut self, o:MonitorOptions) {
        if self.options.mask!=o.mask {self.forget_note();}
        let delay=if self.near>0. {self.near} else {o.delay() as f32};
        self.requested_centre=(self.rate*delay).ceil().max(3.);
        if self.wet <= 0. {
            self.centre=self.requested_centre;
            self.switch=0.;
        }
        self.options=o;
    }
    pub(super) fn configure_print(&mut self,o:MonitorOptions,delay:f64) {
        self.configure(o);
        self.centre=(self.rate*delay as f32).ceil().max(3.);
        self.requested_centre=self.centre;
        self.switch=0.;
        self.wet=1.;
    }
    pub fn reset(&mut self) {
        self.centre=self.requested_centre;
        self.switch=0.;
        self.envelope=Envelope::default();
        self.ring.fill(0.);
        self.head = 0;
        self.wet = 0.;
        self.voiced = 0.;
        self.forget_note();
        self.clock=0;
        self.valid=false;
        self.delta = 0.;
        self.phase = 0.;
        self.age = self.rate as usize;
    }
    fn forget_note(&mut self) {
        self.note=None;
        self.missing=0;
        self.ear.forget();
        self.pending=None;
        self.target_delta=0.;
    }

    #[cfg(test)]
    pub fn begin(&mut self, stamp:u64, strength:f32, frames:usize) {
        self.plan(stamp,strength,frames,MonitorStyle::Natural,None);
    }

    pub fn plan(&mut self, stamp:u64, strength:f32, frames:usize, style:MonitorStyle, aim:impl Into<Aim>) {
        let aim=aim.into();
        self.enabled=strength.is_finite() && strength>0.;
        let fresh=stamp!=self.last;
        let now=self.clock;
        self.clock=self.clock.saturating_add(frames as u64);
        self.lag+=(self.lag_now()-self.lag)*(frames as f32/(self.rate*1.5)).min(1.);
        self.age=if fresh {0} else {self.age.saturating_add(frames)};
        self.last=stamp;
        let hz=f32::from_bits(stamp as u32);
        // An isolated unvoiced analysis hop in a steady vowel must not
        // restart the attack. Keep the existing taps moving for <= 15 ms;
        // never bridge a new guide note, a missing guide or a mode change.
        let same_goal = style != MonitorStyle::Guide || self.note.zip(aim.note)
            .is_some_and(|(note, target)| (note - target).rem_euclid(12.) == 0.);
        if hz == 0. && self.enabled && self.valid && self.voiced >= 0.99
            && style == self.style && same_goal && self.pending.is_none()
            && now.saturating_sub(self.onset) >= (self.rate * 0.08) as u64
        {
            self.missing = self.missing.saturating_add(frames);
            if self.missing <= (self.rate * 0.015) as usize { return; }
        }
        self.missing = 0;
        self.valid=self.enabled && (72.0..=1250.0).contains(&hz) && self.age<self.rate as usize/12;
        if !self.valid || style!=self.style {
            self.forget_note();
            self.style=style;
        }
        if !self.valid {return;}
        let midi=hz_to_midi(hz);
        let tight=style==MonitorStyle::Tight;
        let expression=self.options.humanize as f32/100.;
        if fresh {self.ear.hear(now+1,midi,expression);}
        let moving=self.ear.moving(now+1);
        // The middle of the note, not every vibrato cycle.
        let x=midi+(self.ear.centre().unwrap_or(midi)-midi)*(expression/0.75).min(1.);
        let own=x-aim.lean;
        let candidate=match aim.note {
            // Allow a singer to choose another octave, but never pull a
            // different melody, spill or silence across a large interval.
            Some(note)=>Some(note+12.*((own-note)/12.).round()).filter(|n|(n-own).abs()<=GUIDE_REACH),
            None if style==MonitorStyle::Guide=>None,
            None=>{
                let target=self.options.nearest(own);
                Some(self.note.filter(|&n|(n-own).abs()<=(target-own).abs()+if tight {0.08} else {0.22}).unwrap_or(target))
            }
        };
        if candidate.is_none() && aim.lean==0. {
            self.valid=false;
            self.forget_note();
            return;
        }

        // Don't drag a moving voice back toward the last note. Until it has
        // arrived it is only moved by what the singer is off in general,
        // which is as true of the glide as of the notes at its ends.
        let mut changing=false;
        if self.note.is_some() && self.note!=candidate {
            let goal=candidate.unwrap_or(0.);
            let since=match self.pending {
                Some((n,time)) if n==goal => time,
                _=>{self.pending=Some((goal,now)); now}
            };
            changing=now-since<(self.rate*self.options.transition_ms as f32*0.001) as u64;
        } else {self.pending=None;}
        if !changing && self.note!=candidate {
            self.pending=None;
            self.note=candidate;
            self.onset=now;
        }
        if moving {self.onset=now;}
        let mut general=-aim.lean;
        // Near a note that is known the general offset only helps on the way
        // to it: whoever is mostly flat is sharp now and then.
        if let Some(way)=candidate.map(|n|n-x).filter(|way|way.abs()<1.) {
            general=general.clamp(way.min(0.),way.max(0.));
        }
        let mut error=general;
        if let Some(note)=self.note.filter(|_|!changing && !moving) {
            // Ramp in after a glide without delaying the sound.
            let ramp=if tight || expression==0. {1.} else {((now-self.onset) as f32/(self.rate*0.06*expression)).min(1.)};
            error+=(note-x-general)*ramp;
        }
        if error.abs()*100. <= self.options.tolerance as f32 {error=0.;}
        error*=aim.sure;
        // A jump in F0 (including octave slips) invalidates the tap spacing.
        // Fade out at the old spacing before re-anchoring. Sweeping a live
        // read head across this distance would produce a chirp.
        let period = self.rate / hz;
        if self.voiced > 0. && (period-self.period).abs() > 0.08*self.period {
            self.valid=false;
            self.target_delta=0.;
            return;
        }
        self.target_period=period;
        if self.voiced<=0. {
            self.envelope=Envelope::default();
            self.period=self.target_period;
            self.phase=0.;
            self.delta=ratio(general*aim.sure,strength);
        }
        self.target_delta=ratio(error,strength);
        let speed=self.options.retune_ms.max(1) as f32*0.001;
        let seconds=if changing || moving {speed.max(GLIDE_SECS)} else {speed};
        self.smooth=(1./(self.rate*seconds)).min(1.);
    }

    #[inline]
    fn tap(&self, delay: f32) -> f32 {
        debug_assert!(delay >= 1. && delay + 2. < self.ring.len() as f32);
        let len = self.ring.len();
        let k = delay as usize;
        let i = self.head.wrapping_sub(k) & (len-1);
        let j = i.wrapping_sub(1) & (len-1);
        let x=delay-k as f32;
        let (b,c)=(self.ring[i],self.ring[j]);
        if !self.options.quality {return b+(c-b)*x;}
        let (a,d)=(self.ring[(i+1)&(len-1)],self.ring[j.wrapping_sub(1)&(len-1)]);
        b+0.5*x*(c-a+x*(2.*a-5.*b+4.*c-d+x*(3.*(b-c)+d-a)))
    }

    // Keep the two heads one whole glottal period apart even when that
    // period exceeds our base delay. Use only the older head until the
    // newer one has entered history. Both slopes are zero at the ends of
    // the raised-cosine crossfade. Two samples guard cubic interpolation.
    #[inline]
    fn read_window(&self, centre:f32, formant:bool) -> (f32,f32,f32) {
        let plain=self.ring[self.head.wrapping_sub(centre as usize) & (self.ring.len()-1)];
        if self.voiced<=0. {return (plain,plain,plain);}
        let offset=self.phase*self.period;
        let older=centre+offset;
        let remaining=self.period-offset;
        let overlap=self.period.min(centre-2.);
        let first=self.tap(older);
        let (second,weight)=if remaining>=overlap {
            (older,0.)
        } else {
            (centre-remaining,0.5+0.5*(std::f32::consts::PI*remaining/overlap).cos())
        };
        let shifted=if weight>0. {first+(self.tap(second)-first)*weight} else {first};
        let mut residual=shifted;
        if formant {
            for k in 0..self.envelope.order {
                let lag=(k+1) as f32;
                let a=self.tap(older+lag);
                let mixed=if weight>0. {a+(self.tap(second+lag)-a)*weight} else {a};
                residual+=self.envelope.a[k]*mixed;
            }
        }
        (plain,shifted,residual)
    }

    #[inline]
    pub fn process(&mut self, dry: f32) -> f32 {
        self.ring[self.head] = dry;
        let mask = self.ring.len() - 1;
        // Keep history warm even when the user switches correction off.
        if !self.enabled && self.wet <= 0. {
            self.head = (self.head + 1) & mask;
            return dry;
        }
        let fade = 200. / self.rate;
        self.wet = (self.wet + if self.enabled { fade } else { -fade }).clamp(0.,1.);
        // A stopped phase at a fractional period still blends two delayed
        // copies, colouring even an in-tune voice. Fade to the centre tap
        // once correction has settled within a quarter cent of unity.
        let shifting = self.valid && (self.target_delta != 0. || self.delta.abs() > 0.00014);
        self.voiced = (self.voiced + if shifting { fade } else { -fade }).clamp(0.,1.);
        let out = if self.wet <= 0. { dry } else {
            let formant=self.options.formant || self.envelope.mix>0.001;
            if self.voiced>0. {
                // A slow retune changes the pitch ratio gradually. The tap
                // spacing still follows the physical period of this vowel.
                let follow=self.smooth.max(1./(self.rate*0.006)).min(1.);
                self.period+=(self.target_period-self.period)*follow;
                self.delta+=(self.target_delta-self.delta)*self.smooth;
                if formant {
                    self.envelope.analyse(&self.ring,self.head,self.rate,self.options.quality);
                }
            }
            // Never replace a partly faded route. The most recent request
            // takes effect as soon as the current 8 ms fade has finished.
            if self.switch<=0. && self.requested_centre!=self.centre {
                self.old_centre=self.centre;
                self.centre=self.requested_centre;
                self.switch=1.;
            }
            let (mut plain,mut shifted,mut residual)=self.read_window(self.centre,formant);
            if self.switch>0. {
                let (old,old_shift,old_residual)=self.read_window(self.old_centre,formant);
                let w=0.5-0.5*(self.switch*std::f32::consts::PI).cos();
                plain+=(old-plain)*w;
                shifted+=(old_shift-shifted)*w;
                residual+=(old_residual-residual)*w;
                self.switch=(self.switch-125./self.rate).max(0.);
            }
            if self.voiced>0. {
                self.phase+=self.delta/self.period;
                if self.phase>=1. {self.phase-=1.;}
                else if self.phase<0. {self.phase+=1.;}
                if formant {
                    let level=if self.options.formant {(self.delta.abs()*170.).min(0.85)} else {0.};
                    shifted=self.envelope.synth(shifted,residual,level);
                }
            }
            let wet=plain+(shifted-plain)*self.voiced;
            dry + (wet - dry) * self.wet
        };
        self.head = (self.head + 1) & mask;
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ams_dsp::pitch::{PitchStream,track_pitch,HOP_SECS};
    #[test]
    fn guide_filters_spikes_unvoiced_gaps_offsets_and_key_changes() {
        let mut track = ams_dsp::pitch::PitchTrack {
            hop_secs: 0.01, offset_secs: 0.5,
            midi: vec![57.,57.,69.,57.,57.,57.,57.,0.,55.,60.,64.,67.],
            confidence: vec![1.;11],
        };
        track.confidence[5] = 0.45;
        let guide = Guide::from_track(&track, 3);
        assert_eq!(guide.at(0.499), None);
        assert_eq!(guide.at(0.52), Some(60.));
        assert_eq!(guide.at(0.55), None);
        assert_eq!(guide.at(0.57), None);
        assert_eq!(guide.at(0.59), None);
        assert_eq!(guide.at(0.61), None);
        assert_eq!(guide.at(1.), None);
        assert_eq!(Guide::from_track(&track,-2).at(0.52), Some(55.));
    }

    #[test]
    fn guide_bypasses_missing_or_distant_targets_and_preserves_octaves() {
        let mut t = Tuner::new(48000);
        for (i,target) in [Some(57.), Some(52.), Some(57.), None].into_iter().enumerate() {
            t.plan(((i as u64+1)<<32)|451f32.to_bits() as u64,1.,480,MonitorStyle::Guide,target);
            assert_eq!(t.note, if i%2==0 {Some(69.)} else {None});
            assert_eq!(t.valid, i%2==0);
        }
    }

    #[test]
    fn one_missed_pitch_hop_does_not_restart_the_vowel_or_extend_the_guide() {
        for style in [MonitorStyle::Natural, MonitorStyle::Guide] {
            let mut t = Tuner::new(48000);
            for block in 1..=25u64 {
                t.plan((block << 32) | 451f32.to_bits() as u64, 1., 480, style, Some(69.));
                for _ in 0..480 { t.process(0.1); }
            }
            let goal = t.target_delta;
            assert!(goal > 0.01 && t.voiced >= 0.99);
            t.plan(26 << 32, 1., 480, style, Some(69.));
            assert!(t.valid && t.target_delta == goal);
            t.plan((27 << 32) | 451f32.to_bits() as u64, 1., 480, style, Some(69.));
            assert_eq!(t.onset, 0);
            t.plan(28 << 32, 1., 480, style, None);
            assert_eq!(t.valid, style != MonitorStyle::Guide);
            t.plan(29 << 32, 1., 480, style, None);
            assert!(!t.valid && t.note.is_none());
        }
    }

    #[test]
    fn slide_waits_for_stable_note_and_tight_mode_has_no_hold() {
        let mut t = Tuner::new(48000);
        for i in 0..28u64 {
            let midi=57.3+0.3*i.min(10) as f32;
            let stamp=((i+1)<<32)|ams_dsp::pitch::midi_to_hz(midi).to_bits() as u64;
            t.plan(stamp,0.75,480,MonitorStyle::Natural,None);
            if i<=10 { assert_eq!(t.target_delta,0.); }
        }
        assert!(t.target_delta>0.01 && t.note==Some(60.));
        t.plan((29<<32)|451f32.to_bits() as u64,0.75,480,MonitorStyle::Tight,None);
        assert!(t.target_delta>0.01 && t.note==Some(69.));
    }

    #[test]
    fn the_general_offset_never_pushes_a_wobbling_voice_past_its_note() {
        // Mostly half a semitone flat, but this note is sung sharp and
        // never comes to rest. Up would be away from it.
        for off in [0.6f32,-0.3] {
            let mut t=Tuner::new(48000);
            for i in 0..60u64 {
                let midi=69.+off+if i%2==0 {0.12} else {-0.12};
                let stamp=((i+1)<<32)|ams_dsp::pitch::midi_to_hz(midi).to_bits() as u64;
                t.plan(stamp,1.,480,MonitorStyle::Guide,Aim{note:Some(69.),lean:-0.5,sure:1.});
                if i<3 {continue;}
                let moved=12.*(1.-t.target_delta).log2();
                assert!(t.ear.moving(i*480+1),"{i}");
                // Up to the note where it is above, else not at all.
                let way=(69.-midi).max(0.);
                assert!((-0.001..=way+0.001).contains(&moved) && moved>=way.min(0.1)-0.001,"{off} {i}: {moved} of {way}");
            }
        }
    }

    #[test]
    #[ignore = "synthetic input through the live pitch and correction pipeline"]
    fn monitor_expression_profile(){
     for (cents,vib) in [(20f64,0.),(-35.,0.),(60.,0.),(0.,35.),(10.,45.)] {
        for (style,strength) in [(MonitorStyle::Natural,0f32), (MonitorStyle::Natural,0.75),
            (MonitorStyle::Tight,0.75), (MonitorStyle::Guide,0.75), (MonitorStyle::Guide,1.)] {
           let mut input=PitchStream::new(48000,HOP_SECS).unwrap();
           let mut tuner=Tuner::new(48000);
           let mut p=0f64;let mut audio=Vec::new();let mut frames=Vec::new(); let mut stamp=0u64; let mut seq=0u64;
           for i in 0..300 {
               let mut x=[0f32;480];
               for (j,s) in x.iter_mut().enumerate(){
                   let t=(i*480+j) as f64/48000.;
                   let hz=220.*((cents+vib*(t*5.5*std::f64::consts::TAU).sin())/1200.).exp2();
                   p+=std::f64::consts::TAU*hz/48000.;
                   *s=(0.42*p.sin()+0.18*(2.*p).sin()+0.09*(3.*p).sin()) as f32;
               }
               frames.clear(); input.push(&x,&mut frames);
               if let Some(f)=frames.last(){seq+=1;let hz=if f.confidence>=0.75 && f.rms>=0.0015 {f.f0} else {0.}; stamp=(seq<<32)|hz.to_bits() as u64;}
               tuner.plan(stamp,strength,480,style,Some(57.));
               for v in x {audio.push(tuner.process(v));}
           }
           let mut pitch:Vec<_>=track_pitch(&audio[48000..],48000,HOP_SECS).unwrap().midi.into_iter().filter(|x|*x>0.).map(|x|(x-57.)*100.).collect();
           pitch.sort_by(f32::total_cmp);let n=pitch.len();assert!(n>100);
           println!("{style:?} {cents:>4} vib {vib:>2} strength {strength}: p05/50/95 cents {:.1} {:.1} {:.1} n={n}",pitch[n/20],pitch[n/2],pitch[n*19/20]);
           if style==MonitorStyle::Guide && vib==0. {
               // The target residual at these strengths is capped at half
               // a semitone before scaling (60 ct at 75% leaves 12.5 ct).
               let residual = cents.clamp(-50., 50.) as f32 * (1.-strength);
               assert!((pitch[n/2]-residual).abs()<1.5);
           }
           if style==MonitorStyle::Natural && vib==35. && strength>0. {
               assert!(pitch[n*19/20]-pitch[n/20]>61. && pitch[n/2].abs()<3.);
           }
        }
     }
    }

    #[test]
    #[ignore = "local monitor DSP benchmark"]
    fn monitor_cpu_profile() {
        let signal: Vec<_> = (0..48000).map(|i|(std::f32::consts::TAU * 451. * i as f32 / 48000.).sin()).collect();
        for (hz, amount) in [(451f32,0.), (0.,1.), (451.,1.)] {
            let mut durations = Vec::new();
            for _ in 0..7 {
                let mut tuner = Tuner::new(48000);
                let mut output = [0.;480];
                let start=std::time::Instant::now();
                for (i,block) in signal.chunks(480).cycle().take(6000).enumerate() {
                    tuner.begin(((i as u64+1)<<32) | hz.to_bits() as u64,amount,480);
                    for (dst,&x) in output.iter_mut().zip(block) { *dst=tuner.process(x); }
                    std::hint::black_box(&output);
                }
                durations.push(start.elapsed().as_micros());
            }
            durations.sort_unstable();
            println!("monitor {hz} strength {amount} {} us / 60 s", durations[3]);
        }
    }

    fn modes()->[(MonitorOptions,usize);3] {
        let o=MonitorOptions::default();
        [(MonitorOptions{live:true,..o},5),(o,10),(MonitorOptions{quality:true,..o},18)]
    }

    #[test]
    fn three_delay_modes_keep_exact_impulse_time_and_full_low_notes() {
        for rate in [8000,16000,32000,44100,48000,96000,192000] {
            for (o,ms) in modes() {
                let rate_f=rate as f32;
                assert_eq!(MonitorOptions::unpack(o.pack()),o);
                let mut t=Tuner::new(rate);
                t.configure(o);
                t.begin(0,1.,128);
                let fired=rate as usize/10;
                let delay=(rate as usize*ms).div_ceil(1000);
                for i in 0..(fired+delay+128) {
                    let y=t.process(if i==fired {1.} else {0.});
                    assert_eq!(y,if i==fired+delay {1.} else {0.},"{rate} Hz / {ms} ms");
                }
                for hz in [72f32,75.2,113.,193.,451.] {
                    let mut t=Tuner::new(rate);
                    t.configure(o);
                    let mut energy=0.;
                    let mut crossings=Vec::new();
                    let mut last=0.;
                    let mut slope=0f32;
                    let omega=std::f64::consts::TAU*hz as f64/rate as f64;
                    for i in 0..rate {
                        if i%128==0 {
                            t.begin(((i as u64+1)<<32)|hz.to_bits() as u64,1.,128);
                        }
                        let out=t.process((omega*i as f64).sin() as f32);
                        if i>=rate/2 {
                            if last<0. && out>=0. {crossings.push(i as f32-out/(out-last));}
                            slope=slope.max((out-last).abs());
                            energy+=out*out;
                        }
                        last=out;
                    }
                    assert!(crossings.len()>30);
                    let got=(crossings.len()-1) as f32*rate_f/(crossings.last().unwrap()-crossings[0]);
                    let midi=hz_to_midi(hz);
                    let goal=hz*((midi.round()-midi)/12.).exp2();
                    let cents=1200.*(got/goal).log2();
                    let power=energy*2./rate_f;
                    assert!(cents.abs()<0.5 && (0.46..0.51).contains(&power)
                        && slope<(omega as f32)*1.12,
                        "{rate} Hz, {ms} ms, {hz} -> {got}, error {cents} ct, power {power}, slope {slope}");
                }
            }
        }
        println!("Centre impulses and corrected F0, < 0.5 ct error: 3 modes x 7 rates x 5 notes");
    }

    /// Near the microphone as on a phone: notes are as true as ever, what
    /// needs no correction is 1 ms late, and the lag that is told is the lag
    /// there is.
    #[test]
    fn a_voice_kept_near_is_as_true_and_says_how_late_it_is() {
        const RATE:usize=48000;
        for (cents,near) in [(0f64,true),(35.,true),(-45.,true),(35.,false)] {
            for hz in [98f64,220.,523.25] {
                let sung=hz*(cents/1200.).exp2();
                let mut t=Tuner::new(RATE as u32);
                if near {t.keep_near(NEAR_DELAY);}
                t.configure(MonitorOptions::default());
                // Swelling and fading, so that lateness shows.
                let swell=|i:f64|0.5-0.4*(std::f64::consts::TAU*3.*i/RATE as f64).cos();
                let mut heard=Vec::new();
                let mut told=0.;
                for i in 0..RATE*9 {
                    if i>=RATE {told+=t.lag_now() as f64/(RATE*8) as f64/48.;}
                    if i%192==0 {t.begin(((i as u64+1)<<32)|(sung as f32).to_bits() as u64,1.,192);}
                    let x=swell(i as f64)*(std::f64::consts::TAU*sung*i as f64/RATE as f64).sin();
                    heard.push(t.process(x as f32) as f64);
                }
                // Lateness: the phase of the swell in the power heard.
                let (mut c,mut s)=(0.,0.);
                for (i,y) in heard.iter().enumerate().skip(RATE) {
                    let w=std::f64::consts::TAU*3.*i as f64/RATE as f64;
                    c-=y*y*w.cos(); s-=y*y*w.sin();
                }
                let late=s.atan2(c)/(std::f64::consts::TAU*3.)*1000.;
                assert!((t.lag()*1000.-told).abs()<1.5,"{:.2} {told:.2}",t.lag()*1000.);
                assert!((late-told).abs()<0.35,"{sung:.1} Hz near {near}: {late:.2} ms, told {told:.2}");
                let most=if !near {13.} else if cents==0. {1.2} else {1.1+1000./sung};
                assert!(told<most && told>0.9,"{told}");
                let pitch=track_pitch(&heard[RATE..].iter().map(|x|*x as f32).collect::<Vec<_>>(),RATE as u32,HOP_SECS).unwrap();
                let mut off:Vec<_>=pitch.midi.iter().filter(|m|**m>0.).map(|m|(m-hz_to_midi(hz as f32).round())*100.).collect();
                off.sort_by(f32::total_cmp);
                assert!(off.len()>200 && off[off.len()/2].abs()<2.5,"{sung:.1} Hz near {near}: {} cents",off[off.len()/2]);
            }
        }
    }

    #[test]
    fn changing_latency_and_spurious_octaves_cannot_jump_between_heads() {
        let modes=modes();
        for rate in [16000,44100,48000,96000] {
            let mut t=Tuner::new(rate);
            let mut previous=0.;
            let mut worst=0f32;
            let block=rate/500; // change the mode faster than its crossfade
            let omega=std::f64::consts::TAU*113./rate as f64;
            for i in 0..rate {
                if i%block==0 {
                    let n=(i/block) as usize;
                    let (o,_)=modes[if (65..340).contains(&n) {n%3} else {0}];
                    t.configure(o);
                    let hz=if n%47==21 {226f32} else {113f32};
                    t.begin(((i as u64+1)<<32)|hz.to_bits() as u64,1.,block as usize);
                }
                let y=t.process((omega*i as f64).sin() as f32);
                if i>rate/10 {worst=worst.max((y-previous).abs());}
                previous=y;
            }
            assert!(worst<omega as f32*1.9,"discontinuity {rate} {worst}");
            assert_eq!(t.centre,(rate as f32*0.005).ceil());
        }
    }

    #[test]
    fn retunes_both_directions_at_device_rates() {
        for rate in [32000,44100,48000,96000] {
            for hz in [429.0f32,451.,108.,227.] {
                for amount in [0.,0.5,1.] {
                    let mut t = Tuner::new(rate);
                    let mut crossings = Vec::new();
                    let mut prev = 0.;
                    let mut energy = 0.;
                    for i in 0..rate {
                        if i%256 == 0 {t.begin(((i as u64+1)<<32) | hz.to_bits() as u64,amount,256);}
                        let x = (std::f32::consts::TAU * hz * i as f32 / rate as f32).sin();
                        let y = t.process(x);
                        if amount == 0. { assert_eq!(x,y); }
                        if i>rate/3 {
                            if y>=0. && prev<0. {crossings.push(i as f32-y/(y-prev));}
                            energy += y*y;
                        }
                        prev = y;
                    }
                    assert!(energy > 0.30 * rate as f32);
                    let got = (crossings.len()-1) as f32 * rate as f32 / (crossings.last().unwrap()-crossings[0]);
                    let midi = hz_to_midi(hz);
                    let expected = hz * ((midi.round()-midi)*amount/12.).exp2();
                    assert!((got-expected).abs()<0.1,"rate={rate} {hz} -> {got} expected {expected}");
                }
            }
        }
    }
    #[test]
    fn bypass_keeps_the_exact_consonant_delay_across_wraps() {
        for rate in [32000,44100,48000,96000] {
            let mut tuner = Tuner::new(rate);
            let delay = tuner.centre as usize;
            for i in 0..16000 {
                if i%256==0 {tuner.begin(0, if i<8192 {0.} else {1.}, 256);}
                let y=tuner.process(i as f32 / 16384.);
                if i<8192 { assert_eq!(y,i as f32 / 16384.); }
                if i>=8704 { assert_eq!(y,(i-delay) as f32 / 16384.); }
            }
        }
    }

    #[test]
    fn returning_to_tolerance_releases_the_two_shift_taps() {
        let mut t = Tuner::new(48000);
        t.configure(MonitorOptions {humanize:0,tolerance:10,retune_ms:4,..Default::default()});
        let delay = t.centre as usize;
        let signal = |i:usize| ((i * 73 % 997) as f32 - 498.) / 1024.;
        for block in 0..15usize {
            let hz = if block < 4 {448f32} else {440f32};
            t.begin(((block as u64 + 1)<<32) | hz.to_bits() as u64,1.,480);
            for i in block*480..(block+1)*480 {
                let out = t.process(signal(i));
                if block >= 12 {assert_eq!(out,signal(i-delay));}
            }
            if block == 3 {assert!(t.voiced > 0.99);}
        }
    }

    #[test]
    fn stale_pitch_and_reset_cannot_leak_into_new_input() {
        let mut t=Tuner::new(48000);
        for _ in 0..20 {
            t.begin(447f32.to_bits() as u64,1.,480);
            for _ in 0..480 {t.process(0.5);}
        }
        assert!(!t.valid);
        t.reset();
        t.begin(f32::NAN.to_bits() as u64,1.,480);
        for _ in 0..2400 {assert_eq!(t.process(0.),0.);}
        t.begin(0,0.,480);
        for _ in 0..480 {t.process(0.);}
        assert_eq!(t.process(0.75),0.75);
    }
}

#[cfg(test)]
mod parameter_tests {
    use super::*;
    #[test]
    fn scale_speed_tolerance_and_transition_are_effective() {
        let mut t=Tuner::new(48000);
        let mut o=MonitorOptions{humanize:0,tolerance:20,transition_ms:40,retune_ms:80,mask:0xab5,..Default::default()};
        assert_eq!(o,MonitorOptions::unpack(o.pack()));
        t.configure(o);
        let step=|t:&mut Tuner,i:u64,midi:f32|t.plan((i<<32)|ams_dsp::pitch::midi_to_hz(midi).to_bits() as u64,
            1.,480,MonitorStyle::Natural,None);
        step(&mut t,1,60.15);
        assert_eq!(t.target_delta,0.);
        step(&mut t,2,60.88);
        assert_eq!(t.note,Some(60.));
        assert!(t.target_delta>0.04);
        let slow=t.smooth;
        o.retune_ms=3;
        t.configure(o);
        step(&mut t,3,60.88);
        assert!(t.smooth>slow*20.);
        for i in 4..8 {step(&mut t,i,62.2);assert_eq!(t.note,Some(60.));}
        step(&mut t,8,62.2);
        assert_eq!(t.note,Some(62.));
    }
}

#[cfg(test)]
mod resonance_tests {
    use super::*;
    #[test]
    fn shifted_vowel_envelope() {
        let rate=48000;
        let tau=std::f32::consts::TAU;
        let mut voice=vec![0f32;rate];
        // Periodic glottal source passed through three broad resonances.
        for h in 1..=48 {
            let f=110.*h as f32;
            let peak=|centre:f32,width:f32|1./(1.+((f-centre)/width).powi(2));
            let gain=0.07*(peak(740.,115.)+peak(1790.,155.)+peak(3240.,175.)+0.12/h as f32);
            for (i,x) in voice.iter_mut().enumerate() {
                *x+=gain*(tau*f*i as f32/rate as f32).sin();
            }
        }
        let centre=|audio:&[f32],f0:f32|{
            let mut weight=0f64;
            let mut freq=0f64;
            for h in 23..=35 {
                let f=f0*h as f32;
                let (mut a,mut b)=(0f64,0f64);
                for (i,&sample) in audio[24000..46500].iter().enumerate(){
                    let (sn,cs)=(tau as f64*f as f64*i as f64/rate as f64).sin_cos();
                    a+=cs*sample as f64;
                    b+=sn*sample as f64;
                }
                weight+=a*a+b*b;
                freq+=(a*a+b*b)*f as f64;
            }
            freq/weight
        };
        let original=centre(&voice,110.);
        for (live,quality) in [(true,false),(false,false),(false,true)] {
            let mut errors=[0.;2];
            for formant in [false,true] {
                let mut t=Tuner::new(48000);
                let mut wet=Vec::with_capacity(rate);
                t.configure(MonitorOptions{live,quality,formant,..Default::default()});
                let now=std::time::Instant::now();
                for (i,chunk) in voice.chunks(480).enumerate() {
                    t.plan(((i as u64+1)<<32)|110f32.to_bits() as u64,1.,480,MonitorStyle::Guide,Some(46.));
                    wet.extend(chunk.iter().map(|&x|t.process(x)));
                }
                let cost=now.elapsed().as_micros();
                let measured=centre(&wet,110.*(1f32/12.).exp2());
                println!("live={live} quality={quality} formant={formant} original={original:.1} output={measured:.1} Hz cost={cost} us/s");
                assert!(wet.iter().all(|v|v.is_finite() && v.abs()<=1.));
                errors[formant as usize]=(measured-original).abs();
            }
            assert!(errors[1]<errors[0],"{errors:?}");
        }
    }
}
