---
name: ugli-color-and-look
description: Inspect real frames across clips, match mismatched exposure/temperature/saturation between shots, and apply cohesive non-destructive cinematic looks in Ugli.
---

Never apply a blind filter without looking at the footage first.

### Workflow
1. **Inspect Actual Frames:** Call `get_project_summary` and `get_clip_frame` / `get_storyboard` across every active source to check whether clips are flat/Log, warm tungsten indoor, cool daylight outdoor, or mismatched across cuts.
2. **Match Shots First:** Use `set_clip_filters` (`exposure`, `contrast`, `saturation`, `temperatureK`, `tint`) per `sourceId` to bring mismatched clips to a balanced baseline before styling.
3. **Apply Cohesive Look Layer:**
   - On 9:16 Reels, compose non-destructive Look templates (`dark_gym_cinema` for moody crushed-black +17 contrast gym edits, `teal_orange_letterbox` for DSLR teal-and-orange 16:9 cinema bars) or call `apply_filter_preset` (`clean_studio`, `warm_film`, `crisp_daylight`, `cinema_teal`, `vibrant_pop`, `soft_matte`, `moody_noir`, `bw_contrast`).
   - Preserve natural skin tones (`CameraOnly` scope on screen-recording demos so UI colors stay pixel-accurate).
4. **Verify:** Re-inspect key frames via `get_clip_frame` and `verify_visual_composition`.
