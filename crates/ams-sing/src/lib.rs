//! The karaoke feature layer: lyrics, the reference melody of the original
//! vocal, and scoring of a sung take against it.
//!
//! Everything here is offline analysis on top of the DSP crate; the real-time
//! part (playback, recording, the live pitch readout) is in `ams-engine`.

pub mod align;
pub mod grade;
pub mod hanzi;
pub mod letters;
pub mod live;
pub mod lyrics;
pub mod melody;
pub mod midi;
pub mod place;
pub mod quick;
pub mod range;
pub mod reading;
pub mod score;
pub mod session;
pub mod voices;
pub mod words;

pub use lyrics::{parse_lyrics_file, parse_lrc, parse_srt, shift_lines, suggest_offset, to_lrc, OffsetSuggestion};
pub use melody::reference_melody;
pub use score::{judged_lines, score_spans, score_take, vocal_range, Advice, LineScore, Score, ScoreOptions};
pub use grade::Grade;
