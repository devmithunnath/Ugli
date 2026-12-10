//! Built-in CC0 royalty-free audio library and deterministic WAV synthesizer (D53).
//!
//! All tracks are synthesized deterministically in Rust (48 kHz, 16-bit stereo PCM WAV)
//! with zero external network dependencies and zero copyright/licensing risk.
use crate::{engine::EngineError, settings::paths::OsPaths};
use serde::{Deserialize, Serialize};
use std::{
    f64::consts::TAU,
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::OnceLock,
};

pub const LIBRARY_SAMPLE_RATE: u32 = 48_000;
const LIBRARY_CHANNELS: u16 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ffi", derive(uniffi::Enum))]
#[serde(rename_all = "snake_case")]
pub enum AudioClipKind {
    Music,
    Sfx,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "ffi", derive(uniffi::Record))]
#[serde(rename_all = "camelCase")]
pub struct AudioLibraryTrack {
    pub id: String,
    pub title: String,
    pub category: String,
    pub kind: AudioClipKind,
    pub duration_ms: u32,
    pub bpm: Option<u16>,
    pub mood: String,
    pub license: String,
}

/// Canonical built-in CC0/royalty-free background music & SFX catalog.
#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn builtin_audio_library() -> Vec<AudioLibraryTrack> {
    let license = "Royalty-Free (Ugli Built-In CC0)".to_string();
    vec![
        AudioLibraryTrack {
            id: "lofi_drift".into(),
            title: "Lo-Fi Drift".into(),
            category: "Lo-Fi".into(),
            kind: AudioClipKind::Music,
            duration_ms: 16_000,
            bpm: Some(82),
            mood: "Warm & chill".into(),
            license: license.clone(),
        },
        AudioLibraryTrack {
            id: "ambient_pulse".into(),
            title: "Ambient Pulse".into(),
            category: "Ambient".into(),
            kind: AudioClipKind::Music,
            duration_ms: 16_000,
            bpm: Some(96),
            mood: "Clean & airy".into(),
            license: license.clone(),
        },
        AudioLibraryTrack {
            id: "upbeat_creator".into(),
            title: "Upbeat Creator".into(),
            category: "Upbeat".into(),
            kind: AudioClipKind::Music,
            duration_ms: 16_000,
            bpm: Some(118),
            mood: "Energetic hook".into(),
            license: license.clone(),
        },
        AudioLibraryTrack {
            id: "cinematic_swell".into(),
            title: "Cinematic Swell".into(),
            category: "Cinematic".into(),
            kind: AudioClipKind::Music,
            duration_ms: 16_000,
            bpm: Some(72),
            mood: "Deep & inspiring".into(),
            license: license.clone(),
        },
        AudioLibraryTrack {
            id: "studio_groove".into(),
            title: "Studio Groove".into(),
            category: "Corporate".into(),
            kind: AudioClipKind::Music,
            duration_ms: 16_000,
            bpm: Some(108),
            mood: "Crisp product demo".into(),
            license: license.clone(),
        },
        AudioLibraryTrack {
            id: "minimal_piano".into(),
            title: "Minimal Piano".into(),
            category: "Ambient".into(),
            kind: AudioClipKind::Music,
            duration_ms: 16_000,
            bpm: Some(88),
            mood: "Storytelling".into(),
            license: license.clone(),
        },
        AudioLibraryTrack {
            id: "sfx_whoosh".into(),
            title: "Woosh".into(),
            category: "Transitions".into(),
            kind: AudioClipKind::Sfx,
            duration_ms: 420,
            bpm: None,
            mood: "Quick wipe & micro-cut".into(),
            license: license.clone(),
        },
        AudioLibraryTrack {
            id: "sfx_cinematic_whoosh".into(),
            title: "Cinematic Woosh".into(),
            category: "Transitions".into(),
            kind: AudioClipKind::Sfx,
            duration_ms: 850,
            bpm: None,
            mood: "Deep whip-pan scene sweep".into(),
            license: license.clone(),
        },
        AudioLibraryTrack {
            id: "sfx_riser".into(),
            title: "Riser".into(),
            category: "Impacts & Risers".into(),
            kind: AudioClipKind::Sfx,
            duration_ms: 1_350,
            bpm: None,
            mood: "Tension crescendo into drop".into(),
            license: license.clone(),
        },
        AudioLibraryTrack {
            id: "sfx_metal_hit".into(),
            title: "Metal Hit".into(),
            category: "Impacts & Risers".into(),
            kind: AudioClipKind::Sfx,
            duration_ms: 780,
            bpm: None,
            mood: "Heavy metallic beat slam".into(),
            license: license.clone(),
        },
        AudioLibraryTrack {
            id: "sfx_old_flash".into(),
            title: "Old Flash".into(),
            category: "Camera & Flash".into(),
            kind: AudioClipKind::Sfx,
            duration_ms: 680,
            bpm: None,
            mood: "Vintage flash pop & recharge".into(),
            license: license.clone(),
        },
        AudioLibraryTrack {
            id: "sfx_quick_flash".into(),
            title: "Quick Flash".into(),
            category: "Camera & Flash".into(),
            kind: AudioClipKind::Sfx,
            duration_ms: 320,
            bpm: None,
            mood: "Bright cutout flash snap".into(),
            license: license.clone(),
        },
        AudioLibraryTrack {
            id: "sfx_camera_click".into(),
            title: "Camera Click".into(),
            category: "Camera & Flash".into(),
            kind: AudioClipKind::Sfx,
            duration_ms: 220,
            bpm: None,
            mood: "Crisp DSLR shutter click".into(),
            license: license.clone(),
        },
        AudioLibraryTrack {
            id: "sfx_digital_text".into(),
            title: "Digital Text".into(),
            category: "Text & UI".into(),
            kind: AudioClipKind::Sfx,
            duration_ms: 520,
            bpm: None,
            mood: "HUD staccato text ticks".into(),
            license: license.clone(),
        },
        AudioLibraryTrack {
            id: "sfx_nextel".into(),
            title: "Nextel".into(),
            category: "Text & UI".into(),
            kind: AudioClipKind::Sfx,
            duration_ms: 360,
            bpm: None,
            mood: "2-tone walkie-talkie chirp".into(),
            license: license.clone(),
        },
        AudioLibraryTrack {
            id: "sfx_pop".into(),
            title: "Hook Pop".into(),
            category: "Text & UI".into(),
            kind: AudioClipKind::Sfx,
            duration_ms: 280,
            bpm: None,
            mood: "Caption pop accent".into(),
            license: license.clone(),
        },
        AudioLibraryTrack {
            id: "sfx_shine".into(),
            title: "Shine".into(),
            category: "Accents & Glints".into(),
            kind: AudioClipKind::Sfx,
            duration_ms: 760,
            bpm: None,
            mood: "Metallic sparkle & logo glint".into(),
            license: license.clone(),
        },
        AudioLibraryTrack {
            id: "sfx_chime".into(),
            title: "CTA Chime".into(),
            category: "Accents & Glints".into(),
            kind: AudioClipKind::Sfx,
            duration_ms: 900,
            bpm: None,
            mood: "Clean outro chime".into(),
            license: license.clone(),
        },
        AudioLibraryTrack {
            id: "sfx_night_vision".into(),
            title: "Night Vision".into(),
            category: "Sci-Fi & Tech".into(),
            kind: AudioClipKind::Sfx,
            duration_ms: 920,
            bpm: None,
            mood: "NVG power-up whine & reveal".into(),
            license: license.clone(),
        },
        AudioLibraryTrack {
            id: "sfx_counter".into(),
            title: "Counter".into(),
            category: "Mechanical".into(),
            kind: AudioClipKind::Sfx,
            duration_ms: 760,
            bpm: None,
            mood: "Rolling stat & number ticks".into(),
            license: license.clone(),
        },
        AudioLibraryTrack {
            id: "sfx_bicycle_chain".into(),
            title: "Bicycle Chain".into(),
            category: "Mechanical".into(),
            kind: AudioClipKind::Sfx,
            duration_ms: 720,
            bpm: None,
            mood: "Metallic spin ratchet clicks".into(),
            license: license.clone(),
        },
        AudioLibraryTrack {
            id: "sfx_8bit_talking".into(),
            title: "8 Bit Talking".into(),
            category: "Retro & Game".into(),
            kind: AudioClipKind::Sfx,
            duration_ms: 640,
            bpm: None,
            mood: "Chiptune retro dialogue burst".into(),
            license: license.clone(),
        },
        AudioLibraryTrack {
            id: "sfx_whoosh_soft".into(),
            title: "Soft Whoosh".into(),
            category: "Transitions".into(),
            kind: AudioClipKind::Sfx,
            duration_ms: 450,
            bpm: None,
            mood: "Airy, subtle talking-head sweep".into(),
            license: license.clone(),
        },
        AudioLibraryTrack {
            id: "sfx_whip_pan".into(),
            title: "Whip Pan".into(),
            category: "Transitions".into(),
            kind: AudioClipKind::Sfx,
            duration_ms: 320,
            bpm: None,
            mood: "Fast directional whip for slide/zoom transitions".into(),
            license: license.clone(),
        },
        AudioLibraryTrack {
            id: "sfx_pop_soft".into(),
            title: "Soft Pop".into(),
            category: "Text & UI".into(),
            kind: AudioClipKind::Sfx,
            duration_ms: 220,
            bpm: None,
            mood: "Muted tactile bubble pop for badges & lower thirds".into(),
            license: license.clone(),
        },
        AudioLibraryTrack {
            id: "sfx_ui_click".into(),
            title: "UI Click".into(),
            category: "Text & UI".into(),
            kind: AudioClipKind::Sfx,
            duration_ms: 140,
            bpm: None,
            mood: "Crisp modern mouse/UI click for product demos".into(),
            license: license.clone(),
        },
        AudioLibraryTrack {
            id: "sfx_keystroke_burst".into(),
            title: "Keystroke Burst".into(),
            category: "Mechanical".into(),
            kind: AudioClipKind::Sfx,
            duration_ms: 480,
            bpm: None,
            mood: "Subtle mechanical keyboard & prompt typing cue".into(),
            license: license.clone(),
        },
        AudioLibraryTrack {
            id: "sfx_sub_hit".into(),
            title: "Sub Hit".into(),
            category: "Impacts & Risers".into(),
            kind: AudioClipKind::Sfx,
            duration_ms: 650,
            bpm: None,
            mood: "Clean low-end impact for hero reveals & chapter cards".into(),
            license: license.clone(),
        },
        AudioLibraryTrack {
            id: "sfx_swish_out".into(),
            title: "Swish Out".into(),
            category: "Transitions".into(),
            kind: AudioClipKind::Sfx,
            duration_ms: 300,
            bpm: None,
            mood: "Light dismiss cue when motion cards exit".into(),
            license: license.clone(),
        },
        AudioLibraryTrack {
            id: "sfx_sparkle_reveal".into(),
            title: "Sparkle Reveal".into(),
            category: "Accents & Glints".into(),
            kind: AudioClipKind::Sfx,
            duration_ms: 750,
            bpm: None,
            mood: "Bright subtle AI/magic reveal accent".into(),
            license,
        },
    ]
}

