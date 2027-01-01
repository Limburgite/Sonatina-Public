//! Channel layout conversion.

const C: f32 = std::f32::consts::FRAC_1_SQRT_2;

/// Convert interleaved audio with `channels` channels to interleaved stereo,
/// appending to `out`.
///
/// * mono: duplicated to both sides at unity.
/// * stereo: passed through.
/// * 5.1 / 7.1 in the usual L R C LFE ... order: ITU-R BS.775 style downmix
///   (centre and surrounds at -3 dB, LFE dropped), so a centre-channel vocal
///   is not lost.
/// * anything else: first two channels, which is the least-wrong guess for
///   unlabeled multichannel audio. Callers surface the channel count so the
///   user can see this happened.
pub fn to_stereo(input: &[f32], channels: usize, out: &mut Vec<f32>) {
    match channels {
        0 => {}
        1 => {
            for &s in input {
                out.push(s);
                out.push(s);
            }
        }
        2 => out.extend_from_slice(input),
        6 => {
            for f in input.chunks_exact(6) {
                out.push(f[0] + C * f[2] + C * f[4]);
                out.push(f[1] + C * f[2] + C * f[5]);
            }
        }
        8 => {
            for f in input.chunks_exact(8) {
                out.push(f[0] + C * f[2] + C * f[4] + C * f[6]);
                out.push(f[1] + C * f[2] + C * f[5] + C * f[7]);
            }
        }
        n => {
            for f in input.chunks_exact(n) {
                out.push(f[0]);
                out.push(f[1]);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mono_and_stereo() {
        let mut out = Vec::new();
        to_stereo(&[0.5, -0.25], 1, &mut out);
        assert_eq!(out, [0.5, 0.5, -0.25, -0.25]);
        out.clear();
        to_stereo(&[0.1, 0.2, 0.3, 0.4], 2, &mut out);
        assert_eq!(out, [0.1, 0.2, 0.3, 0.4]);
    }

    #[test]
    fn surround_keeps_the_centre_channel() {
        let mut out = Vec::new();
        // Only the centre channel carries signal (a typical film/concert vocal).
        to_stereo(&[0.0, 0.0, 1.0, 0.0, 0.0, 0.0], 6, &mut out);
        assert!((out[0] - C).abs() < 1e-6 && (out[1] - C).abs() < 1e-6);
    }
}
