# Optional BYO Manim `9:16` STEM Explainer Contract (`manim_byo`)

> **Availability Rule:** Ugli does not bundle Python/TeXLive in its lean installer. Use `engine: "manim_byo"` **only** when `get_catalog(domain: "graphics_engines")` explicitly reports `manim_byo` as `"ready"` on the creator's machine. For charts, counters, code snippets, and equations on standard installs, use `ugli_native` or `hyperframes`.

## `1080×1920` Vertical Scene Rules
1. **Portrait Config:** Configure `config.pixel_width = 1080`, `config.pixel_height = 1920`, `config.frame_rate = 30`, `config.frame_width = 9.0`, `config.frame_height = 16.0`, and `config.transparent = True` for `overlay_transparent` scenes.
2. **Safe-Zone Margins:** Keep `MathTex` / `Axes` / `VGroup` objects inside `x in [-3.4, 2.8]` and `y in [-3.6, 5.2]` so Reels/TikTok right-rail icons and lower captions never overlap equations.
3. **Sandbox Hygiene:** `subprocess`, `socket`, `urllib`, `requests`, `ctypes`, and filesystem reads outside the staged composition directory are blocked by Ugli's static scanner and OS sandbox.
