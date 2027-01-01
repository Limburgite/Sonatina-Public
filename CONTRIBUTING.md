# Contributing to Sonatina Desktop

For a bug report, include the component, a short reproduction, the expected result and the observed result. For timing issues, add the driver mode, sample rate, buffer size, whether monitoring correction was active and how you measured delay. For inference, state the runtime and whether the timing includes model loading. Share broad hardware classes only.

Use generated test signals or material you have the right to publish. Never attach library folders, private recordings, account details, personal paths, full command output, raw diagnostic bundles or model weights. Redact screenshots and check the commit author information before making a public pull request.

- Build with `cargo build --locked --workspace` and run `cargo test --locked --workspace`. Run `python -I -B tests/test_setup.py` after changing the installer.
- Include a focused regression test. Keep audio callbacks free of file I/O, blocking work and allocation. Exercise cancellation and partial writes in long jobs.
- Keep interface text and controls usable in all nine locales. Check compact layouts, keyboard operation and text expansion.
- Identify any new dependencies, their licenses and how the app behaves without them. Keep model downloads explicit. Never embed credentials or personal configuration.
- Report validation gaps alongside results. Avoid universal accuracy claims based on one recording.

Claude, ChatGPT and Gemini are acknowledged as AI tools used during development. Human maintainers review contributions and decide what ships.
