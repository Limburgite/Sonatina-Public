//! Changing the tempo of finished music without changing its pitch (the
//! practice tempo of the karaoke page), and tempo and key at once.
//!
//! It is the phase vocoder of [`crate::shift`] again, with the two things
//! that make it usable on whole songs at another speed:
//!
//! * The phases are locked around spectral peaks (identity phase locking),
//!   and all channels share one rotation per bin, derived from the phase
//!   change within each channel. Even side-only material keeps its pitch.
//! * Transients. Onsets (drum hits, plucks, consonants) are found first,
//!   from the spectral flux. Around each one the audio is not stretched at
//!   all: the time map runs one to one for half a window either side of
//!   the onset, and the stretch is made up in between. Every onset lands
//!   exactly at its scaled time, so the groove does not drift. On the frame
//!   where an onset enters the window, the peaks that carry its new energy
//!   take the phases of the input again instead of the propagated ones, so
//!   the attack is rebuilt as it was rather than smeared over the window.
//!   Peaks that were already sounding keep their propagated phases, which
//!   avoids a jump in sustained notes.
//!
//! The stretch does not move formants (there is nothing to move: the pitch
//! stays), and stretching by more than a few tens of percent makes sustained
//! sounds a little reverberant, as every phase vocoder does. The practice
//! range (70 % to 130 %) is what it is meant for.

use crate::resample::StreamResampler;
use ams_core::{Error, Result};
use realfft::num_complex::Complex32;
use realfft::RealFftPlanner;
use std::f32::consts::TAU;

/// The slowest and fastest tempo accepted, as a factor of the original.
pub const MIN_TEMPO: f64 = 0.5;
pub const MAX_TEMPO: f64 = 2.0;

/// Interleaved audio to be stretched, however it is kept in memory.
pub trait Interleaved: Sync {
    /// Samples, all channels counted.
    fn count(&self) -> usize;
    fn sample(&self, i: usize) -> f32;
}

impl Interleaved for [f32] {
    #[inline(always)]
    fn count(&self) -> usize {
        self.len()
    }
    #[inline(always)]
    fn sample(&self, i: usize) -> f32 {
        self[i]
    }
}

/// A whole song in 16 bit, `scale` being its full scale: half the memory.
pub struct Small<'a> {
    pub samples: &'a [i16],
    pub scale: f32,
}

impl Interleaved for Small<'_> {
    #[inline(always)]
    fn count(&self) -> usize {
        self.samples.len()
    }
    #[inline(always)]
    fn sample(&self, i: usize) -> f32 {
        self.samples[i] as f32 * (self.scale / 32_767.0)
    }
}

fn wrap(phase: f32) -> f32 {
    phase - TAU * (phase / TAU).round()
}

fn window_size(rate: u32) -> usize {
    if rate >= 32_000 {
        4096
    } else {
        2048
    }
}

/// An onset of the input: where its attack begins (input frame) and which
/// bins it brought new energy to.
#[derive(Clone, Debug)]
struct Onset {
    at: f64,
    fresh: Vec<bool>,
}

/// Mean power without cancelling out-of-phase channels.
fn power_at<S: Interleaved + ?Sized>(samples: &S, channels: usize, at: i64) -> f32 {
    if at < 0 || at as usize >= samples.count() / channels {
        return 0.;
    }
    (0..channels).map(|c| samples.sample(at as usize * channels + c)).map(|x| x*x).sum::<f32>() / channels as f32
}

/// Where in `from..to` the attack begins: the start of the short block
/// whose energy rises most over the blocks just before it.
fn attack_in<S: Interleaved + ?Sized>(samples: &S, channels: usize, from: i64, to: i64, block: usize) -> f64 {
    let blocks = ((to - from) / block as i64).max(1) as usize;
    let energy: Vec<f32> = (0..blocks)
        .map(|b| (0..block).map(|i| power_at(samples, channels, from + (b * block + i) as i64)).sum::<f32>())
        .collect();
    let floor = energy.iter().fold(0.0f32, |a, e| a.max(*e)) * 1e-6 + 1e-12;
    let mut best = (0usize, f32::MIN);
    for b in 1..blocks {
        let before = energy[b.saturating_sub(3)..b].iter().sum::<f32>() / (b - b.saturating_sub(3)) as f32;
        let rise = (energy[b] + floor).ln() - (before + floor).ln();
        if rise > best.1 {
            best = (b, rise);
        }
    }
    (from + (best.0 * block) as i64) as f64
}

/// Whether a job is still wanted (checked every few hundred milliseconds
/// of audio): a tempo asked for and then changed again at once is not
/// worked out to the end.
type GoOn<'a> = &'a (dyn Fn() -> bool + Sync);
/// Takes the next piece of the result, whole frames.
type Each<'a> = &'a mut dyn FnMut(&[f32]) -> Result<()>;

/// How often the work stops to ask, in analysis frames.
const ASK_EVERY: usize = 64;

