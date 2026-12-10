# Native Pixel VFX, LGPL `signalstats` Auto-Grade, Transitions & `behind_subject` Matting

## 1. 10-Frame LGPL `signalstats` Auto-Grade & Color Looks
- Call `{ "op": "auto_grade_clips", "scope": "all" }` inside `apply_project_edits` to sample 10 frames per source via bit-depth-normalized `signalstats` and balance exposure/contrast/warmth through pure LGPLv2.1 filters (`exposure`, `lutyuv`, `hue`, `colorbalance`).
- Layer creative looks via `{ "op": "apply_filter_preset", "presetId": "...", "intensity": 0.7 }`, and adjust portrait depth/contrast controls via `set_clip_filters` (`portraitBackgroundBlur: 0.35` or `dimBehindOverlay: 0.25` for subtle background dim behind active KPI cards).

## 2. Native `ClipVfxStack` (`get_catalog(domain: "video_effects")`)
Apply keyframeable LGPL pixel effects with `{ "op": "apply_video_effect", "sourceId": "...", "kind": "...", "intensity": ... }`:
- `punch_zoom_blur` — rapid emphasis punch on a spoken hook word.
- `camera_shake` — subtle handheld energy on high-tempo drops (`intensity: 0.15..0.35`).
- `film_grain`, `vignette`, `chromatic_aberration`, `glitch_slice`, `chroma_key`.

## 3. Seam Transitions (`[⋈]`) & Alpha Stingers
- Inspect playable cut/split seams via `get_editing_brief` and apply `{ "op": "set_transition", "seamIndex": 0, "kind": "smooth_up" | "circle_open" | "radial" | "cross_dissolve", "durationMs": 280, "pairedSfxId": "sfx.whoosh_fast_soft" }`.

## 4. Cross-Platform ONNX `behind_subject` Depth Layering
- Set `"behindSubject": true` on `upsert_timed_text`, `manage_motion_graphics` `placement`, or `cap.depth_hero` captions to composite oversized typography or motion graphics **behind** the ONNX-segmented foreground speaker while keeping lower captions in front.
