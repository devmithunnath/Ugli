# Viral Captions, Depth Hero & Offline `SIL OFL-1.1` Typography

## 1. Zero-Retranscribe Instant Restyling (`< 15 ms`)
Never re-run speech transcription to change caption chunking, colors, or fonts. `set_caption_style` (via `apply_project_edits` or `patch_element(target: "caption_style")`) re-projects existing flick-exact word timings in memory:
- **10 `libass` Viral Presets + `Depth Hero` (`get_catalog(domain: "caption_styles")`):**
  - `cap.active_word_pill` — high-contrast rounded active-word pill (`highlightHex: "#FF5500"`).
  - `cap.depth_hero` — oversized `85%`-width `Anton` display cue composited **behind** the ONNX-segmented foreground speaker (`yNorm: 0.34`).
  - `cap.single_word_punch` — `1 Word` center-lower punch (`maxWordsPerCue: 1..2`).
  - `cap.pop_bounce`, `cap.keyword_emphasis`, `cap.karaoke_fill`, `cap.word_reveal`, `cap.bold_creator`, `cap.minimal_creator`, `cap.cinematic_sub`, `cap.standard_multiline`.

## 2. 16 Bundled `SIL OFL-1.1` Creator Fonts + Multilingual/Emoji Fallback
Query `get_catalog(domain: "fonts")` for exact `font.*` IDs (`font.inter`, `font.montserrat`, `font.poppins`, `font.anton`, `font.bebas_neue`, `font.barlow_condensed`, `font.oswald`, `font.archivo`, `font.space_grotesk`, `font.sora`, `font.dm_sans`, `font.manrope`, `font.playfair_display`, `font.fraunces`, `font.merriweather`, `font.jetbrains_mono`).
- Arabic, Devanagari, Malayalam (`font.noto_sans`, `font.noto_sans_arabic`, `font.noto_sans_devanagari`, `font.noto_sans_malayalam`), and color emoji (`font.twemoji_mozilla`) shape offline automatically with zero `.notdef` tofu boxes.
- Custom `.ttf`/`.otf`/`.ttc` brand fonts must be validated first via `manage_projects(action: "import_media", role: "font")`.

## 3. Transcript Corrections, Glossary & `.SRT`/`.VTT`
- Fix misspelled proper nouns via `captions_and_translate(action: "correct_transcript")` + `glossary_add`—this preserves `Word` UUIDs so word-anchored graphics and SFX never detach!
