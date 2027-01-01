# Validation and measurements

[Home](../README.md) · [Architecture](architecture.md) · [Known limitations](limitations.md)

The public desktop build and the model-equipped reference configuration answer different questions. Results below identify which one was measured. Only aggregate values and synthetic scenario labels are included. No recordings, raw logs, machine paths or project history are needed to read the results.

## Public build · Windows x64

Rust 1.99.1, Cargo 1.99.1, Windows MSVC, Intel Core Ultra 9 275HX. The Rust suite used the optimized development profile, four test threads and an isolated library. Windows release builds used 12 code generation units, no LTO and no debug information. Different configurations can change timings.

| Check | Result | Scope |
|---|---:|---|
| Locked Rust workspace | **966 passed · 0 failed · 47 ignored** | [Counts per target](data/tests.csv), including test binaries and integration suites |
| Explicitly selected ignored engine tests | 9 passed · 0 failed | 6 desktop profiles, 1 additional shared-engine simulation and 2 reused test cases in the allocation harness. These are a subset of the 47. |
| Standalone pitch experiment | 2 passed | Repeats 2 tests from the workspace with measurement output enabled |
| First-run installer | 9 passed | Offline unit tests for integrity, resumption, HTTP range errors, unexpected files, path safety and dependency lock structure |
| Portable ZIP | 46 entries · 22,571,344 bytes | Archive CRC, SHA-256, extraction into a path containing a space, setup decline, native CLI probe, new project, import, info and WAV export |
| Native export | 48,000 stereo frames | One second of synthetic 440 Hz input rendered to 24-bit / 48 kHz WAV |

The main suite exercises UI state, project persistence, effects, scoring, pitch correction, worker protocols, local transfer, path handling and media conversion. Tests with external prerequisites can return early. A passing harness count alone cannot establish that a specific optional runtime or device ran. Never enable every ignored test indiscriminately. Some expect a disposable library, specific devices, large models or auxiliary processes.

### Flash installation

The [lock](../setup/flash-lock.json) lists 14 files for the INT4 model package. All 14 model URLs and the three PyTorch wheels returned valid partial-content responses. The embedded Python environment downloaded and loaded the CPU build of PyTorch 2.15.0 and tokenizers 0.23.3. A partial 12,807,982-byte tokenizer file resumed from byte 2,147,483 and matched SHA-256. The full model integrity test reused existing weights and checked their hashes. The release executable reported **Model ready**. Generation without command-line acceptance of the model terms was rejected.

The new installer was not used for a complete cold download of all 8.59 GB or a fresh CUDA installation. It has no published multi-device reliability rate. The render timings below were obtained separately.

## Pitch detection · synthetic voices

[All 81 measurement rows](data/detector.csv) · [Generator and scoring](../crates/ams-dsp/tests/pitch_accuracy.rs)

The test synthesizes vowels and a known fundamental contour. It excludes frames straddling a note edge using an interval of ±30 ms. Correct pitch means absolute error below 50 cents divided by eligible sung frames. Recall counts any detected pitch on sung frames. False alarms count pitch detections on eligible silent frames. The mean absolute error in cents uses **only correct frames**. A low cents error can therefore coexist with many missed notes.

| Synthetic condition | Correct | Octave errors | Recall | False alarms | Mean error, cents |
|---|---:|---:|---:|---:|---:|
| Worst steady-note summary, three vowels | 100.0% | 0.0% | 100.0% | 0.0% | 0.5 |
| Vibrato, 5.5 Hz, ±60 cents | 100.0% | 0.0% | 100.0% | 0.0% | 8.1 |
| Vibrato, 6.5 Hz, ±100 cents | 100.0% | 0.0% | 100.0% | 0.0% | 19.1 |
| Vowel a, clean phrase | 99.7% | 0.0% | 100.0% | 0.0% | 2.5 |
| Vowel a, small room | 94.5% | 0.0% | 99.2% | 37.4% | 3.7 |
| High phrase, room + noise + backing | 67.9% | 9.2% | 96.6% | 46.1% | 5.3 |
| Same high phrase after bleed reduction | 94.8% | 0.0% | 100.0% | 25.5% | 4.3 |

The last two rows show why headphone monitoring matters. The recovery is substantial on this signal, but a quarter of the silent frames are still classified as pitched. These frame metrics do not equal an end-user grade. The [take score](../crates/ams-sing/src/score.rs) weights pitch 50%, timing 18%, stability 10%, breath 10% and coverage 12%, subject to alignment and evidence checks.

### Correction and expression

[All 25 correction cases](data/pitch.csv) · [Live processor](../crates/ams-engine/src/deck/live_tune.rs)

