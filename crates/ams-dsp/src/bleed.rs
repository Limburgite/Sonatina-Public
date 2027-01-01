//! Taking the backing track back out of a microphone recording.
//!
//! Someone singing along to loudspeakers records the song as well as their
//! voice. The song that was playing is known exactly, so the part of the
//! recording that is a filtered, delayed copy of it can be estimated and
//! subtracted: the acoustic path (loudspeaker, room, microphone) is found
//! per frequency band by least squares over the whole take, with enough taps
//! per band to cover the reverberation of a living room: a sixth of a
//! second. The voice is not a filtered copy of the backing, so it is left
//! alone.
//!
//! This is linear echo cancellation with a fixed path. It does not remove
//! reverberation longer than the taps cover, distortion from a loudspeaker
//! driven hard, or bleed whose path changed during the take (a microphone
//! moved around).

use ams_core::{Error, Result};
use realfft::num_complex::{Complex32, Complex64};
use std::collections::VecDeque;

/// Taps per band: one frame ahead of the aligned reference, the frame
/// itself, and the rest behind it. A room holds the notes of the song for
/// longer than the first reflections, and well enough to pass for somebody
/// singing them.
const TAPS: usize = 16;
/// The path is learnt from this many frames at most, spread over the take:
/// more than a minute's worth.
const LEARNT_FRAMES: usize = 6_000;
/// What a tap can be expected to hold falls as in a room with this
/// reverberation time.
const ROOM_SECS: f32 = 0.4;
/// A tap expected to hold less than about this many frames can tell is not
/// believed to hold much: a faint leak under a loud voice says little about
/// the end of the path. Frames overlap, so it takes several to tell one
/// thing.
const CAUTION: f64 = 10.0;
/// How far the reference may sit from where it was heard: it is searched
/// from this much early to [`LATEST_SECS`] late.
const EARLIEST_SECS: f64 = 0.06;
const LATEST_SECS: f64 = 0.30;
/// Share of the estimated bleed assumed to survive the subtraction.
const RESIDUE: f32 = 0.02;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bleed {
    /// Share of the recording's power that was the reference coming back
    /// in, 0 to 1.
    pub share: f32,
    /// Where the reference was found, in seconds after its nominal place;
    /// `None` when it was not found, in which case nothing was removed.
    pub delay_secs: Option<f64>,
}

impl Bleed {
    /// Level of the bleed relative to everything else in the recording, in
    /// dB; very negative when there is none.
    pub fn level_db(&self) -> f32 {
        let share = self.share.clamp(1e-6, 1.0 - 1e-6);
        10.0 * (share / (1.0 - share)).log10()
    }
}

