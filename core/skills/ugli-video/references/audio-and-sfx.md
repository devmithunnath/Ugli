# Studio Sound Design, 48 kHz Voice AI, Beat Sync & `-14.0 LUFS` Mastering

## 1. 3-Bus `-14.0 LUFS` / `-1.0 dBTP` Mastering Spine
Ugli mixes Dialogue (Bus 1), Music (Bus 2, speech-sidechain ducked), and SFX (Bus 3, `under_voiceover_db` masked) in `48 kHz` `fltp` through a single-stage EBU R128 loudness pass (`-14.0 LUFS`, `-1.0 dBTP`, zero double-`loudnorm` pumping).
- Enable voice enhancement inside `apply_project_edits`:
  - `{ "op": "set_voice_enhance", "mode": "clean_fast", "preset": "broadcast" }` (zero-download FFmpeg high-pass + de-esser + broadcast compressor), OR
  - `{ "op": "set_voice_enhance", "mode": "studio_isolation", "wetDryMix": 0.75, "preset": "broadcast" }` (48 kHz `DeepFilterNet3` ONNX with `75%` wet / `25%` natural room air).

## 2. Perceptual `sync.at` Foley Placement (`350` CC0 `.flac` Studio SFX)
Query `get_catalog(domain: "sfx", query: "whoosh" | "pop" | "riser" | "click")`.
- **Acoustic Peak Alignment:** Many whooshes and risers swell for `120–480 ms` before their perceptual hit (`sync.at`). Never guess negative `startMs` offsets manually—pass a declarative `anchor` (`spoken_word`, `visual_element`, `seam`, or `music_beat`) and Ugli automatically subtracts `sync_point_flicks` so the acoustic peak lands on the exact visual frame or downbeat!
- **Density Discipline:** Limit SFX accents to `1` cue every `2–4s`; never stack >2 SFX hits on the same beat.

## 3. Music Drops & Bar-Aligned Cuts (`16` CC0 Starter Stems)
Query `get_catalog(domain: "music")` and `inspect_visuals(mode: "audio_beats", assetId: "music.*")` to read `bpm`, `downbeatsMs`, `sections` (`intro`, `build`, `drop`, `groove`, `outro`), and `recommendedReelWindowSec`. Align B-roll switches or hook transitions with `drop` downbeats (`duckingDb: -15`, `crossfadePrevMs: 350`).
