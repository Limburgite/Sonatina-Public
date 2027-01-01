//! Offline renderer: turns a project's tracks and clips into a stereo mix at
//! the project sample rate.
//!
//! Current scope: gain, pan/balance, mute/solo, clip offset/length and linear
//! fades. Each clip is rendered whole in memory; a block-based renderer with
//! effects is the planned replacement and will keep this function's contract.

use ams_core::{db_to_lin, AudioBuffer, Error, Result};
use ams_dsp::{to_stereo, StreamResampler};
use ams_project::{Clip, ProjectDir, Track};

pub struct RenderReport {
    /// Post-fader, pre-master sample peaks (L/R) on single-clip tracks.
    /// Omit multi-clip tracks because overlaps require a separate sum.
    pub track_peaks: Vec<(String, [f32; 2])>,
    pub clips_rendered: usize,
    pub clips_resampled: usize,
    /// Packets skipped by decoders across all clips (damaged source files).
    pub decode_errors: u64,
}

pub fn render(dir: &ProjectDir) -> Result<(AudioBuffer, RenderReport)> {
    render_with(dir, &[])
}

/// Audio that stands in for a stored asset during one render, e.g. a voice
/// that has been through effects and was never written to disk.
pub struct Replacement<'a> {
    /// Clips of this asset play `audio` instead.
    pub asset_id: &'a str,
    /// Same frame positions as the asset (frame 0 = the asset's frame 0),
    /// any rate and channel count. It may run past the asset's end (an
    /// effect tail); the clip then plays to the end of `audio`.
    pub audio: &'a AudioBuffer,
}

/// [`render`], with some assets' audio replaced.
pub fn render_with(dir: &ProjectDir, replace: &[Replacement]) -> Result<(AudioBuffer, RenderReport)> {
    render_routed(dir,replace,&[],None)
}

/// Process one post-fader stereo strip at a time. None flushes the shared returns
/// into the main output exactly once before metering and mastering.
pub type Bus<'a> = dyn FnMut(Option<&Track>, &mut Vec<f32>) -> Result<()> + 'a;

pub fn render_routed(dir: &ProjectDir, replace: &[Replacement], extra: &[Track], mut bus: Option<&mut Bus<'_>>) -> Result<(AudioBuffer, RenderReport)> {
    let project = &dir.project;
    let any_solo = project.tracks.iter().any(|t| t.solo);
    let mut mix: Vec<f32> = Vec::new();
    let mut report = RenderReport { track_peaks: Vec::new(), clips_rendered: 0, clips_resampled: 0, decode_errors: 0 };
    let mut scratch = Vec::new();
    for track in project.tracks.iter().chain(extra) {
        if track.mute || (any_solo && !track.solo) {
            continue;
        }
        scratch.clear();
        let out = if bus.is_some() { &mut scratch } else { &mut mix };
        for clip in &track.clips {
            let stand_in = replace.iter().find(|r| r.asset_id == clip.asset_id).map(|r| r.audio);
            render_clip(dir, track, clip, stand_in, out, &mut report)?;
        }
        if let Some(process) = bus.as_deref_mut() {
            process(Some(track), &mut scratch)?;
            report.track_peaks.retain(|(id,_)|id != &track.id);
            let mut peaks = [0.0_f32;2];
            if mix.len()<scratch.len() { mix.resize(scratch.len(),0.); }
            for (i,(dst,s)) in mix.iter_mut().zip(&scratch).enumerate() {
                *dst += s;
                peaks[i%2]=peaks[i%2].max(s.abs());
            }
            report.track_peaks.push((track.id.clone(),peaks));
        }
    }
    if let Some(process) = bus { process(None, &mut mix)?; }
    Ok((
        AudioBuffer { sample_rate: project.sample_rate, channels: 2, samples: mix },
        report,
    ))
}

/// The clip's audio at the project rate, in the source's channel layout.
fn clip_pcm(dir: &ProjectDir, clip: &Clip, report: &mut RenderReport) -> Result<(Vec<f32>, usize)> {
    let project = &dir.project;
    let asset = project
        .asset(&clip.asset_id)
        .ok_or_else(|| Error::Project(format!("clip {} refers to a missing asset", clip.id)))?;
    let mut reader = dir.open_asset(asset)?;
    let info = reader.info().clone();
    let src_ch = info.channels as usize;
    if clip.source_offset > 0 {
        reader.seek_frame(clip.source_offset)?;
    }
    let mut resampler = if info.sample_rate != project.sample_rate {
        report.clips_resampled += 1;
        Some(StreamResampler::new(info.sample_rate, project.sample_rate, src_ch)?)
    } else {
        None
    };

    let mut pcm: Vec<f32> = Vec::new(); // project rate, source channel layout
    let mut remaining = clip.length;
    while remaining > 0 {
        let Some(chunk) = reader.next_chunk()? else { break };
        let take = ((chunk.len() / src_ch) as u64).min(remaining) as usize;
        let part = &chunk[..take * src_ch];
        match resampler.as_mut() {
            Some(rs) => rs.push(part, &mut pcm)?,
            None => pcm.extend_from_slice(part),
        }
        remaining -= take as u64;
    }
    if let Some(rs) = resampler.as_mut() {
        rs.finish(&mut pcm)?;
    }
    report.decode_errors += reader.decode_errors();
    Ok((pcm, src_ch))
}

