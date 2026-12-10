---
name: ugli-launch-demo
description: Direct crisp Apple/Linear/Stripe-style SaaS and product launch videos from raw screen recordings using Ugli's mouse/screen telemetry, auto-zooms, cursor polish, kinetic hooks, and tactile SFX.
---

Turn a raw product screen capture into a high-craft launch film using Ugli's unique telemetry + finishing stack.

### Workflow
1. **Inspect Recording Telemetry:** Call `get_project_summary`, `get_cut_transcript`, `get_screen_events`, `get_mouse_events`, and `get_recording_layouts`.
2. **Tighten & Protect Real UI Demos:** Run `run_auto_cleanup` to remove fillers and dead pauses while preserving active UI transitions and intentional cursor pauses.
3. **Choreograph Camera, Cursor & Zooms:**
   - Polish cursor visibility/ripple with `set_cursor_style`.
   - Add smooth spring click zooms via `generate_auto_zooms` (or targeted `add_zoom` on key UI controls).
   - Generate non-occluding camera/screen layouts via `generate_auto_layouts` (and keep `ColorGradeScope::CameraOnly` when grading webcam so app UI stays pixel-exact).
4. **Add Kinetic Opening Title & Tactile Sound Design:**
   - Add a crisp opening headline (`apply_text_template` / `apply_animation_template`, or composable 9:16 Hook when targeting vertical launch Reels).
   - Layer tasteful `studio_groove` or `ambient_pulse` bed (ducked `-12 dB` under voice) + crisp `sfx_whoosh`, `sfx_pop`, and `sfx_shine` accents on major feature reveals (`add_audio_clip`).
   - Enable broadcast voice polish (`set_voice_polish`).
5. **Verify:** Run `run_dsp_physics_pass`, `verify_cut_seams`, and `verify_visual_composition`.
