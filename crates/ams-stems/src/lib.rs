//! Stem separation as a project operation: read an asset, run a separation
//! model, store each stem as a derived asset and put it on the timeline.
//!
//! The original asset is never changed. Results are recorded with the model
//! and settings that produced them, so asking for the same separation again
//! reuses what is already in the project instead of spending compute.

use ams_core::{AudioBuffer, Error, Result};
use ams_infer::{Device, ModelPackage, Progress, SeparationReport, Separator};
use ams_media::BitDepth;
use ams_project::{Derivation, ProjectDir, Track};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};

pub mod export;

/// Separations under way in this process.
static SEPARATING: AtomicUsize = AtomicUsize::new(0);

/// Held for as long as a separation is under way. Each one holds the model
/// and gigabytes of working memory, so a program that offers several ways to
/// separate (preparing a song, cutting out only the music, stems export)
/// starts a new one only when [`separating`] says none is running. A job
/// takes one before it starts reading its audio and keeps it to the end; the
/// functions here also hold one while their model is loaded, for callers that
/// do not.
pub struct Separating(());

impl Separating {
    pub fn begin() -> Separating {
        SEPARATING.fetch_add(1, Ordering::SeqCst);
        Separating(())
    }
}

impl Drop for Separating {
    fn drop(&mut self) {
        SEPARATING.fetch_sub(1, Ordering::SeqCst);
    }
}

