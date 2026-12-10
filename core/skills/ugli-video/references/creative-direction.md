# Creative Direction: 9:16 Pacing, Style Packs & 5-Platform Safe Zones

## 1. Hook & Visual Cadence (`< 60s` Short-Form)
- **0.0s – 2.5s (The Hook):** Open immediately on the highest-stakes spoken claim (`0 ms` pre-speech dead air). Pair 1 concise hook headline (`<= 6` words) or a punch-in zoom (`1.0 -> 1.12`) + subtle `sync.at` whoosh.
- **Every 6–8 Seconds:** Introduce one deliberate pattern interrupt—a word-anchored KPI graphic, comparison card, B-roll cutaway, or camera angle/zoom shift—never stacking >1 full card at once.
- **Max-2-Tier Typography Law (`bang-motion` Rule):** Never display more than **2** simultaneous `TimedText` tiers above active captions.

## 2. Cohesive Styling via `EditingDna` Style Packs (`CRE-10`)
Instead of picking mismatched hex codes and fonts ad hoc, apply one of Ugli's 8 curated `CreativeStylePack`s (`get_catalog(domain: "style_packs")`):
- `style.tech_creator` (`Space Grotesk` + `Inter` + `JetBrains Mono`, Pulp `#FF5500`, `cap.active_word_pill`)
- `style.minimal_pro` (`DM Sans` + `Fraunces`, Slate `#3B82F6` / `#F5F5F0`, `cap.minimal_creator`)
- `style.high_energy_viral` (`Anton` + `Montserrat`, Electric Yellow `#FFE600`, `cap.depth_hero` + `cap.pop_bounce`)
- `style.cinematic_story` (`Playfair Display` + `Inter`, Warm Cream `#E8DCC4`, `cap.cinematic_sub`)
- `style.educational_explainer`, `style.podcast_clip`, `style.editorial_lifestyle`, `style.product_demo`

## 3. 5-Platform `1080×1920` Safe Zones (`835×1152` Universal Box)
Platform chrome (Reels/TikTok right action rail, top search bar, bottom caption/audio marquee) covers outer edges:
- **`universal` (`835×1152`):** `top >= 15%` (`288 px`), `bottom <= 75%` (`y <= 1440 px`), `left >= 6%` (`65 px`), `right <= 83.3%` (`900 px`).
- Keep `CaptionStyle.yNorm` around `0.68..0.75` and upper callout cards around `yNorm: 0.22..0.32` (or above/below YuNet `faceBox`).
