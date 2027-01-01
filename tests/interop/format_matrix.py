"""Import matrix: feed the `ams` CLI files written by an independent library
(libsndfile, via python-soundfile) and compare what it decodes with what was
written. Also checks that files `ams` exports are read correctly by libsndfile.

Usage: python format_matrix.py <path-to-ams-executable> [work-dir] [ffmpeg-dir]
Needs: pip install numpy soundfile

With an FFmpeg directory, `ams` is run with its FFmpeg backend enabled and a
second set of files (AAC, ALAC, Opus, AC-3, WMA, video containers) is produced
with FFmpeg and compared against FFmpeg's own decode.
Exit code is non-zero if any case that should work does not.
"""
import json, subprocess, sys, tempfile, os
import numpy as np
import soundfile as sf

AMS = sys.argv[1]
WORK = sys.argv[2] if len(sys.argv) > 2 else tempfile.mkdtemp(prefix="ams-matrix-")
os.makedirs(WORK, exist_ok=True)
FFDIR = sys.argv[3] if len(sys.argv) > 3 else None
ENV = dict(os.environ)
ENV.pop("AMS_FFMPEG", None)
if FFDIR:
    ENV["AMS_FFMPEG"] = FFDIR
else:
    # Make "no FFmpeg" deterministic even if one happens to be on PATH.
    ENV["AMS_FFMPEG"] = os.path.join(WORK, "no-ffmpeg-here")

def signal(rate, channels, secs=1.5):
    t = np.arange(int(rate * secs)) / rate
    cols = []
    for c in range(channels):
        f = 220.0 * (c + 1)
        if f > rate * 0.4:
            f = rate * 0.1 * (1 + c % 3)
        cols.append(0.4 * np.sin(2 * np.pi * f * t) * (0.5 + 0.5 * t / secs))
    return np.stack(cols, axis=1).astype(np.float64)

ENV_OFF = dict(ENV, AMS_FFMPEG=os.path.join(WORK, "no-ffmpeg-here"))

def run_without_ffmpeg(*args):
    return subprocess.run([AMS, *args], capture_output=True, text=True, encoding="utf-8", env=ENV_OFF, stdin=subprocess.DEVNULL, timeout=300)

def run(*args):
    return subprocess.run([AMS, *args], capture_output=True, text=True, encoding="utf-8", env=ENV, stdin=subprocess.DEVNULL, timeout=300)

def snr_db(ref, got):
    n = min(len(ref), len(got))
    ref, got = ref[:n].astype(np.float64), got[:n].astype(np.float64)
    err = np.sum((ref - got) ** 2)
    return float("inf") if err == 0 else 10 * np.log10(np.sum(ref ** 2) / err)

def best_alignment(ref, got, max_lag):
    """(snr, lag) of `got` against `ref`; lag > 0 means `got` starts late."""
    win = min(len(ref), len(got), 48000)
    a = np.asarray(ref[:win], dtype=np.float64)
    b = np.asarray(got[:win], dtype=np.float64)
    n = 1 << int(np.ceil(np.log2(2 * win)))
    corr = np.fft.irfft(np.fft.rfft(b, n) * np.conj(np.fft.rfft(a, n)), n)
    lags = np.concatenate([np.arange(0, max_lag + 1), np.arange(-max_lag, 0)])
    lag = int(lags[np.argmax(corr[lags])])
    x = ref[max(0, -lag):]
    y = got[max(0, lag):]
    m = min(len(x), len(y))
    return snr_db(x[:m], y[:m]), lag

# (label, extension, sf format, subtype, rate, channels, kind)
# kind: exact = bit-identical to libsndfile's own decode; lossy = waveform match;
#       reject = must be refused with a clear error (no decoder built in yet).
CASES = []
for rate in (8000, 11025, 16000, 22050, 32000, 44100, 48000, 88200, 96000, 192000):
    CASES.append((f"wav pcm16 {rate}", "wav", "WAV", "PCM_16", rate, 2, "exact"))
for sub in ("PCM_U8", "PCM_24", "PCM_32", "FLOAT", "DOUBLE", "ULAW", "ALAW"):
    CASES.append((f"wav {sub}", "wav", "WAV", sub, 44100, 2, "exact"))
for sub in ("MS_ADPCM", "IMA_ADPCM"):
    CASES.append((f"wav {sub}", "wav", "WAV", sub, 44100, 2, "lossy"))
