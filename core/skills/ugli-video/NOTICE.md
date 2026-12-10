# Third-Party Skill & Composition Pattern Attributions (`ugli-video`)

This progressive-disclosure skill architecture and its sanitized composition contracts incorporate adapted patterns from the following permissively licensed open-source projects:

1. **Video Use (`browser-use/video-use`, commit `43cfc566833548093455c9d4a46bd69913b7e552`) — MIT License**
   - Copyright (c) Browser Use contributors.
   - Adapted progressive-disclosure reference-router structure, audio-first spine editing order, proportional plan-confirmation gate, bit-depth-normalized `signalstats` auto-balance math (ported to pure LGPLv2.1 Rust/FFmpeg filters), and 3-frame visual critic loop.
   - All GPL encoder flags and external cloud transcription API dependencies from upstream scripts are excluded in favor of Ugli's local cross-platform ONNX/GGML speech stack and LGPLv2.1 FFmpeg runner.

2. **HyperFrames (`@hyperframes/cli`, commit `8c543af4`) — Apache License 2.0**
   - Licensed under the Apache License, Version 2.0 (http://www.apache.org/licenses/LICENSE-2.0).
   - Adapted deterministic HTML/CSS/JS `data-composition-id` / `data-composition-variables` composition contract and audited `9:16` vertical template patterns, executed locally inside Ugli's telemetry-free (`--no-telemetry`), zero-network 6-layer OS sandbox.
