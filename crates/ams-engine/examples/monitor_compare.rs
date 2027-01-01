//! Render a synthetic headphone comparison. Does not open any audio device.
//! cargo run --locked --offline -p ams-engine --example monitor_compare -- demo.wav
#[path = "../src/deck/live_tune.rs"]
#[allow(dead_code, unused_imports)]
mod live_tune;

use ams_dsp::pitch::{HOP_SECS, PitchStream, PitchTrack, track_pitch};
use live_tune::{Guide, MonitorStyle, Tuner};
use std::f64::consts::TAU;

const RATE: u32 = 48_000;
const BLOCK: usize = 480;
const SECS: usize = 5;

fn phrase() -> Vec<f32> {
    let mut phase = 0.;
    let mut samples = Vec::new();
    for i in 0..RATE as usize * SECS {
        let t = i as f64 / RATE as f64;
        let beat = t.floor() as usize;
        let dt = t.fract();
        let base = [0., 200., 300., 200., 0.][beat];
        let offset = [28., -30., 22., -25., 60.][beat];
        let bend = if beat == 2 { -85. * (1.-dt/0.18).max(0.) } else { 0. };
        let vib = if beat == 0 || beat == 2 { 24. * (TAU * 5.5 * dt).sin() } else { 0. };
        let hz = 220. * ((base+offset+bend+vib)/1200.).exp2();
        phase += TAU * hz / RATE as f64;
        let env = (dt/0.045).min(1.) * ((0.95-dt)/0.08).clamp(0.,1.);
        let wave = 0.24*phase.sin() + 0.14*(2.*phase).sin() + 0.10*(3.*phase).sin()
            + 0.03*(4.*phase).sin() + 0.04*(5.*phase).sin() + 0.02*(7.*phase).sin();
        samples.push((env * wave) as f32);
    }
    samples
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::args_os().nth(1).ok_or("Pass a new .wav file path")?;
    let file = std::fs::OpenOptions::new().create_new(true).write(true).open(path)?;
    let spec = hound::WavSpec {
        channels: 1, sample_rate: RATE, bits_per_sample: 16, sample_format: hound::SampleFormat::Int,
    };
    let mut wav = hound::WavWriter::new(std::io::BufWriter::new(file), spec)?;
    let raw = phrase();
    let melody = PitchTrack {
        hop_secs: HOP_SECS, offset_secs: 0.,
        midi: [57.,59.,60.,59.,57.].into_iter().flat_map(|x| [x;100]).collect(),
        confidence: vec![1.;500],
    };
    let guide = Guide::from_track(&melody, 0);
    for (style, amount) in [(MonitorStyle::Natural,0.), (MonitorStyle::Natural,0.75),
                            (MonitorStyle::Tight,0.75), (MonitorStyle::Guide,0.75)] {
        let mut detector = PitchStream::new(RATE, HOP_SECS)?;
        let mut tuning = Tuner::new(RATE);
        let mut voice = Vec::new();
        let mut frames = Vec::new();
        let mut stamp = 0;
        for (i, block) in raw.chunks_exact(BLOCK).enumerate() {
            frames.clear();
            detector.push(block, &mut frames);
            if let Some(frame) = frames.last() {
                let f0 = if frame.confidence>=0.75 && frame.rms>=0.0015 { frame.f0 } else { 0. };
                stamp = ((i as u64 + 1)<<32) | f0.to_bits() as u64;
            }
            tuning.plan(stamp, amount, BLOCK, style, guide.at(i as f64 * HOP_SECS - 0.025));
            voice.extend(block.iter().map(|&x| tuning.process(x)));
        }
        let mut last = track_pitch(&voice[4*RATE as usize..],RATE,HOP_SECS)?.midi;
        last.retain(|v| *v>0.);
        last.sort_by(f32::total_cmp);
        let cents = (last[last.len()/2]-57.)*100.;
        println!("{style:?} {amount:.2} final note {cents:+.1} cents");
        let target = if amount==0. {60.} else if style==MonitorStyle::Guide {15.} else {90.};
        assert!((cents-target).abs()<3.);
        for (i,x) in voice.iter().enumerate() {
            let time = i as f64 / RATE as f64;
            let env = (time/0.03).min(1.) * ((5.-time)/0.04).min(1.);
            // A quiet fixed A2 drone gives the same tuning reference in all four passes.
            let mixed = *x + (0.10*env*(TAU*110.*time).sin()) as f32;
            assert!(mixed.abs()<1.);
            wav.write_sample((mixed*32767.) as i16)?;
        }
        for _ in 0..RATE/2 { wav.write_sample(0i16)?; }
    }
    wav.finalize()?;
    Ok(())
}
