# MCP tools

Launch with `--profile composite` for grouped actions or `--profile full` for individually named operations. The server returns a JSON Schema for each tool in `tools/list`. Required fields and available context can vary by action.

## Composite profile

15 tools.

| Tool | Purpose |
| --- | --- |
| `apply_project_edits` | Atomically apply 1..200 ops ([0..1] coords, #RRGGBB, ms) in 1 revision & Undo. |
| `captions_and_translate` | Read/edit caption cues (take & language default to primary source/project language), import .srt/.vtt subtitles, correct transcript words (preserving Word UUIDs), translate, or manage brand glossary. |
| `export_media` | Render 540x960 proxy (quick_preview, optional output path), prepare/start/poll/cancel 1080x1920 or 720x1280 30/60fps MP4 export, export cover_frame or .srt/.vtt subtitles (start_movie/cover_frame/subtitles require confirmExport: true), and run verify_file. |
| `get_catalog` | Query the offline SQLite FTS5 Creative Catalog across all 11 domains (350 CC0 FLAC SFX, 16 music stems, 16 OFL-1.1 fonts, caption/text styles, 19 text animations, 25 9:16 motion templates, Lottie stickers, Lucide icons, VFX, 8 Style Packs) + graphics_engines. |
| `get_editing_brief` | 1-call token-budgeted (&lt;= 5 KB) project bootstrap: metadata, sentences, silence/filler candidates, Z-order tracks, YuNet face freeZones, and active Style Pack. |
| `get_transcript` | Read paginated sentences, compact word tuples [idx, text, srcStartMs, srcEndMs, edStartMs, edEndMs, flags?], or cut list (in ms: startMs/endMs/durationMs). |
| `inspect_visuals` | Inspect change_keyframes contact sheet, frame, 3-panel alpha graphic_frames, 5-platform inspect_composition/caption_layout, YuNet subject_framing, speech_energy, audio_beats, silences, or best_cover. |
| `manage_motion_graphics` | Author, parameterize, validate, duplicate, replace, and word-anchor Tier 0 Native or Tier 1 sandboxed HyperFrames 9:16 motion graphics with zero shell execution. |
| `manage_projects` | Create a 9:16 (1080x1920) .ugli project from local media, open/switch active project, list recent projects, import video/audio/SFX/font/image assets, or relink moved files. |
| `patch_element` | Surgically update, replace, or delete a single timeline element by id (video_clip, timed_text, caption_style, motion_graphic, video_effect, audio_clip, zoom, transition, overlay, cut). |
| `render_graphics_job` | Start, poll (waitUpToMs &lt;= 10s), inspect failure diagnostics, cancel, or render_all_stale motion graphics jobs with blake3 caching and revision fencing. |
| `run_qa_and_physics` | Pre-export quality gate: acoustic seam snap, 5-platform 1080x1920 Safe-Zone (universal 835x1152, ig_reels, tiktok, yt_shorts, fb_reels) & YuNet face check, bang-motion clutter check, graphics state, and -14 LUFS voice/music separation check. |
| `transcribe_media` | Run or poll local offline speech recognition (engine: "auto" — Whisper Large-v3-Turbo Metal/CPU or Parakeet-TDT ONNX; set wait: true on start or status with optional waitUpToMs) + Silero VAD + RCPK waveforms. |
| `undo_redo` | Undo, redo, compare revisions, or restore selected parts of a saved project. |
| `video_template` | List, plan, preview, apply, revise, or compose declarative 9:16 Reel block templates. |

## Full profile

185 tools.

| Tool | Purpose |
| --- | --- |
| `accept_learned_rule` | Approve a suggested preference into active creator style memory (including its structured preferences). |
| `add_audio_clip` | Add a royalty-free library track (libraryId) or custom audio file (assetPath) onto the A2 timeline audio track. |
| `add_broll_cutaway` | Insert a non-destructive B-roll or device-framed mockup cutaway (`fullscreen`, `floating_card`, or `split_top_bottom` with `none`, `rounded_shadow`, `macos_window`, or `phone_mockup` chrome and optional `kenBurns` motion) on V2/V3 while keeping primary V1 voiceover continuous underneath. |
| `add_freeze_frame` | Insert a non-destructive freeze-frame hold (`inline` at `atMs` or appended at `end`) that holds the exact video frame with silent primary audio while A2 music, SFX, and MotionScene animations continue playing. |
| `add_glossary_term` | Add or update a custom spelling term in the project caption glossary. |
| `add_mask` | Add a timed blur, pixelate, or spotlight redaction mask to hide sensitive info or highlight a UI region. |
| `add_media_overlay` | Add a layered video or image clip onto track V2 (default) or V3 above V1. |
| `add_review_note` | Add a timestamped timeline review note (`editedTimeMs`, `text`, optional `x`/`y`/`elementId`) persisted non-destructively on the project. |
| `add_slate_clip` | Insert a native solid/gradient branded intro or outro slate clip (Obsidian `#141416` + Pulp `#FF5500` defaults) playable on the main timeline and transitionable via `set_transition`. |
| `add_zoom` | Add a non-destructive screen-layer zoom section on a source clip (omit scale/startScale/endScale to inherit Editing DNA zoom defaults). |
| `analyze_reference_video` | Read-only hybrid dissection of a user-shared local reference video (.mp4/.mov): detects shot cuts, shot cadence, blackout strobes, B&W segments, brightness/luma, extracts keyframes for visual inspection, and outputs a starter DeclarativeTemplateRecipe to replicate the edit or save as a custom Ugli template. |
| `apply_animation_template` | Insert a validated, aspect-, caption-, and subject-framing-aware v2 animated graphic template (lower_third, step_badge, chapter_card, hook_title_card, big_stat_counter, vs_comparison_card, prompt_command_bar, social_cta_endcard) onto a clip range, with optional `behindSubject: true` depth layering. |
| `apply_filter_preset` | Apply a built-in visual filter preset (or `none` to reset; omit presetId/intensity to inherit Editing DNA defaults) to one video clip or all clips on the timeline. |
| `apply_project_edits` | Apply 1 to 200 mixed full-domain project operations (cuts, restores, split_clip, transitions, zooms, color filters, video effects, voice polish/enhance, A2 music/SFX audio clips, animations, motion graphics, style packs, freeze frames, slates, canvas, framing, layouts, timed text, Billboard layers, captions, transcript, glossary) as one atomic, single-undo revision with optional expectedRevision, idempotencyKey, and dryRun preview. |
| `apply_style_pack` | Atomically apply a built-in or user Creative Style Pack (`style.tech_creator`, `style.cinematic_story`, etc.) to the project's `EditingDna` override, captions (zero retranscription), voice isolation/-14 LUFS target, music ducking, timed text fonts, graphic accents, and color look in 1 Undo step. |
| `apply_text_template` | Insert a new timed text overlay from a built-in text template (source-local or sequence-clock) or restyle an existing timed text overlay by ID, including bundled SIL OFL-1.1 `fontId` and 19 In/Out/Loop animation presets. |
| `apply_transition_to_all` | Apply one transition preset across every clip seam on the timeline (or `none` to clear all transitions). |
| `apply_video_template` | Compile and apply a footage-aware Reel recipe (or pinned `planId`) into a new editable child sequence version in one atomic, undoable transaction. |
| `approve_cuts` | Approve one or more proposed or undone cuts by cutId. |
| `auto_grade_clips` | Sample 10 evenly spaced frames per video clip using bundled LGPL FFmpeg `signalstats` (zero GPL `eq`) and apply bit-depth-normalized automatic exposure, contrast, saturation, and white-balance grading. |
| `auto_reframe_clips` | Center and dynamically track the primary speaker for `9:16` vertical portrait delivery using local cross-platform YuNet ONNX face/eye detection, updating `Fill` source framing and deadzone-smoothed `reframeTracks` pan keyframes with zero black bars. |
| `cancel_movie_export` | Request cancellation of a running movie export. |
| `cleanup_residual_gaps` | Run a 2nd-pass residual silence cleanup after cuts to trim leftover dead air while leaving natural ~120ms breathing room. |
| `clear_clip_filter` | Clear visual filter / color grade from one clip or all clips. |
| `clear_music_track` | Remove the A3 background music track from the project. |
| `clear_style_memory` | Erase all recorded style signals, suggestions, and accepted rules. |
| `compose_video_templates` | Compose multiple templates onto the same 9:16 timeline atomically (e.g. |
| `create_project_from_media` | Bootstrap a saved .ugli project directly from raw local video paths (.mov/.mp4), wait for real import readiness, and return the project handle. |
| `create_version` | Create a named alternate sequence version (e.g. |
| `cut_by_time` | Cut an exact millisecond range [startMs, endMs] on a source clip. |
| `cut_by_words` | Cut a contiguous span of transcript words by wordId on one source clip. |
| `delete_audio_clip` | Remove an A2 audio clip from the timeline by ID. |
| `delete_clip_speed` | Remove a non-destructive speed ramp segment by ID. |
| `delete_custom_template` | Delete a previously saved custom user/agent template from Ugli's CustomTemplates library by `templateId`. |
| `delete_freeze_frame` | Remove a freeze-frame hold from the project by ID. |
| `delete_layout_preset` | Delete a saved custom layout preset by ID. |
| `delete_mask` | Delete a redaction mask by ID. |
| `delete_media_overlay` | Remove a V2 or V3 media overlay by ID. |
| `delete_skill` | Delete a custom editing skill by ID or slashCommand. |
| `delete_slate_clip` | Remove a branded slate clip from the project by ID. |
| `delete_style_playbook` | Delete a custom user Editing DNA playbook by ID (built-in playbooks are protected). |
| `delete_timed_text` | Remove a timed text overlay by ID. |
| `delete_transition` | Remove a clip-to-clip transition by seamIndex or id. |
| `delete_version` | Delete a non-active sequence version by ID. |
| `delete_zoom` | Delete a zoom section by ID. |
| `diff_revisions` | Compare two recorded project revisions and return concise domain-grouped diffs (cuts, transitions, animations, timedTexts, zooms, audioClips, colorGrades, voicePolish, captions). |
| `dismiss_learned_rule` | Dismiss a pending learned suggestion (`neverAsk: false` snoozes 14 days; `neverAsk: true` suppresses permanently). |
| `export_cover_frame` | Export a crisp full-resolution PNG or JPEG cover image at `timeMs` (with optional Ugli-styled title banner overlay). |
| `export_style_profile` | Export a playbook as a portable privacy-sanitized `.uglistyle` JSON document (strips private local paths, project UUIDs, and observation logs). |
| `export_subtitles` | Policy-gated subtitle export (SRT or WebVTT) on the edited clock. |
| `extract_style_profile` | Analyze 1 to 5 finished `.ugli` projects locally (0 LLM tokens) to measure real pacing, transitions, zooms, captions, color, voice LUFS, music & SFX DNA, optionally saving the extracted StylePlaybook. |
| `fc_captions_edit` | Edit text, split, merge or retime by ID. |
| `fc_captions_get` | Page source-time and edited-time captions for a take. |
| `fc_captions_translate` | Write agent translations by caption ID. |
| `fc_cuts_suggest` | Propose word-anchored cuts for the creator to review. |
| `fc_glossary_add` | Add a glossary term with an optional alias and translation preservation preference. |
| `fc_glossary_get` | Read project or app-wide glossary terms. |
| `fc_transcript_correct` | Correct up to three consecutive word IDs per entry, retaining word count and timing. |
| `find_best_cover_frame` | Score candidate frames across the edited timeline using local Vision (face presence, eyes-open confidence, expression) + Laplacian sharpness & exposure quality, returning the top-K crisp cover frame timestamps. |
| `generate_auto_layouts` | Automatically switch between full camera intros/outros and non-occluding screen+PIP demo layouts based on click telemetry and speech. |
| `generate_auto_zooms` | Deterministically generate smooth zoom sections from recorded click clusters on surviving footage while preserving manual zooms. |
| `get_active_project` | Return identity, package path (when known), revision, canvas, and edited duration for the active Ugli project. |
| `get_audio_beats` | Return `bpm`, `analysisConfidence` (`&lt; 0.35` on beatless pads), `barLengthMs`, `downbeatsMs`, `beatsMs`, `strongOnsetsSec`, musical `sections` (`intro`/`build`/`drop`/`groove`/`breakdown`/`outro`), `loopCandidates`, and `recommendedReelWindowSec` for an active music clip (`audioClipId`), catalog/library track (`libraryId`), or local audio file (`audioPath`), backed by pure-Rust `rustfft` 3-band spectral flux + Ellis DP beat tracking and `blake3` caching. |
| `get_audio_levels` | Inspect 5–10 ms dBFS peak and RMS audio level buckets on the edited playback clock or source clock, with cut-seam adjacency flags (max 12,000 steps per call). |
| `get_audio_mix` | Read per-track microphone and system audio gain, mute, ducking, and capture settings. |
| `get_clip_frame` | Capture a single frame at an edited or source timestamp along with active layout, timed text, animation, canvas, and mirroring metadata. |
| `get_clip_preview` | Render a bounded 2–8 second MP4 and/or 16 kHz mono WAV preview snippet around a cut seam or moment on the edited or source timeline. |
| `get_cut_transcript` | Read timed transcript words on both the original source clock and the current edited playback clock, with stable per-source word indices, cut/proposed-cut status, filler flags, speaker, and inter-word pause gaps. |
| `get_editing_brief` | 1-call token-budgeted project bootstrap returning project summary, sources, sentence transcript, timeline/seams, active layers, cached framing/perception, live editor context, open review notes, and accepted style rules. |
| `get_editing_dna` | Inspect global Creator Brand Kit, context playbooks, active rules, pending suggestions, and (when a project is provided) the resolved EffectiveEditingStyle. |
| `get_editor_context` | Inspect the host-provided playhead, active version, selected element/range, and every clip, transition, animation, timed text, zoom, and A2 audio clip visible at the playhead to resolve natural-language feedback ('fix this graphic', 'make the music quieter here'). |
| `get_mouse_events` | Inspect synchronized cursor positions, clicks, drags, scrolls, and click clusters on the edited or source clock. |
| `get_movie_export` | Check whether an MP4 is ready, cancelled or failed. |
| `get_project_state` | Read full structured project state: sources, kept clips, cuts, recording layouts, timed text overlays, clip animations, and caption settings. |
| `get_project_summary` | Read high-level project identity, revision, canvas format, sources, and counts of cuts, layouts, timed text, animations, and captions. |
| `get_recording_layouts` | Inspect screen/camera PictureLayout defaults and timed layout sections for all or one source. |
| `get_screen_events` | Query Ugli's on-device visual activity & OCR screen index (scene changes, UI actions, scroll/motion bursts, and on-screen text) on the edited or source clock. |
| `get_silences` | Detect pauses and silence ranges on the edited or source clock using Ugli's relative speech-loudness floor with pace presets (natural=800ms, fast=500ms, faster=300ms). |
| `get_speech_energy` | Analyze primary voice audio aligned to transcript word timestamps via local Rust DSP (RMS dBFS, transient lift, spectral brightness) to return per-word `emphasisScore` (0..1) and `topEmphasisMoments` for punch-in zooms, pop graphics, and accent SFX. |
| `get_storyboard` | Generate a zoomable 4×4 (default) visual contact sheet over an edited or source time window (e.g., 80s=5s/tile, 16s=1s/tile, 4s=250ms/tile) with exact per-tile timestamps. |
| `get_subject_framing` | Run local cross-platform YuNet ONNX face/5-landmark detection on a source clip (cached per source) to return normalized `faceBox`, `eyeLineY`, `subjectBox`, `recommendedFocusX/Y`, deadzone-smoothed `panKeyframes`, and clean negative-space `freeZones` for zero-occlusion graphic placement. |
| `get_video_template` | Inspect a footage-aware Reel recipe specification (required roles, duration bounds, editable controls, render capabilities, and fallbacks). |
| `get_voice_polish` | Read local voice polish (noise reduction, voice isolation, target LUFS loudness) settings. |
| `import_media` | Import a local video (MP4/MOV/M4V/WEBM/MKV), audio (WAV/MP3/M4A/AAC/FLAC/OGG), image (PNG/JPG/WEBP), custom brand font (TTF/OTF/TTC), SVG, or Lottie (.json/.lottie) into the project (`primary` probes and appends a V1 timeline source; `broll`, `overlay`, `audio`, `music`, `sfx`, `image`, `font`, `svg`, `lottie`, or `vector` validates and registers a reusable mediaId). |
| `import_style_profile` | Import a portable `.uglistyle` file or JSON payload into global Editing DNA with strict schema validation and privacy sanitization. |
| `import_subtitles` | Import an RFC-compliant `.srt` (SubRip) or `.vtt` (WebVTT) subtitle file or inline string onto the edited sequence clock or a target source clip (or into a secondary translation language track when `replaceTranscript=false`). |
| `inspect_graphic_visuals` | Render a stitched 3-panel `10% / 50% / 85%` alpha-checkerboard contact sheet for a `GraphicAsset` (`graphic_frames`), or run automated 5-platform `1080×1920` Safe-Zone, YuNet `faceBox`, caption-band, and WCAG contrast spatial diagnostics (`inspect_composition`, `caption_layout`). |
| `list_animation_templates` | List built-in and viral motion graphic templates (lower_third, step_badge, chapter_card, hook_title_card, big_stat_counter, vs_comparison_card, prompt_command_bar, social_cta_endcard) with spring & cubic-bezier easing. |
| `list_audio_clips` | List all A2 background music and SFX clips placed on the project timeline. |
| `list_audio_library` | List built-in CC0/royalty-free background music loops and transition/editorial Sound Effects (SFX) tracks. |
| `list_clip_transforms` | List active freeform V1 clip spatial & opacity transforms (`scale`, `x`, `y`, `rotationDegrees`, `opacity`). |
| `list_export_presets` | List VideoToolbox hardware export presets (YouTube 4K60, Social 1080p, Shorts/Reels 9:16, 10-bit HDR 4K60) and the recommended preset for this project. |
| `list_filter_presets` | List built-in pre-configured visual filter presets (Clean Studio, Warm Film, Cinema Teal, Vibrant Pop, B&W Contrast, etc.). |
| `list_glossary` | List all project caption glossary terms (custom spellings and brand names). |
| `list_layout_presets` | List built-in and saved custom screen/camera layout presets. |
| `list_masks` | List timed blur, pixelate, and spotlight redaction masks. |
| `list_media_overlays` | List V2 and V3 layered video/image B-roll cutaways and floating cards on the timeline. |
| `list_project_cuts` | Read existing cut suggestions from the selected Ugli project. |
| `list_projects` | Discover saved Ugli project packages (.ugli / .roughcut) in a directory (defaults to ~/Movies/Ugli or current project parent). |
| `list_review_notes` | List timestamped timeline review notes on the project (`status: open \| resolved \| all`). |
| `list_skills` | List built-in and custom reusable editing skills and their slash commands. |
| `list_style_memory` | Inspect opt-in local creator style memory, pending preference suggestions, accepted rules, and consolidated structured preferences. |
| `list_style_packs` | List all 8 built-in `EditingDna`-backed Creative Style Packs (`style.tech_creator` . |
| `list_text_templates` | List built-in CapCut-style text template presets with typography, pill, outline, and shadow styles. |
| `list_timed_text` | List all timed text overlays in the project with their IDs, time spans, positions, and styles. |
| `list_transition_presets` | List built-in clip-to-clip transition presets (Cross Dissolve, Dip to Black, Slide Left/Right, Wipe Left, Zoom In, Smooth Blur). |
| `list_transitions` | List every playable clip seam (both cut seams and blade-split seams from `split_clip`), their `seamKind`, source boundaries, requested/clamped effective durations, exact post-`xfade` offsets, and `renderedDurationMs`. |
| `list_versions` | List non-destructive sequence versions in this project and which version is currently active. |
| `list_video_templates` | List active 9:16 composable Reel templates (Hooks, Bodies, Closings, Looks, Audio), native portrait styles (Layercut, Billboard, Spiral, Eclipse, Wine, Aurora, Explainer, Retro), custom saved templates, and deprioritized legacy recipes with versions, controls, and render capabilities. |
| `list_visual_changes` | List detected visual shot boundaries and 64-bit pHash-deduplicated keyframes for project clips (pure-Rust HSV+Sobel shot detection, auto-computed and cached on demand). |
| `list_zooms` | List all screen-layer zoom sections (on both source and edited clocks) plus current smooth cursor style. |
| `manage_clip_vfx` | List built-in LGPL pixel VFX presets (`camera_shake`, `punch_zoom_blur`, `chromatic_aberration`, `film_grain`, `vignette`, `chroma_key`, `glitch_slice`), inspect active clip VFX stacks, or apply/remove keyframeable pixel VFX on a video clip. |
| `manage_creative_packs` | Inspect (`action: "list"`) or install (`action: "install"`) SHA-256-verified creative & local AI packs (`pack.ai_dfn3_48k`, `pack.fonts_cjk`, `pack.music_expanded_vol1`) from Ugli's compiled manifest. |
| `manage_motion_graphics` | Author, parameterize, validate, duplicate, replace, and place/anchor Tier 0 Native or Tier 1 sandboxed HyperFrames motion graphics on the `.ugli` timeline with zero shell execution (`list`, `get_state`, `create_from_template`, `create_custom`, `update_parameters`, `update_source`, `duplicate`, `validate`, `insert`, `replace`, `update_placement`, `delete`). |
| `patch_clip_animation` | Surgically patch properties on an existing ClipAnimation by `animationId` (title, label, startMs, endMs, accentColor, backdropColor, text, xOffset, yOffset, or targeted `layers` array entries) without rebuilding the entire MotionScene JSON. |
| `plan_video_template` | Plan a read-only edit. |
| `prepare_export_fcpxml` | Check FCPXML export readiness (kept clips, duration, unreviewed cuts, missing media) without writing any files. |
| `prepare_movie_export` | Check the current sequence before writing an MP4. |
| `read_project_transcript` | Read timestamped words from the selected Ugli project. |
| `record_ai_usage` | Record exact measured AI token usage (inputTokens, cachedInputTokens, outputTokens, model, client, operation) onto the project's cumulative AI ledger. |
| `record_edit_feedback` | Record an accepted or undone edit signal with optional structured machine-readable creator preferences when style learning is enabled. |
| `redo` | Redo the most recently undone edit transaction in the active Ugli project (works across both live Studio sessions and stateless MCP / Lite edits). |
| `reject_cuts` | Reject (mark undone / keep footage) one or more cuts by cutId. |
| `remove_template_block` | Remove one applied template block and its owned layers by `blockId` without altering sibling template blocks or unrelated user edits. |
| `render_graphics_job` | Start, poll (`waitUpToMs` up to 10s), inspect structured failure diagnostics, cancel, or batch-render stale motion graphics jobs (`start`, `status`, `cancel`, `diagnostics`, `render_all_stale`) with `blake3` caching and stale-revision fencing. |
| `render_lottie_overlay` | List curated CC0-1.0 animated Lottie stickers (`sticker.arrow_pulse`, `sticker.sparkle_burst`, `sticker.check_badge`) or render a sticker / validated `.json` / `.lottie` file into a `blake3`-cached straight-alpha `.webm` (VP9) or `.mov` (ProRes 4444) clip and optionally place it on V2/V3. |
| `render_quick_preview` | Render a fast hardware-accelerated (VideoToolbox H.264) low-res draft preview MP4 into the project preview cache (default maxDimension 540, full edit for &lt;=45s reels or targeted window), deduplicated by (projectId, revision, window). |
| `render_template_preview` | Read-only preview renderer: build a local playable 9:16 preview MP4 for a resolved Reel recipe plan (by `planId` or `templateId` + overrides) inside cache without mutating the project, revision, or undo stack. |
| `reorder_clips` | Reorder the project's source clips by providing the complete ordered list of sourceIds. |
| `reorder_timed_text` | Move a timed text overlay to the front or back of the overlay stack. |
| `reset_clip_transform` | Reset freeform V1 clip transform back to identity (`scale=1.0, x=0, y=0, rotationDegrees=0, opacity=1.0`). |
| `resolve_recording_look` | Preview a Layout inspector look as editable geometry. |
| `resolve_review_note` | Mark an open timestamped review note as `resolved` and record the revision that addressed it. |
| `restore_range` | Restore cut footage over [startMs, endMs] on a source clip. |
| `revert_domain` | Selectively restore ONLY the specified editing domains (cuts, transitions, animations, timedTexts, zooms, audioClips, colorGrades, voicePolish, captions, freezeFrames, slateClips) from a targetRevision while keeping all other edits intact as one undoable revision. |
| `revise_video_template` | Revise the active Reel recipe child in place: replace the opening shot, trim one shot occurrence, edit the premise line, mute/unmute music, edit a portrait headline or caption by occurrence, adjust Billboard motion or depth, or remove/reorder moments while preserving manual edits. |
| `run_auto_cleanup` | Run Ugli's deterministic local cleanup rules (long pauses with silent-demo protection, filler words, and repeated retakes) and insert resulting cuts. |
| `run_dsp_physics_pass` | Run Ugli's deterministic sub-second Rust/DSP physics pass: acoustic speech-edge snapping & silence coalescing, residual gap cleanup, cut-seam repair, optional click-cluster zoom trajectories, smart layouts, broadcast voice polish (LUFS), and visual overlap/safe-margin geometry repair. |
| `run_post_stop_recipe` | Run a configurable post-recording automated polish pipeline (none, fast_cleanup, clean_walkthrough, auto_polish_demo) atomically. |
| `run_qa_and_physics` | Unified 1-call local QA running optional DSP physics + cut-seam audit + visual composition/platform safe-zone audit + audio mix audit (with optional autoRepair) in ~250 tokens. |
| `save_custom_template` | Save a learned or custom declarative video template permanently inside Ugli's CustomTemplates library so it appears in Studio's Templates sidebar and works with list/plan/apply/compose_video_templates. |
| `save_layout_preset` | Save a reusable named screen/camera layout preset on the project. |
| `save_skill` | Create or update a reusable custom editing skill with a slash command. |
| `save_style_pack` | Save the current project's fonts, brand hex colors, caption style, and audio/look DNA as a portable `.ugli-style.json` Brand Style Pack (`save_from_project`), or `import_json`, `export_json`, or `delete` a custom pack. |
| `search_creative_catalog` | Query Ugli's offline SQLite `FTS5` Unified Creative Asset Catalog (`bm25()` `&lt; 3 ms`) across all 11 domains (`sfx`, `music`, `fonts`, `text_styles`, `text_animations`, `caption_styles`, `motion_templates`, `vector_animations`, `icons`, `video_effects`, `style_packs`) plus live `graphics_engines` capability status. |
| `search_project_moments` | Sub-millisecond SQLite FTS5 BM25 search across the entire project's unified multimodal index (spoken transcript, on-screen Vision OCR text, visual shot boundaries, and mouse click clusters) with ±3s cross-modal temporal fusion. |
| `set_audio_mix` | Adjust microphone and system audio gain (dB), mute flags, speech ducking (dB), or system audio capture. |
| `set_caption_style` | Update caption visual preset (including 10 zero-retranscribe short-form `libass` viral styles `cap.standard_multiline`..`cap.cinematic_sub` + `cap.depth_hero`), font, placement (`yNorm`), and kinetic options (`maxWordsPerCue: 1..=8`, `activeWordHighlight`, `highlightColor`, `highlightStyle: color \| pill \| scale_pop`). |
| `set_captions_enabled` | Enable or disable captions on the project. |
| `set_clip_animation` | Set or clear a declarative MotionScene v2 clip animation for a clip scope. |
| `set_clip_filters` | Apply camera-scoped color grading (exposure, contrast, saturation, warmth, tint) and optional .cube 3D LUT to a clip. |
| `set_clip_speed` | Apply a non-destructive speed ramp (`rate: 0.5..=8.0`, `audioMode: mute \| pitch_preserved`, optional `rampMs`) on a source interval, automatically updating `renderedDurationMs`, transitions, and downstream anchored SFX. |
| `set_clip_transform` | Set or patch freeform V1 clip spatial & opacity transform (`scale: 0.1..=4.0`, `x: -1.0..=1.0`, `y: -1.0..=1.0`, `rotationDegrees: -180..=180`, `opacity: 0.0..=1.0`) for a primary source or sequence instance. |
| `set_cursor_style` | Configure smooth cursor rendering (enabled, scale, smoothingMs, clickRipple, hideWhenIdleMs). |
| `set_layout_transition` | Set hard cut or smooth ease transition duration on recording layout sections. |
| `set_music_track` | Attach or update an A3 background music track with automatic speech-envelope ducking and fades (provide either `assetPath` or bundled CC0 `libraryId`, e.g. |
| `set_project_canvas` | Switch the project aspect ratio / canvas (Legacy, Landscape16x9, Vertical9x16, Square1x1). |
| `set_project_style_override` | Set or clear per-project Editing DNA overrides (`Just for this video`: explicit playbookId, excludeFromLearning, preference overrides, or project-only notes) without polluting global memory. |
| `set_recording_layout` | Update screen/camera PictureLayout for an entire source or specific millisecond ranges. |
| `set_source_framing` | Update crop/fit framing mode, offsetX, offsetY, and rotation override for a source clip. |
| `set_style_memory_enabled` | Enable or disable local opt-in edit learning. |
| `set_transition` | Insert or update a clip-to-clip transition at a 0-based playable seam index (including both cut seams and `split_clip` blade-split seams; pass kind=`none` to remove; omit kind/durationMs/audioLeadInMs to inherit Editing DNA defaults). |
| `set_voice_polish` | Configure local studio voice cleanup, 48 kHz DeepFilterNet3 studio voice isolation (`enhanceMode`: `off` \| `clean_fast` \| `studio_isolation`, `wetDryMix`: `0.0..=1.0`), and EBU R128 loudness normalization (-14 LUFS web / -16 LUFS podcast). |
| `split_clip` | Split a kept clip at source timestamp atMs so each side can be edited or animated independently. |
| `start_movie_export` | Write an MP4 only after the creator approves the destination. |
| `swap_template_block` | Swap one applied template block (e.g. |
| `switch_version` | Save the current version's state and switch the live timeline to another named sequence version. |
| `synthesize_procedural_sfx` | List built-in CC0 procedural SFX presets (`action: "list_presets"`) or deterministically synthesize a pure-Rust 48 kHz procedural riser, counter roll, or UI sound (`action: "synthesize"`, `&lt; 10 ms`, `blake3` `.flac` cache) and optionally place it onto the A2 timeline (`placeOnTimeline: true`). |
| `transcribe_media` | Run or poll local cross-platform speech recognition (Parakeet-TDT-0.6B-v3 ONNX default, Whisper Large-v3-Turbo for 99+ languages, or opt-in CrisperWhisper for verbatim disfluencies), Silero VAD pause analysis, and RCPK speech waveform generation. |
| `trim_clip_edge` | Move the in-point or out-point of an existing kept clip in source-local flicks. |
| `trim_cut` | Adjust an existing cut's source startMs and endMs boundaries. |
| `undo` | Undo the most recent edit transaction in the active Ugli project (works across both live Studio sessions and stateless MCP / Lite edits). |
| `update_audio_clip` | Update timing, declarative anchor (or null to unanchor), volume gain, speech ducking, fades, looping, mute, endMode, or label on an A2 timeline audio clip. |
| `update_brand_kit` | Partially update global Creator Brand Kit (name, role/tagline, brand name, handle/URL, default CTA, accent/text/surface hex colors, font family, hook/outro styles, or local PNG/SVG logo copied into managed storage). |
| `update_freeze_frame` | Update timing, duration, or position on an existing non-destructive freeze-frame hold. |
| `update_mask` | Update geometry, timing, or effect strength on an existing redaction mask. |
| `update_media_overlay` | Update timing, layer (V2/V3), source offset, placement, or styling of an existing video/image overlay. |
| `update_slate_clip` | Update position, duration, colors, or title/subtitle copy on a branded slate clip. |
| `update_zoom` | Update timing, focus point, scale, or easing of an existing zoom section by ID. |
| `upsert_style_playbook` | Create or update a built-in (`global_default`, `reels_9x16`, `demo_16x9`, `talking_head_16x9`, `screen_tutorial`) or custom Editing DNA playbook with typed preferences and optional pinned notes. |
| `upsert_timed_text` | Create or update a timed text overlay on the timeline. |
| `verify_audio_mix` | Audit the project's voice/music/SFX audio balance and true-peak headroom via local Rust DSP (`voiceIntegratedLufs`, `musicUnderSpeechLufs`, `voiceToMusicSeparationDb`, `sfxMaxTruePeakDbtp`, `overallIntegratedLufs`, `overallTruePeakDbtp`, `clippingSampleCount`), with optional 1-pass bounded `autoRepair`. |
| `verify_cut_seams` | Audit every approved cut join for clipped surviving words and loud 10ms acoustic splice spikes, with optional bounded 1-pass auto-repair. |
| `verify_export_file` | Run pre-delivery Export QC on a staged MP4 checking A/V stream sync, duration match, black-frame detection, integrated loudness (LUFS), and true peak clipping. |
| `verify_visual_composition` | Audit camera PIP occlusion over clicks/zooms, 16:9 and 9:16 social/platform safe margins (generic, reels, tiktok, shorts, youtube_16x9), face/eye occlusion against subject framing, and text readability contrast, with optional bounded auto-repair. |
