# Install and run Sonatina Desktop

[Home](../README.md) · [Windows x64 ZIP](https://github.com/Limburgite/Sonatina-Public/releases/download/v0.1.4/Sonatina-Desktop-0.1.4-Windows-x64.zip) · [Release and SHA-256](https://github.com/Limburgite/Sonatina-Public/releases/tag/v0.1.4) · [ACE Music](https://acemusic.ai)

## Windows quick start

1. Download the named **Windows x64 ZIP** under Assets. GitHub's automatic source archives require compilation. Compare `Get-FileHash .\Sonatina-Desktop-0.1.4-Windows-x64.zip -Algorithm SHA256` with the published checksum. These are unsigned community binaries. If you have doubts, inspect the scripts and build from source.
2. Extract **all** files together to a short writable folder on an NTFS disk. A model file exceeds the FAT32 file size limit. Avoid long, network or synchronized paths. Launch `Sonatina.exe` directly for editing. A fresh profile exports WAV at 24-bit / 48 kHz.
3. For composition, close Sonatina and double-click `Setup-Flash.cmd`. Review `licenses/ACE-Music-LICENSE.txt`, especially section 5 and Exhibit A. Enter `YES` only if you agree. Select a runtime or press Enter to use the suggestion. No system Python, package manager or administrator account is required.
4. The installer uses a private Python directory. It obtains packages from PyPI and PyTorch and model files from Hugging Face. It checks sizes and SHA-256 before accepting them. It verifies the runtime with a tensor operation, including on the GPU for CUDA. Keep 22 GB free for installation. Reserve extra space for projects.
5. The app opens when setup succeeds. Choose **Compose → Instrumental** for a short test, or **With lyrics** to supply text. Keep **AI lyrics** off unless the separate lyric writer is installed. Start with one short version. Accept the in-app usage terms when prompted. Audition a completed draft and save it as WAV.
6. Reopen `Sonatina.exe` directly for future sessions. Keep `acestep-runtime` and `models` alongside the executable. Verify installed Flash weights with `.\ams.exe compose --verify`. This command does not start inference.

| Choice | Intended environment | PyTorch wheel, decimal | Qualification |
|---|---|---:|---|
| `cpu` | x64 CPU, including PCs with no supported NVIDIA driver | 127 MB | Slowest option. Tested for installation and tensor execution. |
| `cu128` | NVIDIA with a compatible CUDA 12.8 driver | 2.86 GB | Compatibility option using PyTorch 2.9.1. Validate your GPU locally. |
| `cu132` | Recent NVIDIA driver with CUDA 13.2 support | 2.11 GB | PyTorch 2.15.0. Driver version is only a suggestion. The runtime probe must succeed. |

All modes add the same 8,592,787,247 bytes of model files, including licenses, and common Python dependencies. This package installs the INT4 language model. The DiT alone is 5,875,962,576 bytes. The launcher checks for NVIDIA's driver utility. AMD and Intel systems should choose CPU here. The optional Vulkan experiments require extra libraries and have no speed guarantee. A successful tensor test does not guarantee enough memory for a full song.

### If setup stops

- **Interrupted download** — Reopen the launcher with the same mode. It rechecks completed files and resumes partial downloads where the server supports ranges. Keep the `.sonatina-part` files. A server may require restarting a file.
- **Unexpected file** — Setup preserves existing files that fail verification. Check the named file, move it aside manually and retry. Never place projects inside the model folder.
- **Driver error** — Close Sonatina, verify the graphics driver and [Microsoft's x64 Visual C++ runtime](https://learn.microsoft.com/en-us/cpp/windows/latest-supported-vc-redist). To switch an existing runtime, move only the generated `acestep-runtime` directory aside and rerun setup. Verified model files can be reused.
- **Network restrictions** — This workflow needs access to the upstream file hosts. There is no model mirror in this release. The lock lists individual URLs or the exact model revision. Avoid unofficial replacements.
- **Only editing is needed** — Launch the application directly. To reclaim downloaded model space later, close it and remove only the Flash model and its dedicated runtime after confirming they belong to this installation. Keep your library and projects.

## Components

| Capability | Included or required | Configuration for a source build |
|---|---|---|
| Desktop, CLI, project format, native audio, pitch analysis, tuning, arrangement, WAV and common FLAC settings | Included | Native Windows audio devices. Use a wired headset when monitoring. |
| Local composition | First-run installer | `AMS_FLASH_PYTHON` points to Python with PyTorch and tokenizers. `AMS_FLASH_MODELS` points directly to the [model folder](https://huggingface.co/ACE-Music/ACE-Music-V1-Flash/tree/24af681c6be59f85cca8213a898de2e0b854ea04). Exact files and hashes are in [flash-lock.json](../setup/flash-lock.json). |
| Lyric drafting | Separate [Gemma 4 E4B GGUF](https://huggingface.co/unsloth/gemma-4-E4B-it-qat-GGUF) and llama.cpp | Put `llama-completion.exe`, required DLLs and the [specified GGUF](../scripts/lyric_model.json) under `tools/lyricist`. Set `SONATINA_TOOLS` to the absolute tools directory. |
| Transcription | Separate [Qwen3-ASR 1.7B](https://huggingface.co/Qwen/Qwen3-ASR-1.7B) Q8_0 and matching projector | Use `tools/qwen3-asr` with [runtime and speech files](../workers/qwen_asr_manifest.json). Keep [the ASR worker](../workers/qwen_asr.py) and manifest under `workers` beside `tools`. Requires the Python runtime too. |
| Separation | Separate [ONNX Runtime](https://onnxruntime.ai/) and model package | Set `AMS_ONNXRUNTIME` to the library and `AMS_MODELS` to the store. [HTDemucs conversion](../scripts/export_htdemucs.py) uses torch, demucs, onnx, onnxruntime and NumPy. Review model rights before obtaining weights. See `ams models --help`. |
| MP3, AAC, ALAC, some input containers and high-rate FLAC | External [FFmpeg](https://ffmpeg.org/) | Set `AMS_FFMPEG` to a trusted executable or provide it on PATH. The selected build determines codec availability. |

## Build

Use a Windows x64 MSVC Rust toolchain, Visual Studio C++ Build Tools, a Windows SDK and Git. The lockfile describes the Rust dependencies. Optional model files are unnecessary for standard Rust builds.

```powershell
git clone https://github.com/Limburgite/Sonatina-Public.git
Set-Location Sonatina-Public
cargo build --locked --release --workspace
cargo test --locked --workspace
$env:AMS_LIBRARY = Join-Path $env:TEMP 'Sonatina-Sandbox'
.\target\release\ams.exe --help
.\target\release\Sonatina.exe
```

Keep the default community channel. To use the first-run installer with your own build, put both executables in a new folder, copy `setup`, `Setup-Flash.cmd` and the model license files there as described in [the packaging script](../scripts/package_desktop.py). Running the packaging script assembles the same layout. Use `python -I -B scripts/package_desktop.py` with Python 3.12 after compiling. Set `--bin-dir` if you changed the Cargo target directory. The script downloads the embedded interpreter and license documents, verifies their hashes and collects local Cargo notices. The release includes the [CPython embeddable distribution](https://www.python.org/downloads/release/python-31210/) under its accompanying license.

### Check the native path with a recording you own

```powershell
$ams = '.\target\release\ams.exe'
& $ams probe .\voice.wav
& $ams new .\practice.amsproj --name Practice
& $ams import .\practice.amsproj .\voice.wav --ack-rights
& $ams info .\practice.amsproj
& $ams export .\practice.amsproj --out .\mix.wav --bits 24 --rate 48000
```

The CLI requires `--accept-ace-terms` for generation after reviewing the [model agreement](https://huggingface.co/ACE-Music/ACE-Music-V1-Flash/blob/main/LICENSE). Use `ams compose --help` for flags. No private signing keys, model payloads, user projects or records are required in Git.
