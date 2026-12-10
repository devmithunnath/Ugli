---
name: ugli-shorts
description: Create a non-destructive 9:16 vertical Reel child version from an Ugli project using Ugli's footage-aware Reel recipes (`show_result_first`, `one_line_one_moment`, `before_after`) without altering the parent timeline.
---

Use Ugli's MCP tools only (never crop, filter, or burn captions externally with `ffmpeg`) so the vertical cut stays a real, editable child version inside the `.ugli` project.

### Steps
1. **Locate & inspect:** Call `get_active_project` (or `list_projects`), then `get_project_summary`, `get_cut_transcript`, `list_versions`, and `list_video_templates`.
2. **Plan a footage-aware Reel recipe:** Call `plan_video_template` with the best-fitting active recipe discovered from `list_video_templates` (`show_result_first`, `one_line_one_moment`, or `before_after`). Inspect the proposed shot slots, fit score, and any fallback warnings.
3. **Apply as an isolated child version:** Call `apply_video_template` with `templateId`, `planId`, `expectedRevision`, and `createChildVersion: true`. The original parent sequence stays completely untouched and switchable via `switch_version`.
4. **Revise & polish natively:** Use `revise_video_template` (replace opener, edit premise line, mute/unmute music, trim a shot) or fine-tune individual layers (`upsert_timed_text`, `add_audio_clip`, `set_transition`, `add_zoom`).
5. **Closed-loop QA:** Run `verify_cut_seams` and `verify_visual_composition` on the child version and confirm switching back to the parent restores its original timeline.
