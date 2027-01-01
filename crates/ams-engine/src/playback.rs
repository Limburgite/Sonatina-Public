use crate::dev_err;
use ams_core::{Error, Result};
use ams_dsp::{to_stereo, StreamResampler};
use ams_media::MediaReader;
use crate::host::{self as cpal, traits::{DeviceTrait, HostTrait, StreamTrait}};
use crate::host::{FromSample, SizedSample};
use rtrb::{Consumer, Producer, RingBuffer};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Clone, Debug)]
pub struct PlaybackReport {
    pub device: String,
    pub device_rate: u32,
    pub device_channels: u16,
    pub source_rate: u32,
    pub source_channels: u16,
    pub resampled: bool,
    /// Frames the device callback actually consumed.
    pub frames_played: u64,
    /// Callbacks that ran out of audio while the file was still playing.
    /// Each one is an audible glitch.
    pub underruns: u64,
    pub decode_errors: u64,
    pub stopped_early: bool,
}

#[derive(Default)]
struct Shared {
    feeding_done: AtomicBool,
    drained: AtomicBool,
    started: AtomicBool,
    abort: AtomicBool,
    samples_played: AtomicU64,
    underruns: AtomicU64,
    decode_errors: AtomicU64,
    error: Mutex<Option<String>>,
}

/// Play a media file on the default output device, blocking until it ends or
/// `stop` becomes true. `on_progress` receives the playback position in
/// seconds roughly 20 times a second.
pub fn play_file(
    path: &Path,
    start_secs: f64,
    stop: &AtomicBool,
    mut on_progress: impl FnMut(f64),
) -> Result<PlaybackReport> {
    let mut reader = MediaReader::open(path)?;
    let info = reader.info().clone();
    if start_secs > 0.0 {
        reader.seek_frame((start_secs * info.sample_rate as f64) as u64)?;
    }

    let host = cpal::default_host();
    let device = host
        .default_output_device()
        .ok_or_else(|| Error::Device("no default output device".into()))?;
    let supported = device.default_output_config().map_err(dev_err)?;
    let format = supported.sample_format();
    let config: cpal::StreamConfig = supported.into();
    let dev_rate = config.sample_rate.0;
    let dev_ch = config.channels as usize;

    // Half a second of headroom between the decoder thread and the callback.
    let capacity = (dev_rate as usize * dev_ch / 2).max(4096);
    let (producer, consumer) = RingBuffer::<f32>::new(capacity);
    let shared = Arc::new(Shared::default());

    let feeder = {
        let shared = shared.clone();
        let src_rate = info.sample_rate;
        let src_ch = info.channels as usize;
        std::thread::spawn(move || {
            let result = feed(reader, producer, &shared, src_rate, src_ch, dev_rate, dev_ch, capacity);
            if let Err(e) = result {
                *shared.error.lock().unwrap() = Some(e.to_string());
            }
            shared.feeding_done.store(true, Relaxed);
        })
    };

    let stream = match format {
        cpal::SampleFormat::F32 => build::<f32>(&device, &config, consumer, shared.clone()),
        cpal::SampleFormat::I16 => build::<i16>(&device, &config, consumer, shared.clone()),
        cpal::SampleFormat::U16 => build::<u16>(&device, &config, consumer, shared.clone()),
        cpal::SampleFormat::I32 => build::<i32>(&device, &config, consumer, shared.clone()),
        other => Err(Error::Device(format!("unsupported device sample format {other:?}"))),
    };
    let stream = match stream {
        Ok(s) => s,
        Err(e) => {
            shared.abort.store(true, Relaxed);
            let _ = feeder.join();
            return Err(e);
        }
    };
    stream.play().map_err(dev_err)?;

    let mut stopped_early = false;
    loop {
        std::thread::sleep(Duration::from_millis(50));
        on_progress(start_secs + shared.samples_played.load(Relaxed) as f64 / dev_ch as f64 / dev_rate as f64);
        if shared.drained.load(Relaxed) {
            break;
        }
        if stop.load(Relaxed) {
            stopped_early = true;
            break;
        }
        if shared.error.lock().unwrap().is_some() {
            break;
        }
    }
    shared.abort.store(true, Relaxed);
    drop(stream);
    let _ = feeder.join();
    if let Some(e) = shared.error.lock().unwrap().take() {
        return Err(Error::Device(e));
    }
    Ok(PlaybackReport {
        device: device.name().unwrap_or_default(),
        device_rate: dev_rate,
        device_channels: dev_ch as u16,
        source_rate: info.sample_rate,
        source_channels: info.channels,
        resampled: info.sample_rate != dev_rate,
        frames_played: shared.samples_played.load(Relaxed) / dev_ch as u64,
        underruns: shared.underruns.load(Relaxed),
        decode_errors: shared.decode_errors.load(Relaxed),
        stopped_early,
    })
}