At +20 cents with no vibrato, natural mode left a +5.0-cent median at 75% strength. At +60 cents the guided case measured +12.5 cents at 75% and 0.0 at full strength. Each of these cases had 196 observations. For a centered ±35-cent vibrato the dry 5th / 50th / 95th percentiles were −33.4 / −0.5 / +33.5 cents. Natural correction at 75% produced −33.8 / −0.9 / +33.9. This checks pitch behavior on clean signals. It cannot certify timbre or rule out artifacts in speech-like consonants, layered effects or a noisy take.

## Monitoring · simulated device clocks

[36 clock scenarios](data/monitor.csv) · [Simulation](../crates/ams-engine/src/deck/monitor_bench.rs)

These measurements model capture and playback packets. The tables combine phase sweeps. Mean values average the runs, P99 is the largest per-run P99, and gaps are summed. The reported UI estimate and simulated delay have separate columns in the CSV. Physical converter latency, Bluetooth buffering and acoustic propagation need an external loopback measurement.

| Path and schedule | Mean ms | P99 ms | Maximum ms | Voice gaps | Lost voice ms |
|---|---:|---:|---:|---:|---:|
| Combined, 10 ms input/output | 29.15 | 34.93 | 35.00 | 1 | 10.0 |
| Separate voice, 10 ms input/output | 18.11 | 22.87 | 22.87 | 0 | 0.0 |
| Separate voice, 3 ms input/output | 7.76 | 9.18 | 9.18 | 0 | 0.0 |
| Separate voice, 2.7 ms with late wake-ups | 10.84 | 19.15 | 196.95 | 60 | 260.5 |
| Exclusive, 144 / 144 frames | 9.80 | 11.24 | 11.25 | 3 | 22.5 |
| Exclusive, 144 / 144 with late wake-ups | 12.35 | 20.15 | 20.17 | 43 | 345.5 |
| Exclusive, 480 / 480 frames | 27.13 | 32.04 | 32.25 | 1 | 12.9 |

Short periods can produce a lower average and a worse interruption rate under load. A stable 10 ms period may be preferable on a machine that misses deadlines.

## Reference configuration with optional components

These runs used a desktop installation with additional local dependencies. They illustrate individual workflows. They were not repeated as part of the clean ZIP check.

| Task | Input and method | Observation |
|---|---|---|
| Lyric writing to Flash rendering | Eight original Chinese lines, INT4, one 60 s song | 48 kHz stereo. Generation stage about 56 s, entire test 70.45 s. Peak sample 0.891251. Worker reported about 4 GB of GPU memory. |
| HTDemucs on ONNX Runtime | 16 s, 48 kHz input, four CPU threads, three segments | 8.5 s, about 1.88× real time. Vocals, drums, bass and other. No separation quality score follows from runtime alone. |
| Studio layout | Nine UI languages, 1120×720, 1280×800 and 1600×900, six states each | 162 geometry checks without a reported violation. This does not cover every page or display scale. |
| Render with effect tail | 16 s source, project duration 17.392645833 s after effects | Stereo outputs matched the rendered duration within one sample. The tail retained signal. |

| Output | Frames per channel | Absolute peak |
|---|---:|---:|
| 16-bit WAV, 44.1 kHz | 767,016 | 0.885529 |
| 24-bit WAV, 44.1 kHz | 767,016 | 0.885530 |
| 24-bit FLAC, 192 kHz | 3,339,388 | 0.890535 |
| 24-bit ALAC, 192 kHz | 3,339,388 | 0.890535 |

The two 192 kHz files yielded the same decoded PCM hash. That verifies agreement between these outputs. It does not imply additional source detail at the higher rate.

A separate delay-return benchmark processed 30 seconds of stereo audio at 48 kHz. Median time over nine alternating runs is shown in milliseconds. Each result matched the scalar comparison sample for sample. The short signal occupies the first ten seconds of the same buffer.

| Feedback | Full signal | Short signal |
|---|---:|---:|
| 0% | 3.707 | 2.750 |
| 22% | 3.628 | 19.420 |
| 65% | 2.830 | 3.512 |

This isolates one effect. It does not predict total export time or monitor latency.

## Reproduce the public checks

```powershell
cargo test --locked --workspace --no-fail-fast
python -I -B tests/test_setup.py
cargo test --locked --workspace --test pitch_accuracy -- --nocapture --test-threads=1
cargo test --locked -p ams-engine -- --ignored --nocapture --test-threads=1 delay_table monitor_cpu_profile monitor_expression_profile response_table
```

Read the [installation guide](setup.md) for the portable smoke test. For a hardware report, specify the measured signal path, driver, sample rate, buffer size, warm-up and repetitions. Publish aggregate data and synthetic inputs only.
