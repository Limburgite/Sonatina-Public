//! Classical DSP: measurement, resampling, channel conversion and the
//! vocal effects. Nothing in this crate uses a neural model.

pub mod analysis;
pub mod bleed;
pub mod channels;
pub mod contour;
pub mod denoise;
pub mod fx;
pub mod pitch;
pub mod resample;
pub mod response;
pub mod shift;
pub mod splice;
pub mod stretch;

pub use analysis::{Analyzer, AudioStats, Peaks, PEAK_BLOCK, STATS_ANALYZER, STATS_VERSION};
pub use bleed::{remove_bleed, Bleed};
pub use channels::to_stereo;
pub use pitch::{track_pitch, PitchFrame, PitchStream, PitchTrack};
pub use resample::StreamResampler;
pub use shift::pitch_shift;
pub use stretch::{change_tempo, change_tempo_and_key};