/// Subtract what `reference` contributed to `take`. Both are mono at `rate`
/// and `reference[i]` is what was being played when `take[i]` was recorded
/// (give or take the delay searched for). Returns the cleaned take, the same
/// length, and how much was found.
pub fn remove_bleed(take: &[f32], reference: &[f32], rate: u32) -> Result<(Vec<f32>, Bleed)> {
    if take.is_empty() {
        return Err(Error::Invalid("nothing to clean".into()));
    }
    let n = take.len();
    // Bleed arrives somewhere: if the reference cannot be located in the
    // take, there is none worth the name, and nothing is touched. (Without
    // this check, a voice that happens to line up with the backing could be
    // taken for a little of it.)
    let Some(delay) = bulk_delay(take, reference, rate) else {
        return Ok((take.to_vec(), Bleed { share: 0.0, delay_secs: None }));
    };
    let delay = Some(delay);
    // A verified, sample-coherent loopback needs no spectral fitting.
    // Also covers short recordings with too little data for two halves.
    if let Some(lag) = delay {
        let start = lag.max(0) as usize;
        let offset = (-lag).max(0) as usize;
        let pairs = take.iter().skip(start).zip(reference.iter().skip(offset));
        let (mut xx, mut xy, mut yy) = (0.0f64,0.0f64,0.0f64);
        for (&x,&y) in pairs {
            let (x,y) = (x as f64,y as f64);
            xx += x*x;
            xy += x*y;
            yy += y*y;
        }
        let share = (xy*xy / (xx*yy + 1e-18)).min(1.0);
        // Direct digital returns can also contain a real singer. A
        // single gain is safer than fitting hundreds of frequency bins
        // when independent time windows agree on the same gain. Reject
        // room reflections by checking delayed residual correlations.
        let gain = xy / yy.max(1e-18);
        let direct = || {
            let n = take.len().saturating_sub(start).min(reference.len().saturating_sub(offset));
            let x = &take[start..start+n];
            let y = &reference[offset..offset+n];
            let block = (rate / 2).max(1) as usize;
            let mut good = 0;
            let mut active = 0;
            for (a,b) in x.chunks(block).zip(y.chunks(block)) {
                let energy = b.iter().map(|&s| (s as f64).powi(2)).sum::<f64>();
                if energy < yy * 0.0001 || a.len() < block/2 { continue; }
                let cov = a.iter().zip(b).map(|(&s,&r)| s as f64 * r as f64).sum::<f64>();
                active += 1;
                if (cov / energy - gain).abs() <= gain.abs() * 0.12 { good += 1; }
            }
            if active < 3 || good * 5 < active * 4 { return false; }
            for ms in [0.2,0.5,1.0,2.0,4.0,8.0,14.0,20.0,32.0] {
                let shift = (ms * rate as f64 / 1000.) as usize;
                let mut residual = 0.0;
                for i in (shift..n).step_by(4) {
                    residual += (x[i] as f64 - gain * y[i] as f64) * y[i-shift] as f64;
                }
                if residual.abs() * 4. > xy.abs() * 0.08 { return false; }
            }
            true
        };
        if yy > 1e-8 && gain.abs() <= 4.0 && (share > 0.9995 || (share > 0.025 && direct())) {
            let mut out = take.to_vec();
            for (s,&y) in out.iter_mut().skip(start).zip(reference.iter().skip(offset)) {
                *s -= (xy / yy) as f32 * y;
            }
            return Ok((out, Bleed { share: share as f32, delay_secs: Some(lag as f64 / rate as f64) }));
        }
    }
    // Leave the direct sound a little after the aligned reference, so it
    // falls inside the taps rather than before them.
    let shift = delay.unwrap_or(0) - (0.002 * rate as f64) as i64;
    let mut aligned = vec![0.0f32; n];
    for (i, a) in aligned.iter_mut().enumerate() {
        let j = i as i64 - shift;
        if j >= 0 && (j as usize) < reference.len() {
            *a = reference[j as usize];
        }
    }

    let size = if rate >= 32_000 { 2048 } else { 1024 };
    let hop = size / 4;
    let bins = size / 2 + 1;
    let mut planner = realfft::RealFftPlanner::<f32>::new();
    let fft = planner.plan_fft_forward(size);
    let ifft = planner.plan_fft_inverse(size);
    let window: Vec<f32> = (0..size).map(|i| 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / size as f32).cos()).collect();
    let pad = size - hop;
    let count = (n + pad) / hop + 1;

    // Visit every frame with the reference spectra around it (newest first:
    // one frame ahead, the frame itself, then earlier ones) and the take's.
    let each_frame = |visit: &mut dyn FnMut(usize, &VecDeque<Vec<Complex32>>, &mut [Complex32])| {
        let mut block = vec![0.0f32; size];
        let mut spectrum = |signal: &[f32], frame: usize, out: &mut [Complex32]| {
            for (i, b) in block.iter_mut().enumerate() {
                let at = (frame * hop + i) as i64 - pad as i64;
                *b = if at >= 0 && (at as usize) < n { signal[at as usize] * window[i] } else { 0.0 };
            }
            let _ = fft.process(&mut block, out);
        };
        let mut ring: VecDeque<Vec<Complex32>> = (0..TAPS).map(|_| vec![Complex32::default(); bins]).collect();
        spectrum(&aligned, 0, &mut ring[0]);
        let mut y = vec![Complex32::default(); bins];
        for frame in 0..count {
            let mut newest = ring.pop_back().unwrap();
            spectrum(&aligned, frame + 1, &mut newest);
            ring.push_front(newest);
            spectrum(take, frame, &mut y);
            visit(frame, &ring, &mut y);
        }
    };

    // The path, per band, by least squares on "take = taps * reference".
    // Done three times: first counting every frame alike, then twice more
    // counting each frame by how little was left over in that band last
    // time. A band where the voice is sounding leaves a lot over and so
    // hardly counts; the path is learnt from the moments the voice is not
    // in that band, and the voice cannot be mistaken for bleed.
    //
    // The take is also cut into alternating two-second stretches, and a
    // path learnt from each half on its own: what one half's path removes
    // from the other half is the check that the bleed is real.
    let stretch = ((2.0 * rate as f64) / hop as f64).ceil() as usize;
    let half = |frame: usize| (frame / stretch) % 2;
    let step = count.div_ceil(LEARNT_FRAMES);
    let mut halves = [vec![[Complex32::default(); TAPS]; bins], vec![[Complex32::default(); TAPS]; bins]];
    let mut path = Vec::new();
    let mut level = vec![0.0f32; bins];
    let fade = 10f32.powf(-6.0 * hop as f32 / rate as f32 / ROOM_SECS);
    let mut gain = vec![f32::INFINITY; bins];
    for round in 0..3 {
        // Frames overlap by three quarters: to find out where the voice
        // sounds every other one will do.
        let step = if round < 2 { 2 * step } else { step };
        let mut sums = [Sums::new(bins), Sums::new(bins)];
        let mut power = vec![0.0f64; bins];
        let mut weight = vec![1.0f32; bins];
        each_frame(&mut |frame, x, y| {
            if frame % step != 0 { return; }
            let h = half(frame);
            for k in 0..bins {
                power[k] += y[k].norm_sqr() as f64;
                if round > 0 {
                    let e = (0..TAPS).fold(y[k], |e, a| e - halves[h][k][a] * x[a][k]);
                    weight[k] = 1.0 / (e.norm_sqr() + level[k]);
                }
            }
            sums[h].add(x, y, &weight);
        });
        // Floor of the weights: a hundredth of the band's average power.
        level = power.iter().map(|p| (p / count.div_ceil(step) as f64 * 1e-2) as f32 + 1e-18).collect();
        halves = [sums[0].path(&gain, fade), sums[1].path(&gain, fade)];
        if round == 2 {
            let [mut all, other] = sums;
            all.join(&other);
            path = all.path(&gain, fade);
        }
        gain = (0..bins).map(|k| halves.iter().flat_map(|h| h[k]).map(|h| h.norm_sqr()).sum::<f32>() / 2.0).collect();
    }

    // Subtract and put the signal back together.
    let mut out = vec![0.0f32; n + size];
    // Power before; after the subtraction; and after subtracting with the
    // path learnt from the other half of the take.
    let (mut before, mut after, mut checked) = (0.0f64, 0.0f64, 0.0f64);
    let mut seen = [false; 2];
    let mut block = vec![0.0f32; size];
    each_frame(&mut |frame, x, y| {
        let h = half(frame);
        seen[h] = true;
        for k in 0..bins {
            before += y[k].norm_sqr() as f64;
            let (mut e, mut other) = (y[k], y[k]);
            for a in 0..TAPS {
                e -= path[k][a] * x[a][k];
                other -= halves[1 - h][k][a] * x[a][k];
            }
            after += e.norm_sqr() as f64;
            checked += other.norm_sqr() as f64;
            // What the subtraction leaves of the bleed is small but, in the
            // gaps between phrases, is all there is. Turn a band down by as
            // much as it could be residue: taken to be up to a fiftieth of
            // the bleed estimated there.
            let residue = RESIDUE * (y[k] - e).norm_sqr();
            let kept = e.norm_sqr();
            if kept + residue > 0.0 {
                e *= kept / (kept + residue);
            }
            y[k] = e;
        }
        y[0].im = 0.0;
        y[bins - 1].im = 0.0;
        if ifft.process(y, &mut block).is_err() {
            return;
        }
        for (i, b) in block.iter().enumerate() {
            let at = (frame * hop + i) as i64 - pad as i64;
            if at >= 0 && (at as usize) < n {
                out[at as usize] += b * window[i];
            }
        }
    });
    if before <= 0.0 {
        return Ok((take.to_vec(), Bleed { share: 0.0, delay_secs: None }));
    }
    // Bleed is still removed by a path learnt elsewhere in the take (less
    // completely when the take is noisy, since each half has less to learn
    // from); a chance resemblance between voice and backing is not, and
    // such a path makes the other half worse, not better. Only bleed that
    // passes this check is believed.
    let fitted = (1.0 - after / before).max(0.0);
    let confirmed = 1.0 - checked / before;
    if !(seen[0] && seen[1]) || confirmed < 0.3 * fitted {
        return Ok((take.to_vec(), Bleed { share: 0.0, delay_secs: None }));
    }
    // Hann squared at a quarter-window hop sums to 1.5; the inverse
    // transform is unnormalised.
    let scale = 1.0 / (1.5 * size as f32);
    out.truncate(n);
    out.iter_mut().for_each(|s| *s *= scale);
    Ok((out, Bleed { share: fitted.min(1.0) as f32, delay_secs: delay.map(|d| d as f64 / rate as f64) }))
}