for ch in (1, 3, 4, 6, 8):
    CASES.append((f"wav {ch}ch", "wav", "WAV", "PCM_16", 48000, ch, "exact"))
CASES.append(("wavex 24bit 6ch", "wav", "WAVEX", "PCM_24", 48000, 6, "exact"))
CASES.append(("rf64", "rf64", "RF64", "PCM_24", 48000, 2, "exact2"))
CASES.append(("w64", "w64", "W64", "PCM_16", 48000, 2, "exact2"))
for sub in ("PCM_S8", "PCM_16", "PCM_24", "FLOAT"):
    CASES.append((f"aiff {sub}", "aiff", "AIFF", sub, 44100, 2, "exact2" if sub == "FLOAT" else "exact"))
CASES.append(("caf pcm16", "caf", "CAF", "PCM_16", 44100, 2, "exact"))
CASES.append(("caf alac16", "caf", "CAF", "ALAC_16", 44100, 2, "exact2"))
CASES.append(("au pcm16", "au", "AU", "PCM_16", 44100, 2, "exact2"))
for sub, rate, ch in (("PCM_16", 44100, 2), ("PCM_24", 96000, 2), ("PCM_16", 16000, 1), ("PCM_24", 48000, 6), ("PCM_S8", 22050, 2)):
    CASES.append((f"flac {sub} {rate} {ch}ch", "flac", "FLAC", sub, rate, ch, "exact"))
for rate, ch in ((44100, 2), (48000, 2), (22050, 1), (8000, 1)):
    CASES.append((f"ogg vorbis {rate} {ch}ch", "ogg", "OGG", "VORBIS", rate, ch, "lossy"))
for rate, ch in ((44100, 2), (48000, 2), (32000, 1), (22050, 2), (16000, 1), (8000, 1)):
    CASES.append((f"mp3 {rate} {ch}ch", "mp3", "MP3", "MPEG_LAYER_III", rate, ch, "lossy"))
CASES.append(("ogg opus 48000 2ch", "opus", "OGG", "OPUS", 48000, 2, "lossy2"))

rows, failures, refused = [], 0, 0
for i, (label, ext, fmt, sub, rate, ch, kind) in enumerate(CASES):
    src = os.path.join(WORK, f"case{i:02d}.{ext}")
    try:
        sf.write(src, signal(rate, ch), rate, format=fmt, subtype=sub)
    except Exception as e:
        rows.append((label, "SKIP", f"libsndfile could not write it: {e}"))
        continue
    ref, ref_rate = sf.read(src, dtype="float32", always_2d=True)
    probe = run("probe", src)
    # "...2" kinds need the second (FFmpeg) backend; without it they must be
    # refused with a reason, not mis-decoded.
    if kind.endswith("2"):
        kind = kind[:-1] if FFDIR else "reject"
    if kind == "reject":
        ok = probe.returncode != 0 and "FFmpeg not found" in probe.stderr
        rows.append((label, "REFUSED" if ok else "FAIL", probe.stderr.strip().splitlines()[-1] if probe.stderr.strip() else "accepted?!"))
        failures += not ok
        refused += ok
        continue
    if probe.returncode != 0:
        rows.append((label, "FAIL", probe.stderr.strip().splitlines()[-1]))
        failures += 1
        continue
    info = json.loads(probe.stdout)
    m, s = info["media"], info["stats"]
    out = os.path.join(WORK, f"case{i:02d}.decoded.wav")
    conv = run("export", src, "-o", out, "--bits", "32")
    if conv.returncode != 0:
        rows.append((label, "FAIL", conv.stderr.strip().splitlines()[-1]))
        failures += 1
        continue
    got, got_rate = sf.read(out, dtype="float32", always_2d=True)
    problems = []
    if m["sample_rate"] != rate or got_rate != rate:
        problems.append(f"rate {m['sample_rate']}")
    if m["channels"] != ch or got.shape[1] != ch:
        problems.append(f"channels {m['channels']}")
    if info["decode_errors"]:
        problems.append(f"{info['decode_errors']} decode errors")
    detail = f"[{info['backend']}] {m['codec']}, {s['frames']} frames"
    if kind == "exact":
        if got.shape != ref.shape:
            problems.append(f"shape {got.shape} vs {ref.shape}")
        else:
            diff = float(np.max(np.abs(got - ref))) if ref.size else 0.0
            # 1 LSB of 24 bit: allows for different int->float scaling conventions.
            if diff > 2 ** -23:
                problems.append(f"max abs diff {diff:.3e}")
            detail += f", max diff {diff:.1e}"
    else:
        # Lossy codecs: same length (within a codec frame) and same waveform
        # as libsndfile's decoder, which uses different decoder code.
        if abs(got.shape[0] - ref.shape[0]) > 1200:
            problems.append(f"length {got.shape[0]} vs {ref.shape[0]}")
        best, _ = best_alignment(ref[:, 0], got[:, 0], 1200)
        if best < 40:
            problems.append(f"waveform SNR vs libsndfile only {best:.1f} dB")
        detail += f", SNR vs libsndfile {best:.1f} dB, length {got.shape[0]} vs {ref.shape[0]}"
    rows.append((label, "FAIL" if problems else "OK", "; ".join(problems) if problems else detail))
    failures += bool(problems)


