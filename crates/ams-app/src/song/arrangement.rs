//! Project-local arrangement. Original takes and the monitoring deck are never
//! altered. All times are song seconds except the source trim.
use super::{Song, Settings, voices::Voices};
use crate::lang::tr;
use crate::env::Studio;
use ams_core::{AudioBuffer, Error, Result, db_to_lin};
use ams_project::{Asset, AssetKind, Project, ProjectDir, Track, Clip};
use ams_sing::session::{self, MixReport, MixSettings, NoteEdit, SongParts, StoredTake};
use serde::{Serialize, Deserialize};
use std::path::Path;

pub const MAX_LAYERS: usize = 16;
pub const MAX_POINTS: usize = 256;
const KEY: &str = "sonatina.arrangement.v1";
const VERSIONS: &str = "sonatina.versions.v1";

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Point {
    pub time: f64,
    pub db: f32,
    pub balance: f32,
    pub send: f32,
}
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Strip {
    pub muted: bool,
    pub send: f32,
    pub points: Vec<Point>,
    pub ranges: Vec<RangeEdit>,
    pub inserts: Vec<Insert>,
    pub bypass: bool,
}

/// Declarative effect modules. A project may store coefficients' parameters
/// but never a native module path, executable, or command line.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag="type", rename_all="snake_case", deny_unknown_fields)]
pub enum Insert {
    Peak { hz:f32, q:f32, db:f32 },
    LowCut { hz:f32 },
    Drive { db:f32 },
    Width { percent:f32 },
}
impl Insert {
    fn valid(&self) -> bool {
        match *self {
            Self::Peak{hz,q,db} => (20.0..=20000.).contains(&hz) && (0.15..=12.).contains(&q) && db.abs()<=18.,
            Self::LowCut{hz} => (20.0..=1000.).contains(&hz),
            Self::Drive{db} => (0.0..=24.).contains(&db),
            Self::Width{percent} => (0.0..=200.).contains(&percent),
        }
    }
    fn process(&self, pcm:&mut [f32], rate:u32) {
        use ams_dsp::fx::Biquad;
        let filter=match *self {
            Self::Peak{hz,q,db} => Biquad::peak(rate,hz.min(rate as f32 * 0.45),q,db),
            Self::LowCut{hz} => Biquad::highpass(rate,hz,0.707),
            Self::Drive{db} => {
                // No coloration at zero. Blend in the original saturator over
                // the first 3 dB to avoid a level jump at the neutral setting.
                if db<=0. {return;}
                let g=db_to_lin(db);
                let wet=(db/3.).min(1.);
                let scale=1./g.sqrt();
                pcm.iter_mut().for_each(|x|*x+=wet*((*x*g).tanh()*scale-*x));
                return;
            }
            Self::Width{percent} => {
                for frame in pcm.chunks_exact_mut(2) {
                    let mid=(frame[0]+frame[1])*0.5;
                    let side=(frame[0]-frame[1])*percent*0.005;
                    frame[0]=mid+side;frame[1]=mid-side;
                }
                return;
            }
        };
        let mut filters=[filter.clone(),filter];
        for (i,s) in pcm.iter_mut().enumerate(){*s=filters[i%2].process(*s);}
    }
}

pub fn read_rack(path:&Path)->Result<Vec<Insert>> {
    use std::io::Read;
    let mut bytes=Vec::new();
    std::fs::File::open(path)?.take(16385).read_to_end(&mut bytes)?;
    let bad=||Error::Invalid(tr("音轨、效果或自动化数据无效。").into());
    if bytes.len()>16384 { return Err(bad()); }
    let modules:Vec<Insert>=serde_json::from_slice(&bytes).map_err(|_|bad())?;
    if !(1..=8).contains(&modules.len()) || !modules.iter().all(Insert::valid) { return Err(bad()); }
    Ok(modules)
}

/// Non-destructive range edits. On imported clips positions are relative
/// to the source recording, so a cut follows a moved, split or slipped clip.
/// Lead and backing use song seconds. None denotes a gap, not ripple delete.
#[derive(Clone,Copy,Debug,PartialEq,Serialize,Deserialize)]
pub struct RangeEdit {
    pub start: f64,
    pub end: f64,
    pub gain: Option<f32>,
}
impl RangeEdit {
    fn valid(self)->bool {
        self.start>=0. && self.start<self.end && self.end<=14400. &&
            self.gain.is_none_or(|v|(-60.0..=12.0).contains(&v))
    }
}
impl Strip {
    pub fn edit_range(&mut self, start:f64, end:f64, gain:Option<f32>) -> bool {
        let edit=RangeEdit{start,end,gain};
        if !edit.valid(){return false;}
        // Replace, rather than stack, edits. Restoring a subrange keeps
        // the two remnants and never changes other channels or timings.
        let mut next=Vec::new();
        for r in &self.ranges {
            if r.end<=start || r.start>=end {next.push(*r);continue;}
            if r.start<start {next.push(RangeEdit{end:start,..*r});}
            if r.end>end {next.push(RangeEdit{start:end,..*r});}
        }
        if gain!=Some(0.) {next.push(edit);}
        next.sort_by(|a,b|a.start.total_cmp(&b.start));
        let mut merged:Vec<RangeEdit>=Vec::new();
        for r in next {
            if let Some(last)=merged.last_mut().filter(|v|v.gain==r.gain && (v.end-r.start).abs()<1e-8){
                last.end=r.end;
            }else{merged.push(r);}
        }
        if merged.len()>MAX_POINTS{return false;}
        self.ranges=merged;
        true
    }
    fn render_ranges(&self,pcm:&mut [f32],rate:u32,origin:f64) {
        let frames=pcm.len()/2;
        let sample=|t:f64| ((origin+t)*rate as f64).round() as i64;
        for (index,edit) in self.ranges.iter().enumerate() {
            let from=sample(edit.start);
            let until=sample(edit.end);
            let width=((until-from-1)/2).min((rate as i64*4)/1000);
            let gain=edit.gain.map_or(0.,db_to_lin);
            // Adjacent edits share the lower boundary gain. This keeps a
            // deleted neighbour silent and prevents a spike back to unity.
            let boundary=|neighbour:Option<&RangeEdit>| neighbour
                .map_or(1.,|r|gain.min(r.gain.map_or(0.,db_to_lin)));
            let left=boundary(self.ranges.get(index.wrapping_sub(1)).filter(|r|sample(r.end)==from));
            let right=boundary(self.ranges.get(index+1).filter(|r|sample(r.start)==until));
            for k in from.max(0)..until.min(frames as i64) {
                // Both ramps live inside the range. Samples outside are unchanged.
                let distance=(k-from).min(until-k-1);
                let g=if distance<width {
                    let phase=std::f32::consts::PI*distance as f32/width as f32;
                    let edge=if k-from<width {left} else {right};
                    edge+(gain-edge)*(0.5-0.5*phase.cos())
                } else {gain};
                pcm[k as usize*2]*=g;
                pcm[k as usize*2+1]*=g;
            }
        }
    }
}