/// A stand-in's audio for the clip: from the clip's source offset to the
/// end of the stand-in, at the project rate.
fn stand_in_pcm(dir: &ProjectDir, clip: &Clip, audio: &AudioBuffer, report: &mut RenderReport) -> Result<(Vec<f32>, usize)> {
    let channels = audio.channels.max(1);
    let from = (clip.source_offset as usize * channels).min(audio.samples.len());
    let part = &audio.samples[from..];
    let rate = dir.project.sample_rate;
    if audio.sample_rate == rate {
        return Ok((part.to_vec(), channels));
    }
    report.clips_resampled += 1;
    let mut rs = StreamResampler::new(audio.sample_rate, rate, channels)?;
    let mut pcm = Vec::with_capacity((part.len() as f64 * rate as f64 / audio.sample_rate as f64) as usize + 64);
    rs.push(part, &mut pcm)?;
    rs.finish(&mut pcm)?;
    Ok((pcm, channels))
}

fn render_clip(dir: &ProjectDir, track: &Track, clip: &Clip, stand_in: Option<&AudioBuffer>, mix: &mut Vec<f32>, report: &mut RenderReport) -> Result<()> {
    let (pcm, src_ch) = match stand_in {
        Some(audio) => stand_in_pcm(dir, clip, audio, report)?,
        None => clip_pcm(dir, clip, report)?,
    };
    report.clips_rendered += 1;

    // Avoid allocating a second full stereo backing track.
    let stereo = if src_ch == 2 {
        pcm
    } else {
        let mut stereo = Vec::with_capacity(pcm.len() / src_ch * 2);
        to_stereo(&pcm, src_ch, &mut stereo);
        stereo
    };

    let gain = db_to_lin(track.gain_db + clip.gain_db);
    let pan = track.pan.clamp(-1.0, 1.0);
    let (gl, gr) = if src_ch == 1 {
        // Constant-power pan for mono sources (-3 dB at centre).
        let theta = (pan + 1.0) * std::f32::consts::FRAC_PI_4;
        (theta.cos() * gain, theta.sin() * gain)
    } else {
        // Balance for stereo sources (unity at centre).
        ((1.0 - pan).min(1.0) * gain, (1.0 + pan).min(1.0) * gain)
    };

    let frames = stereo.len() / 2;
    let start = clip.start as usize;
    if mix.len() < (start + frames) * 2 {
        mix.resize((start + frames) * 2, 0.0);
    }
    let mut peaks = [0.0_f32; 2];
    let fade_in = clip.fade_in as usize;
    let fade_out = clip.fade_out as usize;
    for i in 0..frames {
        let mut g = 1.0f32;
        if i < fade_in {
            g *= i as f32 / fade_in as f32;
        }
        let from_end = frames - 1 - i;
        if from_end < fade_out {
            g *= from_end as f32 / fade_out as f32;
        }
        let left = stereo[i * 2] * gl * g;
        let right = stereo[i * 2 + 1] * gr * g;
        peaks[0] = peaks[0].max(left.abs());
        peaks[1] = peaks[1].max(right.abs());
        mix[(start + i) * 2] += left;
        mix[(start + i) * 2 + 1] += right;
    }
    if track.clips.len() == 1 {
        report.track_peaks.push((track.id.clone(), peaks));
    }
    Ok(())
}

/// What [`normalize`] measured and did.
#[derive(Clone, Copy, Debug)]
pub struct LoudnessReport {
    pub lufs_before: Option<f64>,
    pub true_peak_before_dbtp: Option<f64>,
    pub gain_db: f64,
    pub lufs_after: Option<f64>,
    pub true_peak_after_dbtp: Option<f64>,
    /// The peak ceiling, not the loudness target, set the gain: the result
    /// is quieter than the target.
    pub limited_by_peak: bool,
    /// Largest gain reduction of the limiter, dB (0 when it was off or had
    /// nothing to do).
    pub limiter_db: f64,
}

/// Integrated loudness and true peak of a buffer.
pub fn measure(buf: &AudioBuffer) -> Result<(Option<f64>, Option<f64>)> {
    let mut analyzer = ams_dsp::Analyzer::new(buf.sample_rate, buf.channels)?;
    for chunk in buf.samples.chunks(buf.channels * 8192) {
        analyzer.push(chunk)?;
    }
    let (stats, _) = analyzer.finish();
    Ok((stats.integrated_lufs, stats.true_peak_dbtp))
}

