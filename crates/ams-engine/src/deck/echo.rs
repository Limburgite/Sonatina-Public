//! The output callback publishes only music, before monitor effects. Reading
//! the actual mix includes changing guide gains, loop seams and transposition.
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::{Acquire, Relaxed, Release}};

pub(super) struct History {
    ring: Box<[AtomicU32]>,
    side: Box<[AtomicU32]>,
    published: AtomicU64,
}

impl History {
    pub fn new(rate: u32) -> Self {
        let buffer = || (0..rate.max(1)).map(|_| AtomicU32::new(0)).collect();
        Self {ring:buffer(), side:buffer(), published:AtomicU64::new(0)}
    }
    pub fn end(&self) -> u64 { self.published.load(Acquire) }
    #[cfg(test)]
    pub fn put(&self, at: u64, x: f32) {
        self.put_stereo(at,x,x);
    }
    pub fn put_stereo(&self, at:u64, l:f32, r:f32) {
        let i=at as usize % self.ring.len();
        self.ring[i].store(((l+r)*0.5).to_bits(), Relaxed);
        self.side[i].store(((l-r)*0.5).to_bits(), Relaxed);
    }
    pub fn publish(&self, end: u64) { self.published.store(end, Release); }
    fn sample(&self, i: i64, end: u64) -> (f32,f32) {
        if i < 0 || i as u64 >= end || end - i as u64 > self.ring.len() as u64 { return (0.,0.); }
        let index = i as usize % self.ring.len();
        (f32::from_bits(self.ring[index].load(Relaxed)),
         f32::from_bits(self.side[index].load(Relaxed)))
    }
}

/// Short, causal waveform comparison for live feedback. Never compare the
/// singer's note to the target note to decide whether there is an echo.
#[derive(Default)]
pub(super) struct Guard {
    cursor: Option<f64>,
    mic: Vec<f32>,
    music: Vec<f32>,
    // Weighted reference M + balance*S with M=(L+R)/2, S=(L-R)/2.
    // Learn one physical speaker balance, never a microphone waveform.
    side: Vec<f32>,
    balance: f32,
    lag: usize,
    gain: f32,
    until_search: usize,
    last_end: u64,
    stale: usize,
    /// Trailing reference samples ahead of the published output clock.
    pending: usize,
    residual: Vec<f32>,
    bounce: (usize, f32),
}