/// A separation is under way somewhere in this process.
pub fn separating() -> bool {
    SEPARATING.load(Ordering::SeqCst) > 0
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StemLayout {
    /// Vocals and everything else (the karaoke case).
    VocalsAndAccompaniment,
    /// Every source the model produces.
    All,
}

#[derive(Clone, Debug)]
pub struct StemResult {
    pub name: String,
    pub asset_id: String,
    pub track_id: String,
    pub peak_dbfs: Option<f64>,
    /// Stored as 32-bit float because it exceeded full scale and would have
    /// clipped as 24-bit integer.
    pub stored_as_float: bool,
}

#[derive(Clone, Debug)]
pub struct StemsOutcome {
    pub stems: Vec<StemResult>,
    /// `None` when every stem was already in the project and nothing ran.
    pub report: Option<SeparationReport>,
    pub muted_tracks: usize,
}

fn derivation(source: &str, output: &str, package: &ModelPackage, layout: StemLayout) -> Derivation {
    Derivation {
        from: source.to_string(),
        process: "separation".into(),
        output: output.to_string(),
        model: package.manifest.id.clone(),
        model_sha256: package.manifest.files.first().map(|f| f.sha256.clone()).unwrap_or_default(),
        params: serde_json::json!({
            "layout": match layout { StemLayout::All => "all", StemLayout::VocalsAndAccompaniment => "vocals+accompaniment" },
            "overlap": package.manifest.overlap,
            "shifts": 0,
        }),
    }
}

/// Separate `asset_id` and add the stems to the project as new tracks placed
/// where the original sits. Tracks playing the original are muted (not
/// removed) so the mix does not double. The caller saves the project.
/// `threads` = 0 lets the runtime choose.
pub fn separate_into_project(
    dir: &mut ProjectDir,
    asset_id: &str,
    package: &ModelPackage,
    device: Device,
    threads: usize,
    layout: StemLayout,
    progress: impl FnMut(Progress) -> bool,
) -> Result<StemsOutcome> {
    let source = dir
        .project
        .asset(asset_id)
        .cloned()
        .ok_or_else(|| Error::Project(format!("no asset {asset_id} in this project")))?;
    let model_sources = &package.manifest.sources;
    let outputs: Vec<String> = match layout {
        StemLayout::All => model_sources.clone(),
        StemLayout::VocalsAndAccompaniment => {
            if !model_sources.iter().any(|s| s == "vocals") {
                return Err(Error::Invalid(format!("model {} has no vocals output", package.manifest.id)));
            }
            vec!["vocals".into(), "accompaniment".into()]
        }
    };

    // Where the original sits on the timeline, and what to call the stems.
    let placement = dir
        .project
        .tracks
        .iter()
        .find_map(|t| t.clips.iter().find(|c| c.asset_id == source.id).map(|c| (c.start, t.name.clone())));
    let (start, base_name) = placement.unwrap_or_else(|| {
        let stem = Path::new(&source.original_name).file_stem().map(|s| s.to_string_lossy().into_owned());
        (0, stem.unwrap_or_else(|| "audio".into()))
    });

    // Reuse stored results when every requested stem is already there.
    let wanted: Vec<Derivation> = outputs.iter().map(|o| derivation(&source.id, o, package, layout)).collect();
    let cached: Vec<_> = wanted.iter().filter_map(|d| dir.find_derived(d).cloned()).collect();
    let mut results = Vec::new();
    let mut report = None;

    if cached.len() == wanted.len() {
        for (asset, output) in cached.iter().zip(&outputs) {
            let (stats, _, _) = dir.stats(asset)?;
            let track_id = match dir.project.tracks.iter().find(|t| t.clips.iter().any(|c| c.asset_id == asset.id)) {
                Some(t) => t.id.clone(),
                None => dir.add_track_for_asset(asset, stats.frames, &format!("{base_name} - {output}"), start),
            };
            results.push(StemResult {
                name: output.clone(),
                asset_id: asset.id.clone(),
                track_id,
                peak_dbfs: stats.sample_peak_dbfs,
                stored_as_float: asset.media.codec.starts_with("pcm_f"),
            });
        }
    } else {
        let _separating = Separating::begin();
        // Decode the whole source. (Whole-track normalisation needs it all;
        // a two-pass streaming version is the planned low-memory path.)
        let mut reader = dir.open_asset(&source)?;
        let info = reader.info().clone();
        let mut samples = Vec::new();
        while let Some(chunk) = reader.next_chunk()? {
            samples.extend_from_slice(chunk);
        }
        drop(reader);
        let input = AudioBuffer { sample_rate: info.sample_rate, channels: info.channels as usize, samples };

        let mut separator = Separator::load(package, device, threads)?;
        let separation = match layout {
            StemLayout::All => separator.separate(&input, progress)?,
            StemLayout::VocalsAndAccompaniment => separator.separate_pair(&input, progress)?,
        };
        drop(input);
        drop(separator);

        let stems: Vec<_> = separation.stems.into_iter().map(|s| (s.name, s.samples)).collect();

        let scratch = dir.root.join("cache").join(format!(".stems-{}", ams_project::new_id()));
        std::fs::create_dir_all(&scratch)?;
        let stored = (|| -> Result<()> {
            for ((name, samples), wanted) in stems.into_iter().zip(&wanted) {
                let peak = samples.iter().fold(0.0f32, |m, v| m.max(v.abs()));
                let buf = AudioBuffer { sample_rate: separation.sample_rate, channels: 2, samples };
                // 24-bit FLAC unless that would clip the stem.
                let over = peak > 1.0;
                let file = scratch.join(format!("{name}.{}", if over { "wav" } else { "flac" }));
                if over {
                    ams_media::write_wav(&file, &buf, BitDepth::F32, false)?;
                } else {
                    ams_media::write_flac(&file, &buf, BitDepth::I24, false)?;
                }
                let frames = buf.frames() as u64;
                drop(buf);
                let outcome = dir.add_derived(&file, wanted.clone())?;
                let track_id = dir.add_track_for_asset(&outcome.asset, frames, &format!("{base_name} - {name}"), start);
                results.push(StemResult {
                    name,
                    asset_id: outcome.asset.id,
                    track_id,
                    peak_dbfs: ams_core::lin_to_db(peak as f64),
                    stored_as_float: over,
                });
            }
            Ok(())
        })();
        let _ = std::fs::remove_dir_all(&scratch);
        stored?;
        report = Some(separation.report);
    }

    let stem_tracks: Vec<&str> = results.iter().map(|r| r.track_id.as_str()).collect();
    let mut muted_tracks = 0;
    for track in dir.project.tracks.iter_mut() {
        if plays_only(track, &source.id) && !stem_tracks.contains(&track.id.as_str()) && !track.mute {
            track.mute = true;
            muted_tracks += 1;
        }
    }
    Ok(StemsOutcome { stems: results, report, muted_tracks })
}

fn plays_only(track: &Track, asset_id: &str) -> bool {
    !track.clips.is_empty() && track.clips.iter().all(|c| c.asset_id == asset_id)
}

/// Which part of a recording to keep.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Keep {
    /// Everything except voices: the background music of a video, say.
    Music,
    /// Only the voices (singing or speech).
    Vocals,
}

/// Split a piece of audio and return only the wanted part, as stereo at the
/// model's sample rate. Nothing is stored.
///
/// This is an estimate by a model trained on songs: voices are removed well,
/// but applause, room noise and other non-voice sound stay in the "music",
/// and quiet traces of the voices can remain.
pub fn keep_part(
    audio: &AudioBuffer,
    package: &ModelPackage,
    device: Device,
    threads: usize,
    keep: Keep,
    progress: impl FnMut(Progress) -> bool,
) -> Result<(AudioBuffer, SeparationReport)> {
    if !package.manifest.sources.iter().any(|s| s == "vocals") {
        return Err(Error::Invalid(format!("model {} has no vocals output", package.manifest.id)));
    }
    let _separating = Separating::begin();
    let mut separator = Separator::load(package, device, threads)?;
    let separation = if separator.sources().len() == 1 {
        separator.separate(audio, progress)?
    } else {
        separator.separate_pair(audio, progress)?
    };
    let name = if keep == Keep::Vocals { "vocals" } else { "accompaniment" };
    let samples = separation.stems.into_iter().find(|s| s.name == name)
        .ok_or_else(|| Error::Invalid("the model produced nothing to keep".into()))?.samples;
    Ok((AudioBuffer { sample_rate: separation.sample_rate, channels: 2, samples }, separation.report))
}