/// Find the onsets of interleaved audio from the rise of its log spectrum
/// (half-wave rectified spectral flux) on a grid of `hop` frames, then
/// place each attack to within a fraction of a millisecond. `None` when
/// `go_on` said stop.
fn find_onsets<S: Interleaved + ?Sized>(samples: &S, channels: usize, size: usize, hop: usize, go_on: GoOn) -> Result<Option<Vec<Onset>>> {
    let frames = samples.count() / channels;
    let bins = size / 2 + 1;
    let mut planner = RealFftPlanner::<f32>::new();
    let forward = planner.plan_fft_forward(size);
    let window: Vec<f32> = (0..size).map(|i| 0.5 - 0.5 * (TAU * i as f32 / size as f32).cos()).collect();
    let mut time = vec![0.0f32; size];
    let mut spectrum = vec![Complex32::default(); bins];
    let count = frames / hop + 1;
    let half = (size / 2) as i64;
    let scale = 2.0 / size as f32;
    // Log magnitudes of frame `n` into `out`, compressed so that the measure
    // hardly depends on the level: what counts is by how much a bin rises,
    // not how loud it is. Returns the frame's level.
    let mut analyse = |n: usize, out: &mut Vec<f32>| -> Result<f32> {
        let centre = (n * hop) as i64;
        let mut energy = 0.0f32;
        // A mono fold-down misses side-only drum hits. Accumulate spectral
        // power before compression, using one scratch spectrum per pass.
        out.resize(bins, 0.);
        out.fill(0.);
        for c in 0..channels {
            for (i, t) in time.iter_mut().enumerate() {
                let at = centre - half + i as i64;
                let s = if at >= 0 && (at as usize) < frames { samples.sample(at as usize * channels + c) } else { 0. };
                energy += s * s * window[i];
                *t = s * window[i];
            }
            forward.process(&mut time, &mut spectrum).map_err(|e| Error::Invalid(format!("fft: {e}")))?;
            for (power, bin) in out.iter_mut().zip(&spectrum) {
                *power += bin.norm_sqr();
            }
        }
        let gain = 1000. * scale / (channels as f32).sqrt();
        for power in out {
            *power = (1. + gain * power.sqrt()).ln();
        }
        Ok((energy / (size as f32 * channels as f32 * 0.5)).sqrt())
    };
    // First pass: flux and level per frame, keeping only the last spectrum
    // (a long song would otherwise hold every spectrum at once).
    let mut flux = Vec::with_capacity(count);
    let mut levels = Vec::with_capacity(count);
    let (mut previous, mut current): (Vec<f32>, Vec<f32>) = (Vec::with_capacity(bins), Vec::with_capacity(bins));
    for n in 0..count {
        if n % ASK_EVERY == 0 && !go_on() {
            return Ok(None);
        }
        levels.push(analyse(n, &mut current)?);
        flux.push(if n == 0 { 0.0 } else { current.iter().zip(&previous).map(|(a, b)| (a - b).max(0.0)).sum::<f32>() / bins as f32 });
        std::mem::swap(&mut previous, &mut current);
    }
    let mut onsets: Vec<Onset> = Vec::new();
    for n in 2..count.saturating_sub(2) {
        let f = flux[n];
        // A local maximum that stands well above its surroundings and above
        // a floor (a steady tone has next to no flux; a note starting has
        // some; a drum hit has a lot), in audio that is not near silence.
        let peak = f > flux[n - 1] && f >= flux[n + 1] && f > flux[n - 2] && f >= flux[n + 2];
        if !peak || f < 0.04 || levels[n].max(levels[n + 1]) < 1e-4 {
            continue;
        }
        let mut around: Vec<f32> = flux[n.saturating_sub(8)..(n + 9).min(count)].to_vec();
        around.sort_by(f32::total_cmp);
        if f < 2.5 * around[around.len() / 2] {
            continue;
        }
        // The energy appeared somewhere in this frame's window.
        let centre = (n * hop) as i64;
        let at = attack_in(samples, channels, centre - half, centre + half, (size / 128).max(8));
        if onsets.last().is_some_and(|o| at - o.at < (2 * hop) as f64) {
            continue;
        }
        // New energy: at least 6 dB more than two hops earlier, before the
        // onset had entered the window.
        // A bin that was all but silent before counts as new as well: there
        // is nothing sounding in it whose phase could jump.
        // The two spectra are worked out again: few frames are onsets.
        analyse(n, &mut current)?;
        analyse(n - 2, &mut previous)?;
        let fresh = current.iter().zip(&previous).map(|(a, b)| *b < 0.1 || a - b > std::f32::consts::LN_2).collect();
        onsets.push(Onset { at, fresh });
    }
    Ok(Some(onsets))
}

/// Breakpoints (output frame, input frame) of the time map: each onset sits
/// at its scaled time with a one-to-one stretch of up to `protect` frames
/// either side; the rest of the stretch is spread over the gaps.
fn time_map(frames: f64, factor: f64, onsets: &[Onset], protect: f64) -> Vec<(f64, f64)> {
    let mut map = vec![(0.0, 0.0)];
    let anchors: Vec<f64> = onsets.iter().map(|o| o.at).filter(|t| *t > 0.0 && *t < frames).collect();
    for (i, &at) in anchors.iter().enumerate() {
        let before = at - if i == 0 { 0.0 } else { anchors[i - 1] };
        let after = if i + 1 < anchors.len() { anchors[i + 1] } else { frames } - at;
        // Leave room for the stretch in the gaps on both sides.
        let p = protect.min(0.4 * before.min(after) * factor.min(1.0));
        if p < 1.0 {
            map.push((at * factor, at));
            continue;
        }
        map.push((at * factor - p, at - p));
        map.push((at * factor + p, at + p));
    }
    map.push((frames * factor, frames));
    map
}

