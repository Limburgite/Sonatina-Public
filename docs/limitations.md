# Known limits and practical checks

[Desktop overview](../README.md) · [Measurements](validation.md) · [Installation](setup.md)

## Recording and pitch

| What you might hear or see | Why it happens | What to check first |
|---|---|---|
| A target note during an instrumental break | A surviving lead instrument or backing voice can look like a steady fundamental after separation. | Solo the estimated vocal. Check phrase boundaries against timed lyrics and compare an isolated vocal if available. |
| A score or trace while you are quiet | Loudspeaker bleed or a loopback input can deliver backing audio to capture. Noise reduction has limits. | Select the physical mic, wear closed headphones, lower the guide and compare a silent take. |
| Missing notes, low line scores or an octave jump | Breath, growl, vocal fry, rapid slides, very quiet passages and overlapping voices challenge a single-pitch estimator. | Confirm transposition and timing offset, then repeat a short line. The pitch comparison permits octave equivalence. |
| A hollow or electrical quality after correction | A wrong guide, excessive pitch movement or repeated corrections can disrupt transitions and consonants. | Compare the dry track with effects bypassed. Reduce the correction or adjust note boundaries first. Avoid doubling the live corrected track with the dry take by accident. |
| Audible lag or short gaps | Capture packets, output buffering, device clocks, driver scheduling, correction and wireless transport all contribute. | Start dry with wired headphones. Measure the interface and try another buffer size. Increasing a buffer can improve stability while adding delay. |

Scores describe acoustic agreement. They do not measure artistic quality or pronunciation. The breath component is an acoustic estimate. There is no validated population-wide singing accuracy figure. The synthetic detector tests do not establish reliability on commercial mixes.

## Time, tracks and formats

- LRC and SRT imports depend on the source timing. Sync the first and last line before editing individual syllables. Singing transcription can hallucinate in instrumental sections or miss repeated and stretched words. The desktop recognizer needs separate assets. No multilingual lyric word error rates or timestamp error distribution are established here.
- Four-stem separation groups remaining sources into **other**. Guitar, piano and strings can overlap in that output. Cymbal tails, reverb and harmonies can leak into the vocal stem. Separation time and fidelity are different metrics.
- Built-in clip and note editing target vocal production. General third-party plug-in hosting, complete notation editing and full DAW project interchange are outside the documented feature set. MIDI carries a note representation and timing, not the sound of the singer.
- Source material and effects determine output length. Delay and reverb can continue after the source ends. A 192 kHz export of a 48 kHz project resamples existing information. MP3, AAC, ALAC and some FLAC settings require additional codecs. Test WAV first.
- Keep a complete backup of each project folder before sharing or moving it. Use local sharing only on networks you trust. Check rights to songs, lyrics, voices and recordings.

## Models and distribution

- The Windows ZIP is a portable application with an online first-run Flash installer. Access to the upstream hosts is required for initial installation. CUDA support varies by driver, GPU and PyTorch build. CPU generation may take many minutes. Low available memory may disable early preview or prevent completion. The installer does not configure Vulkan, DirectML, ASR, automatic lyric drafting or separation.
- Flash can skip, repeat or change words, drift from a reference and produce unwanted artifacts. Inspect every version and confirm permission to use source material and outputs. A repeatable seed helps comparisons within one software and hardware configuration. It cannot guarantee bit-identical output across hardware.
- The model queue limits concurrent heavy inference within the app. It cannot reserve GPU memory against other programs. Some workers persist briefly for reuse. Release them before another memory-intensive job.
- This release targets Windows x64. No macOS, Linux, ARM64 or mobile binary has been validated for it. Layout checks do not cover every font, scaling factor or input method. The binaries are unsigned. The community build directs manual update checks to GitHub. Automatic installation of publisher updates is disabled.
- Review [ACE Music](https://acemusic.ai) [license sections 3–5 and Exhibit A](https://huggingface.co/ACE-Music/ACE-Music-V1-Flash/blob/main/LICENSE) for the applicable terms. In particular, services focused on music generation have separate licensing conditions. Revenue alone cannot establish eligibility. PyTorch, model weights, transcribers, separation packages and individual FFmpeg builds have their own terms.
