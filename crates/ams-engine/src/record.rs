use crate::dev_err;
use ams_core::{Error, Result};
use crate::host::{self as cpal, traits::{DeviceTrait, HostTrait, StreamTrait}};
use crate::host::{FromSample, Sample, SizedSample};
use rtrb::{Producer, RingBuffer};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Clone, Debug)]
pub struct RecordReport {
    pub device: String,
    pub sample_rate: u32,
    pub channels: u16,
    pub frames: u64,
    /// Samples lost because the disk writer fell behind. Non-zero means the
    /// take has gaps.
    pub dropped_samples: u64,
    pub peak_dbfs: Option<f64>,
}

#[derive(Default)]
struct Shared {
    dropped: AtomicU64,
    error: Mutex<Option<String>>,
}

/// Record the default input device to a 32-bit float WAV at the device's
/// native rate and channel count, until `stop` is set or `max_secs` elapses.
pub fn record_wav(out: &Path, max_secs: Option<f64>, stop: &AtomicBool) -> Result<RecordReport> {
    let host = cpal::default_host();
    let device = host
        .default_input_device()
        .ok_or_else(|| Error::Device("no default input device".into()))?;
    let supported = device.default_input_config().map_err(dev_err)?;
    let format = supported.sample_format();
    let config: cpal::StreamConfig = supported.into();
    let rate = config.sample_rate.0;
    let channels = config.channels;

    let (producer, mut consumer) = RingBuffer::<f32>::new(rate as usize * channels as usize * 2);
    let shared = Arc::new(Shared::default());
    let stream = match format {
        cpal::SampleFormat::F32 => build::<f32>(&device, &config, producer, shared.clone()),
        cpal::SampleFormat::I16 => build::<i16>(&device, &config, producer, shared.clone()),
        cpal::SampleFormat::U16 => build::<u16>(&device, &config, producer, shared.clone()),
        cpal::SampleFormat::I32 => build::<i32>(&device, &config, producer, shared.clone()),
        other => Err(Error::Device(format!("unsupported device sample format {other:?}"))),
    }?;

    let enc = |e: hound::Error| Error::Encode(e.to_string());
    let mut writer = hound::WavWriter::create(
        out,
        hound::WavSpec {
            channels,
            sample_rate: rate,
            bits_per_sample: 32,
            sample_format: hound::SampleFormat::Float,
        },
    )
    .map_err(enc)?;

    stream.play().map_err(dev_err)?;
    let limit = max_secs.map(|s| (s * rate as f64) as u64 * channels as u64);
    let mut written = 0u64;
    let mut peak = 0.0f32;
    let mut stopping = false;
    loop {
        let mut got_any = false;
        while let Ok(sample) = consumer.pop() {
            got_any = true;
            if limit.map_or(false, |l| written >= l) {
                stopping = true;
                break;
            }
            peak = peak.max(sample.abs());
            writer.write_sample(sample).map_err(enc)?;
            written += 1;
        }
        if stopping || shared.error.lock().unwrap().is_some() {
            break;
        }
        if stop.load(Relaxed) {
            // One more pass to collect what the callback already delivered.
            stopping = !got_any;
            if !stopping {
                continue;
            }
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    drop(stream);
    // Keep whole frames only.
    let frames = written / channels as u64;
    writer.finalize().map_err(enc)?;
    if let Some(e) = shared.error.lock().unwrap().take() {
        return Err(Error::Device(e));
    }
    Ok(RecordReport {
        device: device.name().unwrap_or_default(),
        sample_rate: rate,
        channels,
        frames,
        dropped_samples: shared.dropped.load(Relaxed),
        peak_dbfs: ams_core::lin_to_db(peak as f64),
    })
}

fn build<T>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    mut producer: Producer<f32>,
    shared: Arc<Shared>,
) -> Result<cpal::Stream>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let errors = shared.clone();
    device
        .build_input_stream(
            config,
            move |data: &[T], _: &cpal::InputCallbackInfo| {
                let mut dropped = 0u64;
                for &s in data {
                    if producer.push(f32::from_sample(s)).is_err() {
                        dropped += 1;
                    }
                }
                if dropped > 0 {
                    shared.dropped.fetch_add(dropped, Relaxed);
                }
            },
            move |e| {
                if let Ok(mut slot) = errors.error.try_lock() {
                    *slot = Some(e.to_string());
                }
            },
            None,
        )
        .map_err(dev_err)
}
