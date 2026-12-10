---
name: ugli-motion-graphics
description: Generate custom programmable transparent-background motion graphics (HTML/SVG/Canvas or Remotion alpha overlays) and layer them natively onto Ugli's editable V2 MediaOverlay track.
---

Bridge code-driven motion graphics (3D perspective titles, animated stat counters, glowing logo stings, interactive UI cards, charts, callouts) directly into Ugli's non-destructive NLE timeline.

### Golden Rule
Never re-encode or flatten the creator's main video through external `ffmpeg` scripts. Generate **ONLY the standalone transparent graphic overlay asset** (`.mov` with alpha / PNG card), then attach it onto Ugli's V2 track via `add_media_overlay` so timing, position, opacity, fade, and undo remain 100% native inside Ugli.

### Steps
1. **Inspect Canvas & Timing:** Call `get_project_summary` and `get_cut_transcript` to get exact canvas dimensions (`1080×1920` for 9:16, `1920×1080` for 16:9) and exact `startMs` / `endMs` anchor timestamps.
2. **Choose Built-In vs. Custom Overlay:**
   - For standard kinetic text, titles, or built-in animations, prefer native `apply_text_template`, `upsert_timed_text`, and `apply_animation_template` (fastest, directly text-editable in Studio).
   - For bespoke motion graphics (custom SVG charts, glowing brand logos, floating holographic UI panels, 3D perspective kinetic cards), render a crisp transparent-background overlay asset into the project's cache/assets directory.
3. **Layer Natively onto V2:** Call `add_media_overlay` (`kind: "floating_card"` or `"cutaway"`, exact normalized `x`, `y`, `width`, `height`, `cornerRadius`, `shadowOpacity`, `fadeMs`, `muteOverlayAudio: true`).
4. **Sync Sound Effects:** Pair the overlay entrance with a matching SFX (`sfx_shine`, `sfx_pop`, `sfx_digital_text`, `sfx_whoosh`) via `add_audio_clip`.
5. **Verify:** Inspect rendered frames with `get_clip_frame` and `verify_visual_composition` to ensure crisp alignment and zero face/caption occlusion.