/// Studio metadata for a bundled 48 kHz lossless `.flac` CC0 sound effect (`CRE-02a`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BundledSfxEntry {
    pub id: String,
    pub name: String,
    pub description: String,
    pub category: String,
    pub file_path: PathBuf,
    pub sha256: String,
    pub duration_ms: u32,
    pub sync_at_ms: f64,
    pub meets: String,
    pub lufs: f64,
    pub true_peak_dbtp: f64,
    pub under_voiceover_db: f64,
    pub sample_rate: u32,
    pub channels: u16,
    pub license: String,
}

fn load_bundled_sfx_from_dir(sfx_dir: &Path) -> Vec<BundledSfxEntry> {
    let manifest_path = sfx_dir.join("sfx_manifest.json");
    let Ok(bytes) = fs::read(&manifest_path) else {
        return Vec::new();
    };
    let Ok(root) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return Vec::new();
    };
    let Some(sounds) = root["sounds"].as_array() else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(sounds.len());
    for s in sounds {
        let Some(id) = s["id"].as_str().filter(|v| !v.is_empty()) else {
            continue;
        };
        let Some(rel) = s["file"].as_str().filter(|v| !v.is_empty()) else {
            continue;
        };
        if rel.contains("..") || rel.starts_with('/') || rel.starts_with('\\') || rel.contains(':')
        {
            continue;
        }
        let file_path = sfx_dir.join(rel);
        let dur_ms = (s["duration_sec"].as_f64().unwrap_or(0.35) * 1000.0)
            .round()
            .clamp(20.0, 60_000.0) as u32;
        out.push(BundledSfxEntry {
            id: id.to_owned(),
            name: s["name"].as_str().unwrap_or(id).to_owned(),
            description: s["description"].as_str().unwrap_or("").to_owned(),
            category: s["category"].as_str().unwrap_or("general").to_owned(),
            file_path,
            sha256: s["sha256"].as_str().unwrap_or("").to_owned(),
            duration_ms: dur_ms,
            sync_at_ms: s["sync_at_ms"].as_f64().unwrap_or(0.0),
            meets: s["meets"].as_str().unwrap_or("peak").to_owned(),
            lufs: s["lufs"].as_f64().unwrap_or(-16.0),
            true_peak_dbtp: s["true_peak_dbtp"].as_f64().unwrap_or(-1.5),
            under_voiceover_db: s["under_voiceover_db"].as_f64().unwrap_or(-4.0),
            sample_rate: s["sample_rate"].as_u64().unwrap_or(48_000) as u32,
            channels: s["channels"].as_u64().unwrap_or(2) as u16,
            license: s["license"].as_str().unwrap_or("CC0-1.0").to_owned(),
        });
    }
    out
}

/// Returns all 350 bundled 48 kHz `.flac` studio SFX entries from `resources/creative/sfx/`.
pub fn bundled_sfx_entries() -> &'static [BundledSfxEntry] {
    static SFX_CACHE: OnceLock<Vec<BundledSfxEntry>> = OnceLock::new();
    SFX_CACHE.get_or_init(|| {
        let Some(paths) = OsPaths::resolve() else {
            return Vec::new();
        };
        load_bundled_sfx_from_dir(&paths.creative_resources_dir.join("sfx"))
    })
}

/// Looks up studio sound-design metadata (`sync.at`, `under_voiceover_db`, `.flac` path) by ID.
pub fn find_bundled_sfx(id: &str) -> Option<&'static BundledSfxEntry> {
    bundled_sfx_entries().iter().find(|e| e.id == id)
}

/// Studio metadata & pre-baked `rustfft` beat/section grid for a bundled 48 kHz `.m4a` `CC0-1.0` music stem (`CRE-02b`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BundledMusicEntry {
    pub id: String,
    pub title: String,
    pub composer: String,
    pub genre: String,
    pub mood: Vec<String>,
    pub tags: Vec<String>,
    pub file_path: PathBuf,
    pub sha256: String,
    pub duration_ms: u32,
    pub bpm: f64,
    pub lufs: f64,
    pub true_peak_dbtp: f64,
    pub loopable: bool,
    pub sample_rate: u32,
    pub channels: u16,
    pub license: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub beat_grid: Option<crate::audio::beats::MusicBeatAnalysis>,
}

