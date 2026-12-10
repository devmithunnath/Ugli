---
name: ugli-editorial-qa
description: Run a closed-loop broadcast QA and self-repair pass on an Ugli project to catch cut-seam clicks, dead gaps, safe-zone overlaps, bad captions, or audio clipping before export.
---

Never hand a creator a sloppy edit. Run Ugli's deterministic QA & physics tools as a mandatory finishing critic before declaring an edit or export complete.

### Closed-Loop QA Checklist
1. **Run Local DSP Physics & Seam Repair:**
   - Call `run_dsp_physics_pass` (or individually: `cleanup_residual_gaps`, `verify_cut_seams`, `verify_visual_composition`).
   - Fix any mid-word clips, stray <120ms black flash slivers, or residual pause gaps.
2. **Inspect Visual Safe Zones & Framing (`get_storyboard` / `get_clip_frame`):**
   - For **9:16 Reels/Shorts/TikTok:** confirm titles and captions stay inside `y: 0.12..0.76` (clearing top status bar and bottom 22% platform caption/button overlay) and never cover the speaker's eyes or mouth.
   - Verify no unintended text/label leaks onto unrelated sequence instances.
3. **Audit Audio Mix & Loudness (`get_audio_levels`, `list_audio_clips`, `get_voice_polish`):**
   - Confirm speech stays clearly intelligible above music (`duckingDb` around `-10` to `-14 dB` when spoken voice exists).
   - Confirm SFX peaks never clip (`< -1.0 dBFS`).
4. **Post-Export Health Check:**
   - After `start_movie_export` finishes, run `verify_export_file` to validate video/audio stream integrity, duration, and loudness before reporting the final path.
