# Optional BYO Remotion Composition Contract (`remotion_byo`)

> **Availability Rule:** Ugli **never** bundles or auto-installs Remotion due to Remotion's commercial source-available license restrictions. Use `engine: "remotion_byo"` **only** when `get_catalog(domain: "graphics_engines")` explicitly reports `remotion_byo` as `"ready"` (installed and acknowledged by the customer on their own machine). Otherwise use `ugli_native` or `hyperframes`.

## Authoring & Straight-Alpha Render Contract
1. **Canvas & Props:** Export a `1080×1920` (`fps: 30`) composition driven strictly by `useCurrentFrame()` and `useVideoConfig()` + serialized JSON props matching `GraphicParameterManifest`.
2. **Transparent Overlay Alpha:** Render overlays with transparent root background (`ProRes 4444` `yuva444p10le` straight alpha or `VP9` alpha `.webm`)—never key out `#000000` with `colorkey`.
3. **Zero Network Inside Sandbox:** Even BYO compositions execute inside Ugli's Layer 1–6 zero-network OS jail; use only offline bundled fonts (`ugli-fonts.css`) and staged `approvedAssetIds`.