fn load_bundled_music_from_dir(music_dir: &Path) -> Vec<BundledMusicEntry> {
    let manifest_path = music_dir.join("music_manifest.json");
    let Ok(bytes) = fs::read(&manifest_path) else {
        return Vec::new();
    };
    let Ok(root) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return Vec::new();
    };
    let default_lic = root["license"].as_str().unwrap_or("CC0-1.0");
    let Some(tracks) = root["tracks"].as_array() else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(tracks.len());
    for t in tracks {
        let Some(id) = t["id"].as_str().filter(|v| !v.is_empty()) else {
            continue;
        };
        let Some(rel) = t["file"].as_str().filter(|v| !v.is_empty()) else {
            continue;
        };
        if rel.contains("..") || rel.starts_with('/') || rel.starts_with('\\') || rel.contains(':')
        {
            continue;
        }
        let file_path = music_dir.join(rel);
        let dur_ms = (t["duration_sec"].as_f64().unwrap_or(30.0) * 1000.0)
            .round()
            .clamp(1_000.0, 600_000.0) as u32;
        let beat_grid = t.get("beat_grid").and_then(|bg| {
            serde_json::from_value::<crate::audio::beats::MusicBeatAnalysis>(bg.clone()).ok()
        });
        let bpm = beat_grid
            .as_ref()
            .map(|bg| bg.bpm)
            .or_else(|| t["bpm"].as_f64())
            .or_else(|| t["estimated_bpm"].as_f64())
            .unwrap_or(110.0);
        let mood = t["mood"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(serde_json::Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let tags = t["tags"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(serde_json::Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        out.push(BundledMusicEntry {
            id: id.to_owned(),
            title: t["title"].as_str().unwrap_or(id).to_owned(),
            composer: t["composer"].as_str().unwrap_or("FreePD CC0").to_owned(),
            genre: t["genre"].as_str().unwrap_or("general").to_owned(),
            mood,
            tags,
            file_path,
            sha256: t["sha256"].as_str().unwrap_or("").to_owned(),
            duration_ms: dur_ms,
            bpm,
            lufs: t["lufs"].as_f64().unwrap_or(-14.5),
            true_peak_dbtp: t["true_peak_dbtp"].as_f64().unwrap_or(-1.0),
            loopable: t["loopable"].as_bool().unwrap_or(true),
            sample_rate: t["sample_rate"].as_u64().unwrap_or(48_000) as u32,
            channels: t["channels"].as_u64().unwrap_or(2) as u16,
            license: t["license"].as_str().unwrap_or(default_lic).to_owned(),
            beat_grid,
        });
    }
    out
}

/// Returns all 16 bundled 48 kHz `.m4a` `CC0-1.0` starter music stems from `resources/creative/music/`.
pub fn bundled_music_entries() -> &'static [BundledMusicEntry] {
    static MUSIC_CACHE: OnceLock<Vec<BundledMusicEntry>> = OnceLock::new();
    MUSIC_CACHE.get_or_init(|| {
        let Some(paths) = OsPaths::resolve() else {
            return Vec::new();
        };
        load_bundled_music_from_dir(&paths.creative_resources_dir.join("music"))
    })
}

/// Looks up a bundled `CC0-1.0` starter music stem (including pre-baked `beat_grid`) by ID.
pub fn find_bundled_music(id: &str) -> Option<&'static BundledMusicEntry> {
    bundled_music_entries().iter().find(|e| e.id == id)
}

pub fn find_library_track(id: &str) -> Option<AudioLibraryTrack> {
    if id.starts_with("proc.")
        && let Some(p) = crate::audio::proc_sfx::built_in_procedural_presets()
            .into_iter()
            .find(|p| p.id == id)
    {
        return Some(AudioLibraryTrack {
            id: p.id,
            title: p.name,
            category: "procedural".into(),
            kind: AudioClipKind::Sfx,
            duration_ms: p.default_duration_ms,
            bpm: None,
            mood: p.description,
            license: p.license,
        });
    }
    if let Some(track) = builtin_audio_library().into_iter().find(|t| t.id == id) {
        return Some(track);
    }
    if let Some(music) = find_bundled_music(id) {
        return Some(AudioLibraryTrack {
            id: music.id.clone(),
            title: music.title.clone(),
            category: music.genre.clone(),
            kind: AudioClipKind::Music,
            duration_ms: music.duration_ms,
            bpm: Some(music.bpm.round().clamp(40.0, 240.0) as u16),
            mood: music.mood.join(", "),
            license: music.license.clone(),
        });
    }
    find_bundled_sfx(id).map(|sfx| AudioLibraryTrack {
        id: sfx.id.clone(),
        title: sfx.name.clone(),
        category: sfx.category.clone(),
        kind: AudioClipKind::Sfx,
        duration_ms: sfx.duration_ms,
        bpm: None,
        mood: sfx.description.clone(),
        license: sfx.license.clone(),
    })
}

/// Resolves the playable audio file path for a bundled `.flac` studio SFX (`sfx.*`),
/// a bundled `.m4a` CC0 music stem (`music.*`), a built-in procedural SFX preset (`proc.*`),
/// or a legacy synthesized Studio WAV track.
pub fn resolve_library_audio_path(track_id: &str, cache_root: &Path) -> Result<PathBuf, String> {
    if track_id.starts_with("proc.")
        && let Some(recipe) = crate::audio::proc_sfx::build_procedural_preset(track_id, None, None)
    {
        return crate::audio::proc_sfx::ensure_cached_procedural_sfx(&recipe, cache_root, None)
            .map(|c| c.asset_path);
    }
    if let Some(sfx) = find_bundled_sfx(track_id) {
        if sfx.file_path.is_file() {
            return Ok(sfx.file_path.clone());
        }
        return Err(format!(
            "Bundled studio SFX `{track_id}` file is missing at `{}`",
            sfx.file_path.display()
        ));
    }
    if let Some(music) = find_bundled_music(track_id) {
        if music.file_path.is_file() {
            return Ok(music.file_path.clone());
        }
        return Err(format!(
            "Bundled CC0 music stem `{track_id}` file is missing at `{}`",
            music.file_path.display()
        ));
    }
    ensure_library_wav(track_id, cache_root)
}

/// Materialize (or reuse cached) stereo 48 kHz 16-bit PCM WAV file for a built-in library track,
/// or return the bundled `.flac` / `.m4a` / cached procedural audio path directly.
pub fn ensure_library_wav(track_id: &str, cache_root: &Path) -> Result<PathBuf, String> {
    if track_id.starts_with("proc.")
        && let Some(recipe) = crate::audio::proc_sfx::build_procedural_preset(track_id, None, None)
    {
        return crate::audio::proc_sfx::ensure_cached_procedural_sfx(&recipe, cache_root, None)
            .map(|c| c.asset_path);
    }
    if let Some(sfx) = find_bundled_sfx(track_id) {
        if sfx.file_path.is_file() {
            return Ok(sfx.file_path.clone());
        }
        return Err(format!(
            "Bundled studio SFX `{track_id}` file is missing at `{}`",
            sfx.file_path.display()
        ));
    }
    if let Some(music) = find_bundled_music(track_id) {
        if music.file_path.is_file() {
            return Ok(music.file_path.clone());
        }
        return Err(format!(
            "Bundled CC0 music stem `{track_id}` file is missing at `{}`",
            music.file_path.display()
        ));
    }
    let track = find_library_track(track_id)
        .ok_or_else(|| format!("Unknown built-in audio track `{track_id}`"))?;
    let dir = cache_root.join("ugli-audio-library");
    fs::create_dir_all(&dir).map_err(|e| format!("Failed to create audio library cache: {e}"))?;
    let suffix = match track.kind {
        AudioClipKind::Sfx => "v3",
        AudioClipKind::Music => "v1",
    };
    let target = dir.join(format!("{}-{suffix}.wav", track.id));
    if target.is_file() && target.metadata().map(|m| m.len() > 44).unwrap_or(false) {
        return Ok(target);
    }

    let samples = synthesize_stereo_pcm(&track);
    let tmp = dir.join(format!(".{}-{}.tmp", track.id, uuid::Uuid::now_v7()));
    write_stereo_wav(&tmp, LIBRARY_SAMPLE_RATE, &samples)
        .map_err(|e| format!("Failed to write audio track WAV: {e}"))?;
    fs::rename(&tmp, &target).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("Failed to install audio track WAV: {e}")
    })?;
    Ok(target)
}

