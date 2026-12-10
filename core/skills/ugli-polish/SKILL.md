---
name: ugli-polish
description: Polish an Ugli recording into a crisp product demo or creator video with auto-zooms, smart layouts, visual filters, clip transitions, CC0 background music, broadcast voice polish, styled text templates, and visual QA.
---

Use Ugli's MCP tools only (never burn text, filters, transitions, zooms, or graphics into an MP4 with `ffmpeg`) so every title card, filter, transition, music clip, zoom, layout, and audio adjustment remains natively editable inside Ugli.

### Steps (4-Step Low-Token Workflow)
1. **1-call bootstrap:** Locate the project (`manage_projects(action: "active")` / `get_active_project`), then call **`get_editing_brief`** to get summary, sources, sentence transcript, seams, active layers, cached Vision framing, editor context, open review notes, and style rules in one call. Only call `get_subject_framing` / `get_speech_energy` / `get_audio_beats` / `get_transcript(detail: "words", compact: true)` when additional fine-grained perception is needed.
2. **Optional full template baseline:** If the creator wants a complete cohesive style (e.g. YouTube Studio Pro or SaaS Launch Demo), call `get_catalog(kind: "video_templates")` / `list_video_templates` and `video_template(action: "apply")` / `apply_video_template` first, then refine individual layers below.
3. **1 atomic full-domain polish (`apply_project_edits`):** Combine all edits into ONE atomic `apply_project_edits` call using zero-token Rust macros (`add_animation_preset`, `add_zoom(focus: "auto_face", startScale: 1.0, endScale: 1.12)`, `set_clip_speed`, `set_transition` with J/L-cut `audioLeadInMs`/`audioTrailMs`, `apply_filter_preset`, `set_voice_polish`, `add_audio_clip` with `endMode: "musical_sting"` and seam-anchored CC0 SFX, `set_caption_style` kinetic highlights, `add_broll_cutaway`, and `add_freeze_frame` / `add_slate_clip`) so every edit lands in one `Cmd+Z` revision.
4. **1-call unified QA & minimal-image visual verify:**
   - Run **`run_qa_and_physics`** (`platform: "reels" | "tiktok" | "shorts" | "youtube_16x9"`, `autoRepair: true`) to audit and auto-balance cut seams, platform HUD safe zones, face occlusion, and >= 14 dB voice-to-music separation / <= -1.0 dBTP peak headroom.
   - Visually verify only distinct visual states with `inspect_visuals(mode: "change_keyframes", focusRangeMs: [startMs, endMs])`, generate a fast draft preview via `render_quick_preview`, pick the sharpest eyes-open thumbnail via `find_best_cover_frame` (export via `export_cover_frame(confirmExport: true)` after creator confirmation), and resolve any open review notes via `manage_memory_and_notes(action: "resolve_note")` / `resolve_review_note`.
5. **Summarize:** List the edits, QA results, preview/cover paths, and remind the creator they can fine-tune or export directly in Ugli.
