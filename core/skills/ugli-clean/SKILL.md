---
name: ugli-clean
description: Clean filler words, retakes, and awkward pauses from the active Ugli video project's video and audio, then verify cut seams.
---

Use Ugli's MCP tools only (never re-render or trim with `ffmpeg`) so all cuts remain non-destructive and undoable inside Ugli.

### Steps
1. **Locate the project:** If no project path was provided, call `get_active_project` (or `list_projects` if none is open).
2. **Inspect speech & pauses:** Call `get_project_summary`, `get_cut_transcript` (also check `onlyFillers: true`), and `get_silences` (default `mode: "fast"` unless the creator asked for `"natural"` or `"faster"`).
3. **Cut fillers & dead air from video and audio:**
   - Remove filler words (`um`, `uh`, `ah`, `er`, `like`, `you know`, stray `so` hesitations) using `cut_by_words` with `approve: true` so they are trimmed from video and audio, not merely hidden in captions.
   - Tighten long pauses and obvious retakes via `run_auto_cleanup` or `cut_by_time` / `cut_by_words` (`approve: true`).
4. **Verify & self-repair seams:**
   - Run `verify_cut_seams` on the project.
   - If any residual dead-air gaps or clipped words are flagged, call `cleanup_residual_gaps` or adjust with `trim_cut` and re-run `verify_cut_seams` until clean.
5. **Report concisely:** Summarize how many filler/pause cuts were applied, the before/after edited duration, and confirm the edits are ready to preview and export in Ugli.
