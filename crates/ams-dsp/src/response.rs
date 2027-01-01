//! What a path makes of a known sound: its impulse response, from the sound
//! that was sent and what came back. Shows the delay, every repetition and
//! the sign, also where the sound itself is long.

use realfft::RealFftPlanner;

/// `sent` as heard in `heard`: the value at sample n is what comes back n
/// samples after the start of `heard`, an exact copy counting as 1. Only
/// the frequencies between `low` and `high` (Hz) count.
pub fn response(heard: &[f32], sent: &[f32], rate: u32, low: f64, high: f64) -> Vec<f32> {
    if heard.is_empty() || !sent.iter().any(|x| *x != 0.0) { return vec![0.0; heard.len()]; }
    let size = (heard.len() + sent.len()).next_power_of_two();
    let mut planner = RealFftPlanner::<f32>::new();
    let (there, back) = (planner.plan_fft_forward(size), planner.plan_fft_inverse(size));
    let spectrum = |x: &[f32]| {
        let mut block = vec![0.0; size];
        block[..x.len()].copy_from_slice(x);
        let mut out = there.make_output_vec();
        let _ = there.process(&mut block, &mut out);
        out
    };
    let (mut y, s) = (spectrum(heard), spectrum(sent));
    let hz = rate as f64 / size as f64;
    // Soft edges, a third of an octave wide.
    let edge = |x: f64| (0.5 - 0.5 * (x.clamp(0.0, 1.0) * std::f64::consts::PI).cos()) as f32;
    let weight = |i: usize| {
        let f = i as f64 * hz;
        if f <= 0.0 { 0.0 } else { edge((f / low).log2() * 3.0) * edge((high / f).log2() * 3.0) }
    };
    let (power, share) = s.iter().enumerate().fold((0.0f64, 0.0f64), |(p, w), (i, v)| (p + (weight(i) * v.norm_sqr()) as f64, w + weight(i) as f64));
    // Where the sound has little nothing can be told, and noise is not to grow.
    let least = (0.03 * power / share.max(1e-9)) as f32;
    let mut whole = 0.0f64;
    for (i, (y, s)) in y.iter_mut().zip(&s).enumerate() {
        let g = weight(i) / (s.norm_sqr() + least);
        whole += (g * s.norm_sqr()) as f64;
        *y = *y * s.conj() * g;
    }
    y[0].im = 0.0;
    if let Some(last) = y.last_mut() { last.im = 0.0; }
    let mut out = vec![0.0; size];
    let _ = back.process(&mut y, &mut out);
    let scale = (0.5 / whole.max(1e-12)) as f32;
    out.truncate(heard.len());
    out.iter_mut().for_each(|v| *v *= scale);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_copy_and_its_echo_are_found_with_their_level_and_sign() {
        let rate = 48_000;
        let sent: Vec<f32> = (0..9_600).map(|i| { let t = i as f64 / rate as f64; ((std::f64::consts::TAU * (200.0 * t + 0.5 * 25_000.0 * t * t)).sin() * (std::f64::consts::PI * t / 0.2).sin()) as f32 }).collect();
        let mut heard = vec![0.0f32; 48_000];
        for (i, x) in sent.iter().enumerate() {
            heard[i + 1_000] += 0.5 * x;
            heard[i + 2_500] -= 0.1 * x;
        }
        let h = response(&heard, &sent, rate, 150.0, 6_000.0);
        assert!((h[1_000] - 0.5).abs() < 0.03, "{}", h[1_000]);
        assert!((h[2_500] + 0.1).abs() < 0.03, "{}", h[2_500]);
        let rest = h.iter().enumerate().filter(|(i, _)| i.abs_diff(1_000) > 200 && i.abs_diff(2_500) > 200).map(|(_, v)| v.abs()).fold(0.0, f32::max);
        assert!(rest < 0.03, "{rest}");
    }
}