/// As many bands are added up at a time as the nearest cache holds.
const MANY: usize = 64;

/// What least squares needs to know of the frames seen, for every band: how
/// the taps go with each other and with the take. Bands lie side by side, so
/// that many of them are added up at a time.
struct Sums {
    bins: usize,
    /// Real and imaginary parts, band after band for each pair of taps
    /// `(a, b)` with `a <= b`, and then for each tap with the take.
    parts: Vec<[Vec<f32>; 2]>,
    /// The taps and the take of the frame being added.
    frame: Vec<[Vec<f32>; 2]>,
}

impl Sums {
    fn new(bins: usize) -> Self {
        let zeros = |n: usize| (0..n).map(|_| [vec![0.0; bins], vec![0.0; bins]]).collect::<Vec<_>>();
        Self { bins, parts: zeros(TAPS * (TAPS + 1) / 2 + TAPS), frame: zeros(TAPS + 1) }
    }

    fn add(&mut self, x: &VecDeque<Vec<Complex32>>, y: &[Complex32], weight: &[f32]) {
        for (to, from) in self.frame.iter_mut().zip(x.iter().map(Vec::as_slice).chain([y])) {
            let [re, im] = to;
            for ((re, im), z) in re.iter_mut().zip(im).zip(from) { (*re, *im) = (z.re, z.im); }
        }
        let mut weighted = [[0.0f32; MANY]; 2];
        for from in (0..self.bins).step_by(MANY) {
            let range = from..(from + MANY).min(self.bins);
            let mut at = 0;
            let (pairs, takes) = self.parts.split_at_mut(TAPS * (TAPS + 1) / 2);
            for a in 0..TAPS {
                let [re, im] = &self.frame[a];
                for (k, w) in range.clone().zip(&weight[range.clone()]) {
                    (weighted[0][k - from], weighted[1][k - from]) = (w * re[k], w * im[k]);
                }
                for b in a..=TAPS {
                    let sum = if b < TAPS { at += 1; &mut pairs[at - 1] } else { &mut takes[a] };
                    add_products(sum, &weighted, &self.frame[b], range.clone());
                }
            }
        }
    }

