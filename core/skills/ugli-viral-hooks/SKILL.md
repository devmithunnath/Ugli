---
name: ugli-viral-hooks
description: Craft high-retention 2–5 second 9:16 visual hooks in Ugli (B&W-to-color snaps, gesture word pops, swipe-down banners, prop lean-in callouts, hand-wipe reveals, and upper-third negative-space typography).
---

Build scroll-stopping 2–5 second 9:16 portrait visual hooks natively inside Ugli using composable Hook templates, `TimedText`, `ZoomSection`, `ColorGrade`, and transition SFX.

### Core Visual Hook Grammar
1. **Reserve the Upper Third (`y: 0.12..0.28`):** Keep headlines in the clean negative space above the subject's head—never over faces and never in the bottom 22% covered by Instagram Reels / TikTok UI.
2. **Pick the Right Hook Mechanic for the Footage:**
   - **Finger snap / beat reveal:** Use `bw_to_color_snap` (`B&W > color` flipping to Pulp orange `#FF5500` on the snap cut + `sfx_camera_click` & `sfx_quick_flash`).
   - **Talking head with gestures:** Use `gesture_word_pop` (3-beat cumulative crisp white uppercase words synced to hands/syllables + `sfx_digital_text` & `sfx_pop`).
   - **Bold statement opener:** Use `swipe_down_hook` (neon lime-yellow `#D9F93D` high-visibility banner + `sfx_whoosh`).
   - **Curiosity prop / object:** Use `prop_callout_hook` (`1.18×` spring punch-in + stacked upper-left callout + `sfx_nextel`).
   - **Physical hand/object wipe:** Use `hand_wipe_reveal` (`WipeLeft` synced to hand motion + `sfx_whoosh`).
3. **Editorial Typography Contrast:** Pair ultra-bold Sans punchlines (`#E51A1A` crimson, `#FF5500` Pulp, `#FFF3B0` butter-yellow, or `#FFFFFF`) with lighter Serif connectors. Keep hooks under 6 words.

### Steps
1. Verify 9:16 portrait canvas (`get_project_summary`).
2. Inspect opening 0–5s frames via `get_storyboard` / `get_clip_frame` and speech via `get_cut_transcript`.
3. Apply or compose the chosen Hook block via `compose_video_templates` (passing custom `hookTitle`) or refine timing with `upsert_timed_text` and `add_audio_clip`.
4. Verify safe margins and visual legibility with `verify_visual_composition`.
