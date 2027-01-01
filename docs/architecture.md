# How Sonatina processes a song

[Desktop overview](../README.md) · [Install](setup.md) · [Measurements](validation.md) · [Limits](limitations.md)

## 1 · Project, recording and playback

```mermaid
flowchart LR
  F["Media or stems"] --> D["Decode · resample"]
  D --> A["Original asset"]
  A --> B["Backing track"]
  A --> S["Optional separator"]
  S --> B
  S --> G["Guide vocal"]
  G --> P["Melody + phrase boundaries"]
  G --> H["Headphone mix"]
  B --> H
  M["Microphone"] --> I["Capture buffer"]
  I --> T["Recorded take"]
  I --> V["Live pitch estimate"]
  P --> Q["Timing + pitch comparison"]
  V --> Q
  T --> Q
  I --> C["Optional live correction"]
  C --> H
  T --> E["Editable notes + clips"]
  E --> R["Mix, render, export"]
  B --> R
  classDef voice fill:#f9c5b4,color:#211625,stroke:#bf715d
  classDef ref fill:#b4e8fa,color:#10243e,stroke:#47779f
  classDef mix fill:#aeefdb,color:#122732,stroke:#44816c
  class M,I,T,V,C,E voice
  class A,B,G,P,S ref
  class H,R,Q mix
```

Blue boxes are sources and references. Coral follows the singer. Green indicates output or comparison. The guide has a playback route and a measurement route. Raising its fader changes the monitor mix. It does not create a digital input to the dry recording. A microphone can still pick up loudspeakers or a loopback device.

An `.amsproj` directory contains project metadata and assets. The project keeps original media separate from derived results. Separation records the settings and source identity, so a matching result can be reused. Edits describe what to render. For a backup, copy the complete project with the app closed.

**Audio deadlines.** The device path exchanges samples through bounded buffers. File decoding, resampling, analysis and long-running inference happen away from the real-time callback. A small buffer reduces waiting but also reduces the time available to survive a late callback. Different device clocks can drift. The [clock tables](data/monitor.csv) measure simulated packet schedules and include a separate voice stream and exclusive-device configurations.

**Scoring.** A reference pitch curve is built from the estimated lead vocal. The recording is aligned by phrase. The scorer compares pitch and coverage and reports timing separately. A configured transposition moves the target. An octave-equivalent performance can still agree. Silence or insufficient overlap can yield no score. See [the comparison code](../crates/ams-sing/src/score.rs) and [lead selection](../crates/ams-sing/src/melody.rs).

![A practice line with pitch reference, microphone route, take and corrected contour](images/sing.png)

## 2 · Two pitch processors

| | While singing | After recording |
|---|---|---|
| Input | Current pitch estimate and recent audio | Complete take, editable note regions, optional reference |
| Synthesis | Two interpolated delay taps about one pitch period apart with complementary raised-cosine weights | Time-domain pitch-synchronous overlap-add, using short waveform grains around glottal cycles |
| Controls | Target mode, strength, transition behavior, tolerance and monitoring | Target pitch, drift, note boundaries, timing, dynamics, harmony and mix |
| Practical check | Compare with dry monitoring before lowering the buffer | Loop a transition, compare raw and processed audio at matched levels and check the exported result |

Strength changes how far a note moves toward the target. Naturalness affects the treatment of expressive variation. They interact. A guide built from a wrong note can make stronger correction sound worse. The correction engine is Sonatina's own DSP. It does not require the Antares plug-in. See [live tuning](../crates/ams-engine/src/deck/live_tune.rs) and [offline synthesis](../crates/ams-tune/src/lib.rs).

![The lower lane edits gain. The inspector follows the selected channel and separates sends, inserts and return settings.](images/arrange.png)

The horizontal scale is project time. Moving a clip changes when the source is heard. Trimming changes which source samples are used. Fades soften discontinuities. Automation changes gain, pan or sends along the timeline. Inserts process a channel. A send feeds a parallel effect whose return can outlast the source. Keep a little space at the end when comparing exports.

## 3 · Local generation