    fn join(&mut self, other: &Self) {
        for (sum, more) in self.parts.iter_mut().flatten().zip(other.parts.iter().flatten()) {
            sum.iter_mut().zip(more).for_each(|(s, m)| *s += m);
        }
    }

    /// The taps of every band that fit best. Expected (see [`CAUTION`]) is a
    /// room that dies away by `fade` from tap to tap in a band of this `gain`.
    fn path(&self, gain: &[f32], fade: f32) -> Vec<[Complex32; TAPS]> {
        (0..self.bins).map(|k| {
            let part = |[re, im]: &[Vec<f32>; 2]| Complex64::new(re[k] as f64, im[k] as f64);
            let mut m = [[Complex64::default(); TAPS]; TAPS];
            let mut at = 0;
            for a in 0..TAPS {
                for b in a..TAPS {
                    m[a][b] = part(&self.parts[at]);
                    m[b][a] = m[a][b].conj();
                    at += 1;
                }
            }
            // A little loading keeps bands the reference barely reaches from
            // producing wild taps.
            let load = (0..TAPS).map(|a| m[a][a].re).sum::<f64>() / TAPS as f64 * 1e-4 + 1e-30;
            for (a, row) in m.iter_mut().enumerate() {
                row[a] += load + CAUTION / (gain[k] * fade.powi(a.saturating_sub(1) as i32)).max(1e-30) as f64;
            }
            let h = solve(m, std::array::from_fn(|a| part(&self.parts[at + a])));
            std::array::from_fn(|a| Complex32::new(h[a].re as f32, h[a].im as f32))
        }).collect()
    }
}

