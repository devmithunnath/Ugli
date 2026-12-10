---
name: ugli-style-clone
description: Reverse-engineer any user-shared reference video into exact pacing, color, typography, transition, and SFX DNA, replicate it on the creator's own footage in Ugli, and optionally save it permanently as a custom Ugli template.
---

Turn any reference video the creator loves into a real, editable Ugli timeline—and save it as a reusable template under **My Templates**—without copying private footage or copyrighted audio.

### Workflow
1. **Dissect the Reference Clip (`analyze_reference_video`):**
   - Run read-only `analyze_reference_video(videoPath, maxKeyframes: 8)` on the creator's local reference `.mp4`/`.mov`.
   - Read the extracted `keyframePaths` visually to identify font pairings (`Sans`/`Serif`/`Mono`), accent palette (e.g. `#E51A1A` crimson, `#FFF3B0` butter-yellow, `#D9F93D` lime), safe-zone text placement, lighting/color look, and transition motifs.
   - Combine visual inspection with `detectedCutsSec`, `medianShotDurationMs`, `hasBlackoutStrobes`, `hasBwSegment`, and `suggestedDeclarativeRecipe`.
2. **Map Honestly to the Creator's Project:**
   - Confirm canvas compatibility (e.g. `Vertical9x16` for 9:16 Reels).
   - Refine `suggestedDeclarativeRecipe` with exact `textCues`, `sfxCues` (from `list_audio_library(kind: "sfx")`), `color`, `transitionKind`, `beatSliceMs`, and `zoomScale`.
   - If the reference relies on an in-camera shot the creator didn't film (e.g. a circular steering-wheel spin), state that clearly and offer the closest clean substitute (`ZoomIn` / `WipeLeft` + `sfx_bicycle_chain`).
3. **Save & Apply:**
   - Call `save_custom_template` with a clean slug (`templateId`), proper `name`, `slotKind`, `aspectScope`, and `declarative` spec so it persists inside Ugli's **My Templates** shelf.
   - Apply it (or stack it alongside other blocks) via `compose_video_templates` / `apply_video_template`.
   - Also record recurring creator style preferences via `accept_learned_rule` when approved.
4. **Verify:** Run `verify_cut_seams` and `verify_visual_composition` before sharing the result.