/// Input position for an output position, by the breakpoints.
fn input_at(map: &[(f64, f64)], out: f64, from: &mut usize) -> f64 {
    while *from + 2 < map.len() && map[*from + 1].0 <= out {
        *from += 1;
    }
    let (a, b) = (map[*from], map[(*from + 1).min(map.len() - 1)]);
    if b.0 - a.0 <= 1e-9 {
        return a.1;
    }
    a.1 + (out - a.0) / (b.0 - a.0) * (b.1 - a.1)
}

/// Stretch interleaved audio to `factor` times its length without changing
/// its pitch. With `transients` off, every frame is stretched alike (for
/// comparing in tests). `None` when `go_on` said stop.
fn stretch(samples: &[f32], channels: usize, rate: u32, factor: f64, transients: bool, go_on: GoOn) -> Result<Option<Vec<f32>>> {
    let mut out = Vec::new();
    let done = stretch_into(samples, channels, rate, factor, transients, go_on, &mut |piece| { out.extend_from_slice(piece); Ok(()) })?;
    Ok(done.then_some(out))
}

/// [`stretch`] handing the result on as it is made: only one window of it is
/// ever in memory. False when `go_on` said stop.
fn stretch_into<S: Interleaved + ?Sized>(samples: &S, channels: usize, rate: u32, factor: f64, transients: bool, go_on: GoOn, each: Each) -> Result<bool> {
    let size = window_size(rate);
    let synth_hop = size / 4;
    let bins = size / 2 + 1;
    let frames = samples.count() / channels;
    let out_frames = (frames as f64 * factor).round() as usize;

    let onsets = match transients {
        true => match find_onsets(samples, channels, size, synth_hop, go_on)? {
            Some(onsets) => onsets,
            None => return Ok(false),
        },
        false => Vec::new(),
    };
    let map = time_map(frames as f64, factor, &onsets, (size / 2) as f64);

    let mut planner = RealFftPlanner::<f32>::new();
    let forward = planner.plan_fft_forward(size);
    let inverse = planner.plan_fft_inverse(size);
    let window: Vec<f32> = (0..size).map(|i| 0.5 - 0.5 * (TAU * i as f32 / size as f32).cos()).collect();
    // Hann squared at 75 % overlap sums to 1.5; the inverse transform is
    // unnormalised, which adds a factor of `size`.
    let norm = 1.0 / (1.5 * size as f32);

    // What later windows still add to, from output frame `first` on.
    let mut open = vec![0.0f32; size * channels];
    let mut first = 0usize;
    let mut time = vec![0.0f32; size];
    let mut spectra = vec![vec![Complex32::default(); bins]; channels];
    let mut previous = spectra.clone();
    let mut delta = vec![Complex32::default(); bins];
    let mut magnitude = vec![0.0f32; bins];
    let mut turns = vec![0.0f32; bins];
    let mut rotation = vec![Complex32::new(1.0, 0.0); bins];
    let mut peaks: Vec<usize> = Vec::new();
    let fft_err = |e: realfft::FftError| Error::Invalid(format!("fft: {e}"));

    let half = (size / 2) as i64;
    let mut last_centre = 0i64;
    let mut segment = 0usize;
    // The next onset whose phases are still to be reset.
    let mut next_onset = 0usize;
    let count = out_frames / synth_hop + 2;
    for k in 0..count {
        if k % ASK_EVERY == 0 && !go_on() {
            return Ok(false);
        }
        let centre = input_at(&map, (k * synth_hop) as f64, &mut segment).round() as i64;
        let hop = (centre - last_centre) as f32;
        last_centre = centre;
        // An onset is entering this frame's window: its new energy is
        // rebuilt with the input's own phases.
        let mut reset: Option<&[bool]> = None;
        while next_onset < onsets.len() && onsets[next_onset].at <= (centre + half) as f64 {
            reset = Some(&onsets[next_onset].fresh);
            next_onset += 1;
        }
        magnitude.fill(0.);
        delta.fill(Complex32::default());
        for (c, spectrum) in spectra.iter_mut().enumerate() {
            for (i, t) in time.iter_mut().enumerate() {
                let at = centre - half + i as i64;
                *t = if at >= 0 && (at as usize) < frames { samples.sample(at as usize * channels + c) * window[i] } else { 0.0 };
            }
            forward.process(&mut time, spectrum).map_err(fft_err)?;
            // The cross-spectrum advances in the same direction even
            // when the two channels are in opposite polarity. Taking its
            // angle after summing also weights the louder channel more.
            for j in 0..bins {
                magnitude[j] += spectrum[j].norm_sqr();
                delta[j] += spectrum[j] * previous[c][j].conj();
            }
            previous[c].copy_from_slice(spectrum);
        }
        if k != 0 {
            peaks.clear();
            for j in 2..bins - 2 {
                let m = magnitude[j];
                if m > magnitude[j - 1] && m > magnitude[j - 2] && m >= magnitude[j + 1] && m >= magnitude[j + 2] {
                    peaks.push(j);
                }
            }
            if peaks.is_empty() {
                turns.fill(0.);
            }
            for (n, &p) in peaks.iter().enumerate() {
                let turn = if hop <= 0. || reset.is_some_and(|fresh| fresh[p]) {
                    0.
                } else {
                    // Advance just the difference between synthesis and
                    // analysis. A one-to-one hop leaves the rotation alone.
                    let centre_freq = TAU * p as f32 / size as f32;
                    let deviation = wrap(delta[p].arg() - centre_freq * hop);
                    wrap(turns[p] + (centre_freq + deviation / hop) * (synth_hop as f32 - hop))
                };
                // Every bin up to halfway to the neighbouring peaks keeps
                // its phase relation to this peak.
                let from = if n == 0 { 0 } else { (peaks[n - 1] + p) / 2 + 1 };
                let to = if n + 1 == peaks.len() { bins - 1 } else { (p + peaks[n + 1]) / 2 };
                turns[from..=to].fill(turn);
            }
        }
        for j in 0..bins {
            let (sin, cos) = turns[j].sin_cos();
            rotation[j] = Complex32::new(cos, sin);
        }
        // The first and last bins of a real transform must stay real.
        rotation[0] = Complex32::new(1.0, 0.0);
        rotation[bins - 1] = Complex32::new(1.0, 0.0);
        let start = k as i64 * synth_hop as i64 - half;
        // Nothing is added any more to what lies before this window.
        let settled = (start.max(0) as usize).min(out_frames) - first;
        if settled > 0 {
            each(&open[..settled * channels])?;
            open.copy_within(settled * channels.., 0);
            open[(size - settled) * channels..].fill(0.0);
            first += settled;
        }
        for (c, spectrum) in spectra.iter_mut().enumerate() {
            for (b, r) in spectrum.iter_mut().zip(&rotation) {
                *b *= *r;
            }
            spectrum[0].im = 0.0;
            spectrum[bins - 1].im = 0.0;
            inverse.process(spectrum, &mut time).map_err(fft_err)?;
            for (i, t) in time.iter().enumerate() {
                let at = start + i as i64;
                if at >= 0 && (at as usize) < out_frames {
                    open[(at as usize - first) * channels + c] += t * window[i] * norm;
                }
            }
        }
    }
    each(&open[..(out_frames - first) * channels])?;
    Ok(true)
}