impl Guard {
    pub fn process(&mut self, history: &History, rate: u32, mic: &mut [f32], save: Option<&mut Vec<f32>>) {
        let n = mic.len();
        let hz = rate as usize;
        let step = history.ring.len() as f64 / rate as f64;
        let end = history.end();
        let resumed = self.stale > hz / 20 && end != self.last_end;
        if end == self.last_end { self.stale += n; } else { self.stale = 0; }
        self.last_end = end;
        let start = end as f64 - n as f64 * step;
        let mut cursor = self.cursor.unwrap_or(start);
        if resumed || (cursor - start).abs() > 0.06 * history.ring.len() as f64 {
            cursor = start;
            self.gain = 0.;
            self.bounce = (0, 0.);
            self.until_search = 0;
            self.pending = 0;
            self.music.clear();
            self.side.clear();
            self.balance=0.;
            self.mic.clear();
        }
        let base = self.music.len();
        // A microphone period can end before the corresponding output
        // period is published. Backfill that short tail next time instead
        // of permanently storing zeros in the cancellation reference.
        // Never delay input or replay older music as the singer.
        let stale = self.stale > hz / 20;
        let repair = if stale { 0 } else { self.pending.min(base) };
        let begin = base - repair;
        cursor -= repair as f64 * step;
        self.music.resize(base+n, 0.);
        self.side.resize(base+n, 0.);
        self.pending = 0;
        if !stale {
            for i in begin..base+n {
                // Keep exact sample boundaries exact across 44.1/48 kHz.
                let at = (cursor + 1e-7).floor() as i64;
                let f = (cursor - at as f64).max(0.) as f32;
                if at >= end as i64 || (f > 0. && at + 1 >= end as i64) {
                    // For a fractional position on the last published
                    // frame hold that frame until its neighbour arrives.
                    let (mid,side) = history.sample(at, end);
                    self.side[i]=side;
                    self.music[i]=mid+self.balance*side;
                    self.pending = base+n-i;
                    cursor += self.pending as f64 * step;
                    break;
                }
                let (a,sa) = history.sample(at, end);
                let (b,sb) = if f==0. {(a,sa)} else {history.sample(at + 1, end)};
                self.side[i] = sa + f*(sb-sa);
                self.music[i] = a + f*(b-a) + self.balance*self.side[i];
                cursor += step;
            }
        } else {
            cursor += n as f64 * step;
        }
        self.cursor = Some(cursor);
        let mut rewrite=repair;
        self.mic.extend_from_slice(mic);
        let available = self.mic.len() - self.pending;
        let win = (hz / 12).max(1).min(available);
        // Cover the full 300 ms delay also supported by offline isolation.
        let search = (hz * 3 / 10).min(available - win);
        if self.until_search <= n && win >= hz / 25 {
            let x = &self.mic[available-win..available];
            let y = &self.music[available-win-search..available];
            let (lag,mut gain) = match_echo(x, y, search, hz, self.lag);
            // An off-centre microphone (or a one-channel return) may
            // receive very different L/R levels. Reuse the mono lag
            // search; do not run a separate correlation scan per channel.
            let from=available-win-lag;
            let side=&self.side[from..from+win];
            if side.iter().step_by(5).any(|s|s.abs()>0.001) {
                if let Some((a,b))=fit_pair(x,&self.music[from..from+win],side,false) {
                    let balance=self.balance+b/a;
                    // Physical speaker weights must be nonnegative and
                    // sum to one. Reject uncertain, small fluctuations.
                    if a.abs()>0.005 && balance.abs()<=1.05 && (b/a).abs()>0.02 {
                        let next=balance.clamp(-1.,1.);
                        for (v,s) in self.music.iter_mut().zip(&self.side) {
                            *v+=(next-self.balance)*s;
                        }
                        self.balance=next;
                        gain=a;
                        rewrite=base;
                    }
                }
            }
            let y=&self.music[available-win-search..available];
            self.lag = lag;
            self.gain = gain;
            self.bounce = (0, 0.);
            if let Some((a,d,b))=fractional(x,y,search,lag) {
                self.gain=a;
                self.bounce=(d,b);
            }
            // A weaker, early reflection can still dominate a soft voice.
            // Fit only a verified second return, never a free-running
            // adaptive filter that could learn the singer during a phrase.
            let span = (search-lag).min(hz/50);
            if gain != 0. && span > 0 && self.bounce.1 == 0. {
                let direct = &y[search-lag..search-lag+win];
                self.residual.clear();
                self.residual.extend(x.iter().zip(direct).map(|(a,b)| a-gain*b));
                let power = |data: &[f32]| data.iter().map(|s| s*s).sum::<f32>();
                let energy = power(&self.residual);
                if energy > win as f32 * 1e-6 && energy < power(x)*0.20 {
                    let region = &y[search-lag-span..search-lag+win];
                    let (extra, g) = match_echo(&self.residual, region, span, hz, 0);
                    if extra > 0 && g != 0. && g.abs() < gain.abs()*0.5 {
                        let delayed = &region[span-extra..span-extra+win];
                        let xy = direct.iter().zip(delayed).map(|(a,b)| a*b).sum::<f32>();
                        let xx = power(direct);
                        let yy = power(delayed);
                        let overlap = xy*xy/(xx*yy+1e-14);
                        if overlap < 0.30 {
                            let adjusted = g/(1.-overlap);
                            self.gain -= adjusted*xy/(xx+1e-12);
                            self.bounce = (lag+extra, adjusted);
                        }
                    }
                }
            }
            self.until_search = hz / 24;
        } else {
            self.until_search = self.until_search.saturating_sub(n);
        }
        if let Some(track) = save {
            // Backfill the short observation window so offline bleed
            // analysis sees the same speaker mix from the first return.
            let replaced = track.len().min(rewrite);
            track.truncate(track.len()-replaced);
            track.extend_from_slice(&self.music[base-replaced..]);
        }
        if self.gain != 0. && base >= self.lag {
            let mut raw = 0.;
            let mut rest = 0.;
            for (i, v) in mic.iter_mut().enumerate() {
                raw += *v * *v;
                *v -= self.gain * self.music[base + i - self.lag];
                let (delay, gain) = self.bounce;
                if gain != 0. && base+i >= delay {
                    *v -= gain*self.music[base+i-delay];
                }
                rest += *v * *v;
            }
            // The residual can be a quiet singer even 20 dB below the
            // loudspeaker. Gate only below the pitch detector noise floor.
            if rest < raw * 0.024 && rest < n as f32 * 0.001f32.powi(2) { mic.fill(0.); }
            else if rest > raw * 1.01 {
                mic.copy_from_slice(&self.mic[base..]);
                self.until_search = 0;
            }
        }
        if self.mic.len() > hz / 2 {
            let trim = self.mic.len() - hz * 2 / 5;
            self.mic.drain(..trim);
            self.music.drain(..trim);
            self.side.drain(..trim);
        }
    }
}

