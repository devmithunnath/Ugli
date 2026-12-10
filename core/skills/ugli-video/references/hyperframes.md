# Sandboxed `1080×1920` HyperFrames Composition Contract (`create_custom`)

Load this guide **only** when none of the 25 built-in `native.*` or `hf.*` templates in `get_catalog(domain: "motion_templates")` fit the creator's visual beat.

## 1. Mandatory Root DOM & Deterministic Timeline Contract
Every custom `index.html` passed to `manage_motion_graphics(action: "create_custom", engine: "hyperframes", files: { "index.html": "..." })` MUST satisfy:
1. **Root Composition Element (`1080×1920`, Duration in Seconds):**
   ```html
   <link rel="stylesheet" href="ugli-fonts.css" />
   <body
     data-width="1080"
     data-height="1920"
     data-fps="30"
     data-duration="3.2"
     data-composition-variables='[{"id":"headline","label":"Headline","type":"string","value":"+300%","default":"+300%"},{"id":"accentColor","label":"Accent","type":"color","value":"#FF5500","default":"#FF5500"}]'>
   ```
   *(Alternatively, place `data-composition-id="main" data-width="1080" data-height="1920" data-fps="30" data-duration="3.2"` on `#root`; `data-duration` is always in **seconds**, e.g. `"3.2"` for `3200 ms`.)*
2. **Straight-Alpha Transparent Backdrop for Overlays:**
   - When `kind == "overlay_transparent"`, keep `html, body { margin: 0; width: 1080px; height: 1920px; overflow: hidden; background: transparent !important; }` so FFmpeg composites straight alpha cleanly with zero black rectangle or dark halo.
3. **Deterministic Seekable Animation (`window.__timelines` & `hf-seek`):**
   - Register a deterministic timeline controller via `window.__timelines = [{ duration() { return 3.2; }, seek(timeSec) { renderAt(timeSec); }, pause() {} }]` plus `window.addEventListener("hf-seek", (ev) => renderAt(ev.detail.time ?? (ev.detail.frame || 0) / 30))` (or paused `gsap.timeline({ paused: true })` using `.fromTo(...)`—never `.from(...)`—or Anime.js v4 `anime.createTimeline({ autoplay: false })`).
   - Never use `setInterval`, free-running `requestAnimationFrame`, `Date.now()`, or `Math.random()`. Hold the settled readable state for **`>= 0.6s`** before exit.
4. **Unicode Grapheme Safety:**
   - Segment kinetic characters/words via `new Intl.Segmenter("en", { granularity: "grapheme" })`—never `str.split("")`, which corrupts emoji and Indic/Arabic ligatures.
5. **Inspector Parameterization (`window.__HF_VARIABLES__` & `data-composition-variables`):**
   - Declare user-editable titles, numbers, fonts, and `#RRGGBB` colors in `manifest.parameters` and `data-composition-variables` on `<body>`, reading runtime overrides from `window.__HF_VARIABLES__` (falling back to `data-composition-variables` defaults) so creators can tweak values in the React 19 Inspector without rewriting HTML.

## 2. Zero-Network 6-Layer Sandbox Rules (Static Scanner Blocks Violations)
- **Forbidden:** External `http://` or `https://` `<script>`, `<link>`, `<img>`, `@import`, `fetch()`, `XMLHttpRequest`, `WebSocket`, `EventSource`, or Node `fs` / `child_process` imports.
- **Bundled `SIL OFL-1.1` Fonts & Media:** Reference only bundled families via `ugli-fonts.css` (`Inter`, `Montserrat`, `Poppins`, `Anton`, `Bebas Neue`, `Barlow Condensed`, `Oswald`, `Archivo`, `Space Grotesk`, `Sora`, `DM Sans`, `Manrope`, `Playfair Display`, `Fraunces`, `Merriweather`, `JetBrains Mono`) and project media strictly via `approvedAssetIds` (`assets/<id>`).