/// Materialize a beat-aligned musical ending sting WAV (`endMode: "musical_sting"`) for a built-in
/// music track trimmed/looped to `target_duration_ms`, ending cleanly on a resolved tonic chord
/// + smooth exponential reverb tail strictly `<= -1.0 dBTP` with exact zero-crossing edges.
pub fn ensure_library_wav_with_sting(
    track_id: &str,
    cache_root: &Path,
    target_duration_ms: u32,
) -> Result<PathBuf, String> {
    if find_bundled_music(track_id).is_some() || find_bundled_sfx(track_id).is_some() {
        return Err(format!(
            "Bundled audio asset `{track_id}` uses a real mastered recording rather than oscillator sting synthesis."
        ));
    }
    let track = find_library_track(track_id)
        .ok_or_else(|| format!("Unknown built-in audio track `{track_id}`"))?;
    let dur_ms = target_duration_ms.clamp(1_000, 300_000);
    let dir = cache_root.join("ugli-audio-library");
    fs::create_dir_all(&dir).map_err(|e| format!("Failed to create audio library cache: {e}"))?;
    let target = dir.join(format!("{}-sting-{dur_ms}ms-v1.wav", track.id));
    if target.is_file() && target.metadata().map(|m| m.len() > 44).unwrap_or(false) {
        return Ok(target);
    }

    let base = synthesize_stereo_pcm(&track);
    let base_frames = (base.len() / 2).max(1);
    let total_frames = (u64::from(dur_ms) * u64::from(LIBRARY_SAMPLE_RATE) / 1000) as usize;
    let sr = f64::from(LIBRARY_SAMPLE_RATE);
    let bpm = f64::from(track.bpm.unwrap_or(96));
    let beat_sec = 60.0 / bpm;
    // Align resolving cadence sting onto the last beat boundary (~1.5–2 beats before end).
    let sting_tail_sec = (beat_sec * 1.5)
        .clamp(0.65, 1.8)
        .min((dur_ms as f64 / 1000.0) * 0.45);
    let sting_start_frame = total_frames.saturating_sub((sting_tail_sec * sr).round() as usize);

    // Tonic triad frequencies matched to track mood (C major / A minor / D major warm resolution).
    let root = match track.id.as_str() {
        "lofi_drift" | "minimal_piano" => 220.0, // A3
        "cinematic_swell" => 146.83,             // D3
        _ => 261.63,                             // C4
    };
    let freqs = [root * 0.5, root, root * 1.2599, root * 1.4983, root * 2.0];

    let mut mix_f64 = Vec::with_capacity(total_frames * 2);
    let mut peak = 0.0_f64;
    for frame in 0..total_frames {
        let src_idx = (frame % base_frames) * 2;
        let mut l = f64::from(base[src_idx]) / 32768.0;
        let mut r = f64::from(base[src_idx + 1]) / 32768.0;

        if frame >= sting_start_frame {
            let local_t = (frame - sting_start_frame) as f64 / sr;
            let local_frac = (local_t / sting_tail_sec).clamp(0.0, 1.0);
            // Smoothly duck underlying loop out while resonant tonic cadence chord blooms & decays.
            let loop_fade = (1.0 - (local_frac * 2.4).min(1.0)).powi(2);
            let attack = (local_t / 0.018).min(1.0);
            let tail_env = attack * (-local_t * 3.6).exp() * (1.0 - local_frac.powi(3));
            let mut chord_l = 0.0;
            let mut chord_r = 0.0;
            for (k, &f) in freqs.iter().enumerate() {
                let phase = TAU * f * local_t;
                let w = match k {
                    0 => 0.34,
                    1 => 0.30,
                    2 => 0.22,
                    3 => 0.18,
                    _ => 0.10,
                };
                chord_l += w * phase.sin();
                chord_r += w * (phase + 0.07 * (k as f64 + 1.0)).sin();
            }
            l = l * loop_fade + chord_l * tail_env * 0.48;
            r = r * loop_fade + chord_r * tail_env * 0.48;
        }
        // Zero-crossing micro-edges (5ms).
        let edge_frames = (0.005 * sr) as usize;
        if frame < edge_frames {
            let env = frame as f64 / edge_frames.max(1) as f64;
            l *= env;
            r *= env;
        } else if frame + edge_frames >= total_frames {
            let rem = total_frames.saturating_sub(1).saturating_sub(frame);
            let env = rem as f64 / edge_frames.max(1) as f64;
            l *= env;
            r *= env;
        }
        peak = peak.max(l.abs()).max(r.abs());
        mix_f64.push(l);
        mix_f64.push(r);
    }

    // Peak-normalize strictly <= -1.0 dBTP (0.89125 linear ceiling).
    let ceiling = 0.885_f64;
    let norm = if peak > ceiling { ceiling / peak } else { 1.0 };
    let mut pcm: Vec<i16> = mix_f64
        .into_iter()
        .map(|s| ((s * norm).clamp(-0.99, 0.99) * 32767.0).round() as i16)
        .collect();
    if pcm.len() >= 4 {
        pcm[0] = 0;
        pcm[1] = 0;
        let n = pcm.len();
        pcm[n - 2] = 0;
        pcm[n - 1] = 0;
    }

    let tmp = dir.join(format!(".{}-sting-{}.tmp", track.id, uuid::Uuid::now_v7()));
    write_stereo_wav(&tmp, LIBRARY_SAMPLE_RATE, &pcm)
        .map_err(|e| format!("Failed to write musical sting WAV: {e}"))?;
    fs::rename(&tmp, &target).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("Failed to install musical sting WAV: {e}")
    })?;
    Ok(target)
}

/// UniFFI bridge entrypoint so Swift UI can audition or add any built-in royalty-free track.
#[cfg_attr(feature = "ffi", uniffi::export)]
pub fn materialize_library_audio(
    track_id: String,
    cache_directory: String,
) -> Result<String, EngineError> {
    let base = if cache_directory.trim().is_empty() {
        std::env::temp_dir()
    } else {
        PathBuf::from(cache_directory)
    };
    let path = resolve_library_audio_path(&track_id, &base)
        .map_err(|message| EngineError::Tool { message })?;
    Ok(path.to_string_lossy().into_owned())
}