// Input and output clocks rarely land on the same sample. Estimate a
// fractional delay with two adjacent taps, not an unconstrained room
// filter. Require both halves to independently identify the same path.
// Refuse narrow-band ambiguities (e.g. a singer holding the same note),
// weak evidence, sign changes and any fit with little residual improvement.
fn fit_pair(x: &[f32], direct: &[f32], other: &[f32], adjacent: bool) -> Option<(f32, f32)> {
    let fit = |from: usize, to: usize| {
        let (mut xx, mut aa, mut bb, mut xa, mut xb, mut ab) = (0.,0.,0.,0.,0.,0.);
        for i in from..to {
            let (v, a, b) = (x[i] as f64, direct[i] as f64, other[i] as f64);
            xx += v*v;
            aa += a*a;
            bb += b*b;
            xa += v*a;
            xb += v*b;
            ab += a*b;
        }
        let det = aa*bb - ab*ab;
        if xx < 1e-8 || det < 1e-12 || det < aa*bb*0.04 {return None;}
        let a = (xa*bb - xb*ab)/det;
        let b = (xb*aa - xa*ab)/det;
        let before = xx - xa*xa/aa;
        let after = xx - a*xa - b*xb;
        if after > 0.13*xx || after > before*0.4 {return None;}
        if adjacent && (a*b <= 0. || a.abs()+b.abs() > 4.) {return None;}
        if a.abs() > 4. || b.abs() > a.abs()*1.1 {return None;}
        Some((a as f32, b as f32))
    };
    let mid=x.len()/2;
    let (a,b)=fit(0,mid)?;
    let (c,d)=fit(mid,x.len())?;
    if (a-c).abs()+(b-d).abs() > 0.15*(a.abs()+b.abs()) {return None;}
    Some(((a+c)*0.5,(b+d)*0.5))
}

fn fractional(x: &[f32], y: &[f32], limit: usize, lag: usize) -> Option<(f32,usize,f32)> {
    let at = |d:usize| &y[limit-d..limit-d+x.len()];
    for d in [lag.saturating_sub(1),lag+1] {
        if d > limit || d == lag {continue;}
        if let Some((a,b))=fit_pair(x,at(lag),at(d),true) {
            return Some((a,d,b));
        }
    }
    None
}