fn check(samples: &[f32], channels: usize, rate: u32) -> Result<()> {
    if channels == 0 || rate == 0 || samples.len() % channels != 0 {
        return Err(Error::Invalid("tempo change needs frame-aligned audio".into()));
    }
    Ok(())
}

/// Stretch interleaved audio to `factor` times its length (2 = twice as
/// long, half as fast), pitch unchanged. The result has exactly
/// `round(frames × factor)` frames. A factor of 1 returns the input.
pub fn time_stretch(samples: &[f32], channels: usize, rate: u32, factor: f64) -> Result<Vec<f32>> {
    check(samples, channels, rate)?;
    if !(1.0 / MAX_TEMPO..=1.0 / MIN_TEMPO).contains(&factor) {
        return Err(Error::Invalid(format!("the length can change by a factor of {} to {} only", 1.0 / MAX_TEMPO, 1.0 / MIN_TEMPO)));
    }
    if factor == 1.0 || samples.is_empty() {
        return Ok(samples.to_vec());
    }
    Ok(stretch(samples, channels, rate, factor, true, &|| true)?.unwrap_or_default())
}

/// Play interleaved audio at `tempo` times its speed (0.8 = 80 %, slower),
/// pitch unchanged: `round(frames / tempo)` frames come out.
pub fn change_tempo(samples: &[f32], channels: usize, rate: u32, tempo: f64) -> Result<Vec<f32>> {
    if !(MIN_TEMPO..=MAX_TEMPO).contains(&tempo) {
        return Err(Error::Invalid(format!("the tempo can be {MIN_TEMPO} to {MAX_TEMPO} times the original")));
    }
    time_stretch(samples, channels, rate, 1.0 / tempo)
}

/// Tempo and key at once: one stretch and one resampling, so the audio goes
/// through the vocoder only once. At the original tempo this is exactly
/// [`crate::pitch_shift`].
pub fn change_tempo_and_key(samples: &[f32], channels: usize, rate: u32, tempo: f64, semitones: f32) -> Result<Vec<f32>> {
    Ok(change_tempo_and_key_while(samples, channels, rate, tempo, semitones, &|| true)?.unwrap_or_default())
}

/// [`change_tempo_and_key`], given up (`None`) as soon as `go_on` says the
/// result is no longer wanted, so that a tempo changed again at once does
/// not keep the processor and memory busy with the one before.
pub fn change_tempo_and_key_while(samples: &[f32], channels: usize, rate: u32, tempo: f64, semitones: f32, go_on: GoOn) -> Result<Option<Vec<f32>>> {
    let mut out = Vec::with_capacity(if tempo > 0.0 { (samples.len() as f64 / tempo.max(MIN_TEMPO)) as usize + channels * 64 } else { 0 });
    let done = change_in_pieces(samples, channels, rate, tempo, semitones, go_on, &mut |piece| { out.extend_from_slice(piece); Ok(()) })?;
    Ok(done.then_some(out))
}

