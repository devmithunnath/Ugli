---
name: ugli-sound-design
description: Autonomously layer CC0 transition, cut, text-pop, flash, riser, and impact sound effects onto Ugli's A2 audio track using Ugli's built-in Sound Effects library.
---

Give edits tactile rhythm and polish by placing Ugli's built-in 48kHz CC0 Sound Effects (`list_audio_library(kind: "sfx")`) accurately on transitions, hard cuts, text pops, and beat drops—without cluttering speech.

### Sound Effects Mapping Playbook
Discover live IDs via `list_audio_library(kind: "sfx")` and match each moment to its ideal SFX:
- **Transitions & Wipes:** `sfx_whoosh` (quick wipes, text slides, micro-cuts), `sfx_cinematic_whoosh` (whip-pans, big scene sweeps)
- **Drops & Build-Ups:** `sfx_riser` (place 1.0–1.3s *before* a drop so its peak lands right on the cut), `sfx_metal_hit` (heavy beat slams, pose drops, blackout hits)
- **Camera & Flash Cuts:** `sfx_camera_click` (freeze frames, B&W→color snaps, jump cuts), `sfx_old_flash` (vintage flash bulb pop + recharge), `sfx_quick_flash` (bright cutout flash transitions, pair with `sfx_metal_hit`)
- **Kinetic Text & UI:** `sfx_digital_text` (word-by-word HUD captions), `sfx_pop` (headline pops), `sfx_nextel` (2-tone walkie-talkie callout chirp), `sfx_8bit_talking` (retro/comedic dialogue bursts)
- **Stats, Spins & Glints:** `sfx_counter` (rolling numbers, distances, dates), `sfx_bicycle_chain` (circular match cuts, spin transitions, 0.4s teleports), `sfx_shine` (logo reveals, stat cards, clean highlights), `sfx_night_vision` (dark grade reveal / lock-in), `sfx_chime` (clean CTA outro)

### Mixing & Placement Rules
1. Inspect kept clip boundaries (`get_project_state`), transitions (`list_transitions`), timed text (`list_timed_text`), and audio levels (`get_audio_levels`).
2. Align **whooshes** so their peak crosses the exact seam (`startMs = cutMs - durationMs / 2`); align **risers** to end right at the cut (`startMs = cutMs - durationMs`); align **hits/clicks/pops** directly on the frame (`startMs = cutMs`).
3. Keep SFX tasteful: typically `-8 dB` to `-5 dB` for hits/flashes and `-11 dB` to `-8 dB` for subtle text ticks; avoid stacking SFX over critical spoken syllables.
4. Run `get_audio_levels` and `verify_cut_seams` afterward to confirm clean peaks with zero clipping.
