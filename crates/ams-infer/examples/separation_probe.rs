//! The separation model behind a pipe, for measuring it from a script:
//! standard input is a series of requests, standard output their results,
//! both raw little-endian `f32`. Everything readable goes to standard error.
//!
//! A request is a line of JSON followed by its samples:
//! `{"op":"segment"}` runs the network on one planar stereo segment and
//! answers with `[source][channel][sample]`; `{"op":"track","rate":48000,
//! "channels":2,"frames":N,"pair":true}` runs the whole procedure the app
//! uses and answers with one JSON line and the interleaved stems.
//!
//! Needs `AMS_TEST_MODEL` and `AMS_ONNXRUNTIME`; `PROBE_THREADS` sets the
//! number of threads (0 = what the app uses).

use ams_core::AudioBuffer;
use ams_infer::{Device, ModelPackage, Separator};
use std::io::{BufRead, Read, Write};
use std::path::Path;

fn samples(input: &mut impl Read, count: usize) -> Vec<f32> {
    let mut bytes = vec![0u8; count * 4];
    input.read_exact(&mut bytes).expect("samples");
    bytes.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect()
}

fn send(output: &mut impl Write, samples: &[f32]) {
    let bytes: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
    output.write_all(&bytes).expect("send");
}

fn main() {
    let dir = std::env::var_os("AMS_TEST_MODEL").expect("AMS_TEST_MODEL");
    let threads = std::env::var("PROBE_THREADS").ok().and_then(|t| t.parse().ok()).unwrap_or(0);
    let package = ModelPackage::open(Path::new(&dir)).expect("model package");
    let mut separator = Separator::load(&package, Device::Cpu, threads).expect("model");
    let segment = separator.segment_samples();
    let (stdin, stdout) = (std::io::stdin(), std::io::stdout());
    let (mut input, mut output) = (stdin.lock(), stdout.lock());
    let mut line = String::new();
    while input.read_line(&mut line).expect("request") > 0 {
        let request: serde_json::Value = serde_json::from_str(&line).expect("request");
        line.clear();
        if request["op"] == "segment" {
            let mix = samples(&mut input, 2 * segment);
            let out = separator.run_segment(&mix).expect("segment");
            send(&mut output, &out);
        } else {
            let number = |key: &str| request[key].as_u64().unwrap_or(0) as usize;
            let (rate, channels, frames) = (number("rate") as u32, number("channels"), number("frames"));
            let song = AudioBuffer { sample_rate: rate, channels, samples: samples(&mut input, frames * channels) };
            let result = if request["pair"] == true { separator.separate_pair(&song, |_| true) } else { separator.separate(&song, |_| true) };
            let result = match result {
                Ok(result) => result,
                Err(e) => {
                    writeln!(output, "{}", serde_json::json!({ "error": e.to_string() })).expect("send");
                    output.flush().expect("send");
                    continue;
                }
            };
            let names: Vec<_> = result.stems.iter().map(|s| s.name.as_str()).collect();
            let frames = result.stems.first().map_or(0, |s| s.samples.len() / 2);
            writeln!(output, "{}", serde_json::json!({ "stems": names, "frames": frames, "rate": result.sample_rate,
                "segments": result.report.segments, "seconds": result.report.compute_secs })).expect("send");
            for stem in &result.stems {
                send(&mut output, &stem.samples);
            }
        }
        output.flush().expect("send");
    }
}