/// [`change_tempo_and_key_while`] handing the result on as it is made, sample
/// for sample the same: of a whole song only the input has to be in memory.
/// Altogether `each` gets exactly `round(frames / tempo)` frames. False when
/// `go_on` said stop.
pub fn change_in_pieces<S: Interleaved + ?Sized>(samples: &S, channels: usize, rate: u32, tempo: f64, semitones: f32, go_on: GoOn, each: Each) -> Result<bool> {
    if channels == 0 || rate == 0 || samples.count() % channels != 0 {
        return Err(Error::Invalid("tempo change needs frame-aligned audio".into()));
    }
    if !go_on() {
        return Ok(false);
    }
    if !(MIN_TEMPO..=MAX_TEMPO).contains(&tempo) {
        return Err(Error::Invalid(format!("the tempo can be {MIN_TEMPO} to {MAX_TEMPO} times the original")));
    }
    if !(semitones.abs() <= crate::shift::MAX_SHIFT_SEMITONES) {
        return Err(Error::Invalid(format!("the key can move at most {} semitones", crate::shift::MAX_SHIFT_SEMITONES)));
    }
    let count = samples.count();
    if count == 0 {
        return Ok(true);
    }
    // Attacks are kept sharp where the tempo changes. The key alone is
    // changed as it always was (see `crate::shift`).
    let transients = tempo != 1.0;
    if semitones == 0.0 {
        if transients {
            return stretch_into(samples, channels, rate, 1.0 / tempo, true, go_on, each);
        }
        let mut piece = Vec::with_capacity(channels * PIECE);
        for from in (0..count).step_by(channels * PIECE) {
            piece.clear();
            piece.extend((from..(from + channels * PIECE).min(count)).map(|i| samples.sample(i)));
            each(&piece)?;
        }
        return Ok(true);
    }
    let out_count = ((count / channels) as f64 / tempo).round() as usize * channels;
    let key = 2f64.powf(semitones as f64 / 12.0);
    // Stretched to `key / tempo` times the length, then played `key` times
    // faster: `1 / tempo` times the length, `key` times the pitch.
    let mut resampler = StreamResampler::new((rate as f64 * key).round() as u32, rate, channels)?;
    let (mut made, mut given) = (Vec::new(), 0usize);
    let mut give = |made: &mut Vec<f32>, each: Each| -> Result<()> {
        let fits = made.len().min(out_count - given);
        given += fits;
        let done = each(&made[..fits]);
        made.clear();
        done
    };
    let done = stretch_into(samples, channels, rate, key / tempo, transients, go_on, &mut |piece| {
        resampler.push(piece, &mut made)?;
        if made.len() >= channels * PIECE { give(&mut made, each) } else { Ok(()) }
    })?;
    if !done {
        return Ok(false);
    }
    resampler.finish(&mut made)?;
    give(&mut made, each)?;
    if given < out_count {
        each(&vec![0.0; out_count - given])?;
    }
    Ok(true)
}

/// How many frames are handed on at a time, about.
const PIECE: usize = 16_384;