/// Add the products of `a`, conjugate, and the bands `range` of `b`.
fn add_products(sum: &mut [Vec<f32>; 2], a: &[[f32; MANY]; 2], b: &[Vec<f32>; 2], range: std::ops::Range<usize>) {
    let n = range.len();
    let [sum_re, sum_im] = sum;
    let (sum_re, sum_im) = (&mut sum_re[range.clone()][..n], &mut sum_im[range.clone()][..n]);
    let (a_re, a_im, b_re, b_im) = (&a[0][..n], &a[1][..n], &b[0][range.clone()][..n], &b[1][range][..n]);
    for i in 0..n {
        sum_re[i] += a_re[i] * b_re[i] + a_im[i] * b_im[i];
        sum_im[i] += a_re[i] * b_im[i] - a_im[i] * b_re[i];
    }
}

/// Solve a small complex system by elimination with pivoting.
fn solve(mut m: [[Complex64; TAPS]; TAPS], mut v: [Complex64; TAPS]) -> [Complex64; TAPS] {
    for col in 0..TAPS {
        let pivot = (col..TAPS).max_by(|a, b| m[*a][col].norm_sqr().total_cmp(&m[*b][col].norm_sqr())).unwrap();
        m.swap(col, pivot);
        v.swap(col, pivot);
        if m[col][col].norm_sqr() < 1e-300 {
            return [Complex64::default(); TAPS];
        }
        for row in col + 1..TAPS {
            let f = m[row][col] / m[col][col];
            for c in col..TAPS {
                let t = m[col][c];
                m[row][c] -= f * t;
            }
            let t = v[col];
            v[row] -= f * t;
        }
    }
    let mut x = [Complex64::default(); TAPS];
    for row in (0..TAPS).rev() {
        let mut s = v[row];
        for c in row + 1..TAPS {
            s -= m[row][c] * x[c];
        }
        x[row] = s / m[row][row];
    }
    x
}