if FFDIR:
    FF = os.path.join(FFDIR, "ffmpeg")
    def ffmpeg(*args):
        try:
            r = subprocess.run([FF, "-v", "error", "-nostdin", "-y", *args], capture_output=True, text=True,
                               encoding="utf-8", errors="replace", stdin=subprocess.DEVNULL, timeout=120)
        except subprocess.TimeoutExpired:
            return False, "timed out"
        return r.returncode == 0, r.stderr.strip()

    VIDEO = ["-f", "lavfi", "-t", "2", "-i", "testsrc2=size=160x120:rate=10"]
    # (label, file name, rate, channels, audio encoder args, video?, container args, kind)
    FCASES = [
        ("m4a aac-lc 44.1k", "f.m4a", 44100, 2, ["-c:a", "aac", "-b:a", "192k"], None, [], "lossy"),
        ("m4a aac-lc 48k mono", "f_mono.m4a", 48000, 1, ["-c:a", "aac", "-b:a", "96k"], None, [], "lossy"),
        ("m4a aac-lc 22.05k", "f_22k.m4a", 22050, 2, ["-c:a", "aac", "-b:a", "96k"], None, [], "lossy"),
        ("m4a aac-lc 5.1", "f_51.m4a", 48000, 6, ["-c:a", "aac", "-b:a", "384k"], None, [], "lossy"),
        ("adts .aac", "f.aac", 44100, 2, ["-c:a", "aac", "-b:a", "192k"], None, [], "lossy"),
        ("m4a alac 16bit", "f_alac.m4a", 44100, 2, ["-c:a", "alac"], None, [], "exact"),
        ("m4a alac 24bit 96k", "f_alac24.m4a", 96000, 2, ["-c:a", "alac", "-sample_fmt", "s32p"], None, [], "exact"),
        ("mp4 video + aac", "v.mp4", 44100, 2, ["-c:a", "aac", "-b:a", "192k"], ["-c:v", "mpeg4"], [], "lossy"),
        ("mp4 video(h264) + aac", "v_h264.mp4", 48000, 2, ["-c:a", "aac", "-b:a", "192k"], ["-c:v", "libopenh264"], [], "lossy"),
        ("mov video + aac", "v.mov", 48000, 2, ["-c:a", "aac", "-b:a", "192k"], ["-c:v", "mpeg4"], [], "lossy"),
        ("mov video + pcm24", "v_pcm.mov", 48000, 2, ["-c:a", "pcm_s24le"], ["-c:v", "mpeg4"], [], "exact"),
        ("mp4 video + mp3", "v_mp3.mp4", 44100, 2, ["-c:a", "libmp3lame", "-b:a", "192k"], ["-c:v", "mpeg4"], [], "lossy"),
        ("mkv video + aac", "v.mkv", 48000, 2, ["-c:a", "aac", "-b:a", "192k"], ["-c:v", "mpeg4"], [], "lossy"),
        ("mkv video + flac", "v_flac.mkv", 48000, 2, ["-c:a", "flac"], ["-c:v", "mpeg4"], [], "exact"),
        ("mkv video + opus", "v_opus.mkv", 48000, 2, ["-c:a", "libopus", "-b:a", "160k"], ["-c:v", "mpeg4"], [], "lossy"),
        ("mkv video + ac3", "v_ac3.mkv", 48000, 6, ["-c:a", "ac3", "-b:a", "448k"], ["-c:v", "mpeg4"], [], "lossy"),
        ("mka vorbis", "f.mka", 44100, 2, ["-c:a", "libvorbis", "-q:a", "6"], None, [], "lossy"),
        ("webm video(vp9) + opus", "v.webm", 48000, 2, ["-c:a", "libopus", "-b:a", "160k"], ["-c:v", "libvpx-vp9", "-b:v", "200k"], [], "lossy"),
        ("webm video(vp9) + vorbis", "v_vorbis.webm", 44100, 2, ["-c:a", "libvorbis", "-q:a", "6"], ["-c:v", "libvpx-vp9", "-b:v", "200k"], [], "lossy"),
        ("ogg opus mono 16k source", "f_16k.opus", 16000, 1, ["-c:a", "libopus", "-b:a", "48k"], None, [], "lossy48"),
        ("wma v2", "f.wma", 44100, 2, ["-c:a", "wmav2", "-b:a", "192k"], None, [], "lossy"),
        ("ac3 5.1", "f.ac3", 48000, 6, ["-c:a", "ac3", "-b:a", "448k"], None, [], "lossy"),
        ("wavpack", "f.wv", 44100, 2, ["-c:a", "wavpack"], None, [], "exact"),
        ("mp2", "f.mp2", 44100, 2, ["-c:a", "mp2", "-b:a", "256k"], None, [], "lossy"),
        ("amr-less 8k mp3", "f_8k.mp3", 8000, 1, ["-c:a", "libmp3lame", "-b:a", "32k"], None, [], "lossy"),
        ("mp4 with two audio tracks", "v_2a.mp4", 44100, 2, ["-c:a", "aac", "-b:a", "192k"], ["-c:v", "mpeg4"], ["-map", "1:v", "-map", "0:a", "-map", "0:a"], "lossy"),
        ("video only (no audio)", "v_silent.mp4", 44100, 2, ["-an"], ["-c:v", "mpeg4"], [], "noaudio"),
    ]
    for i, (label, name, rate, ch, aenc, venc, cargs, kind) in enumerate(FCASES):
        base = os.path.join(WORK, f"ffsrc{i:02d}.wav")
        sf.write(base, signal(rate, ch, 2.0), rate, subtype="PCM_24")
        src = os.path.join(WORK, name)
        args = ["-i", base]
        if venc:
            args += VIDEO + venc
        ok, err = ffmpeg(*args, *cargs, *aenc, src)
        if not ok:
            rows.append((label, "SKIP", f"ffmpeg could not create it: {err.splitlines()[-1] if err else '?'}"))
            continue
        probe = run("probe", src)
        if kind == "noaudio":
            good = probe.returncode != 0 and "no audio track" in probe.stderr
            rows.append((label, "REFUSED" if good else "FAIL", probe.stderr.strip().splitlines()[-1] if probe.stderr.strip() else "accepted?!"))
            failures += not good
            refused += good
            continue
        refp = os.path.join(WORK, f"ffref{i:02d}.wav")
        ok, err = ffmpeg("-i", src, "-map", "0:a:0", "-c:a", "pcm_f32le", refp)
        if not ok or probe.returncode != 0:
            rows.append((label, "FAIL", (probe.stderr.strip() or err).splitlines()[-1]))
            failures += 1
            continue
        ref, ref_rate = sf.read(refp, dtype="float32", always_2d=True)
        info = json.loads(probe.stdout)
        m, s = info["media"], info["stats"]
        out = os.path.join(WORK, f"ffout{i:02d}.wav")
        conv = run("export", src, "-o", out, "--bits", "32")
        if conv.returncode != 0:
            rows.append((label, "FAIL", conv.stderr.strip().splitlines()[-1])); failures += 1; continue
        got, got_rate = sf.read(out, dtype="float32", always_2d=True)
        problems = []
        want_rate = 48000 if kind == "lossy48" else rate   # Opus always decodes at 48 kHz
        if got_rate != ref_rate or got_rate != want_rate:
            problems.append(f"rate {got_rate} (ffmpeg {ref_rate})")
        if got.shape[1] != ref.shape[1] or got.shape[1] != ch:
            problems.append(f"channels {got.shape[1]} (ffmpeg {ref.shape[1]})")
        if info["decode_errors"]:
            problems.append(f"{info['decode_errors']} decode errors")
        detail = f"[{info['backend']}] {m['codec']}, {got.shape[0]} frames"
        # Same file with FFmpeg unavailable: it must either still be timed
        # right, or say that it is not, or be refused. Never silently wrong.
        alone = run_without_ffmpeg("probe", src)
        if alone.returncode != 0:
            detail += "; without FFmpeg: refused"
        else:
            solo = json.loads(alone.stdout)
            extra = solo["stats"]["frames"] - ref.shape[0]
            flagged = not solo["timing_exact"]
            detail += f"; without FFmpeg: {extra:+d} frames, {'flagged inexact' if flagged else 'exact'}"
            if extra != 0 and not flagged and name != "f.aac":
                problems.append("SILENTLY mistimed without FFmpeg")
        if not problems:
            if kind == "exact":
                if got.shape != ref.shape or float(np.max(np.abs(got - ref))) > 2 ** -23:
                    problems.append(f"differs from ffmpeg decode ({got.shape} vs {ref.shape})")
                else:
                    detail = detail.replace(" frames;", " frames, identical to ffmpeg decode;", 1)
            else:
                snr, lag = best_alignment(ref[:, 0], got[:, 0], 2400)
                dlen = got.shape[0] - ref.shape[0]
                same = "same decoder" if info["backend"] == "ffmpeg" else f"SNR vs ffmpeg {snr:.1f} dB"
                detail = detail.replace(" frames;", f" frames, {same}, offset {lag:+d}, length {dlen:+d};", 1)
                if snr < 40:
                    problems.append(f"waveform SNR vs ffmpeg only {snr:.1f} dB")
                # A start offset means the track would play out of sync with
                # lyrics/pitch data measured on another decoder: report it.
                if lag != 0 or dlen != 0:
                    problems.append("timing differs from ffmpeg")
        rows.append((label, "FAIL" if problems else "OK", (detail + " -- " + "; ".join(problems)) if problems else detail))
        failures += bool(problems)