fn synthesize_stereo_pcm(track: &AudioLibraryTrack) -> Vec<i16> {
    let total_frames =
        (u64::from(track.duration_ms) * u64::from(LIBRARY_SAMPLE_RATE) / 1000) as usize;
    let sr = f64::from(LIBRARY_SAMPLE_RATE);
    let mut out = Vec::with_capacity(total_frames * 2);
    let mut noise_state: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut lp_l = 0.0_f64;
    let mut lp_r = 0.0_f64;

    let mut next_noise = || -> f64 {
        noise_state = noise_state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let bits = (noise_state >> 33) as i32;
        f64::from(bits) / f64::from(i32::MAX)
    };

    match track.id.as_str() {
        "sfx_whoosh" => {
            for i in 0..total_frames {
                let t = i as f64 / sr;
                let u = i as f64 / total_frames.max(1) as f64;
                let env = (u * std::f64::consts::PI).sin().powf(1.6);
                let alpha = (0.015 + 0.22 * (u * std::f64::consts::PI).sin()).clamp(0.01, 0.35);
                let nl = next_noise();
                let nr = next_noise();
                lp_l += alpha * (nl - lp_l);
                lp_r += alpha * (nr - lp_r);
                let sweep = (TAU * (120.0 + 480.0 * u) * t).sin() * 0.14;
                let pan_l = (1.0 - 0.35 * u).clamp(0.4, 1.0);
                let pan_r = (0.65 + 0.35 * u).clamp(0.4, 1.0);
                push_stereo(
                    &mut out,
                    (lp_l * 0.72 + sweep) * env * pan_l * 0.75,
                    (lp_r * 0.72 + sweep) * env * pan_r * 0.75,
                );
            }
        }
        "sfx_pop" => {
            for i in 0..total_frames {
                let t = i as f64 / sr;
                let u = i as f64 / total_frames.max(1) as f64;
                let env = (-t * 24.0).exp() * (1.0 - (-t * 320.0).exp());
                let freq = 260.0 + 520.0 * (-t * 32.0).exp();
                let body = (TAU * freq * t).sin() + 0.35 * (TAU * freq * 2.0 * t).sin();
                let click = (1.0 - u).powi(8) * next_noise() * 0.18;
                let v = (body * 0.65 + click) * env * 0.78;
                push_stereo(&mut out, v, v * 0.96);
            }
        }
        "sfx_riser" => {
            let mut phase = 0.0_f64;
            for i in 0..total_frames {
                let u = i as f64 / total_frames.max(1) as f64;
                let freq = 140.0 * 2.0_f64.powf(u * 2.3);
                phase += TAU * freq / sr;
                let tail_fade = if u > 0.92 { (1.0 - u) / 0.08 } else { 1.0 };
                let env = u.powf(1.5) * tail_fade;
                let tone =
                    phase.sin() * 0.45 + (phase * 1.5).sin() * 0.25 + (phase * 2.0).sin() * 0.15;
                let air = next_noise() * 0.18 * u;
                lp_l += (0.04 + 0.18 * u) * (air - lp_l);
                push_stereo(
                    &mut out,
                    (tone + lp_l) * env * 0.62,
                    (tone * 0.95 + lp_l * 1.05) * env * 0.62,
                );
            }
        }
        "sfx_cinematic_whoosh" => {
            let mut sub_phase = 0.0_f64;
            for i in 0..total_frames {
                let u = i as f64 / total_frames.max(1) as f64;
                let env = (u * std::f64::consts::PI).sin().powf(1.35);
                let alpha =
                    (0.01 + 0.28 * (u * std::f64::consts::PI).sin().powf(1.2)).clamp(0.008, 0.38);
                let nl = next_noise();
                let nr = next_noise();
                lp_l += alpha * (nl - lp_l);
                lp_r += alpha * (nr - lp_r);
                let sub_freq = 48.0 + 135.0 * (u * std::f64::consts::PI).sin();
                sub_phase += TAU * sub_freq / sr;
                let sub = sub_phase.sin() * 0.42 + (sub_phase * 2.0).sin() * 0.14;
                let pan_l = (1.0 - 0.55 * u).clamp(0.35, 1.0);
                let pan_r = (0.45 + 0.55 * u).clamp(0.35, 1.0);
                push_stereo(
                    &mut out,
                    (lp_l * 0.65 + sub) * env * pan_l * 0.85,
                    (lp_r * 0.65 + sub) * env * pan_r * 0.85,
                );
            }
        }
        "sfx_metal_hit" => {
            let modes = [118.0, 293.0, 467.0, 742.0, 1188.0, 1875.0];
            for i in 0..total_frames {
                let t = i as f64 / sr;
                let sub_env = (-t * 14.0).exp();
                let sub = (TAU * (52.0 + 70.0 * (-t * 28.0).exp()) * t).sin() * sub_env * 0.58;
                let mut ring_l = 0.0;
                let mut ring_r = 0.0;
                for (idx, &f) in modes.iter().enumerate() {
                    let decay = (-t * (4.2 + idx as f64 * 1.4)).exp();
                    let amp = 0.22 / (1.0 + idx as f64 * 0.45);
                    ring_l += (TAU * f * t).sin() * decay * amp;
                    ring_r += (TAU * (f * 1.008) * t).sin() * decay * amp;
                }
                let transient = (-t * 95.0).exp() * next_noise() * 0.45;
                let attack = (t / 0.002).min(1.0);
                push_stereo(
                    &mut out,
                    (sub + ring_l + transient) * attack * 0.82,
                    (sub + ring_r + transient * 0.92) * attack * 0.82,
                );
            }
        }
        "sfx_old_flash" => {
            let mut whine_phase = 0.0_f64;
            for i in 0..total_frames {
                let t = i as f64 / sr;
                let u = i as f64 / total_frames.max(1) as f64;
                // Initial flash bulb pop (0..65ms)
                let pop_env = (-t * 52.0).exp() * (t / 0.0015).min(1.0);
                let pop = (next_noise() * 0.65 + (TAU * 190.0 * t).sin() * 0.45) * pop_env;
                // Vintage capacitor recharge whine rising smoothly from 1.9kHz -> 4.6kHz
                let charge_u = ((t - 0.05) / 0.60).clamp(0.0, 1.0);
                let whine_freq = 1900.0 + 2700.0 * charge_u.powf(0.75);
                whine_phase += TAU * whine_freq / sr;
                let whine_env = if t > 0.05 {
                    ((t - 0.05) / 0.04).min(1.0) * (1.0 - u).powf(0.45)
                } else {
                    0.0
                };
                let whine =
                    (whine_phase.sin() * 0.26 + (whine_phase * 2.0).sin() * 0.08) * whine_env;
                push_stereo(
                    &mut out,
                    (pop + whine) * 0.82,
                    (pop * 0.96 + whine * 1.04) * 0.82,
                );
            }
        }
        "sfx_quick_flash" => {
            let mut sweep_phase = 0.0_f64;
            for i in 0..total_frames {
                let t = i as f64 / sr;
                let u = i as f64 / total_frames.max(1) as f64;
                let env = (t / 0.004).min(1.0) * (-t * 16.0).exp();
                let f = 2200.0 * (1.0 - 0.62 * u);
                sweep_phase += TAU * f / sr;
                let shimmer = sweep_phase.sin() * 0.45 + (sweep_phase * 1.5).sin() * 0.28;
                let burst = next_noise() * (-t * 36.0).exp() * 0.42;
                let v = (shimmer + burst) * env * 0.84;
                push_stereo(&mut out, v, v * 0.97);
            }
        }
        "sfx_camera_click" => {
            for i in 0..total_frames {
                let t = i as f64 / sr;
                // Two crisp mechanical transients: mirror slap at 0ms + shutter close at 58ms
                let c1 = (-t * 140.0).exp() * (t / 0.0008).min(1.0);
                let c2 = if t >= 0.058 {
                    let dt = t - 0.058;
                    (-dt * 125.0).exp() * (dt / 0.0008).min(1.0) * 0.85
                } else {
                    0.0
                };
                let n = next_noise();
                lp_l += 0.35 * (n - lp_l);
                let body1 = (TAU * 1450.0 * t).sin() * 0.35 + (TAU * 3100.0 * t).sin() * 0.22;
                let body2 = (TAU * 980.0 * t).sin() * 0.32 + (TAU * 2450.0 * t).sin() * 0.20;
                let v = (c1 * (lp_l * 0.72 + body1) + c2 * (lp_l * 0.68 + body2)) * 0.88;
                push_stereo(&mut out, v, v * 0.95);
            }
        }
        "sfx_digital_text" => {
            // 7 crisp HUD staccato telemetry ticks across 520ms
            let tick_spacing = 0.068;
            for i in 0..total_frames {
                let t = i as f64 / sr;
                let tick_idx = (t / tick_spacing) as usize;
                let local_t = t % tick_spacing;
                let env = if tick_idx < 7 {
                    (local_t / 0.001).min(1.0) * (-local_t * 110.0).exp()
                } else {
                    0.0
                };
                let base_f = 1650.0 + ((tick_idx % 3) as f64) * 320.0;
                let tone = (TAU * base_f * local_t).sin() * 0.55
                    + (TAU * base_f * 2.0 * local_t).sin() * 0.25
                    + next_noise() * (-local_t * 240.0).exp() * 0.20;
                let pan = if tick_idx.is_multiple_of(2) {
                    0.85
                } else {
                    1.0
                };
                push_stereo(
                    &mut out,
                    tone * env * pan * 0.76,
                    tone * env * (1.85 - pan) * 0.76,
                );
            }
        }
        "sfx_nextel" => {
            // Classic 2-tone walkie-talkie chirp (two crisp 60ms dual-tone bursts separated by 35ms)
            for i in 0..total_frames {
                let t = i as f64 / sr;
                let gate = if (0.008..0.072).contains(&t) {
                    let lt = t - 0.008;
                    (lt / 0.003).min(1.0) * ((0.072 - t) / 0.004).min(1.0)
                } else if (0.105..0.185).contains(&t) {
                    let lt = t - 0.105;
                    (lt / 0.003).min(1.0) * ((0.185 - t) / 0.005).min(1.0)
                } else if (0.215..0.285).contains(&t) {
                    let lt = t - 0.215;
                    (lt / 0.003).min(1.0) * ((0.285 - t) / 0.006).min(1.0) * 0.78
                } else {
                    0.0
                };
                let f1 = if t < 0.10 { 1800.0 } else { 2120.0 };
                let f2 = f1 * 1.18;
                let chirp = ((TAU * f1 * t).sin() * 0.55 + (TAU * f2 * t).sin() * 0.35) * gate;
                push_stereo(&mut out, chirp * 0.74, chirp * 0.74);
            }
        }
        "sfx_shine" => {
            // Sparkling metallic bell/glint cascade with staggered stereo overtones
            let notes = [1567.98, 2093.0, 2637.02, 3135.96, 4186.01];
            for i in 0..total_frames {
                let t = i as f64 / sr;
                let mut l = 0.0;
                let mut r = 0.0;
                for (idx, &f) in notes.iter().enumerate() {
                    let onset = idx as f64 * 0.042;
                    if t >= onset {
                        let dt = t - onset;
                        let env = (dt / 0.006).min(1.0) * (-dt * (4.5 + idx as f64 * 0.7)).exp();
                        let s = ((TAU * f * dt).sin() * 0.65 + (TAU * f * 1.5 * dt).sin() * 0.22)
                            * env
                            * 0.28;
                        let pan_r = 0.25 + 0.75 * (idx as f64 / (notes.len() - 1) as f64);
                        l += s * (1.25 - pan_r);
                        r += s * pan_r;
                    }
                }
                push_stereo(&mut out, l * 0.85, r * 0.85);
            }
        }
        "sfx_night_vision" => {
            // Iconic NVG high-pitched power-up whine (click on + fast exponential pitch rise 900Hz -> 4700Hz)
            let mut phase = 0.0_f64;
            for i in 0..total_frames {
                let t = i as f64 / sr;
                let u = i as f64 / total_frames.max(1) as f64;
                let click = (-t * 180.0).exp() * next_noise() * 0.35;
                let freq = 850.0 + 3850.0 * (1.0 - (-t * 5.2).exp());
                phase += TAU * freq / sr;
                let tail = if u > 0.78 {
                    ((1.0 - u) / 0.22).powf(1.2)
                } else {
                    1.0
                };
                let env = (t / 0.015).min(1.0) * tail;
                let whine = (phase.sin() * 0.52 + (phase * 2.0).sin() * 0.14) * env;
                let hum = (TAU * 180.0 * t).sin() * 0.09 * env;
                push_stereo(
                    &mut out,
                    (click + whine + hum) * 0.72,
                    (click + whine * 0.98 + hum) * 0.72,
                );
            }
        }
        "sfx_counter" => {
            // 10 crisp rolling odometer/counter ticks accelerating into a final lock ping
            for i in 0..total_frames {
                let t = i as f64 / sr;
                let mut v = 0.0;
                for idx in 0..10usize {
                    let onset = idx as f64 * 0.064;
                    if t >= onset && t < onset + 0.045 {
                        let dt = t - onset;
                        let env = (dt / 0.001).min(1.0) * (-dt * 145.0).exp();
                        let f = if idx == 9 {
                            2480.0
                        } else {
                            1120.0 + idx as f64 * 85.0
                        };
                        v += ((TAU * f * dt).sin() * 0.65 + next_noise() * 0.22) * env;
                    }
                }
                push_stereo(&mut out, v * 0.78, v * 0.76);
            }
        }
        "sfx_bicycle_chain" => {
            // Rapid metallic freewheel ratchet clicks sweeping faster then settling (great for spin transitions)
            let mut ratchet_phase = 0.0_f64;
            let mut prev_step = 0u64;
            let mut click_age = 1.0_f64;
            for i in 0..total_frames {
                let u = i as f64 / total_frames.max(1) as f64;
                let clicks_per_sec = 22.0 + 34.0 * (u * std::f64::consts::PI).sin();
                ratchet_phase += clicks_per_sec / sr;
                let step = ratchet_phase as u64;
                if step != prev_step {
                    prev_step = step;
                    click_age = 0.0;
                } else {
                    click_age += 1.0 / sr;
                }
                let env = (u / 0.08).min(1.0) * ((1.0 - u) / 0.14).min(1.0);
                let pawl = (-click_age * 240.0).exp()
                    * ((TAU * 2850.0 * click_age).sin() * 0.55
                        + (TAU * 4320.0 * click_age).sin() * 0.30
                        + next_noise() * 0.28);
                push_stereo(&mut out, pawl * env * 0.85, pawl * env * 0.82);
            }
        }
        "sfx_8bit_talking" => {
            // Retro chiptune quantized square-wave syllable hops
            let pitches = [
                523.25, 659.25, 587.33, 783.99, 659.25, 880.0, 523.25, 698.46,
            ];
            let step_sec = 0.072;
            for i in 0..total_frames {
                let t = i as f64 / sr;
                let idx = (t / step_sec) as usize;
                let lt = t % step_sec;
                let gate = if idx < pitches.len() && lt < 0.052 {
                    (lt / 0.002).min(1.0) * ((0.052 - lt) / 0.006).min(1.0)
                } else {
                    0.0
                };
                let f = pitches[idx.min(pitches.len() - 1)];
                let sq = if (TAU * f * t).sin() >= 0.0 {
                    1.0
                } else {
                    -1.0
                };
                let sub_sq = if (TAU * (f * 0.5) * t).sin() >= 0.0 {
                    0.35
                } else {
                    -0.35
                };
                let v = (sq * 0.42 + sub_sq * 0.20) * gate * 0.65;
                push_stereo(&mut out, v, v * 0.96);
            }
        }
        "sfx_chime" => {
            // Warm Cmaj9 bell chord
            let freqs = [523.25, 659.25, 783.99, 987.77, 1174.66];
            for i in 0..total_frames {
                let t = i as f64 / sr;
                let attack = (1.0 - (-t * 180.0).exp()).clamp(0.0, 1.0);
                let mut l = 0.0;
                let mut r = 0.0;
                for (idx, &f) in freqs.iter().enumerate() {
                    let decay = (-t * (2.6 + idx as f64 * 0.55)).exp();
                    let s = (TAU * f * t).sin() * decay * (0.28 / (1.0 + idx as f64 * 0.22));
                    let spread = (idx as f64 / (freqs.len() - 1) as f64) * 0.4 + 0.3;
                    l += s * (1.0 - spread * 0.35);
                    r += s * (0.65 + spread * 0.35);
                }
                push_stereo(&mut out, l * attack * 0.85, r * attack * 0.85);
            }
        }
        "sfx_whoosh_soft" => {
            // Airy, subtle talking-head sweep with smooth raised-cosine envelope
            for i in 0..total_frames {
                let t = i as f64 / sr;
                let u = i as f64 / total_frames.max(1) as f64;
                let env = (u * std::f64::consts::PI).sin().powf(2.0);
                let alpha = (0.012 + 0.14 * (u * std::f64::consts::PI).sin()).clamp(0.01, 0.22);
                let nl = next_noise();
                let nr = next_noise();
                lp_l += alpha * (nl - lp_l);
                lp_r += alpha * (nr - lp_r);
                let air = (TAU * (180.0 + 320.0 * u) * t).sin() * 0.08;
                let pan_l = (0.95 - 0.22 * u).clamp(0.55, 1.0);
                let pan_r = (0.73 + 0.22 * u).clamp(0.55, 1.0);
                push_stereo(
                    &mut out,
                    (lp_l * 0.85 + air) * env * pan_l * 0.65,
                    (lp_r * 0.85 + air) * env * pan_r * 0.65,
                );
            }
        }
        "sfx_whip_pan" => {
            // Fast directional whip for slide_left / slide_right / zoom_in
            for i in 0..total_frames {
                let t = i as f64 / sr;
                let u = i as f64 / total_frames.max(1) as f64;
                let peak_env = if u < 0.35 {
                    (u / 0.35).powf(1.4)
                } else {
                    ((1.0 - u) / 0.65).powf(1.9)
                };
                let alpha = (0.03 + 0.42 * (u * std::f64::consts::PI).sin()).clamp(0.02, 0.48);
                let nl = next_noise();
                let nr = next_noise();
                lp_l += alpha * (nl - lp_l);
                lp_r += alpha * (nr - lp_r);
                let whip_freq = 220.0 + 1_180.0 * (u * std::f64::consts::PI).sin();
                let whip = (TAU * whip_freq * t).sin() * 0.22;
                let pan_l = (1.0 - 0.65 * u).clamp(0.25, 1.0);
                let pan_r = (0.35 + 0.65 * u).clamp(0.25, 1.0);
                push_stereo(
                    &mut out,
                    (lp_l * 0.9 + whip) * peak_env * pan_l * 0.78,
                    (lp_r * 0.9 + whip) * peak_env * pan_r * 0.78,
                );
            }
        }
        "sfx_pop_soft" => {
            // Muted tactile bubble pop for badges & lower thirds
            let mut phase = 0.0_f64;
            for i in 0..total_frames {
                let t = i as f64 / sr;
                let u = i as f64 / total_frames.max(1) as f64;
                let attack = (t / 0.008).min(1.0);
                let decay = (-t * 20.0).exp();
                let env = attack * decay * (1.0 - u).powf(0.4);
                let freq = 420.0 * (-t * 14.0).exp() + 170.0;
                phase += TAU * freq / sr;
                let body = phase.sin() * 0.68 + (phase * 2.0).sin() * 0.14;
                push_stereo(&mut out, body * env * 0.72, body * env * 0.70);
            }
        }
        "sfx_ui_click" => {
            // Crisp modern mouse/UI click for product demos
            for i in 0..total_frames {
                let t = i as f64 / sr;
                let attack = (t / 0.0015).min(1.0);
                let click_env = attack * (-t * 72.0).exp();
                let body_env = attack * (-t * 36.0).exp();
                let n = next_noise();
                lp_l += 0.38 * (n - lp_l);
                let tone = (TAU * 2_650.0 * t).sin() * 0.42
                    + (TAU * 5_100.0 * t).sin() * 0.24
                    + (TAU * 1_150.0 * t).sin() * 0.18 * body_env;
                let sample = (tone * click_env + lp_l * 0.35 * click_env) * 0.75;
                push_stereo(&mut out, sample, sample * 0.96);
            }
        }
        "sfx_keystroke_burst" => {
            // Subtle mechanical keyboard / prompt typing cue (5 humanized keystrokes)
            let hits = [0.025_f64, 0.105, 0.190, 0.285, 0.375];
            let pitches = [1_680.0_f64, 1_920.0, 1_540.0, 2_050.0, 1_760.0];
            for i in 0..total_frames {
                let t = i as f64 / sr;
                let n = next_noise();
                lp_l += 0.42 * (n - lp_l);
                let mut l = 0.0;
                let mut r = 0.0;
                for (k, (&ht, &pf)) in hits.iter().zip(pitches.iter()).enumerate() {
                    if t >= ht {
                        let dt = t - ht;
                        if dt < 0.075 {
                            let att = (dt / 0.0015).min(1.0);
                            let thock = (TAU * (240.0 + (k as f64) * 18.0) * dt).sin()
                                * (-dt * 48.0).exp()
                                * 0.32;
                            let tick =
                                ((TAU * pf * dt).sin() * 0.28 + lp_l * 0.32) * (-dt * 85.0).exp();
                            let s = (thock + tick) * att;
                            let pan = if k % 2 == 0 { 0.88 } else { 1.0 };
                            l += s * pan;
                            r += s * (1.88 - pan);
                        }
                    }
                }
                push_stereo(&mut out, l * 0.72, r * 0.72);
            }
        }
        "sfx_sub_hit" => {
            // Clean low-end impact for hero reveals & chapter cards
            let mut phase = 0.0_f64;
            for i in 0..total_frames {
                let t = i as f64 / sr;
                let attack = (t / 0.005).min(1.0);
                let sub_env = attack * (-t * 5.2).exp();
                let punch_env = attack * (-t * 28.0).exp();
                let freq = 42.0 + 78.0 * (-t * 16.0).exp();
                phase += TAU * freq / sr;
                let sub = phase.sin() * sub_env * 0.72;
                let warm = (phase * 2.0).sin() * punch_env * 0.22;
                let n = next_noise();
                lp_l += 0.08 * (n - lp_l);
                let transient = lp_l * punch_env * 0.25;
                let sample = (sub + warm + transient) * 0.82;
                push_stereo(&mut out, sample, sample);
            }
        }
        "sfx_swish_out" => {
            // Light dismiss cue when motion cards exit (downward airy sweep, R -> L)
            for i in 0..total_frames {
                let t = i as f64 / sr;
                let u = i as f64 / total_frames.max(1) as f64;
                let env = (u * std::f64::consts::PI).sin().powf(1.5) * (1.0 - 0.35 * u);
                let alpha = (0.28 * (1.0 - u) + 0.02).clamp(0.015, 0.32);
                let nl = next_noise();
                let nr = next_noise();
                lp_l += alpha * (nl - lp_l);
                lp_r += alpha * (nr - lp_r);
                let tone = (TAU * (760.0 - 520.0 * u) * t).sin() * 0.14;
                let pan_l = (0.45 + 0.55 * u).clamp(0.35, 1.0);
                let pan_r = (1.0 - 0.55 * u).clamp(0.35, 1.0);
                push_stereo(
                    &mut out,
                    (lp_l * 0.82 + tone) * env * pan_l * 0.70,
                    (lp_r * 0.82 + tone) * env * pan_r * 0.70,
                );
            }
        }
        "sfx_sparkle_reveal" => {
            // Bright subtle AI/magic reveal accent (ascending Cmaj9 crystalline bell partials)
            let notes = [
                (0.00_f64, 1_046.50_f64), // C6
                (0.07, 1_318.51),         // E6
                (0.14, 1_567.98),         // G6
                (0.21, 1_975.53),         // B6
                (0.29, 2_349.32),         // D7
            ];
            for i in 0..total_frames {
                let t = i as f64 / sr;
                let mut l = 0.0;
                let mut r = 0.0;
                for (k, &(onset, freq)) in notes.iter().enumerate() {
                    if t >= onset {
                        let dt = t - onset;
                        let att = (dt / 0.006).min(1.0);
                        let dec = (-dt * 5.6).exp();
                        let shimmer = 1.0 + 0.08 * (TAU * 9.0 * dt).sin();
                        let bell = ((TAU * freq * dt).sin() * 0.55
                            + (TAU * freq * 2.0 * dt).sin() * 0.20)
                            * att
                            * dec
                            * shimmer;
                        let spread = (k as f64 / (notes.len() - 1) as f64) * 0.4;
                        l += bell * (1.0 - spread) * 0.36;
                        r += bell * (0.6 + spread) * 0.36;
                    }
                }
                push_stereo(&mut out, l, r);
            }
        }
        _ => {
            // Musical 4-chord progression loops tailored per track ID
            let (chords, bpm, bright, pulse_amp): (&[[f64; 4]; 4], f64, f64, f64) =
                match track.id.as_str() {
                    "lofi_drift" => (
                        &[
                            [174.61, 220.00, 261.63, 329.63], // Fmaj7
                            [164.81, 196.00, 246.94, 293.66], // Em7
                            [146.83, 174.61, 220.00, 261.63], // Dm7
                            [130.81, 164.81, 196.00, 246.94], // Cmaj7
                        ],
                        82.0,
                        0.18,
                        0.16,
                    ),
                    "ambient_pulse" => (
                        &[
                            [130.81, 196.00, 246.94, 293.66], // Cmaj9
                            [146.83, 220.00, 261.63, 329.63], // Dm9
                            [174.61, 220.00, 261.63, 329.63], // Fmaj7
                            [196.00, 246.94, 293.66, 392.00], // G6
                        ],
                        96.0,
                        0.26,
                        0.12,
                    ),
                    "upbeat_creator" => (
                        &[
                            [196.00, 246.94, 293.66, 392.00], // G
                            [146.83, 220.00, 293.66, 369.99], // D
                            [164.81, 196.00, 246.94, 329.63], // Em
                            [130.81, 196.00, 261.63, 329.63], // C
                        ],
                        118.0,
                        0.38,
                        0.26,
                    ),
                    "cinematic_swell" => (
                        &[
                            [110.00, 164.81, 220.00, 261.63], // Am
                            [87.31, 130.81, 174.61, 220.00],  // F
                            [130.81, 196.00, 261.63, 329.63], // C
                            [98.00, 146.83, 196.00, 246.94],  // G
                        ],
                        72.0,
                        0.20,
                        0.08,
                    ),
                    "studio_groove" => (
                        &[
                            [146.83, 220.00, 261.63, 329.63], // Dm9
                            [196.00, 246.94, 293.66, 349.23], // G7
                            [130.81, 196.00, 246.94, 329.63], // Cmaj7
                            [110.00, 164.81, 196.00, 261.63], // Am7
                        ],
                        108.0,
                        0.32,
                        0.24,
                    ),
                    _ => (
                        // minimal_piano
                        &[
                            [130.81, 164.81, 196.00, 261.63],
                            [110.00, 164.81, 220.00, 261.63],
                            [174.61, 220.00, 261.63, 349.23],
                            [196.00, 246.94, 293.66, 392.00],
                        ],
                        88.0,
                        0.24,
                        0.18,
                    ),
                };
            let beat_sec = 60.0 / bpm;
            let bar_sec = 4.0; // 4 chords across 16s loop -> seamless loop wrap!
            for i in 0..total_frames {
                let t = i as f64 / sr;
                let chord_idx = ((t / bar_sec) as usize) % chords.len();
                let bar_pos = t % bar_sec;
                let chord = chords[chord_idx];
                // Smooth crossfade envelope at chord edges for click-free transitions
                let chord_env = (bar_pos / 0.14).min(1.0) * ((bar_sec - bar_pos) / 0.14).min(1.0);
                // Seamless loop fade at very start/end (40ms)
                let edge_env =
                    (t / 0.04).min(1.0) * (((total_frames - 1 - i) as f64 / sr) / 0.04).min(1.0);

                let beat_phase = (t % beat_sec) / beat_sec;
                let pluck_env = (-beat_phase * 4.5).exp();
                let arp_note = chord[((t / (beat_sec * 0.5)) as usize) % chord.len()] * 2.0;

                // Warm stereo chord pad
                let mut l = 0.0;
                let mut r = 0.0;
                for (n, &f) in chord.iter().enumerate() {
                    let detune = 1.0 + (n as f64 - 1.5) * 0.0018;
                    let fund_l = (TAU * f * t).sin();
                    let fund_r = (TAU * f * detune * t).sin();
                    let harm = (TAU * f * 2.0 * t).sin() * bright;
                    l += (fund_l + harm) * 0.14;
                    r += (fund_r + harm) * 0.14;
                }
                // Soft rhythmic pulse / bass anchor
                let bass = (TAU * (chord[0] * 0.5) * t).sin() * (0.20 + pulse_amp * pluck_env);
                // Gentle melodic arpeggio voice
                let arp = (TAU * arp_note * t).sin() * pluck_env * (0.09 + bright * 0.12);
                let shimmer_l = (TAU * 0.35 * t).sin() * 0.08 + 0.92;
                let shimmer_r = (TAU * 0.35 * t + 1.2).sin() * 0.08 + 0.92;

                let sample_l = ((l * chord_env + bass + arp * 0.85) * shimmer_l) * edge_env * 0.52;
                let sample_r = ((r * chord_env + bass + arp * 1.15) * shimmer_r) * edge_env * 0.52;
                push_stereo(&mut out, sample_l, sample_r);
            }
        }
    }
    if track.kind == AudioClipKind::Sfx {
        normalize_and_declick_sfx(&mut out);
    }
    out
}