/// Where the reference arrives in the take, in samples (positive = later);
/// `None` when nothing stands out.
///
/// The cross-spectrum of the two is averaged over the whole take first, so
/// that in each frequency the voice, which bears no fixed relation to the
/// reference, averages away and the bleed, which does, adds up. Each
/// frequency then counts by how consistent that relation was (its
/// coherence), and the result is turned back into a function of delay: a
/// sharp peak at the arrival.
fn bulk_delay(take: &[f32], reference: &[f32], rate: u32) -> Option<i64> {
    let usable = take.len().min(reference.len());
    let early = (EARLIEST_SECS * rate as f64) as usize;
    let late = (LATEST_SECS * rate as f64) as usize;
    // No rate, or one too low to hold a block: nothing can be measured
    // (and the block size below would be nothing to divide by).
    if late < 4 || usable < rate as usize / 2 {
        return None;
    }
    let size = (late * 5 / 2).next_power_of_two();
    let hop = size / 4;
    let mut planner = realfft::RealFftPlanner::<f32>::new();
    let fft = planner.plan_fft_forward(size);
    let ifft = planner.plan_fft_inverse(size);
    let window: Vec<f32> = (0..size).map(|i| 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / size as f32).cos()).collect();
    let (mut a, mut b) = (vec![0.0f32; size], vec![0.0f32; size]);
    let (mut sa, mut sb) = (fft.make_output_vec(), fft.make_output_vec());
    let mut cross = vec![Complex64::default(); sa.len()];
    let (mut power_a, mut power_b) = (vec![0.0f64; sa.len()], vec![0.0f64; sa.len()]);
    // At most a few hundred frames, spread over the take.
    let frames = usable / hop + 1;
    let step = (frames / 400).max(1);
    for frame in (0..frames).step_by(step) {
        let start = frame * hop;
        for i in 0..size {
            let at = start + i;
            a[i] = if at < reference.len() { reference[at] * window[i] } else { 0.0 };
            b[i] = if at < take.len() { take[at] * window[i] } else { 0.0 };
        }
        if fft.process(&mut a, &mut sa).is_err() || fft.process(&mut b, &mut sb).is_err() {
            return None;
        }
        for k in 0..sa.len() {
            let (x, y) = (Complex64::new(sa[k].re as f64, sa[k].im as f64), Complex64::new(sb[k].re as f64, sb[k].im as f64));
            cross[k] += x.conj() * y;
            power_a[k] += x.norm_sqr();
            power_b[k] += y.norm_sqr();
        }
    }
    let floor = power_a.iter().sum::<f64>() / power_a.len() as f64 * 1e-4;
    for k in 0..sa.len() {
        let c = if power_a[k] > floor && power_b[k] > 0.0 { cross[k] / (power_a[k] * power_b[k]).sqrt() } else { Complex64::default() };
        sa[k] = Complex32::new(c.re as f32, c.im as f32);
    }
    let last = sa.len() - 1;
    sa[0].im = 0.0;
    sa[last].im = 0.0;
    if ifft.process(&mut sa, &mut a).is_err() {
        return None;
    }
    let at = |lag: i64| a[lag.rem_euclid(size as i64) as usize].abs() as f64;
    let lags = -(early as i64)..=late as i64;
    let best = lags.clone().max_by(|x, y| at(*x).total_cmp(&at(*y)))?;
    // The level everything else sits at: the median, which the arrival
    // and its reflections do not move.
    let mut all: Vec<f64> = lags.map(at).collect();
    all.sort_by(f64::total_cmp);
    let typical = all[all.len() / 2].max(1e-30);
    // Measured on test material: a real arrival, even 20 dB under the
    // voice, stands 40 to 300 times above that level; two unrelated pieces
    // of music in the same key reach about 9.
    (at(best) > 20.0 * typical).then_some(best)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::TAU;

    const RATE: u32 = 44_100;

    fn random(seed: &mut u32) -> f32 {
        *seed ^= *seed << 13;
        *seed ^= *seed >> 17;
        *seed ^= *seed << 5;
        *seed as f32 / u32::MAX as f32
    }

    /// Notes with harmonics, each `len` seconds, pitches drawn from `scale`.
    fn notes(secs: f32, len: f32, scale: &[f32], decay: f32, seed: u32) -> Vec<f32> {
        let mut seed = seed;
        let n = (secs * RATE as f32) as usize;
        let per = (len * RATE as f32) as usize;
        let mut out = vec![0.0f32; n];
        let mut start = 0;
        while start < n {
            let hz = 440.0 * 2f32.powf((scale[(random(&mut seed) * scale.len() as f32) as usize % scale.len()] - 69.0) / 12.0);
            let phase = random(&mut seed) * TAU;
            for i in 0..per.min(n - start) {
                let t = i as f32 / RATE as f32;
                let fade = (t / 0.01).min(1.0) * ((len - t) / 0.03).clamp(0.0, 1.0) * (-decay * t).exp();
                out[start + i] += fade * (1..=6).map(|k| (TAU * hz * k as f32 * t + phase * k as f32).sin() / k as f32).sum::<f32>() * 0.2;
            }
            start += per;
        }
        out
    }

    /// Loudspeaker to microphone: a delay, a thin low end, a few reflections.
    fn through_room(x: &[f32], delay_ms: f32) -> Vec<f32> {
        let mut y = vec![0.0f32; x.len()];
        for (ms, level) in [(0.0f32, 1.0f32), (3.1, -0.4), (7.3, 0.3), (12.9, 0.22), (21.0, -0.15), (33.0, 0.1)] {
            let d = ((delay_ms + ms) / 1000.0 * RATE as f32) as usize;
            for i in d..x.len() {
                y[i] += level * x[i - d];
            }
        }
        let a = 1.0 / (1.0 + TAU * 150.0 / RATE as f32);
        let (mut x1, mut y1) = (0.0f32, 0.0f32);
        for s in y.iter_mut() {
            let v = a * (y1 + *s - x1);
            x1 = *s;
            y1 = v;
            *s = v;
        }
        y
    }

    fn power(x: &[f32]) -> f64 {
        x.iter().map(|s| (*s as f64) * (*s as f64)).sum::<f64>() / x.len() as f64
    }

    fn db(ratio: f64) -> f64 {
        10.0 * ratio.max(1e-30).log10()
    }

    #[test]
    fn bleed_is_found_and_taken_out_and_the_voice_is_left() {
        let voice = notes(12.0, 0.45, &[57.0, 59.0, 60.0, 62.0, 64.0, 65.0, 67.0], 0.5, 7);
        let backing = notes(12.0, 0.2, &[36.0, 43.0, 48.0, 52.0, 55.0, 60.0, 64.0, 67.0, 72.0], 6.0, 99);
        for (level_db, delay_ms) in [(-10.0f32, 14.0f32), (-20.0, 4.0), (-3.0, 90.0)] {
            let mut leak = through_room(&backing, delay_ms);
            let gain = (power(&voice) / power(&leak)).sqrt() as f32 * 10f32.powf(level_db / 20.0);
            leak.iter_mut().for_each(|s| *s *= gain);
            let take: Vec<f32> = voice.iter().zip(&leak).map(|(v, l)| v + l).collect();
            let (clean, found) = remove_bleed(&take, &backing, RATE).unwrap();
            assert_eq!(clean.len(), take.len());
            // The level reported is about the level that was mixed in.
            assert!((found.level_db() - level_db).abs() < 2.0, "bleed at {level_db} dB reported as {:.1} dB", found.level_db());
            let delay = found.delay_secs.expect("the arrival is found") * 1000.0;
            assert!((delay - delay_ms as f64).abs() < 1.0, "delay {delay_ms} ms found as {delay:.1} ms");
            // What is left that is not the voice is far below what leaked in.
            let wrong: Vec<f32> = clean.iter().zip(&voice).map(|(c, v)| c - v).collect();
            let removed = db(power(&leak) / power(&wrong));
            println!("bleed {level_db} dB, {delay_ms} ms: found {:.1} dB at {delay:.1} ms; reduced by {removed:.1} dB", found.level_db());
            assert!(removed > 20.0, "bleed at {level_db} dB only reduced by {removed:.1} dB");
        }
    }

    /// Loudspeakers across a living room: more of what arrives has been
    /// round the room, for 0.45 s, than came straight.
    fn through_living_room(x: &[f32]) -> Vec<f32> {
        let mut seed = 77;
        let mut path: Vec<f32> = (0..RATE as usize * 45 / 100)
            .map(|i| (random(&mut seed) - 0.5) * 10f32.powf(-3.0 * i as f32 / RATE as f32 / 0.45)).collect();
        let round = power(&path).sqrt() as f32 * (path.len() as f32).sqrt();
        path.iter_mut().for_each(|h| *h *= 1.2 / round);
        path[0] = 1.0;
        let size = (x.len() + path.len()).next_power_of_two();
        let mut planner = realfft::RealFftPlanner::<f32>::new();
        let (fft, ifft) = (planner.plan_fft_forward(size), planner.plan_fft_inverse(size));
        let spectrum = |signal: &[f32]| {
            let (mut padded, mut out) = (vec![0.0; size], fft.make_output_vec());
            padded[..signal.len()].copy_from_slice(signal);
            fft.process(&mut padded, &mut out).unwrap();
            out
        };
        let mut product: Vec<Complex32> = spectrum(x).iter().zip(spectrum(&path)).map(|(a, b)| a * b / size as f32).collect();
        let mut out = vec![0.0; size];
        ifft.process(&mut product, &mut out).unwrap();
        let delay = RATE as usize * 18 / 1000;
        (0..x.len()).map(|i| if i < delay { 0.0 } else { out[i - delay] }).collect()
    }

    #[test]
    fn what_a_room_holds_of_the_playback_is_taken_out_too() {
        let voice = notes(20.0, 0.45, &[57.0, 59.0, 60.0, 62.0, 64.0, 65.0, 67.0], 0.5, 7);
        // Held notes, as the original's voice in the playback has them.
        let played: Vec<f32> = notes(20.0, 0.2, &[36.0, 43.0, 48.0, 52.0, 55.0, 60.0, 64.0, 67.0, 72.0], 6.0, 99).iter()
            .zip(notes(20.0, 0.5, &[60.0, 62.0, 64.0, 65.0, 67.0], 0.3, 5)).map(|(a, b)| a + b).collect();
        let mut leak = through_living_room(&played);
        // The voice is 10 dB softer than the loudspeakers, or silent.
        let gain = (10.0 * power(&voice) / power(&leak)).sqrt() as f32;
        leak.iter_mut().for_each(|s| *s *= gain);
        for (sung, least) in [(1.0f32, 18.0), (0.0, 22.0)] {
            let take: Vec<f32> = leak.iter().zip(&voice).map(|(l, v)| l + sung * v).collect();
            let (clean, _) = remove_bleed(&take, &played, RATE).unwrap();
            let wrong: Vec<f32> = clean.iter().zip(&voice).map(|(c, v)| c - sung * v).collect();
            let removed = db(power(&leak) / power(&wrong));
            println!("a voice at {sung}: {removed:.1} dB of the room taken out");
            assert!(removed > least, "a voice at {sung}: only {removed:.1} dB taken out");
        }
    }

    #[test]
    fn a_take_without_bleed_is_left_as_it_was() {
        let voice = notes(10.0, 0.45, &[57.0, 59.0, 60.0, 62.0, 64.0, 65.0, 67.0], 0.5, 7);
        let backing = notes(10.0, 0.2, &[36.0, 43.0, 48.0, 52.0, 55.0, 60.0, 64.0, 67.0, 72.0], 6.0, 99);
        let (clean, found) = remove_bleed(&voice, &backing, RATE).unwrap();
        assert!(found.share < 0.01 && found.delay_secs.is_none(), "found {found:?} in a take that had no bleed");
        let wrong: Vec<f32> = clean.iter().zip(&voice).map(|(c, v)| c - v).collect();
        let change = db(power(&wrong) / power(&voice));
        println!("no bleed: reported share {:.4}, change to the voice {change:.1} dB", found.share);
        assert!(change < -25.0, "voice changed by {change:.1} dB");
        // Silence in, silence out; nothing to divide by.
        let (clean, found) = remove_bleed(&vec![0.0; 30_000], &backing, RATE).unwrap();
        assert!(clean.iter().all(|s| *s == 0.0) && found.share == 0.0);
        assert!(remove_bleed(&[], &backing, RATE).is_err());
    }
}