# Our exports must be readable by an independent decoder.
src = os.path.join(WORK, "export-src.wav")
ref = signal(44100, 2, 2.0)
sf.write(src, ref, 44100, subtype="FLOAT")
ref32 = ref.astype(np.float32)
for label, name, extra, bits in (("export flac 16", "e16.flac", ["--bits", "16", "--no-dither"], 16), ("export flac 24", "e24.flac", ["--bits", "24"], 24),
                                 ("export wav 16", "e16.wav", ["--bits", "16", "--no-dither"], 16), ("export wav 24", "e24.wav", ["--bits", "24"], 24), ("export wav f32", "ef.wav", ["--bits", "32"], 32)):
    out = os.path.join(WORK, name)
    r = run("export", src, "-o", out, *extra)
    if r.returncode != 0:
        rows.append((label, "FAIL", r.stderr.strip())); failures += 1; continue
    got, rate = sf.read(out, dtype="float64", always_2d=True)
    if bits == 32:
        expect = ref32.astype(np.float64)
    else:
        # Round half away from zero, as the exporter does (np.round is half-to-even,
        # and float32 input lands exactly on .5 LSB surprisingly often at 24 bit).
        scaled = ref32.astype(np.float64) * 2 ** (bits - 1)
        expect = np.sign(scaled) * np.floor(np.abs(scaled) + 0.5) / 2 ** (bits - 1)
    ok = rate == 44100 and got.shape == expect.shape and float(np.max(np.abs(got - expect))) == 0.0
    rows.append((label, "OK" if ok else "FAIL", f"read back by libsndfile {sf.__libsndfile_version__}: {'bit-exact' if ok else 'MISMATCH'}, {got.shape[0]} frames"))
    failures += not ok
out = os.path.join(WORK, "e48k.wav")
r = run("export", src, "-o", out, "--rate", "48000", "--bits", "24")
got, rate = sf.read(out, dtype="float64", always_2d=True)
ok = r.returncode == 0 and rate == 48000 and got.shape[0] == 96000
rows.append(("export 44.1k -> 48k", "OK" if ok else "FAIL", f"{got.shape[0]} frames at {rate} Hz"))
failures += not ok

width = max(len(r[0]) for r in rows)
for label, status, detail in rows:
    print(f"{label:<{width}}  {status:<12} {detail}")
print(f"\n{sum(r[1] == 'OK' for r in rows)} ok, {refused} correctly refused, {failures} failed, {sum(r[1] == 'SKIP' for r in rows)} skipped (of {len(rows)})"
      f"  [FFmpeg backend: {'on' if FFDIR else 'off'}]")
sys.exit(1 if failures else 0)
