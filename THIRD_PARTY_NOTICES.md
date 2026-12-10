# Ugli Third-Party Open-Source & Creative Asset Notices

The Ugli editing engine and its optional runtimes use permissively licensed open-source software, machine-learning models, `SIL OFL-1.1` fonts, `ISC` icons, and `CC0-1.0` public-domain studio audio assets. Machine-verifiable per-file SHA-256 checksums for the bundled creative assets are maintained in [`resources/creative/THIRD_PARTY_CREATIVE_NOTICES.json`](resources/creative/THIRD_PARTY_CREATIVE_NOTICES.json).

---

## 1. Media Processing & Graphics Rendering

### FFmpeg `9.0.2` (Custom Pure-LGPLv2.1+ Build)
- **License:** GNU Lesser General Public License v2.1 or later (`LGPL-2.1-or-later`).
- **Build Configuration:** Invoked strictly as an external subprocess (`ffmpeg` / `ffprobe`), compiled with `--disable-gpl --disable-nonfree`, `--enable-zlib` (`Zlib`), `--enable-libvpx` (`BSD-3-Clause`), `--enable-libopenh264` (`BSD-2-Clause`), and `--enable-libass` (`ISC`). Reproducible cross-OS build scripts are published in `scripts/bundle-ffmpeg.sh` and `scripts/bundle-ffmpeg-cross.sh`.

### HyperFrames (`@hyperframes/cli@0.10.18`, commit `8c543af4`)
- **License:** Apache License, Version 2.0 (`Apache-2.0`).
- **Usage:** Sandboxed deterministic HTML/CSS/JS motion-graphic renderer and 17 audited vertical `9:16` template compositions (`resources/hyperframes-templates/`), executed with telemetry disabled (`--no-telemetry`, `HYPERFRAMES_NO_TELEMETRY=1`, `DO_NOT_TRACK=1`) inside Ugli's zero-network OS sandbox.

### Chromium Headless Shell (`chrome-headless-shell@158.0.8127.88`, Managed Graphics Runtime Pack)
- **License:** `BSD-3-Clause` License (Copyright The Chromium Authors) + Chromium open-source component notices (`credits.html` included in the managed Graphics Runtime Pack). No proprietary AAC/H.264 browser media codecs are used; frame encoding is performed by Ugli's LGPLv2.1 FFmpeg runner.

### GSAP (`3.14.2`, Vendored in Managed Graphics Runtime Pack)
- **License:** Webflow Standard "No Charge" GSAP License.
- **Distribution:** GSAP has a separate license for the runtime that supplies it.

### Video Use (`browser-use/video-use`, commit `43cfc566833548093455c9d4a46bd69913b7e552`)
- **License:** MIT License (`MIT`), Copyright (c) Browser Use contributors.
- **Usage:** Adapted progressive-disclosure agent skill router structure (`core/skills/ugli-video/`) and bit-depth-normalized 10-frame `signalstats` auto-balance math ported to pure-Rust LGPLv2.1 filtergraphs.

### Browser & Native Vector Animation Libraries
- **`velato`** (Pure-Rust Lottie Vector Renderer) — `MIT OR Apache-2.0` License, Linebender Contributors.
- **Anime.js v4** — `MIT` License, Copyright (c) Julian Garnier.
- **Three.js (`0.187.0`)** — `MIT` License, Copyright (c) Three.js authors.
- **dotLottie Web (`@lottiefiles/dotlottie-web@0.81.0`)** — `MIT` License, Copyright (c) LottieFiles.
- **Lucide Icons (`resources/creative/icons/lucide/`, 2,181 SVGs)** — `ISC` License, Copyright (c) Lucide Contributors (derived from Feather Icons, `MIT`, Copyright (c) Cole Bemis).

---

## 2. Offline Typography (`resources/creative/fonts/`)

### 16 Creator Font Families & 4 `Noto` Multilingual Fallback Families (`SIL OFL-1.1`)
- **License:** SIL Open Font License, Version 1.1 (`OFL-1.1`). Full per-family license texts are bundled under [`resources/creative/fonts/LICENSES/`](resources/creative/fonts/LICENSES) (`*-OFL.txt`).
- **16 Bundled Creator Families:** `Inter`, `Montserrat`, `Poppins`, `Anton`, `Bebas Neue`, `Barlow Condensed`, `Oswald`, `Archivo`, `Space Grotesk`, `Sora`, `DM Sans`, `Manrope`, `Playfair Display`, `Fraunces`, `Merriweather`, and `JetBrains Mono`.
- **4 Bundled Multilingual Fallback Families:** `Noto Sans`, `Noto Sans Arabic`, `Noto Sans Devanagari`, and `Noto Sans Malayalam`.

### Twemoji Color Emoji Font (`TwemojiMozilla.ttf`)
- **License:** Creative Commons Attribution 4.0 International (`CC-BY-4.0`) for graphics, Copyright (c) Twitter, Inc. and contributors; `SIL OFL-1.1` / `MIT` packaging by Mozilla Foundation.

### FreeType / `libass` / `cosmic-text` / `tiny-skia` / `resvg`
- **FreeType** (via `libass` subprocess) — FreeType Project License (`FTL`).
- **`libass`** — `ISC` License.
- **`cosmic-text`**, **`tiny-skia`**, **`resvg`** — `MIT OR Apache-2.0` / `MPL-2.0` (file-level unmodified crate dependencies).

---

## 3. Local Speech, Vision & Voice Isolation AI Models

- **NVIDIA `Parakeet-TDT-0.6B-v3` (ONNX INT8)** — `CC-BY-4.0`, Copyright (c) NVIDIA Corporation.
- **OpenAI `Whisper Large-v3-Turbo` (`whisper-rs` / `whisper.cpp`)** — `MIT` License, Copyright (c) OpenAI & Georgi Gerganov. *(Opt-in `CrisperWhisper` model requires explicit user non-commercial `CC-BY-NC-4.0` consent before download.)*
- **Silero VAD** — `MIT` License, Copyright (c) Silero Team.
- **OpenCV `YuNet` (`face_detection_yunet_2023mar.onnx`)** — `MIT` License, Copyright (c) Shiqi Yu & OpenCV contributors.
- **`DeepFilterNet3` (48 kHz Studio Voice Isolation)** — `MIT OR Apache-2.0`, Copyright (c) Hendrik Schröter.
- **ONNX Runtime (`ort`)** — `MIT` License (`ort` crate `MIT OR Apache-2.0`; Microsoft ONNX Runtime `MIT`).

---

## 4. Bundled Royalty-Free Studio SFX & Starter Music (`resources/creative/`)

- **`wyzowl/sfx-kit` (`92780e7a`, 320 lossless 48 kHz `.flac` studio SFX + `sync.at` metadata)** — Creative Commons Zero v1.0 Universal (`CC0-1.0`).
- **Kenney UI & Digital Audio (`30` lossless 48 kHz `.flac` UI sounds)** — Creative Commons Zero v1.0 Universal (`CC0-1.0`), Kenney (`kenney.nl`).
- **FreePD Starter Music Stems (`16` 48 kHz `.m4a` stems with pre-baked `rustfft` beat/section JSON)** — Creative Commons Zero v1.0 Universal (`CC0-1.0` Public Domain); courtesy attribution to Kevin MacLeod and FreePD contributors (`freepd.com`).
- **Ugli Procedural SFX & Studio Audio Library (`core/src/audio/`)** — First-party deterministic Rust synthesis (`CC0-1.0` equivalent for creator video exports).

---

## Rust dependencies

Cargo.lock identifies the resolved versions. The repository checks their declared licenses against [the dependency policy](deny.toml).
