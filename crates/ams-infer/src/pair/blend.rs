//! Small, streaming time-frequency ensemble. Both channels use the same
//! weights so a disagreement never moves a singer across the stereo image.
use super::fourier::{Fourier,HOP};
use super::pcm::{Pcm,RATE};
use ams_core::Result;
use realfft::num_complex::Complex32;

const N:usize=4096;
const BINS:usize=N/2+1;
pub(super) const PIECE:usize=32*HOP;
const LEN:usize=PIECE+2*(N-HOP);

pub(super) struct Blend {
    transform: Fourier,
    // Two inputs and one overlap-add output. Channels are planar.
    a:Vec<f32>, b:Vec<f32>, out:Vec<f32>,
    spec:[Vec<Complex32>;4],
    weights:Vec<f32>,
    cumulative:Vec<(f64,f64)>,
}
impl Blend {
    pub fn new()->Self {
        Self {
            transform:Fourier::new(N),
            a:vec![0.;2*LEN], b:vec![0.;2*LEN], out:vec![0.;2*LEN],
            spec:std::array::from_fn(|_| vec![Complex32::default();BINS]),
            weights:vec![0.;BINS], cumulative:vec![(0.,0.);BINS+1],
        }
    }

    /// Read only the context needed on each side. Every block uses the same
    /// absolute FFT grid. Nothing can jump when a decoder sends a short block.
    pub fn read(&mut self, first:&mut Pcm, second:&mut Pcm, at:usize, output:&mut [i16], gate:&super::gate::Window)->Result<()> {
        debug_assert!(at.is_multiple_of(HOP));
        debug_assert!(output.len()<=2*PIECE);
        let origin=at as i64-(N-HOP) as i64;
        first.read_apart(origin,&mut self.a)?;
        second.read_apart(origin,&mut self.b)?;
        self.out.fill(0.);
        for start in (0..output.len()/2+N-HOP).step_by(HOP) {
            for (i,s) in self.spec.iter_mut().enumerate() {
                let samples=if i<2 { &self.a } else { &self.b };
                let x=start+(i%2)*LEN;
                s.copy_from_slice(self.transform.spectrum(&samples[x..x+N])?);
            }
            let [al,ar,bl,br]=&self.spec;
            // Average energy across both channels and five neighbouring bins
            // (~54 Hz). Independent bin decisions produce audible speckle.
            let sums=&mut self.cumulative;
            for k in 0..BINS {
                sums[k+1]=(sums[k].0+(al[k].norm_sqr()+ar[k].norm_sqr()) as f64,
                           sums[k].1+(bl[k].norm_sqr()+br[k].norm_sqr()) as f64);
            }
            let frame=(at+start+HOP).saturating_sub(N/2);
            let preserve=super::gate::between(&gate.preserve,frame);
            let fuller=super::gate::between(&gate.toward_second,frame);
            for (k,w) in self.weights.iter_mut().enumerate() {
                let left=sums[k.saturating_sub(2)];
                let right=sums[(k+3).min(BINS)];
                let a=right.0-left.0;
                let b=right.1-left.1;
                // Trust the cleaner high-resolution estimate most when both
                // agree. Reduce it when it alone has found a loud instrument.
                let blend=(0.76+0.32*((a-b)/(a+b+1e-12)) as f32).clamp(0.05,0.95);
                // The second network already doubles the top band.
                let upper=((k as f32*RATE as f32/N as f32-10600.)/400.).clamp(0.,1.);
                let blend=blend+(fuller-blend)*preserve;
                *w=blend+(0.5-blend)*upper;
            }
            for ch in 0..2 {
                let lo=start+ch*LEN;
                let (a,b,w)=(&self.spec[ch],&self.spec[ch+2],&self.weights);
                self.transform.add_sound(|s| {
                    for k in 0..BINS { s[k]=a[k]+(b[k]-a[k])*w[k]; }
                },&mut self.out[lo..lo+N])?;
            }
        }
        for (i,f) in output.chunks_exact_mut(2).enumerate() {
            let factor=super::gate::between(&gate.gain,at+i)*32768.;
            f[0]=(self.out[i+N-HOP]*factor).round() as i16;
            f[1]=(self.out[i+N-HOP+LEN]*factor).round() as i16;
        }
        Ok(())
    }
}