/// Bring a finished mix to `target_lufs` with one static gain, but never let
/// the true peak exceed `ceiling_dbtp`. No limiter or compressor is involved,
/// so the sound is unchanged apart from level; a dynamic mix may therefore
/// end up below the target, which the report states.
pub fn normalize(mix: &mut AudioBuffer, target_lufs: f64, ceiling_dbtp: f64) -> Result<LoudnessReport> {
    master(mix, target_lufs, ceiling_dbtp, false)
}

/// Most gain reduction [`master`] lets its limiter apply, dB. Past this a
/// limiter audibly flattens the music; the mix stays below the target.
pub const MAX_LIMITING_DB: f64 = 12.0;

/// [`normalize`], or with `limit`: gain towards the target, a lookahead
/// limiter holding the peaks under the ceiling (with 0.3 dB to spare for
/// peaks between samples), and the whole mix turned down by any true peak
/// still over. Limiting takes away some loudness of its own, so this is
/// measured and the gain raised again, up to three passes, never past
/// [`MAX_LIMITING_DB`] of limiting.
pub fn master(mix: &mut AudioBuffer, target_lufs: f64, ceiling_dbtp: f64, limit: bool) -> Result<LoudnessReport> {
    let (lufs, peak) = measure(mix)?;
    let mut report = LoudnessReport {
        lufs_before: lufs,
        true_peak_before_dbtp: peak,
        gain_db: 0.0,
        lufs_after: lufs,
        true_peak_after_dbtp: peak,
        limited_by_peak: false,
        limiter_db: 0.0,
    };
    let Some(peak) = peak else { return Ok(report) };
    let allowed = ceiling_dbtp - peak;
    // Selections shorter than one 400 ms loudness block may have peaks
    // but no integrated LUFS. Never boost them, but honor the ceiling
    // with linked, static gain even when the limiter is enabled.
    if lufs.is_none() && allowed >= 0.0 {
        return Ok(report);
    }
    let wanted = lufs.map_or(0.0, |l| target_lufs - l);
    if !limit || lufs.is_none() {
        report.gain_db = wanted.min(allowed);
        report.limited_by_peak = allowed < wanted;
        let gain = db_to_lin(report.gain_db as f32);
        mix.samples.iter_mut().for_each(|s| *s *= gain);
        let (lufs_after, peak_after) = measure(mix)?;
        report.lufs_after = lufs_after;
        report.true_peak_after_dbtp = peak_after;
        return Ok(report);
    }
    let original = std::mem::take(&mut mix.samples);
    let ceiling = db_to_lin((ceiling_dbtp - 0.3) as f32);
    // Never more limiting than the cap: the pre-limiter gain may exceed
    // what the peaks allow by at most that much.
    let mut gain_db = wanted.min(allowed + MAX_LIMITING_DB);
    // (gain, loudness) of the previous pass: the more is limited, the
    // less each extra dB of gain adds, so the next step follows the slope.
    let mut previous: Option<(f64, f64)> = None;
    for pass in 0..3 {
        let gain = db_to_lin(gain_db as f32);
        mix.samples = original.iter().map(|s| s * gain).collect();
        report.limiter_db = ams_dsp::fx::limit(&mut mix.samples, mix.channels, mix.sample_rate, ceiling) as f64;
        report.gain_db = gain_db;
        let (mut lufs_now, peak_now) = measure(mix)?;
        if let Some(over) = peak_now.map(|p| p - ceiling_dbtp).filter(|o| *o > 0.0) {
            let g = db_to_lin(-over as f32);
            mix.samples.iter_mut().for_each(|s| *s *= g);
            report.gain_db -= over;
            lufs_now = lufs_now.map(|l| l - over);
        }
        let Some(now) = lufs_now else { break };
        let short = target_lufs - now;
        let room = allowed + MAX_LIMITING_DB - gain_db;
        if short.abs() < 0.3 || pass == 2 || room <= 0.05 {
            break;
        }
        let slope = previous
            .map(|(g, l)| if (gain_db - g).abs() > 0.01 { (now - l) / (gain_db - g) } else { 1.0 })
            .unwrap_or(1.0)
            .clamp(0.25, 1.0);
        previous = Some((gain_db, now));
        gain_db += (short / slope).min(room);
    }
    let (lufs_after, peak_after) = measure(mix)?;
    report.lufs_after = lufs_after;
    report.true_peak_after_dbtp = peak_after;
    report.limited_by_peak = lufs_after.is_some_and(|l| l < target_lufs - 0.5);
    Ok(report)
}