fn match_echo(x: &[f32], y: &[f32], search: usize, rate: usize, previous: usize) -> (usize, f32) {
    if !x.iter().any(|a| a.abs() > 0.001) || !y.iter().any(|b| b.abs() > 0.001) {
        return (0, 0.);
    }
    let eval = |lag: usize, stride: usize| {
        let (mut xx, mut xy, mut yy) = (0.,0.,0.);
        for i in (0..x.len()).step_by(stride) {
            let (a,b) = (x[i],y[search-lag+i]);
            xx += a*a;
            xy += a*b;
            yy += b*b;
        }
        (xy*xy / (xx*yy + 1e-14), xy / (yy + 1e-12))
    };
    // A stable path is common. Verify it on every sample first. Otherwise
    // search every possible lag on a decimated window (not every fourth
    // lag: an off-grid broadband return is invisible to such a search).
    if previous <= search {
        let (quality, gain) = eval(previous, 1);
        if quality > 0.99 && gain.abs() <= 4. { return (previous, gain); }
    }
    let stride = (rate / 1100).max(1);
    let mut best = (0,0.);
    for lag in 0..=search {
        let (quality, _) = eval(lag, stride);
        if quality > best.1 { best = (lag, quality); }
    }
    if best.1 < 0.32 { return (0,0.); }
    // A lower-confidence lag is only a candidate for a separately
    // verified fractional path. Never lower the single-tap threshold.
    let mut result = (0,0.);
    let mut score = 0.25;
    for lag in best.0.saturating_sub(1)..=(best.0 + 1).min(search) {
        let (quality, gain) = eval(lag, 1);
        if quality > score && gain.abs() <= 4. { result = (lag, gain); score = quality; }
    }
    if score <= 0.60 {result.1=0.;}
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::TAU;

    // Model a digital return with unrelated, much softer singing. A mixer
    // can publish two input periods at once rather than one per callback.
    #[test]
    fn weak_singing_survives_loopback_and_callback_skew() {
        let rate=48000;
        let block=480;
        let mut seed=29u32;
        let music: Vec<_>=(0..rate*2).map(|_| {
            seed=seed.wrapping_mul(1664525).wrapping_add(1013904223);
            0.3*(seed as i32 as f32/i32::MAX as f32)
        }).collect();
        let voice=|i:usize| {
            let time=i as f32/rate as f32;
            0.009*(TAU*342.*time+0.3*(time*35.).sin()).sin()
        };
        let mut ok=true;
        for (lag,batched,reflection) in [(2640,false,0.),(2642,false,0.),(2640,true,0.),(2642,true,0.07)] {
            let output=History::new(rate as u32);
            let mut guard=Guard::default();
            let mut saved=Vec::new();
            let (mut err,mut power)=(0.,0.);
            let mut mic=[0.;480];
            for start in (0..music.len()).step_by(block) {
                let end=start+block;
                if !batched || start%(2*block)==0 || end==music.len() {
                    for i in output.end() as usize..end {output.put(i as u64,music[i]);}
                    output.publish(end as u64);
                }
                for (j,m) in mic.iter_mut().enumerate() {
                    let i=start+j;
                    *m=voice(i)+0.6*i.checked_sub(lag).map_or(0.,|k|music[k])
                        +reflection*i.checked_sub(lag+153).map_or(0.,|k|music[k]);
                }
                guard.process(&output,rate as u32,&mut mic,Some(&mut saved));
                if start<rate/2 {continue;}
                for (j,&v) in mic.iter().enumerate() {
                    let target=voice(start+j);
                    err+=(v-target).powi(2);
                    power+=target*target;
                }
            }
            let missing=saved.iter().zip(&music).filter(|(a,b)|a!=b).count();
            eprintln!("lag={lag} batched={batched} reflection={reflection} missing={missing} relative_rms={:.5}",(err/power).sqrt());
            ok &= missing==0 && err/power<0.01;
        }
        assert!(ok);
    }

    #[test]
    fn delayed_and_resampled_music_cannot_cover_a_soft_voice() {
        let rate=16_000usize;
        let mut seed=721u32;
        let mut noise=|| {
            seed=seed.wrapping_mul(1664525).wrapping_add(1013904223);
            seed as i32 as f32/i32::MAX as f32
        };
        let music: Vec<_>=(0..rate*3).map(|i| {
            let t=i as f32/rate as f32;
            0.17*noise()+0.09*(TAU*t*(173.+15.*t)).sin()
        }).collect();
        let mut good=true;
        for (lag,frac) in [(4437,0.),(991,0.42),(987,0.61)] {
            let history=History::new(rate as u32);
            let mut guard=Guard::default();
            let voice=|i:usize| {
                let t=i as f32/rate as f32;
                if i<rate*2 {0.} else {0.018*(TAU*t*343.+0.7*(t*34.).sin()).sin()}
            };
            let mut leak=0.;
            let mut error=0.;
            let mut power=0.;
            let mut mic=[0.;160];
            for start in (0..music.len()).step_by(mic.len()) {
                for (j,m) in mic.iter_mut().enumerate() {
                    let i=start+j;
                    history.put(i as u64,music[i]);
                    let part=|k|i.checked_sub(k).map_or(0.,|u|music[u]);
                    *m=voice(i)+0.58*((1.-frac)*part(lag)+frac*part(lag+1));
                }
                history.publish((start+mic.len()) as u64);
                guard.process(&history,rate as u32,&mut mic,None);
                for (j,&sample) in mic.iter().enumerate() {
                    let i=start+j;
                    if (rate..2*rate).contains(&i) {leak+=sample*sample;}
                    if i>=2*rate {
                        error+=(sample-voice(i)).powi(2);
                        power+=voice(i).powi(2);
                    }
                }
            }
            eprintln!("lag={lag}+{frac} music-only rms={:.6} relative voice error={:.4}",(leak/rate as f32).sqrt(),(error/power).sqrt());
            good &= leak/(rate as f32)<1e-6 && error/power<0.03;
        }
        assert!(good);
    }

    #[test]
    fn asymmetric_speakers_keep_independent_singing_in_live_and_saved_paths() {
        let rate=16_000usize;
        let mut seed=79u32;
        let mut noise=|| {
            seed=seed.wrapping_mul(1664525).wrapping_add(1013904223);
            seed as i32 as f32/i32::MAX as f32
        };
        let stereo:Vec<_>=(0..rate*3).map(|i| {
            let t=i as f32/rate as f32;
            [0.19*noise()+0.09*(TAU*t*(173.+15.*t)).sin(),
             0.19*noise()+0.09*(TAU*t*(237.+9.*t)).sin()]
        }).collect();
        let voice=|i:usize| {
            let t=i as f32/rate as f32;
            if i<rate*2 {0.} else {0.018*(TAU*t*343.+0.7*(t*34.).sin()).sin()}
        };
        let mut good=true;
        for left in [0.,0.27,0.87,1.] {
            let history=History::new(rate as u32);
            let mut guard=Guard::default();
            let mut saved=Vec::new();
            let mut raw=Vec::new();
            let mut live=Vec::new();
            let mut mic=[0.;160];
            for start in (0..stereo.len()).step_by(mic.len()) {
                for (j,m) in mic.iter_mut().enumerate() {
                    let i=start+j;
                    let [a,b]=stereo[i];
                    history.put_stereo(i as u64,a,b);
                    *m=voice(i)+0.58*i.checked_sub(797).map_or(0.,|k| {
                        left*stereo[k][0]+(1.-left)*stereo[k][1]
                    });
                }
                history.publish((start+mic.len()) as u64);
                raw.extend_from_slice(&mic);
                guard.process(&history,rate as u32,&mut mic,Some(&mut saved));
                live.extend_from_slice(&mic);
            }
            assert_eq!(saved.len(), raw.len());
            let (offline,_)=ams_dsp::remove_bleed(&raw,&saved,rate as u32).unwrap();
            let power=(2*rate..3*rate).map(|i|voice(i).powi(2)).sum::<f32>();
            for (name,output) in [("live",live),("saved",offline)] {
                let leak=(output[rate..2*rate].iter().map(|x|x*x).sum::<f32>()/rate as f32).sqrt();
                let error=((2*rate..3*rate).map(|i|(output[i]-voice(i)).powi(2)).sum::<f32>()/power).sqrt();
                eprintln!("{name} L={left} music-only rms={leak:.6} relative voice error={error:.4}");
                good &= leak<0.001 && error<0.15;
            }
        }
        assert!(good);
    }

    #[test]
    fn do_not_fit_an_ambiguous_or_changing_stereo_image() {
        let y:Vec<_>=(0..512).map(|i|(0.18*i as f32).sin()).collect();
        let z:Vec<_>=(0..512).map(|i|(0.07*i as f32).cos()).collect();
        let changing:Vec<_>=(0..512).map(|i|y[i]+if i<256 {z[i]} else {-z[i]}).collect();
        assert_eq!(fit_pair(&changing,&y,&z,false),None);
        assert_eq!(fit_pair(&y,&y,&y,false),None);
        assert_eq!(fit_pair(&z,&y,&z,false),None);
    }

    #[test]
    fn different_device_rates_keep_voice_and_reference_timing() {
        for (rate, out) in [(48_000usize, 44_100usize), (44_100, 48_000)] {
            let history=History::new(out as u32);
            let mut guard=Guard::default();
            let mut saved=Vec::new();
            let sample=|i:usize| {
                let t=i as f32/out as f32;
                0.18*(TAU*t*(173.+18.*t)).sin()+0.09*(TAU*t*417.).cos()
            };
            let block=rate/100;
            for k in 0..103 {
                if k%2==0 {
                    let end=(k+1)*(out/100);
                    for i in history.end() as usize..end {history.put(i as u64,sample(i));}
                    history.publish(end as u64);
                }
                let mut mic:Vec<_>=(k*block..(k+1)*block).map(|i|{
                    let t=i as f32/rate as f32;
                    0.06*(TAU*t*293.+0.5*(TAU*t*6.).sin()).sin()
                }).collect();
                let dry=mic.clone();
                guard.process(&history,rate as u32,&mut mic,Some(&mut saved));
                assert!(mic==dry,"independent voice changed");
            }
            assert_eq!(saved.len(),103*block);
            for (i,&v) in saved.iter().enumerate() {
                let at=i as f64*out as f64/rate as f64;
                let a=at.floor() as usize;
                let b=(a+1).min(history.end() as usize-1);
                let ideal=sample(a)+(sample(b)-sample(a))*at.fract() as f32;
                assert!((v-ideal).abs()<2e-6,"{rate}->{out} at {i}: {v} vs {ideal}");
            }
            let pause=saved.len();
            for _ in 0..20 {
                guard.process(&history,rate as u32,&mut vec![0.;block],Some(&mut saved));
            }
            let end=history.end() as usize+out/100;
            for i in history.end() as usize..end {history.put(i as u64,0.12);}
            history.publish(end as u64);
            guard.process(&history,rate as u32,&mut vec![0.;block],Some(&mut saved));
            assert!(saved[pause..pause+20*block].iter().all(|&x|x==0.));
            assert!(saved[pause+20*block..].iter().all(|&x|(x-0.12).abs()<1e-6));
        }
    }
}
