# Sonatina Desktop

**English** · [简体中文](docs/languages/zh-Hans.md) · [繁體中文](docs/languages/zh-Hant.md) · [日本語](docs/languages/ja.md) · [한국어](docs/languages/ko.md) · [Deutsch](docs/languages/de.md) · [Español](docs/languages/es.md) · [Français](docs/languages/fr.md) · [Português (Brasil)](docs/languages/pt-BR.md)

**Sing over a backing track, correct individual notes, arrange a mix and write original music on a Windows PC.** Sonatina keeps the recording, the guide vocal and the editable mix separate. You can listen to the guide while recording, repeat a difficult line, then compare the raw performance with a corrected version in the same project.

[**Download for Windows x64**](https://github.com/Limburgite/Sonatina-Public/releases/download/v0.1.4/Sonatina-Desktop-0.1.4-Windows-x64.zip) · [Release and checksum](https://github.com/Limburgite/Sonatina-Public/releases/tag/v0.1.4) · [Installation](docs/setup.md) · [Signal flow](docs/architecture.md) · [Test data](docs/validation.md) · [Known limitations](docs/limitations.md)

![Three tracks on a shared timeline, with gain automation and the selected vocal channel at right](docs/images/arrange.png)

### Two ways to start

1. **Record and edit** — Extract the entire ZIP into a short, writable folder. Open **Sonatina.exe**. Use WAV stems you have permission to edit. For a first mix, import the vocal and backing track separately, monitor through wired headphones and export a 24-bit WAV.
2. **Compose locally** — Close the app and double-click **Setup-Flash.cmd** in the extracted folder. Read the terms and select a runtime. The installer fetches and verifies the INT4 edition of ACE Music v1 Flash plus its decoder, DiT, tokenizers and Python dependencies. Reserve 22 GB for installation. The first download needs internet. Later sessions can run offline. The model comes from [ACE Music](https://acemusic.ai) under its [own license](https://huggingface.co/ACE-Music/ACE-Music-V1-Flash/blob/main/LICENSE).

The ZIP includes the app, CLI, embedded Python and setup tool. The model files alone total 8.59 GB and download on demand. **Flash handles manual lyrics and instrumentals.** Automatic lyric writing, speech recognition, source separation and additional codecs each use separate optional components. See [what is included](docs/setup.md#components).

### A take from start to finish

![Practice mode with a reference melody, lyric line, score components and a comparison of raw and corrected pitch](docs/images/sing.png)

| Work area | What to try | What to watch |
|---|---|---|
| Library and Extract | Import a track, attach timed lyrics, or derive vocals and accompaniment. HTDemucs also offers drums, bass, other and vocals. | A finished stereo mix rarely yields perfectly isolated instruments. |
| Sing | Set the key and tempo, toggle the guide, loop a phrase, record another take and inspect pitch relative to the melody. | The microphone can pick up speakers. Use headphones and check the recording device. |
| Tune | Compare the raw take with a guided correction. Split or merge note regions, adjust pitch drift, transitions, timing and sibilance protection. | Listen to consonants and vibrato after large shifts. Use A/B and bypass. |
| Arrangement | Trim, split, move or remove clips, adjust gain, pan and sends, add EQ or filters, automate changes and compare mixes. | The right-hand strip follows the selected channel. Check effect tails at the end of a render. |
| Compose | Describe the arrangement, supply lyrics or select Instrumental, choose duration and versions, audition drafts and retake a section. | A reference melody guides the result. Arrangement and wording may vary between takes. |
| Delivery | Export audio, stems or a melody as MIDI where available. Share selected material over a trusted local network. | Check the codec, sample rate, rights and contents before sharing. |

![Composition with manual lyrics, optional AI lyrics and a separate list of generated drafts](docs/images/compose.png)

For a first composition, choose **Instrumental**, enter a short description such as *Muted electric piano, brushed drums, slow 6/8, sparse bass, gradual build*, then select a short duration and one version. For vocals, choose **With lyrics**, leave **AI lyrics** off and supply one line per phrase. Tags such as `[verse]` and `[chorus]` describe sections. Keep a draft before changing the seed.

### What has been tested

The [validation report](docs/validation.md) separates reproducible tests, simulated audio clocks and measurements from a model-equipped workstation. It includes failures under scheduling stress, pitch percentiles, export checks and machine-readable data. A 60-second model output took about 56 seconds in one GPU run. A 16-second input separated in 8.5 seconds on CPU. Neither is a minimum hardware specification.

### Build and contribute

Windows x64 is the tested desktop target. Install [Rust with the MSVC toolchain](https://rustup.rs/) and Visual Studio C++ Build Tools with a Windows SDK. [Build instructions and model layout](docs/setup.md#build) cover an isolated library, CLI examples and the dependency map.

```powershell
cargo build --locked --release --workspace
cargo test --locked --workspace
.\target\release\Sonatina.exe
```

Sonatina's own code is available under [Apache-2.0](LICENSE). See [NOTICE](NOTICE) and [third-party components](docs/architecture.md#components). External model licenses and rights in recordings remain separate. This repository covers the desktop application only.

[Contributing](CONTRIBUTING.md) · [Report a reproducible problem](https://github.com/Limburgite/Sonatina-Public/issues)

**Credits** — Sonatina contributors, with assistance from Claude, ChatGPT and Gemini.
