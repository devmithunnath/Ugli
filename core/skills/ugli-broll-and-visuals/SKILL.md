---
name: ugli-broll-and-visuals
description: Read the transcript and screen telemetry to layer contextual visual proof, cursor zooms, 5-panel Bento grids, and clean V2 MediaOverlay cutaways in Ugli.
---

Transform flat talking-head or static recordings into visually dynamic edits grounded in real proof.

### Workflow
1. **Mine Visual Cues:** Call `get_cut_transcript`, `get_screen_events`, and `get_mouse_events` to spot every concrete metric, UI interaction, product mention, or before/after claim.
2. **Choose Real Visual Proof (Never Random Stock Spam):**
   - **Screen / Product UI Moments:** Add smooth cursor-focused punch-ins via `add_zoom` or `generate_auto_zooms` and avoid camera occlusion via `generate_auto_layouts`.
   - **Multi-Clip Lifestyle / Aesthetic Montages (9:16):** Compose `bento_vibe_grid` (5-panel asymmetric rounded Bento collage) or `match_cut_teleport`.
   - **Supporting Screenshots / Local B-Roll:** Place local clips or visual cards onto the V2 track via `add_media_overlay` (`kind: "cutaway"` or `"floating_card"`, crisp `cornerRadius`, `fadeMs: 160`, `muteOverlayAudio: true`).
   - **Key Numbers / Claims:** Pair with high-contrast `TimedText` callouts (`apply_text_template`) + `sfx_counter` / `sfx_pop`.
3. **Verify:** Run `verify_visual_composition` so overlays never cover faces or captions.