impl Strip {
    pub fn insert(&mut self,point:Point) {
        self.points.retain(|p|(p.time-point.time).abs()>=0.005);
        if self.points.len()<MAX_POINTS {
            self.points.push(point);
            self.points.sort_by(|a,b|a.time.total_cmp(&b.time));
        }
    }
    pub fn at(&self,time:f64)->Point {
        let n=self.points.partition_point(|p|p.time<=time);
        let mut p=if n==0 {Point{send:self.send,..Default::default()}} else {self.points[n-1].clone()};
        if let Some(b)=self.points.get(n) {
            let k=((time-p.time)/(b.time-p.time).max(0.000001)).clamp(0.,1.) as f32;
            p.db+=(b.db-p.db)*k;p.balance+=(b.balance-p.balance)*k;p.send+=(b.send-p.send)*k;
        }
        p.time=time;
        p
    }
    /// The same strip for sound that begins `secs` into the song.
    fn from(&self,secs:f64)->Self {
        let mut later=self.clone();
        if !self.points.is_empty() {
            later.points.retain(|p|p.time>secs);
            later.points.insert(0,self.at(secs));
            later.points.iter_mut().for_each(|p|p.time-=secs);
        }
        later
    }
    fn process(&self,pcm:&mut [f32],hz:u32,aux:&mut Vec<f32>,dry:bool) {
        if self.muted {pcm.fill(0.);return;}
        if !self.bypass && !dry {for fx in &self.inserts {fx.process(pcm,hz);}}
        let sends=!dry && (self.send>0. || self.points.iter().any(|p|p.send>0.));
        if sends {aux.resize(aux.len().max(pcm.len()),0.);}
        // No envelope: gain and pan have already been applied by the mixer.
        // Add this track to the shared bus without any per-block searches.
        if self.points.is_empty() {
            if sends {
                let gain = self.send * 0.01;
                for (dest, sample) in aux.iter_mut().zip(pcm) { *dest += *sample * gain; }
            }
            return;
        }
        // Interpolate at control blocks of at most 32 samples, bounded by
        // every breakpoint. Amplitude endpoints use dB, balance is linear.
        let mut i=0;
        let frames=pcm.len()/2;
        let rate=hz as f64;
        let mut a=self.at(0.);
        while i<frames {
            let t=i as f64/rate;
            let next=self.points.partition_point(|p|p.time<=t);
            let boundary=self.points.get(next).map_or(frames, |p|(p.time*rate).ceil() as usize);
            let j=frames.min(i+32).min(boundary.max(i+1));
            let b=self.at(j as f64/rate);
            let g=db_to_lin(a.db);
            let dg=db_to_lin(b.db)-g;
            for k in i..j {
                let f=(k-i) as f32/(j-i) as f32;
                let pan=a.balance+(b.balance-a.balance)*f;
                let level=g+dg*f;
                pcm[k*2]*=level*(1.-pan).min(1.);
                pcm[k*2+1]*=level*(1.+pan).min(1.);
                if sends {
                    let send=(a.send+(b.send-a.send)*f)*0.01;
                    aux[k*2]+=pcm[k*2]*send;aux[k*2+1]+=pcm[k*2+1]*send;
                }
            }
            i=j;a=b;
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Layer {
    pub asset:String, pub name:String, pub start:f64, pub offset:f64, pub length:f64,
    pub duration:f64, pub fade:f64, pub db:f32, pub pan:f32, pub strip:Strip,
    #[serde(default)] pub fade_out:Option<f64>,
    #[serde(default)] pub power_in:bool,
    #[serde(default)] pub power_out:bool,
    #[serde(default)] pub clip_gain:f32,
    #[serde(default,skip_serializing_if="Option::is_none")]
    pub printed_from:Option<String>,
}
impl Layer {
    pub fn end(&self) -> f64 { self.start + self.length }
    pub fn fades(&self) -> (f64,f64) {
        // Old projects only have one symmetric duration, limited to half the clip.
        let limit = if self.fade_out.is_none() {self.length*0.5} else {self.length};
        (self.fade.min(limit),self.fade_out.unwrap_or(self.fade).min(limit))
    }
    pub fn trim(&mut self, left:bool, time:f64) {
        let end = self.end();
        if left {
            let at = time.clamp((self.start-self.offset).max(0.),(end-0.01).max(self.start));
            self.offset = (self.offset + at - self.start).max(0.);
            self.start = at;
            self.length = (end-at).max(0.01);
        } else {
            self.length = (time-self.start).clamp(0.01,(self.duration-self.offset).min(1800.-self.start).max(0.01));
        }
    }
    pub fn split(&mut self, cut:f64) -> Self {
        let mut right = self.clone();
        let (fade_in,fade_out) = self.fades();
        right.start += cut;
        right.offset += cut;
        right.length -= cut;
        right.fade = 0.;
        right.power_in = false;
        right.fade_out = Some(fade_out.min(right.length));
        self.length = cut;
        self.fade = fade_in.min(cut);
        self.fade_out = Some(0.);
        self.power_out = false;
        right
    }
    /// Post-trim, before inserts and sends. The renderer owns the linear
    /// ramps. Only the two explicitly selected equal-power ends come here.
    fn apply_power(&self, out:&mut [f32], rate:u32) {
        if !self.power_in && !self.power_out {return;}
        let first = (self.start*rate as f64).round() as usize;
        let (fade_in,fade_out) = self.fades();
        let frames = out.len()/2;
        for (incoming,enabled,secs) in [(true,self.power_in,fade_in),(false,self.power_out,fade_out)] {
            if !enabled {continue;}
            let n = ((secs*rate as f64).round() as usize).min(frames.saturating_sub(first));
            for i in 0..n {
                let frame = if incoming {first+i} else {frames-i-1};
                let gain = (std::f32::consts::FRAC_PI_2 * i as f32 / n.saturating_sub(1).max(1) as f32).sin();
                out[frame*2] *= gain;
                out[frame*2+1] *= gain;
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Arrangement {
    #[serde(skip)] pub extra_solo:Option<usize>,
    pub voice:Strip, pub music:Strip, pub layers:Vec<Layer>,
    pub delay_ms:f32, pub feedback:f32, pub return_db:f32,
}
impl Default for Arrangement {
    fn default()->Self { Self{extra_solo:None,voice:Strip::default(),music:Strip::default(),layers:vec![],delay_ms:215.,feedback:0.22,return_db:-9.} }
}

impl Arrangement {
    /// A one-shot edit, never infer an automatic duck from a layer overlap.
    pub fn overlap(&self, index:usize) -> Option<(usize,usize,f64)> {
        let selected = self.layers.get(index)?;
        let mut candidates = self.layers.iter().enumerate().filter_map(|(j,other)| {
            if j == index {return None;}
            let (a,b) = if selected.start < other.start {(index,j)} else {(j,index)};
            let (left,right) = (&self.layers[a],&self.layers[b]);
            let len = left.end()-right.start;
            (left.start < right.start && left.end() < right.end() && (0.01..=10.).contains(&len)
             && left.fades().0+len<=left.length && right.fades().1+len<=right.length).then_some((a,b,len))
        });
        let pair = candidates.next()?;
        candidates.next().is_none().then_some(pair)
    }
    pub fn crossfade(&mut self, index:usize) {
        if let Some((a,b,len)) = self.overlap(index) {
            let left = &mut self.layers[a];
            left.fade = left.fades().0;
            left.fade_out = Some(len);
            left.power_out = true;
            let right = &mut self.layers[b];
            right.fade_out = Some(right.fades().1);
            right.fade = len;
            right.power_in = true;
        }
    }
    pub fn snap(&self, index:usize, pos:f64, cursor:f64, threshold:f64) -> f64 {
        std::iter::once(cursor).chain(std::iter::once(0.))
            .chain(self.layers.iter().enumerate().filter(|(i,_)|*i!=index).flat_map(|(_,l)|[l.start,l.end()]))
            .filter(|&t|(t-pos).abs()<=threshold)
            .min_by(|a,b|(a-pos).abs().total_cmp(&(b-pos).abs())).unwrap_or(pos)
    }
    pub fn strip(&mut self,i:usize)->&mut Strip {
        match i {0=>&mut self.voice,1=>&mut self.music,_=>&mut self.layers[i-2].strip}
    }
    pub fn check(&self, project:&Project)->Result<()> {
        let bad=|| Error::Invalid(tr("音轨、效果或自动化数据无效。").into());
        if self.layers.len()>MAX_LAYERS || !(25.0..=1200.).contains(&self.delay_ms)
            || !(0.0..=0.75).contains(&self.feedback) || !(-60.0..=6.).contains(&self.return_db) {return Err(bad());}
        for s in [&self.voice,&self.music].into_iter().chain(self.layers.iter().map(|l|&l.strip)) {
            if s.ranges.len()>MAX_POINTS || !s.ranges.iter().copied().all(RangeEdit::valid) ||
                s.ranges.windows(2).any(|p|p[0].end>p[1].start) ||
                s.points.len()>MAX_POINTS || !(0.0..=100.).contains(&s.send) ||
                s.points.windows(2).any(|p|p[0].time>=p[1].time) ||
                s.points.iter().any(|p|!(0.0..=14400.).contains(&p.time) || !(-60.0..=12.).contains(&p.db) || p.balance.abs()>1. || !(0.0..=100.).contains(&p.send)) ||
                s.inserts.len()>8 || !s.inserts.iter().all(Insert::valid) {return Err(bad());}
        }
        for l in &self.layers {
            let Some(asset)=project.asset(&l.asset) else {return Err(bad())};
            if asset.kind!=AssetKind::Imported || asset.media.sample_rate==0 || !(0.0..=1800.).contains(&l.start) ||
                !(0.0..=14400.).contains(&l.offset) || !(0.01..=1800.).contains(&l.length) ||
                l.start+l.length>1800.001 || !(-60.0..=12.).contains(&l.db) || l.pan.abs()>1. ||
                !(0.01..=14400.).contains(&l.duration) || l.offset+l.length>l.duration+0.001 ||
                !(-60.0..=12.).contains(&l.clip_gain) || l.fade_out.is_some_and(|s|!(0.0..=10.).contains(&s)) ||
                !(0.0..=10.).contains(&l.fade) {return Err(bad());}
        }
        Ok(())
    }
    fn returns(&self,main:&mut Vec<f32>,send:&[f32],rate:u32) {
        // A clip may end well before the project. Trim exact silence
        // for a single echo. Feedback depends on the full tail budget.
        let Some(last_signal) = send.iter().rposition(|v| *v != 0.) else { return };
        let send = if self.feedback == 0. {
            &send[..(last_signal | 1).saturating_add(1).min(send.len())]
        } else { send };
        let n=((rate as f32*self.delay_ms*0.001).round() as usize).max(1)*2;
        let g=db_to_lin(self.return_db);
        let tail=if self.feedback==0. {n} else {n*((-4. / self.feedback.log10()).ceil() as usize).clamp(1,32)};
        let end=send.len()+tail;
        let before=main.len();
        main.resize(before.max(end),0.);
        let mut last=before;
        // Each block reads the previous delay period. This also handles a
        // one-shot echo without allocating a ring or multiplying by feedback.
        let mut ring = if self.feedback == 0. { Vec::new() } else { vec![0.;n] };
        for start in (n..end).step_by(n) {
            let len = (end - start).min(n);
            for (j, out) in main[start..start+len].iter_mut().enumerate() {
                let input = send.get(start - n + j).copied().unwrap_or(0.);
                let wet = if ring.is_empty() { input } else {
                    ring[j] = input + ring[j] * self.feedback;
                    ring[j]
                };
                let delta = wet * g;
                *out += delta;
                if delta.abs() > 1e-5 { last = last.max(((start + j) | 1) + 1); }
            }
        }
        main.truncate(last);
    }
    /// What a change to the lead voice adds to the mix, before the master:
    /// `before` and `after` are the voice (stereo, at its level in the mix)
    /// from frame `first` of the song on.
    pub(super) fn change(&self,mut before:Vec<f32>,mut after:Vec<f32>,first:usize,rate:u32)->Vec<f32> {
        let from=first as f64/rate as f64;
        let strip=self.voice.from(from);
        let run=|pcm:&mut [f32]| {
            let mut send=Vec::new();
            self.voice.render_ranges(pcm,rate,-from);
            strip.process(pcm,rate,&mut send,false);
            send
        };
        let (a,mut send)=(run(&mut before),run(&mut after));
        after.iter_mut().zip(&before).for_each(|(x,y)|*x-=y);
        send.iter_mut().zip(&a).for_each(|(x,y)|*x-=y);
        self.returns(&mut after,&send,rate);
        after
    }
    pub(super) fn render(&self,dir:&mut ProjectDir,parts:&SongParts,take:&StoredTake,tuned:Option<&Asset>,backing:&Asset,lead:Option<&AudioBuffer>,settings:MixSettings,dry:bool)->Result<(AudioBuffer,MixReport)> {
        if *self==Self::default(){return session::mix_take_with(dir,parts,take,tuned,Some(backing),lead,settings);}
        self.check(&dir.project)?;
        let rate=dir.project.sample_rate;
        let solo=settings.mute_backing||settings.mute_vocal;
        let mut settings=settings;
        if self.extra_solo.is_some() {settings.mute_backing=true;settings.mute_vocal=true;}
        let mut extra=Vec::new();
        if !solo {
            for (i,l) in self.layers.iter().enumerate() {
                let src=dir.project.asset(&l.asset).unwrap().media.sample_rate as f64;
                let frames=|s:f64|(s*rate as f64).round() as u64;
                let (fade_in,fade_out) = l.fades();
                let id=format!("layer-{i}");
                extra.push(Track{id:id.clone(),name:l.name.clone(),gain_db:l.db,pan:l.pan,mute:self.extra_solo.map_or(l.strip.muted,|s|s!=i),solo:false,
                    clips:vec![Clip{id,asset_id:l.asset.clone(),start:frames(l.start),source_offset:(l.offset*src).round() as u64,
                    length:(l.length*src).round() as u64,gain_db:l.clip_gain,
                    fade_in:if l.power_in {0} else {frames(fade_in)},fade_out:if l.power_out {0} else {frames(fade_out)}}]});
            }
        }
        let mut send=Vec::new();
        let mut bus=|track:Option<&Track>,out:&mut Vec<f32>|{
            if let Some(t)=track {
                let mut origin=0.;
                let strip=if t.id==take.track_id {&self.voice}
                    else if let Some(index)=extra.iter().position(|v|std::ptr::eq(v,t)) {
                        let layer=&self.layers[index];
                        origin=layer.start-layer.offset;
                        layer.apply_power(out,rate);
                        &layer.strip
                    }
                    else {&self.music};
                strip.render_ranges(out,rate,origin);
                // Selecting solo clears mute in the UI. A subsequent M must
                // still silence this lane, including its return and export.
                strip.process(out,rate,&mut send,dry);
            } else {self.returns(out,&send,rate);}
            Ok(())
        };
        session::mix_routed(dir,parts,take,tuned,Some(backing),lead,settings,&extra,Some(&mut bus))
    }
}

pub fn match_levels(a:Option<f64>,b:Option<f64>)->[f32;2] {
    match (a,b) {
        (Some(a),Some(b)) if a.is_finite() && b.is_finite() => [db_to_lin((b-a).min(0.) as f32),db_to_lin((a-b).min(0.) as f32)],
        _=>[1.,1.]
    }
}

#[derive(Clone,Serialize,Deserialize)]
pub struct Version {
    pub name:String, pub take:String, pub mode:String, pub studio:Studio, pub trim:f32,
    pub voices:Voices, pub edits:Vec<NoteEdit>, pub arrangement:Arrangement,
}
#[derive(Default)]
pub struct Work {
    pub waves:std::collections::BTreeMap<String,Option<ams_dsp::Peaks>>,
    pub lane:usize,pub inspector:usize,pub drag_point:Option<usize>,pub fader_dirty:bool,
    pub left:f64,pub zoom:f64,
    pub extra_solo:Option<usize>,
    pub tab:usize, pub row:usize, pub cursor:f64, pub looping:bool, pub from:f64, pub to:f64,
    pub arrangement:Arrangement, pub versions:Vec<Version>, pub title:String, pub confirm:Option<usize>,
    /// The version whose 载入 was pressed once: the second press loads it.
    pub confirm_load:Option<usize>,
    pub gesture:Option<Arrangement>,
    pub selection:Option<(usize,f64,f64)>,
    pub undo:Vec<Arrangement>, pub redo:Vec<Arrangement>,
    pub pending:Option<std::sync::mpsc::Receiver<Result<ams_project::ImportOutcome>>>,
    /// Stored entries that could not be read (written by a newer version,
    /// or damaged). The song opens without them, and the first save keeps
    /// each under another name instead of writing over it.
    pub unread:Vec<&'static str>,
}
impl Work {
    pub fn load(project:&Project)->Self {
        let mut unread=Vec::new();
        fn read<T:serde::de::DeserializeOwned+Default>(project:&Project,key:&'static str,unread:&mut Vec<&'static str>)->T {
            match project.extra.get(key) {
                None=>T::default(),
                Some(value)=>serde_json::from_value(value.clone()).unwrap_or_else(|_|{unread.push(key);T::default()}),
            }
        }
        let arrangement=read(project,KEY,&mut unread);
        let versions=read(project,VERSIONS,&mut unread);
        Self{arrangement,versions,unread,to:5.,..Self::default()}
    }
    pub fn span(&self,duration:f64)->Option<(f64,f64)> {
        let end=self.to.min(duration);
        (self.looping && self.from>=0. && end-self.from>=0.5).then_some((self.from,end))
    }
}
impl Song {
    pub fn update_loop(&self)->Result<()> {
        if let Some(deck)=&self.preview {
            let span=self.work.span(deck.duration_secs());
            deck.set_loop(span)?;
            if let Some((a,b))=span {
                if deck.position_secs()<a || deck.position_secs()>=b {deck.seek(a);}
            }
        }
        Ok(())
    }
    pub fn save_arrangement(&mut self)->Result<()> {
        self.work.arrangement.check(&self.dir.project)?;
        let set=|v:serde_json::Result<serde_json::Value>|v.map_err(|e|Error::Invalid(e.to_string()));
        let current=set(serde_json::to_value(&self.work.arrangement))?;
        let versions=set(serde_json::to_value(&self.work.versions))?;
        for key in std::mem::take(&mut self.work.unread) {
            if let Some(value)=self.dir.project.extra.get(key).cloned() {
                self.dir.project.extra.entry(format!("{key}.unreadable")).or_insert(value);
            }
        }
        let previous=self.dir.project.extra.insert(KEY.into(),current);
        let versions_before=self.dir.project.extra.insert(VERSIONS.into(),versions);
        if let Err(e)=self.dir.save(){
            for (key,value) in [(KEY,previous),(VERSIONS,versions_before)] {
                if let Some(value)=value { self.dir.project.extra.insert(key.into(),value); }
                else { self.dir.project.extra.remove(key); }
            }
            return Err(e);
        }
        Ok(())
    }
    pub fn snapshot(&mut self,settings:&Settings)->Result<()> {
        let Some(t)=&self.take else{return Err(Error::Invalid(tr("还没有录音。").into()))};
        if self.work.versions.len()>=24 {return Err(Error::Invalid("24 versions".into()));}
        let mut name=self.work.title.trim().chars().take(48).collect::<String>();
        if name.is_empty(){name=format!("V{:02}",self.work.versions.len()+1);}
        self.work.versions.push(Version{name,take:t.asset.id.clone(),mode:settings.tune_mode.clone(),
            studio:settings.studio.clone(),trim:settings.vocal_trim_db,voices:self.voices.clone(),edits:self.edits.clone(),arrangement:self.work.arrangement.clone()});
        if let Err(e)=self.save_arrangement(){self.work.versions.pop();return Err(e);}
        self.work.title.clear();
        Ok(())
    }
    pub fn restore_version(&mut self,settings:&mut Settings,i:usize)->Result<()> {
        let v=self.work.versions.get(i).filter(|v|self.take.as_ref().is_some_and(|t|t.asset.id==v.take))
            .ok_or_else(||Error::Invalid(tr("这个版本属于另一次录音。").into()))?.clone();
        v.arrangement.check(&self.dir.project)?;
        let old=self.dir.project.extra.clone();
        let voices=std::mem::replace(&mut self.voices,v.voices);
        let arrangement=std::mem::replace(&mut self.work.arrangement,v.arrangement);
        self.dir.project.extra.insert(KEY.into(),serde_json::to_value(&self.work.arrangement).map_err(|e|Error::Invalid(e.to_string()))?);
        if let Err(e)=self.save_voices(){self.dir.project.extra=old;self.voices=voices;self.work.arrangement=arrangement;return Err(e);}
        settings.studio=v.studio;settings.tune_mode=v.mode;settings.vocal_trim_db=v.trim;
        self.set_edits(v.edits);
        self.work.selection=None;
        self.work.row=0;
        self.work.undo.clear();self.work.redo.clear();
        self.work.extra_solo=None;
        self.solo_vocal=None;
        self.set_comparing(false);
        Ok(())
    }
    pub fn add_audio(&mut self,path:std::path::PathBuf) {
        let mut target=ProjectDir{root:self.dir.root.clone(),project:self.dir.project.clone()};
        let (tx,rx)=std::sync::mpsc::channel();
        let ctx=self.ctx.clone();
        self.work.pending=Some(rx);
        std::thread::spawn(move || {
            let _=tx.send(target.import(&path,AssetKind::Imported));
            ctx.request_repaint();
        });
    }
    // A user-moved, trimmed or split print is now an independent clip.
    pub(super) fn align_print(&mut self,old:f64,start:f64,id:&str)->Result<()> {
        let layers=&mut self.work.arrangement.layers;
        let mut candidates=layers.iter().enumerate().filter(|(_,l)|l.printed_from.as_deref()==Some(id));
        let Some((i,layer))=candidates.next() else {return Ok(());};
        if candidates.next().is_some() || (layer.start-old.max(0.)).abs()>1e-5
            || (layer.offset-(-old).max(0.)).abs()>1e-5
            || (layer.length-(layer.duration-layer.offset).min(1800.-layer.start)).abs()>1e-5 {return Ok(());}
        let prior=layer.clone();
        let l=&mut layers[i];
        l.start=start.max(0.);
        l.offset=(-start).max(0.);
        l.length=(l.duration-l.offset).min(1800.-l.start);
        if let Err(e)=self.save_arrangement() {
            self.work.arrangement.layers[i]=prior;
            return Err(e);
        }
        Ok(())
    }
    pub(super) fn store_print(&mut self,samples:Vec<f32>,rate:u32,start:f64)->Result<()> {
        if self.work.arrangement.layers.len()>=MAX_LAYERS {
            return Err(Error::Invalid(crate::lang::tr("音轨数量已达上限").into()));
        }
        let tmp=tempfile::tempdir()?;
        let path=tmp.path().join("Live Tune.wav");
        ams_media::write_wav(&path,&AudioBuffer {sample_rate:rate,channels:1,samples},ams_media::BitDepth::F32,false)?;
        let mut target=ProjectDir{root:self.dir.root.clone(),project:self.dir.project.clone()};
        let source=target.import(&path,AssetKind::Imported)?;
        let previous=(self.work.row,self.work.extra_solo,self.solo_vocal);
        let assets=self.dir.project.assets.len();
        self.append_audio(source)?;
        let index=self.work.arrangement.layers.len();
        let layer=self.work.arrangement.layers.last_mut().unwrap();
        layer.printed_from=self.take.as_ref().map(|t|t.asset.id.clone());
        layer.name=format!("{} · {:02}",crate::lang::tr("实时修音"),index);
        layer.start=start.max(0.);
        layer.offset=(-start).max(0.);
        layer.length=(layer.duration-layer.offset).min(1800.-layer.start);
        layer.db=0.;
        layer.strip.muted=true;
        if let Err(e)=self.save_arrangement() {
            self.work.arrangement.layers.pop();
            self.dir.project.assets.truncate(assets);
            (self.work.row,self.work.extra_solo,self.solo_vocal)=previous;
            return Err(e);
        }
        Ok(())
    }
    pub fn append_audio(&mut self,source:ams_project::ImportOutcome)->Result<()> {
        let asset=source.asset;
        if self.work.arrangement.layers.len()>=MAX_LAYERS {
            return Err(Error::Invalid(tr("附加音轨已达上限。").into()));
        }
        if asset.kind!=AssetKind::Imported || source.stats.frames==0 || source.stats.sample_rate==0 {
            return Err(Error::Invalid(tr("这个文件里没有可用的音频。").into()));
        }
        let length=(source.stats.frames as f64/source.stats.sample_rate as f64).min(1800.);
        if length<0.01{return Err(Error::Invalid(tr("这个文件里没有可用的音频。").into()));}
        self.work.arrangement.layers.push(Layer{asset:asset.id.clone(),name:asset.original_name.clone(),start:0.,offset:0.,length,duration:length,fade:0.005,fade_out:Some(0.005),power_in:false,power_out:false,clip_gain:0.,printed_from:None,db:-6.,pan:0.,strip:Strip::default()});
        if self.dir.project.asset(&asset.id).is_none(){self.dir.project.assets.push(asset);}
        self.work.row=self.work.arrangement.layers.len()+1;
        self.work.extra_solo=None;
        self.solo_vocal=None;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn neutral_saturation_is_transparent_and_turns_on_smoothly() {
        let raw=[0.9,-0.87,0.12,-0.5];
        let mut a=raw;
        Insert::Drive{db:0.}.process(&mut a,48_000);
        assert_eq!(raw,a);
        Insert::Drive{db:0.001}.process(&mut a,48_000);
        assert!((a[0]-raw[0]).abs()<0.0001);
        Insert::Drive{db:6.}.process(&mut a,48_000);
        assert!((a[0]-raw[0]).abs()>0.05);
    }
    #[test]
    fn constant_sends_accumulate_with_no_dry_or_muted_leakage() {
        let mut s=Strip{send:50.,..Default::default()};
        let mut audio=[0.6,-0.4,0.,0.];
        let mut aux=vec![0.1,0.,0.,0.,0.25,0.];
        s.process(&mut audio,48000,&mut aux,false);
        assert_eq!(aux,[0.4,-0.2,0.,0.,0.25,0.]);
        s.process(&mut audio,48000,&mut aux,true);
        assert_eq!(audio,[0.6,-0.4,0.,0.]);
        s.muted=true;
        s.process(&mut audio,48000,&mut aux,false);
        assert_eq!(aux,[0.4,-0.2,0.,0.,0.25,0.]);
        assert_eq!(audio,[0.;4]);
    }

    #[test]
    fn echo_keeps_stereo_timing_and_the_full_feedback_tail() {
        let mut sent=vec![0.;2124];
        for i in 0..212 { sent[i]=(i as f32 * 0.12).sin()*0.1; }
        for feedback in [0.,0.25,0.65] {
            let a=Arrangement{delay_ms:50.,feedback,return_db:0.,..Default::default()};
            let mut out=vec![0.1,0.2];
            a.returns(&mut out,&sent,1000);
            let mut reference=vec![0.;out.len()];
            for i in 100..out.len() {
                reference[i]=sent.get(i-100).copied().unwrap_or(0.)+feedback*reference[i-100];
            }
            reference[..2].copy_from_slice(&[0.1,0.2]);
            assert_eq!(out,reference);
            assert_eq!(out.len()%2,0);
            assert!(out.len()>=312);
        }
    }

    #[test]
    fn linear_envelopes_send_after_balance_and_mute() {
        let mut strip=Strip::default();
        strip.insert(Point{time:1.,db:-6.,balance:1.,send:100.});
        strip.insert(Point{time:0.,db:0.,balance:-1.,send:0.});
        assert_eq!(strip.at(0.5).db,-3.);
        let mut track=vec![1.;2002];
        let mut aux=vec![];
        strip.process(&mut track,1000,&mut aux,false);
        assert_eq!(&track[..2],&[1.,0.]);
        assert!((track[1000]-db_to_lin(-3.)).abs()<0.001);
        assert!((track[1001]-track[1000]).abs()<0.001);
        assert!((aux[1000]-0.5*track[1000]).abs()<0.001);
        assert_eq!(track[2000],0.);
        assert!((aux[2001]-db_to_lin(-6.)).abs()<1e-5);
        strip.muted=true;
        let mut muted=Vec::new();
        strip.process(&mut track,1000,&mut muted,false);
        assert!(muted.is_empty() && track.iter().all(|v|*v==0.));
    }
    #[test]
    fn a_change_to_the_voice_is_what_it_adds_to_the_whole_track() {
        // An envelope, a balance, a send into the shared echo: the change
        // from 2.5 s on, against the whole track with and without it.
        let rate=1000;
        let mut voice=Strip::default();
        voice.insert(Point{time:0.,db:0.,balance:0.,send:20.});
        voice.insert(Point{time:3.,db:-9.,balance:-0.5,send:60.});
        voice.insert(Point{time:5.,db:2.,balance:0.5,send:0.});
        let a=Arrangement{voice,delay_ms:120.,feedback:0.4,return_db:-3.,..Default::default()};
        let old:Vec<f32>=(0..12_000).map(|i|(i as f32*0.7).sin()*0.3).collect();
        let mut new=old.clone();
        for (i,s) in new.iter_mut().enumerate().skip(6000).take(1500) {*s=(i as f32*0.9).sin()*0.4;}
        let whole=|x:&[f32]| {
            let (mut pcm,mut send)=(x.to_vec(),vec![]);
            a.voice.render_ranges(&mut pcm,rate,0.);
            a.voice.process(&mut pcm,rate,&mut send,false);
            a.returns(&mut pcm,&send,rate);
            pcm
        };
        let (x,y)=(whole(&old),whole(&new));
        let first=2500;
        let change=a.change(old[first*2..].to_vec(),new[first*2..].to_vec(),first,rate);
        let mut most=0f32;
        for i in 0..y.len() {
            let c=if i<first*2 {0.} else {change.get(i-first*2).copied().unwrap_or(0.)};
            assert!((x[i]+c-y[i]).abs()<1e-4,"{i}: {} {c} {}",x[i],y[i]);
            most=most.max(c.abs());
        }
        assert!(most>0.1);
    }
    #[test]
    fn shared_return_is_wet_only_and_feedback_is_timed() {
        let a=Arrangement{delay_ms:50.,feedback:0.5,return_db:0.,..Default::default()};
        let mut main=vec![0.25,0.];
        a.returns(&mut main,&[0.75,0.],1000);
        assert_eq!(main[0],0.25);
        assert!(main[1..100].iter().all(|x|*x==0.));
        assert_eq!(main[100],0.75);
        assert_eq!(main[200],0.375);
        assert!(main.iter().skip(1).step_by(2).all(|s|*s==0.));
    }
    #[test]
    fn matching_only_attenuates_and_loop_is_clipped_to_audio() {
        let gains=match_levels(Some(-11.),Some(-17.));
        assert_eq!(gains[1],1.);
        assert_eq!(gains[0],db_to_lin(-6.));
        assert_eq!(match_levels(None,Some(-7.)),[1.,1.]);
        let w=Work{looping:true,from:1.75,to:5.,..Work::default()};
        assert_eq!(w.span(2.),None);
        assert_eq!(w.span(2.5),Some((1.75,2.5)));
    }
    #[test]
    fn rack_controls_change_audio_and_file_import_accepts_only_data() {
        let tmp=tempfile::tempdir().unwrap();
        let file=tmp.path().join("rack.json");
        for bad in [r#"[{"type":"native","path":"anything"}]"#,r#"[{"type":"drive","db":28}]"#,
            r#"[{"type":"width","percent":110,"command":"extra"}]"#,"[]"]{
            std::fs::write(&file,bad).unwrap();
            assert!(read_rack(&file).is_err());
        }
        let modules=vec![Insert::Peak{hz:1800.,q:1.,db:4.},Insert::LowCut{hz:80.},Insert::Drive{db:7.},Insert::Width{percent:130.}];
        std::fs::write(&file,serde_json::to_vec(&modules).unwrap()).unwrap();
        assert_eq!(read_rack(&file).unwrap(),modules);
        let mut base=vec![0.;4096];
        base[0]=0.22;base[1]=0.04;
        for module in modules {
            let mut strip=Strip{inserts:vec![module],..Strip::default()};
            let mut data=base.clone();
            strip.process(&mut data,48000,&mut vec![],false);
            assert!(data.iter().all(|x|x.is_finite()));
            assert_ne!(base,data);
            strip.bypass=true;
            data.clone_from(&base);
            strip.process(&mut data,48000,&mut vec![],false);
            assert_eq!(data,base);
        }
    }
}

#[cfg(test)]
mod clip_tests {
    use super::*;
    #[test]
    fn adjacent_ranges_do_not_reintroduce_the_deleted_voice() {
        let mut strip=Strip::default();
        strip.edit_range(0.1,0.2,None);
        strip.edit_range(0.2,0.3,Some(-12.));
        strip.edit_range(0.3,0.4,Some(-18.));
        for rate in [32000,44100,48000,96000] {
            let mut pcm=vec![1.;rate as usize*2];
            strip.render_ranges(&mut pcm,rate,0.);
            let cut=rate as usize/5;
            assert!(pcm[2*(cut-100)..2*(cut+1)].iter().all(|v|*v==0.));
            assert!(pcm[2*cut..2*(cut*3/2+100)].iter().all(|&v|v<=0.252));
            assert_eq!(pcm[cut-1],1.);
            assert_eq!(pcm[4*cut],1.);
        }
    }

    #[test]
    fn reversible_range_edits_follow_source_and_never_ripple() {
        let mut s=Strip::default();
        assert!(s.edit_range(1.,3.,None));
        assert!(s.edit_range(1.5,2.,Some(-6.)));
        assert_eq!(s.ranges.len(),3);
        let mut pcm=vec![1.;10000];
        s.render_ranges(&mut pcm,1000,1.);
        assert_eq!(pcm.len(),10000);
        for i in [0,1999,2100,3999,8000,9999] {assert_eq!(pcm[i],1.);}
        for i in [4100,4101,7800,7801] {assert_eq!(pcm[i],0.);}
        assert!((pcm[5400]-0.501187).abs()<1e-5);
        assert!(s.edit_range(1.,3.,Some(0.)));
        assert!(s.ranges.is_empty());
        assert!(!s.edit_range(3.,1.,None));
        assert!(!s.edit_range(-1.,1.,None));
        assert!(!s.edit_range(0.,1.,Some(f32::NAN)));
    }
    fn layer(start:f64)->Layer {
        serde_json::from_value(serde_json::json!({"asset":"a","name":"old","start":start,"offset":1.0,
            "length":5.0,"duration":12.0,"fade":0.2,"db":0,"pan":0,"strip":{}})).unwrap()
    }
    #[test]
    fn minimum_clip_left_trim_is_stable_at_fractional_positions() {
        for tick in 1..1000 {
            let start = tick as f64 / 1000.;
            let mut l = layer(start);
            l.length = 0.01;
            l.offset = 0.;
            l.trim(true, 0.);
            assert_eq!(l.start, start);
            assert!(l.length >= 0.01);
        }
    }
    #[test]
    fn old_clip_trims_and_splits_without_muting_the_cut() {
        let mut l=layer(2.);
        assert_eq!(l.fades(),(0.2,0.2));
        l.trim(true,0.);
        assert_eq!((l.start,l.offset,l.end()),(1.,0.,7.));
        l.trim(true,4.);
        l.trim(false,24.);
        assert_eq!((l.start,l.offset,l.length),(4.,3.,9.));
        let r=l.split(3.);
        assert_eq!(r.offset,6.);
        assert_eq!(l.end(),r.start);
        assert_eq!(l.fades(),(0.2,0.));
        assert_eq!(r.fades(),(0.,0.2));
    }
    #[test]
    fn equal_power_is_complementary_only_on_the_selected_overlap() {
        let mut a=Arrangement{layers:vec![layer(0.),layer(4.)],..Default::default()};
        assert_eq!(a.snap(0,4.01,2.,0.03),4.);
        assert_eq!(a.snap(1,2.01,2.,0.03),2.);
        assert_eq!(a.snap(0,4.01,2.,0.),4.01);
        a.crossfade(1);
        let mut left=vec![1.;1000];
        let mut right=vec![1.;1800];
        a.layers[0].apply_power(&mut left,100);
        a.layers[1].apply_power(&mut right,100);
        for i in 800..1000 {assert!((left[i]*left[i]+right[i]*right[i]-1.).abs()<1e-5);}
        assert_eq!(left[799],1.);
        assert_eq!(right[1000],1.);
        assert_eq!(left[800],1.);
        assert_eq!(right[800],0.);
        a.layers.push(layer(3.));
        assert!(a.overlap(0).is_none());
        let reload: Arrangement=serde_json::from_str(&serde_json::to_string(&a).unwrap()).unwrap();
        assert_eq!(a,reload);
    }
}