```mermaid
flowchart TD
  U["Description + controls"] --> A{"Lyric source"}
  A -->|User| L["Section-tagged lyrics"]
  A -->|Optional| W["Gemma 4 E4B via llama.cpp"]
  W --> L
  A -->|Instrumental| K["Request + seed"]
  L --> K
  X["Optional reference contour"] --> Y["ABC representation"]
  Y --> K
  K --> J["Job queue · worker protocol"]
  J --> P["Flash looped LM · INT4"]
  P --> T["Plan · optional score · 25 music tokens/s"]
  T --> D["DiT · latent windows"]
  D --> V["Spectral decoder · inverse STFT"]
  V --> Z["48 kHz stereo draft"]
  Z --> O["Audition · versions · save"]
  classDef input fill:#dce7fe,color:#142744,stroke:#6282b2
  classDef model fill:#fed4bd,color:#321d2d,stroke:#ac6c60
  classDef result fill:#adf1dc,color:#142c27,stroke:#518f75
  class U,A,L,W,X,Y,K input
  class J,P,T,D,V model
  class Z,O result
```

The Rust client uses a separate Python process. JSON lines carry requests, progress, errors and cancellation. Files carry audio. A queue coordinates memory-intensive transcription, lyric and composition jobs. The runtime can select a staged render or overlapping generation and rendering according to device capabilities and memory. The default idle timeout is five minutes.

[ACE Music](https://acemusic.ai) v1 Flash consumes a description, control fields and optional lyrics. The local worker implements inference in PyTorch. The installer uses a fixed model revision, reads safetensors and fetches no upstream model Python files. The generated plan and optional ABC score precede the music token sequence. A melodic reference encodes a contour. It cannot guarantee the original timbre, timing, accompaniment or wording. The [worker](../workers/acemusic/sonatina_acemusic.py) and [Rust client](../crates/ams-infer/src/compose.rs) document the interface.

![The Flash-only configuration with manual lyrics and native WAV delivery](images/compose.png)

## Components

| Source | Responsibility | Building blocks |
|---|---|---|
| [ams-app](../crates/ams-app) · [ams-cli](../crates/ams-cli) | Desktop workspace and command-line operations | [egui / eframe](https://github.com/emilk/egui), [clap](https://github.com/clap-rs/clap) |
| [ams-core](../crates/ams-core) · [ams-project](../crates/ams-project) | Audio types, asset references, package checks and project persistence | [Serde](https://serde.rs/), [BLAKE3](https://github.com/BLAKE3-team/BLAKE3) |
| [ams-media](../crates/ams-media) · [ams-dsp](../crates/ams-dsp) | Decode, export, resampling, pitch, noise reduction and effects | [Symphonia](https://github.com/pdeljanov/Symphonia), [Rubato](https://github.com/HEnquist/rubato), [flacenc](https://crates.io/crates/flacenc), optional [FFmpeg](https://ffmpeg.org/legal.html) |
| [ams-engine](../crates/ams-engine) | Playback, capture, monitor buffers and device handling | [CPAL](https://github.com/RustAudio/cpal), [rtrb](https://github.com/mgeier/rtrb), Windows audio paths |
| [ams-sing](../crates/ams-sing) · [ams-tune](../crates/ams-tune) | Reference, scoring, lyrics, MIDI and vocal editing | Rust DSP, [adapted OpenCC data](../crates/ams-sing/data/opencc/README.md) |
| [ams-render](../crates/ams-render) · [ams-stems](../crates/ams-stems) | Offline mix and separated assets | [Demucs](https://github.com/facebookresearch/demucs) adapter and project caches |
| [ams-infer](../crates/ams-infer) | Model store, worker lifecycle, inference providers | [ONNX Runtime](https://onnxruntime.ai/), [PyTorch](https://pytorch.org/), [llama.cpp](https://github.com/ggml-org/llama.cpp) via optional lyric and ASR tools |
| [ams-share](../crates/ams-share) | Local peer discovery and selected transfers | Local networking, explicit transfer UI and project validation |

## Network and license boundaries

The optional setup downloads dependencies and model files from upstream hosts. Those hosts receive normal download requests. The local inference path does not require sending a recording to a hosted generation service. The transcription worker communicates with a loopback server. Local sharing intentionally sends selected data to another device. The community update button opens the repository release page.

The repository license covers original Sonatina code. See [NOTICE](../NOTICE), the [OpenCC modifications](../crates/ams-sing/data/opencc/README.md), [MPL text](MPL-2.0.txt) and release notices for third-party components. Review the [Flash agreement and acceptable use policy](https://huggingface.co/ACE-Music/ACE-Music-V1-Flash/blob/main/LICENSE) before use, particularly attribution, commercial use, services and end-user terms in sections 3–5. The distribution of a recording, code and model weights can involve different rights. Verify your intended use and every external build separately.