/// How often [`change_in_pieces`] will ask `go_on` for so many frames, about:
/// by counting, it can be told how far the work is.
pub fn times_asked(frames: usize, rate: u32, tempo: f64, semitones: f32) -> usize {
    let every = window_size(rate) / 4 * ASK_EVERY;
    let stretched = frames as f64 * 2f64.powf(semitones as f64 / 12.0) / tempo;
    2 + stretched as usize / every + if tempo != 1.0 { frames / every } else { 0 }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pitch::track_pitch;

    fn tone(hz: f32, rate: u32, secs: f32) -> Vec<f32> {
        // A fundamental with two harmonics, like a simple instrument.
        (0..(rate as f32 * secs) as usize)
            .map(|i| {
                let t = i as f32 / rate as f32;
                0.4 * (TAU * hz * t).sin() + 0.2 * (TAU * 2.0 * hz * t).sin() + 0.1 * (TAU * 3.0 * hz * t).sin()
            })
            .collect()
    }

    fn median_midi(samples: &[f32], rate: u32) -> f32 {
        let track = track_pitch(samples, rate, 0.01).unwrap();
        let mut voiced: Vec<f32> = track.midi.iter().copied().filter(|m| *m > 0.0).collect();
        assert!(voiced.len() > 50, "the stretched tone should still be pitched");
        voiced.sort_by(f32::total_cmp);
        voiced[voiced.len() / 2]
    }

    fn rms(samples: &[f32]) -> f32 {
        (samples.iter().map(|s| s * s).sum::<f32>() / samples.len().max(1) as f32).sqrt()
    }

    #[test]
    fn anti_phase_tone_keeps_pitch_level_and_width() {
        let rate = 48_000;
        let mono = tone(220., rate, 1.5);
        let stereo: Vec<_> = mono.iter().flat_map(|&s| [s, -s]).collect();
        for (tempo, key) in [(0.8, 0.), (1.25, -2.), (1., 3.)] {
            let out = change_tempo_and_key(&stereo, 2, rate, tempo, key).unwrap();
            assert_eq!(out.len(), 2 * (mono.len() as f64 / tempo).round() as usize);
            assert!(out.chunks_exact(2).all(|s| (s[0] + s[1]).abs() < 1e-5));
            let left: Vec<_> = out.chunks_exact(2).map(|s| s[0]).collect();
            let level = 20.*(rms(&left[left.len()/4..left.len()*3/4]) / rms(&mono)).log10();
            eprintln!("anti-phase tempo {tempo}, key {key}, level {level} dB");
            assert!(level.abs() < 1.);
            let cents = (median_midi(&left, rate) - 57. - key) * 100.;
            eprintln!("anti-phase error {cents} cents");
            assert!(cents.abs() < 5.);
        }
    }

    #[test]
    fn anti_phase_attacks_are_detected() {
        let rate = 48_000;
        let (mono, times) = hits(rate, 2., 0.3, 0.37, 0.);
        let stereo: Vec<_> = mono.iter().flat_map(|&s| [s, -s]).collect();
        let size = window_size(rate);
        let events = find_onsets(&stereo[..], 2, size, size / 4, &|| true).unwrap().unwrap();
        assert_eq!(events.len(), times.len());
        for (event, at) in events.iter().zip(times) {
            assert!((event.at - at).abs() < rate as f64 * 0.001);
        }
    }

    #[test]
    fn keeps_the_pitch_and_reaches_the_requested_length() {
        let rate = 48_000;
        let input = tone(220.0, rate, 2.0);
        let before = median_midi(&input, rate);
        for tempo in [0.7, 0.75, 0.85, 0.95, 1.05, 1.15, 1.3] {
            let out = change_tempo(&input, 1, rate, tempo).unwrap();
            assert_eq!(out.len(), (input.len() as f64 / tempo).round() as usize, "tempo {tempo}");
            let moved = median_midi(&out, rate) - before;
            assert!(moved.abs() < 0.03, "tempo {tempo} moved the pitch by {moved} semitones");
            // The middle keeps its level (the edges fade in and out).
            let (a, b) = (out.len() / 4, out.len() * 3 / 4);
            let change_db = 20.0 * (rms(&out[a..b]) / rms(&input[input.len() / 4..input.len() * 3 / 4])).log10();
            assert!(change_db.abs() < 1.0, "tempo {tempo} changed the level by {change_db} dB");
        }
        // 44.1 kHz uses the smaller window.
        let input = tone(330.0, 44_100, 1.5);
        let out = change_tempo(&input, 1, 44_100, 0.8).unwrap();
        assert_eq!(out.len(), (input.len() as f64 / 0.8).round() as usize);
        assert!((median_midi(&out, 44_100) - median_midi(&input, 44_100)).abs() < 0.03);
    }

    #[test]
    fn stereo_image_is_preserved() {
        let rate = 48_000;
        // Left only stays left only.
        let mono = tone(262.0, rate, 1.0);
        let left_only: Vec<f32> = mono.iter().flat_map(|s| [*s, 0.0]).collect();
        let out = change_tempo(&left_only, 2, rate, 0.75).unwrap();
        let left: Vec<f32> = out.chunks_exact(2).map(|f| f[0]).collect();
        let right: Vec<f32> = out.chunks_exact(2).map(|f| f[1]).collect();
        assert!(rms(&left) > 0.2);
        assert!(rms(&right) < 1e-5, "the right channel leaked {}", rms(&right));
        // Two different sounds panned apart keep their balance, and each
        // stays on its side: a low tone mostly left, a high one mostly right.
        let low = tone(196.0, rate, 1.5);
        let high = tone(523.0, rate, 1.5);
        let panned: Vec<f32> = low.iter().zip(&high).flat_map(|(l, h)| [0.8 * l + 0.2 * h, 0.2 * l + 0.8 * h]).collect();
        let out = change_tempo(&panned, 2, rate, 1.25).unwrap();
        let (left, right): (Vec<f32>, Vec<f32>) = out.chunks_exact(2).map(|f| (f[0], f[1])).unzip();
        let (a, b) = (left.len() / 4, left.len() * 3 / 4);
        let balance = 20.0 * (rms(&left[a..b]) / rms(&right[a..b])).log10();
        assert!(balance.abs() < 0.2, "the two sides should stay as loud as each other: {balance} dB");
        assert!((median_midi(&left[a..b], rate) - median_midi(&low[..], rate)).abs() < 0.1, "the low tone dominates the left");
        assert!((median_midi(&right[a..b], rate) - median_midi(&high[..], rate)).abs() < 0.1, "the high tone dominates the right");
        // The same rotation for both channels: the difference between them
        // is the stretched difference, so the side signal keeps its share.
        let side_in = rms(&panned.chunks_exact(2).map(|f| f[0] - f[1]).collect::<Vec<_>>());
        let side_out = rms(&out.chunks_exact(2).map(|f| f[0] - f[1]).collect::<Vec<_>>()[a..b]);
        assert!((20.0 * (side_out / side_in).log10()).abs() < 1.0);
    }

    /// Short decaying noise bursts, like hi-hats, every `every` seconds
    /// starting at `first`, over a low tone of level `under` (0 for none).
    /// Also returns where each burst begins.
    fn hits(rate: u32, secs: f32, first: f32, every: f32, under: f32) -> (Vec<f32>, Vec<f64>) {
        let n = (rate as f32 * secs) as usize;
        let mut out: Vec<f32> = (0..n).map(|i| under * (TAU * 110.0 * i as f32 / rate as f32).sin()).collect();
        let mut seed = 12_345u32;
        let mut at = Vec::new();
        let mut t = first;
        while t < secs - 0.2 {
            let start = (t * rate as f32) as usize;
            at.push(start as f64);
            for i in 0..(rate as usize / 25) {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let noise = (seed >> 9) as f32 / (1u32 << 23) as f32 * 2.0 - 1.0;
                out[start + i] += 0.6 * noise * (-(i as f32) / (rate as f32 * 0.006)).exp();
            }
            t += every;
        }
        (out, at)
    }

    /// Energy in the 25 ms before an expected onset (up to 2 ms before it),
    /// against the 10 ms after it, in dB: how much of the attack was
    /// smeared ahead of it.
    fn pre_echo_db(out: &[f32], rate: u32, at: f64) -> f32 {
        let at = at.round() as usize;
        let before = rms(&out[at - rate as usize / 40..at - rate as usize / 500]);
        let after = rms(&out[at..at + rate as usize / 100]);
        20.0 * ((before + 1e-9) / after).log10()
    }

    #[test]
    fn hits_stay_sharp_and_land_on_their_scaled_times() {
        let rate = 48_000;
        let (input, onsets) = hits(rate, 3.0, 0.3, 0.37, 0.0);
        for tempo in [0.75, 1.25] {
            let factor = 1.0 / tempo;
            let sharp = change_tempo(&input, 1, rate, tempo).unwrap();
            let plain = stretch(&input, 1, rate, factor, false, &|| true).unwrap().unwrap();
            let (mut with, mut without) = (Vec::new(), Vec::new());
            for &at in &onsets {
                let expected = at * factor;
                // The attack is where it belongs: the first sample that is
                // clearly part of the hit is within a millisecond of it.
                let from = (expected - rate as f64 * 0.01) as usize;
                let first = sharp[from..].iter().position(|s| s.abs() > 0.2).unwrap() + from;
                let error_ms = (first as f64 - expected) / rate as f64 * 1000.0;
                assert!(error_ms.abs() < 1.0, "tempo {tempo}: a hit at {expected} came {error_ms} ms off");
                with.push(pre_echo_db(&sharp, rate, expected));
                without.push(pre_echo_db(&plain, rate, expected));
            }
            let mean = |v: &[f32]| v.iter().sum::<f32>() / v.len() as f32;
            assert!(with.iter().all(|db| *db < -30.0), "tempo {tempo}: smeared ahead of the hits {with:?}");
            assert!(mean(&without) - mean(&with) > 10.0, "tempo {tempo}: handling transients should clearly reduce the smear: {with:?} against {without:?}");
        }
    }

    #[test]
    fn a_tone_under_the_hits_keeps_its_pitch_and_level() {
        let rate = 48_000;
        let (input, onsets) = hits(rate, 4.0, 0.3, 0.7, 0.15);
        for tempo in [0.75, 1.25] {
            let factor = 1.0 / tempo;
            let out = change_tempo(&input, 1, rate, tempo).unwrap();
            // Between two hits, once the hit has died away: the tone alone.
            for pair in onsets.windows(2) {
                let (a, b) = ((pair[0] * factor) as usize + rate as usize / 20, (pair[1] * factor) as usize - rate as usize / 100);
                let level_db = 20.0 * (rms(&out[a..b]) / (0.15 / 2f32.sqrt())).log10();
                assert!(level_db.abs() < 1.5, "tempo {tempo}: the tone between hits is {level_db} dB off");
                let track = track_pitch(&out[a..b], rate, 0.01).unwrap();
                assert!(track.midi.iter().all(|m| (m - crate::pitch::hz_to_midi(110.0)).abs() < 0.05), "tempo {tempo}: {:?}", track.midi);
            }
        }
    }

    #[test]
    fn tempo_and_key_together() {
        let rate = 48_000;
        let input = tone(220.0, rate, 2.0);
        let before = median_midi(&input, rate);
        for (tempo, semitones) in [(0.8, 2.0f32), (1.2, -3.0), (0.7, -5.0)] {
            let out = change_tempo_and_key(&input, 1, rate, tempo, semitones).unwrap();
            assert_eq!(out.len(), (input.len() as f64 / tempo).round() as usize);
            let moved = median_midi(&out, rate) - before;
            assert!((moved - semitones).abs() < 0.05, "asked for {semitones} at {tempo}, measured {moved}");
        }
        // At the original tempo it is the key change the app always used.
        assert_eq!(change_tempo_and_key(&input, 1, rate, 1.0, 2.0).unwrap(), crate::shift::pitch_shift(&input, 1, rate, 2.0).unwrap());
    }

    /// Time for the two parts of a four-minute song (48 kHz stereo, a tone
    /// with a hit every quarter second), as the karaoke page computes them:
    /// both at once. Memory is measured from outside the process. Run with
    /// `cargo test -p ams-dsp a_whole_song -- --ignored --nocapture`;
    /// `AMS_STRETCH_CASE=0.85,2` runs one tempo and key only.
    #[test]
    #[ignore]
    fn a_whole_song() {
        let rate = 48_000;
        let (hits, _) = hits(rate, 240.0, 0.1, 0.25, 0.2);
        let song: Vec<f32> = hits.iter().enumerate().flat_map(|(i, s)| [*s, 0.7 * s + 0.1 * (TAU * 330.0 * i as f32 / rate as f32).sin()]).collect();
        drop(hits);
        let chosen = std::env::var("AMS_STRETCH_CASE").ok().and_then(|c| {
            let (t, k) = c.split_once(',')?;
            Some(vec![(t.trim().parse().ok()?, k.trim().parse().ok()?)])
        });
        for (tempo, semitones) in chosen.unwrap_or(vec![(0.7, 0.0f32), (0.85, 2.0), (1.3, 0.0)]) {
            let started = std::time::Instant::now();
            let (a, b) = std::thread::scope(|scope| {
                let other = scope.spawn(|| change_tempo_and_key(&song, 2, rate, tempo, semitones).unwrap());
                (change_tempo_and_key(&song, 2, rate, tempo, semitones).unwrap(), other.join().unwrap())
            });
            eprintln!("tempo {tempo}, key {semitones:+}: {:.1} s for two 4-minute parts ({} frames each)", started.elapsed().as_secs_f64(), a.len().min(b.len()) / 2);
        }
    }

    /// A song in 16 bit, changed piece by piece, is the song changed whole.
    #[test]
    fn in_pieces_and_from_sixteen_bit_it_is_the_same() {
        let rate = 44_100;
        let (mono, _) = hits(rate, 3.0, 0.3, 0.37, 0.2);
        let small: Vec<i16> = mono.iter().flat_map(|x| [*x, 0.6 * x]).map(|x| (x * 32_767.0 / 1.5).round() as i16).collect();
        let small = Small { samples: &small, scale: 1.5 };
        let same: Vec<f32> = (0..small.count()).map(|i| small.sample(i)).collect();
        for (tempo, key) in [(1.0, 0.0), (1.0, 3.0), (1.0, -6.0), (0.7, 0.0), (1.3, 2.0)] {
            let whole = change_tempo_and_key(&same, 2, rate, tempo, key).unwrap();
            let (mut pieces, mut longest) = (Vec::new(), 0);
            let asked = std::sync::atomic::AtomicUsize::new(0);
            let go_on = || { asked.fetch_add(1, std::sync::atomic::Ordering::Relaxed); true };
            assert!(change_in_pieces(&small, 2, rate, tempo, key, &go_on, &mut |piece| {
                longest = longest.max(piece.len());
                pieces.extend_from_slice(piece);
                Ok(())
            }).unwrap());
            assert_eq!(pieces.len(), 2 * (mono.len() as f64 / tempo).round() as usize);
            let guess = times_asked(mono.len(), rate, tempo, key) as i64;
            assert!(key == 0.0 && tempo == 1.0 || (guess - asked.into_inner() as i64).abs() <= 2, "{guess} expected");
            assert!(pieces == whole && longest <= 2 * 2 * PIECE, "tempo {tempo}, key {key}, {longest}");
        }
    }

    #[test]
    fn a_job_no_longer_wanted_stops_early() {
        let rate = 48_000;
        let input = tone(220.0, rate, 4.0);
        // Wanted for the first two checks only: given up long before the end.
        let asked = std::sync::atomic::AtomicUsize::new(0);
        let go_on = || asked.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 2;
        assert!(change_tempo_and_key_while(&input, 1, rate, 0.8, 2.0, &go_on).unwrap().is_none());
        assert!(asked.load(std::sync::atomic::Ordering::Relaxed) <= 3);
        let asked = std::sync::atomic::AtomicUsize::new(0);
        let go_on = || asked.fetch_add(1, std::sync::atomic::Ordering::Relaxed) < 2;
        assert!(change_tempo_and_key_while(&input, 1, rate, 1.25, 0.0, &go_on).unwrap().is_none());
        // Still wanted: the same result as without asking.
        let kept = change_tempo_and_key_while(&input, 1, rate, 0.8, 2.0, &|| true).unwrap().unwrap();
        assert_eq!(kept, change_tempo_and_key(&input, 1, rate, 0.8, 2.0).unwrap());
    }

    #[test]
    fn silence_stays_silent_and_bad_requests_are_refused() {
        let silence = vec![0.0f32; 96_000];
        let out = change_tempo(&silence, 2, 48_000, 0.85).unwrap();
        assert_eq!(out.len(), (silence.len() as f64 / 2.0 / 0.85).round() as usize * 2);
        assert!(out.iter().all(|s| *s == 0.0));
        let input = tone(200.0, 48_000, 0.3);
        assert_eq!(change_tempo(&input, 1, 48_000, 1.0).unwrap(), input);
        assert!(change_tempo(&input, 1, 48_000, 0.2).is_err());
        assert!(change_tempo(&input, 1, 48_000, 3.0).is_err());
        assert!(change_tempo(&input[..input.len() - 1], 2, 48_000, 0.8).is_err());
        assert!(change_tempo(&[], 1, 48_000, 0.8).unwrap().is_empty());
    }
}
