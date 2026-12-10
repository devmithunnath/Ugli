# Motion Graphics Tier Selection Matrix

Always check `get_catalog(domain: "graphics_engines")` and `get_catalog(domain: "motion_templates")` before choosing an authoring path:

| Tier | Engine & Format | Render Latency | Best Use Cases | Tool Call |
|---|---|---|---|---|
| **Tier 0 (Pure Rust)** | `ugli_native` (`MotionScene` v2 + `TimedText` 19 animations) | `< 150 ms` (0 Node/Chromium) | Hook titles, lower thirds, stat counters, step callouts, kinetic word stagger, works on locked-down/offline hosts. | `manage_motion_graphics(action: "create_from_template", templateId: "native.*")` or `upsert_timed_text` |
| **Tier 0.5 (Pure Rust Vector)** | `ugli_native` (`resvg` `.svg` + native Lottie + 2,181 `Lucide` icons) | `< 250 ms` (0 Node/Chromium) | Crisp vector badges, animated arrows/checkmarks (`sticker.*`), icon callouts. | `render_lottie_overlay` or `manage_motion_graphics` with `.svg` / Lottie |
| **Tier 1A (Curated Templates)** | `hyperframes` (`17` audited `1080×1920` blocks) | `~1.5–2.5s` draft (`blake3` cached) | Bar chart races, metric counter cards, before/after splits, glass quote cards, 3D phone/screen tilts, code typewriters, chat bubbles. | `manage_motion_graphics(action: "create_from_template", templateId: "hf.*")` |
| **Tier 1B (Custom Code)** | `hyperframes` (`create_custom` HTML/CSS/JS) | `~2.0–3.5s` draft (`blake3` cached) | Bespoke multi-node architecture diagrams, custom data visualizations, or domain-specific cards no built-in template covers. | Read `references/hyperframes.md`, then `manage_motion_graphics(action: "create_custom")` |
| **Tier 2 (Optional BYO)** | `remotion_byo` / `manim_byo` | `~4–12s` | Customer-installed React compositions or LaTeX/calculus STEM proofs **only** when `graphics_engines` reports the BYO engine `ready`. | Read `references/remotion.md` or `references/manim.md` |
