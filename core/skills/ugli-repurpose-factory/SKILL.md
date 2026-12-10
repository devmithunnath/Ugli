---
name: ugli-repurpose-factory
description: Turn one long-form recording into 3–5 standalone platform-native short versions (9:16 Reels/Shorts/TikTok, 16:9 teasers) with localized caption translations inside Ugli.
---

Multiply one long video into a ready-to-publish distribution pack using non-destructive Ugli sequence versions.

### Workflow
1. **Mine High-Signal Moments:** Call `get_cut_transcript` and `search_project_moments` to identify the top 3–5 self-contained stories, contrarian takes, or product payoffs (15–55 seconds each).
2. **Spawn Isolated Child Versions:** For each selected moment:
   - Call `create_version` (e.g. `"Reel 1 — Hook Name"`), switch to it (`switch_version`), trim to the exact moment, and clean fillers/dead air (`run_auto_cleanup`).
   - Set target aspect ratio via `set_project_canvas` (`Vertical9x16` for Reels/Shorts/TikTok; `Landscape16x9` for YouTube/X teasers).
   - On 9:16 versions, compose a matching Hook + Look + SFX via `compose_video_templates` and `add_audio_clip`.
3. **Captions & Global Localization:**
   - Enable readable platform-safe captions (`set_captions_enabled`, `set_caption_style`).
   - When the creator asks for multilingual distribution, run `fc_captions_translate` for each target language (translations enter `Needs review`).
4. **QA Every Version:** Run `verify_cut_seams` and `verify_visual_composition` on each child version before reporting back.
