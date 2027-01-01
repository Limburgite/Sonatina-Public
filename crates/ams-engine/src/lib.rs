//! Real-time audio I/O on top of cpal (WASAPI / CoreAudio / AAudio / ALSA).
//!
//! The device callback never allocates, locks or touches the file system: it
//! only exchanges samples with a lock-free ring buffer. Decoding, resampling
//! and disk writes happen on ordinary threads.

mod care;
mod ceiling;
mod deck;
mod host;
mod monitor_fx;
mod playback;
mod record;
mod stream;

pub use deck::check;
pub use deck::{ProbeState, AudioConfig, choose_audio, asio_supported, asio_drivers, shared_periods, allow_silent_output, choose_devices, silent_output_only, default_devices, input_devices, output_devices, Deck, DeckClip, DeckTrack, SmallTrack, Heard, LivePitch, MonitorKey, MonitorKeys, MonitorOptions, MonitorStyle, Take, MAX_CLIPS, MicSignal};
#[cfg(target_os = "android")]
pub use host::{choose_voice_input, phone_status, set_phone_devices, PhoneDevice, StreamStatus, VoiceInput};
pub use monitor_fx::{choose_monitor_preset, monitor_preset, MonitorPreset, MONITOR_PRESETS};
pub use playback::{play_file, PlaybackReport};
pub use record::{record_wav, RecordReport};
pub use stream::{Limiter, StreamPlayer, CEILING_DB};

use ams_core::{Error, Result};
use host::{self as cpal, traits::{DeviceTrait, HostTrait}};

#[derive(Clone, Debug)]
pub struct DeviceInfo {
    pub name: String,
    pub is_default: bool,
    pub is_input: bool,
    pub sample_rate: u32,
    pub channels: u16,
    pub sample_format: String,
}

pub(crate) fn dev_err(e: impl std::fmt::Display) -> Error {
    Error::Device(e.to_string())
}

/// Enumerate audio devices with their default stream format. Opens nothing.
pub fn list_devices() -> Result<Vec<DeviceInfo>> {
    let host = cpal::default_host();
    let default_in = host.default_input_device().and_then(|d| d.name().ok());
    let default_out = host.default_output_device().and_then(|d| d.name().ok());
    let mut out = Vec::new();
    for device in host.output_devices().map_err(dev_err)? {
        let Ok(name) = device.name() else { continue };
        let Ok(cfg) = device.default_output_config() else { continue };
        out.push(DeviceInfo {
            is_default: default_out.as_deref() == Some(name.as_str()),
            name,
            is_input: false,
            sample_rate: cfg.sample_rate().0,
            channels: cfg.channels(),
            sample_format: format!("{:?}", cfg.sample_format()),
        });
    }
    for device in host.input_devices().map_err(dev_err)? {
        let Ok(name) = device.name() else { continue };
        let Ok(cfg) = device.default_input_config() else { continue };
        out.push(DeviceInfo {
            is_default: default_in.as_deref() == Some(name.as_str()),
            name,
            is_input: true,
            sample_rate: cfg.sample_rate().0,
            channels: cfg.channels(),
            sample_format: format!("{:?}", cfg.sample_format()),
        });
    }
    Ok(out)
}