/// Enforce a clean <= -1.0 dBTP peak ceiling (0.885 linear) and smooth zero-crossing fade edges
/// on every built-in SFX so no transient ever clips or clicks.
fn normalize_and_declick_sfx(interleaved: &mut [i16]) {
    let frames = interleaved.len() / 2;
    if frames < 4 {
        return;
    }
    // 1. Short zero-crossing fade-in (3 ms) & fade-out (6 ms)
    let fade_in_frames = ((LIBRARY_SAMPLE_RATE as usize * 3) / 1000).min(frames / 4);
    let fade_out_frames = ((LIBRARY_SAMPLE_RATE as usize * 6) / 1000).min(frames / 4);
    for f in 0..fade_in_frames {
        let g = f as f64 / fade_in_frames.max(1) as f64;
        interleaved[f * 2] = (f64::from(interleaved[f * 2]) * g).round() as i16;
        interleaved[f * 2 + 1] = (f64::from(interleaved[f * 2 + 1]) * g).round() as i16;
    }
    for k in 0..fade_out_frames {
        let f = frames - 1 - k;
        let g = k as f64 / fade_out_frames.max(1) as f64;
        interleaved[f * 2] = (f64::from(interleaved[f * 2]) * g).round() as i16;
        interleaved[f * 2 + 1] = (f64::from(interleaved[f * 2 + 1]) * g).round() as i16;
    }
    // Guarantee exact 0 on first and last stereo frames
    interleaved[0] = 0;
    interleaved[1] = 0;
    interleaved[interleaved.len() - 2] = 0;
    interleaved[interleaved.len() - 1] = 0;

    // 2. Enforce -1.0 dBTP ceiling (max linear ~ 0.89125 -> target 0.880 = -1.11 dBTP)
    let peak = interleaved
        .iter()
        .map(|&s| i32::from(s).unsigned_abs())
        .max()
        .unwrap_or(0);
    let ceiling = (f64::from(i16::MAX) * 0.880).floor() as u32;
    if peak > ceiling && peak > 0 {
        let scale = f64::from(ceiling) / f64::from(peak);
        for s in interleaved.iter_mut() {
            *s = (f64::from(*s) * scale).round() as i16;
        }
    }
}

