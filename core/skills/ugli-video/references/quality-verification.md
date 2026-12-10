# Quality Verification: 3-Panel Visual Critic, Safe Zones & Loudness Gate

Never finish a motion graphic or Reel edit without running this closed-loop verification pass:

## 1. 3-Panel `10% / 50% / 85%` Graphic Contact Sheet (`graphic_frames`)
Call `inspect_visuals({ mode: "graphic_frames", graphicId })` (~650 vision tokens) and check all 3 lifecycle phases:
- **`10%` (Entrance):** Card enters smoothly without zero-frame flash or off-canvas clipping.
- **`50%` (Peak Hold):** Every number, title, and badge is crisp, unclipped, high-contrast (`>= 4.5:1`), free of `.notdef` tofu boxes, and surrounded by clean alpha checkerboard (no unintended opaque background box).
- **`85%` (Hold / Exit):** Settles cleanly without premature cutoff.

## 2. Spatial Composition & 5-Platform `835×1152` Safe-Zone Audit
Call `inspect_visuals({ mode: "inspect_composition", targetPlatform: "universal" })` and `run_qa_and_physics({ targetPlatform: "universal", checkGraphics: true, autoRepair: true })`:
- **Platform Chrome Clearance:** Zero overlap with `universal` (`835×1152` inside `1080×1920`), `ig_reels`, `tiktok`, `yt_shorts`, or `fb_reels` dead zones.
- **YuNet Face Clearance (`face_occlusion`):** Centered overlays (`!behindSubject`) must not cover the speaker's eyes/mouth (`faceBox`); reposition into `freeZones` (`yNorm: 0.20..0.30` or `0.62..0.72`) or enable `behindSubject: true`.
- **Anti-Clutter (`bang-motion`):** Maximum 2 simultaneous `TimedText` tiers over active captions.
- **Audio & Seams:** Zero-crossing seam check + `-14.0 ± 1.0 LUFS` integrated loudness, `<= -1.0 dBTP` true peak, and `>= 12 dB` speech-to-music separation.
