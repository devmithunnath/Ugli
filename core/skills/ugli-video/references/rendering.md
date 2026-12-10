# Straight-Alpha Rendering, Offline Fonts & 10-Input `blake3` Caching

## 1. Straight-Alpha Compositing Law (Zero Dark Halos)
- All Ugli motion layers (`TimedText`, `MotionScene` v2, `resvg` SVG, Lottie, and `HyperFrames` overlays) render **straight (unpremultiplied) RGBA**:
  - **Draft tier (`quality: "draft"`):** `540×960` `@ 30 fps` `VP9 Alpha` (`.webm`, `yuva420p` + `ALPHA_MODE=1`) for fast `~1.5–2.5s` iteration and live `<video>` stage preview.
  - **Final tier (`quality: "final"`):** `1080×1920` `ProRes 4444` (`.mov`, `yuva444p10le`) composited in Rec.709 (`bt709`) via `overlay=...:format=auto:alpha=straight`.
- **Never** render graphics over a solid `#000000` background and attempt FFmpeg `colorkey` / `chromakey`—semi-transparent drop shadows and anti-aliased glyph edges turn into jagged grey fringes.
- Final `export_media(action: "start_movie")` automatically promotes any visible `DraftReady` `GraphicAsset` to `FinalReady` `1080×1920` before encoding.

## 2. Zero-Regen Transforms vs Content Edits (`blake3` 10-Input Cache)
- Moving (`xNorm`, `yNorm`), scaling (`scale`), rotating (`rotationDeg`), trimming, or word-reanchoring a `MediaOverlay` via `patch_element` happens in FFmpeg/Canvas placement space and requires **`0 ms` graphic re-rendering**!
- Changing `parameters` (`update_parameters`) or `files` (`update_source`) increments `source_revision` and checks the content-addressed 10-input `blake3` cache—undoing back to a previous parameter set hits cache in **`0 ms`**.