#[inline]
fn push_stereo(out: &mut Vec<i16>, left: f64, right: f64) {
    let l = (left.clamp(-0.98, 0.98) * f64::from(i16::MAX)).round() as i16;
    let r = (right.clamp(-0.98, 0.98) * f64::from(i16::MAX)).round() as i16;
    out.push(l);
    out.push(r);
}

fn write_stereo_wav(path: &Path, sample_rate: u32, interleaved_pcm: &[i16]) -> std::io::Result<()> {
    let bits_per_sample: u16 = 16;
    let block_align = LIBRARY_CHANNELS * (bits_per_sample / 8);
    let byte_rate = sample_rate * u32::from(block_align);
    let data_bytes = (interleaved_pcm.len() * 2) as u32;
    let riff_size = 36u32.saturating_add(data_bytes);

    let mut file = fs::File::create(path)?;
    file.write_all(b"RIFF")?;
    file.write_all(&riff_size.to_le_bytes())?;
    file.write_all(b"WAVE")?;
    file.write_all(b"fmt ")?;
    file.write_all(&16u32.to_le_bytes())?;
    file.write_all(&1u16.to_le_bytes())?; // PCM
    file.write_all(&LIBRARY_CHANNELS.to_le_bytes())?;
    file.write_all(&sample_rate.to_le_bytes())?;
    file.write_all(&byte_rate.to_le_bytes())?;
    file.write_all(&block_align.to_le_bytes())?;
    file.write_all(&bits_per_sample.to_le_bytes())?;
    file.write_all(b"data")?;
    file.write_all(&data_bytes.to_le_bytes())?;
    let mut raw = Vec::with_capacity(interleaved_pcm.len() * 2);
    for &s in interleaved_pcm {
        raw.extend_from_slice(&s.to_le_bytes());
    }
    file.write_all(&raw)?;
    file.flush()?;
    Ok(())
}
