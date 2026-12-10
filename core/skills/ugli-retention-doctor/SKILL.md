---
name: ugli-retention-doctor
description: Audit a draft video for pacing dips, static stretches, dead air, and unsafe 9:16 margins, then spawn 2–3 non-destructive A/B hook versions inside Ugli so the creator can pick the strongest opener.
---

Diagnose why viewers drop off in the first 3–15 seconds and generate editable A/B hook variants without risking the creator's main timeline.

### Audit Pass (Read-Only)
1. Call `get_project_summary`, `get_cut_transcript`, `get_silences(mode: "fast")`, `list_visual_changes`, `get_storyboard`, and `get_audio_levels`.
2. Flag concrete retention risks with timestamps:
   - **Weak 0–3s hook:** slow throat-clearing, dead air >0.4s before speech/action, or zero visual pattern interrupt.
   - **Static fatigue:** any stretch >3.5s with no visual change, zoom, cutaway, or text beat.
   - **Platform safe-zone collisions:** titles or captions inside the bottom 22% or right 14% of a 9:16 frame.
   - **Flat audio energy:** long stretches with no music/SFX punctuation on key transitions.

### A/B Hook Variant Generation
1. Keep the creator's original timeline untouched as the parent version.
2. Spawn 2–3 distinct non-destructive child versions via `create_version` + `compose_video_templates` (e.g. Version A: `bw_to_color_snap` hook, Version B: `gesture_word_pop` hook, Version C: `prop_callout_hook` or `swipe_down_hook`)—each paired with tightened pacing and transition SFX.
3. Run `verify_cut_seams` and `verify_visual_composition` on every variant and summarize the exact differences so the creator can switch versions in one click (`switch_version`).