/// Decoder thread: file -> (resample) -> stereo -> device layout -> ring.
#[allow(clippy::too_many_arguments)]
fn feed(
    mut reader: MediaReader,
    mut producer: Producer<f32>,
    shared: &Shared,
    src_rate: u32,
    src_ch: usize,
    dev_rate: u32,
    dev_ch: usize,
    capacity: usize,
) -> Result<()> {
    let mut resampler = if src_rate != dev_rate {
        Some(StreamResampler::new(src_rate, dev_rate, src_ch)?)
    } else {
        None
    };
    let mut converted = Vec::new();
    let mut stereo = Vec::new();
    let mut pushed = 0usize;
    let mut eof = false;
    while !eof {
        converted.clear();
        match reader.next_chunk()? {
            Some(chunk) => match resampler.as_mut() {
                Some(rs) => rs.push(chunk, &mut converted)?,
                None => converted.extend_from_slice(chunk),
            },
            None => {
                eof = true;
                if let Some(rs) = resampler.as_mut() {
                    rs.finish(&mut converted)?;
                }
            }
        }
        stereo.clear();
        to_stereo(&converted, src_ch, &mut stereo);
        for frame in stereo.chunks_exact(2) {
            for c in 0..dev_ch {
                let sample = match (dev_ch, c) {
                    (1, _) => 0.5 * (frame[0] + frame[1]),
                    (_, 0) => frame[0],
                    (_, 1) => frame[1],
                    _ => 0.0,
                };
                while producer.push(sample).is_err() {
                    if shared.abort.load(Relaxed) {
                        return Ok(());
                    }
                    // Ring is full: the device is being fed, so start
                    // counting underruns from here on.
                    shared.started.store(true, Relaxed);
                    std::thread::sleep(Duration::from_millis(2));
                }
            }
            pushed += dev_ch;
            if pushed >= capacity / 2 {
                shared.started.store(true, Relaxed);
            }
        }
        shared.decode_errors.store(reader.decode_errors(), Relaxed);
    }
    shared.started.store(true, Relaxed);
    Ok(())
}

fn build<T>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    mut consumer: Consumer<f32>,
    shared: Arc<Shared>,
) -> Result<cpal::Stream>
where
    T: SizedSample + FromSample<f32>,
{
    let errors = shared.clone();
    device
        .build_output_stream(
            config,
            move |data: &mut [T], _: &cpal::OutputCallbackInfo| {
                // Hold silence until the feeder has pre-filled the ring, so
                // start-up is not miscounted as underruns.
                if !shared.started.load(Relaxed) {
                    data.fill(T::EQUILIBRIUM);
                    return;
                }
                let mut played = 0u64;
                let mut starved = false;
                for slot in data.iter_mut() {
                    match consumer.pop() {
                        Ok(v) => {
                            *slot = T::from_sample(v);
                            played += 1;
                        }
                        Err(_) => {
                            *slot = T::EQUILIBRIUM;
                            starved = true;
                        }
                    }
                }
                shared.samples_played.fetch_add(played, Relaxed);
                if starved {
                    if shared.feeding_done.load(Relaxed) {
                        shared.drained.store(true, Relaxed);
                    } else {
                        shared.underruns.fetch_add(1, Relaxed);
                    }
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
