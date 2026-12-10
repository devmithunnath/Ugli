---
name: ugli-templates
description: Plan, compose, preview, apply, swap, and revise Ugli's 9:16 Reel templates (Hooks, Bodies, Closings, Looks, Audio), eight native portrait styles (Layercut, Billboard, Spiral, Eclipse, Wine, Aurora, Explainer, Retro), and saved Custom Templates as editable child versions.
---

Use Ugli's canonical MCP tools only (never invoke `ffmpeg` directly) so every template block and portrait style stays natively editable and undoable inside the `.ugli` project.

### Strict 9:16 Portrait Aspect-Ratio Policy
- Curated Reel templates, native portrait styles, and custom 9:16 templates are **only available on 9:16 Portrait projects** (`Vertical9x16`, or `MatchFirstVideo` with portrait footage).
- If `list_video_templates` returns `isPortrait9x16: false`, tell the creator that 9:16 Reel templates require a 9:16 portrait canvas and ask (or call `set_project_canvas` with `canvas: "Vertical9x16"` when explicitly requested) before composing.

### Active Catalog
- **Hooks:** `bw_to_color_snap`, `gesture_word_pop`, `swipe_down_hook`, `prop_callout_hook`, `hand_wipe_reveal`
- **Bodies:** `beat_sync_strobe`, `editorial_red_white`, `bento_vibe_grid`, `match_cut_teleport`
- **Closings:** `tripod_pose_drop`, `stat_reveal_card`
- **Looks:** `dark_gym_cinema`, `teal_orange_letterbox`
- **Native Portrait Styles:** `layercut`, `billboard`, `spiral`, `eclipse`, `wine`, `aurora`, `explainer`, `retro` (each supports automatic footage direction, `phraseCues`, `slotOverrides`, and `render_template_preview`)
- **Custom Templates:** User/agent-saved templates created via `analyze_reference_video` + `save_custom_template`
- **Legacy (deprioritized bottom):** `show_result_first`, `one_line_one_moment`, `before_after`

### Workflow
1. **Inspect & Discover:** Call `get_active_project`, `get_project_summary`, and `list_video_templates` (supports `slotKind`: `hook` | `body` | `closing` | `look` | `audio` | `full_reel`). Never guess retired IDs.
2. **Single Template or Portrait Style (Plan → Preview → Apply):** Call read-only `plan_video_template` (supports automatic footage direction, `baseVersionId`, `selectedRange`, `hookTitle`, `slotOverrides`, and `phraseCues`), optionally render a preview via `render_template_preview`, then commit via `apply_video_template` with `planId` and `expectedRevision` (or explicit `baseVersionId`). When re-applying a different template while a template child is active, Ugli automatically branches cleanly from the nearest non-template ancestor (`Main`) and strips prior template layers while preserving earlier template versions in `list_versions`.
3. **Multi-Template Stack (`compose_video_templates`):** When the creator asks for a Hook + Body + Closing + Look + Audio, pass an ordered `blocks` array to `compose_video_templates` in one atomic child version.
4. **Surgical Iteration:** Swap one section without touching sibling blocks via `swap_template_block(blockId, newTemplateId)`, remove a block via `remove_template_block(blockId)`, or revise slots/premise/music via `revise_video_template`.
5. **Verify:** Run `verify_cut_seams` and `verify_visual_composition` before reporting completion.
