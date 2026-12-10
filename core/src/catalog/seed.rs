//! Transactional seeding of all 11 creative catalog domains from built-in engine presets
//! and verified `resources/creative/` manifests (`sfx`, `music`, `fonts`, `icons`) (`CRE-01`).

use super::{
    CatalogError,
    schema::{
        CreativeAssetRecord, CreativeAssetType, CreativeTypeMeta, InstallStatus, RendererTier,
    },
};
use crate::audio::library::{AudioClipKind, builtin_audio_library};
use crate::model::{
    color::builtin_filter_presets, timed_text::builtin_text_templates,
    transition::builtin_all_transition_presets, vfx::builtin_vfx_presets,
};
use rusqlite::{Connection, Transaction, params};
use serde_json::Value;
use std::{fs, path::Path};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SeedSummary {
    pub total_inserted: usize,
    pub sfx_count: usize,
    pub music_count: usize,
    pub font_count: usize,
    pub icon_count: usize,
}

const UPSERT_ASSET_SQL: &str = "INSERT INTO creative_assets (
            id, asset_type, name, description, category, tags_csv, use_cases_csv,
            renderer_tier, duration_ms, license, source_origin, version,
            install_status, commercial_ok, preview_ref, params_schema, type_meta_json
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)
         ON CONFLICT(id) DO UPDATE SET
            asset_type = excluded.asset_type,
            name = excluded.name,
            description = excluded.description,
            category = excluded.category,
            tags_csv = excluded.tags_csv,
            use_cases_csv = excluded.use_cases_csv,
            renderer_tier = excluded.renderer_tier,
            duration_ms = excluded.duration_ms,
            license = excluded.license,
            source_origin = excluded.source_origin,
            version = excluded.version,
            install_status = excluded.install_status,
            commercial_ok = excluded.commercial_ok,
            preview_ref = excluded.preview_ref,
            params_schema = excluded.params_schema,
            type_meta_json = excluded.type_meta_json";

pub fn upsert_asset_stmt(
    stmt: &mut rusqlite::Statement<'_>,
    rec: &CreativeAssetRecord,
) -> Result<(), CatalogError> {
    let params_json = rec
        .params_schema
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .map_err(|e| CatalogError::InvalidManifest(e.to_string()))?;
    let meta_json = serde_json::to_string(&rec.type_meta)
        .map_err(|e| CatalogError::InvalidManifest(e.to_string()))?;
    stmt.execute(params![
        rec.id,
        rec.asset_type.as_str(),
        rec.name,
        rec.description,
        rec.category,
        rec.tags_csv,
        rec.use_cases_csv,
        rec.renderer_tier.as_str(),
        rec.duration_ms,
        rec.license,
        rec.source_origin,
        rec.version,
        rec.install_status.as_str(),
        i64::from(rec.commercial_ok),
        rec.preview_ref,
        params_json,
        meta_json,
    ])?;
    Ok(())
}

pub fn upsert_asset(tx: &Transaction<'_>, rec: &CreativeAssetRecord) -> Result<(), CatalogError> {
    let mut stmt = tx.prepare(UPSERT_ASSET_SQL)?;
    upsert_asset_stmt(&mut stmt, rec)
}

pub fn seed_catalog(
    conn: &mut Connection,
    creative_dir: Option<&Path>,
) -> Result<SeedSummary, CatalogError> {
    let tx = conn.transaction()?;
    let mut summary = SeedSummary::default();

    // 1. Built-in Text Styles
    for tpl in builtin_text_templates() {
        let bg_hex = (tpl.style.background_opacity > 0.01)
            .then(|| format!("#{:06X}", tpl.style.background_rgb & 0xFF_FF_FF));
        let fg_hex = format!("#{:06X}", tpl.style.foreground_rgb & 0xFF_FF_FF);
        let stroke_hex = tpl
            .style
            .stroke_rgb
            .map(|rgb| format!("#{:06X}", rgb & 0xFF_FF_FF));
        upsert_asset(
            &tx,
            &CreativeAssetRecord {
                id: format!("text_style.{}", tpl.id),
                asset_type: CreativeAssetType::TextStyle,
                name: tpl.name.clone(),
                description: format!(
                    "{} ({}, sample: {})",
                    tpl.name, tpl.category, tpl.sample_text
                ),
                category: tpl.category.clone(),
                tags_csv: format!("text,title,card,{},{}", tpl.category, tpl.id),
                use_cases_csv: "hook_title,callout,chapter_header".into(),
                renderer_tier: RendererTier::NativeRust,
                duration_ms: None,
                license: "Ugli-Owned".into(),
                source_origin: "ugli-core/timed_text".into(),
                version: "1.0.0".into(),
                install_status: InstallStatus::Bundled,
                commercial_ok: true,
                preview_ref: None,
                params_schema: None,
                type_meta: CreativeTypeMeta::TextStyle {
                    template_id: tpl.id,
                    background_hex: bg_hex,
                    text_hex: fg_hex,
                    accent_hex: stroke_hex,
                },
            },
        )?;
        summary.total_inserted += 1;
    }

    // 2. Built-in 19 Consolidated Text Animations (11 Tier 0 Native Rust + 8 Tier 1 HyperFrames)
    for anim in crate::render::timed_text::builtin_text_animation_presets() {
        upsert_asset(
            &tx,
            &CreativeAssetRecord {
                id: anim.id.clone(),
                asset_type: CreativeAssetType::TextAnim,
                name: anim.name.clone(),
                description: format!(
                    "{} ({} text animation, {} ms default).",
                    anim.name, anim.category, anim.default_duration_ms
                ),
                category: anim.category,
                tags_csv: anim.tags_csv,
                use_cases_csv: "headline,hook,stat_reveal,lower_third".into(),
                renderer_tier: if anim.tier == 0 {
                    RendererTier::NativeRust
                } else {
                    RendererTier::Hyperframes
                },
                duration_ms: Some(i64::from(anim.default_duration_ms)),
                license: "Ugli-Owned".into(),
                source_origin: "ugli-core/animations".into(),
                version: "1.0.0".into(),
                install_status: InstallStatus::Bundled,
                commercial_ok: true,
                preview_ref: None,
                params_schema: Some(anim.params_schema),
                type_meta: CreativeTypeMeta::TextAnim {
                    preset_id: anim.slug,
                    tier: anim.tier,
                    default_duration_ms: anim.default_duration_ms,
                    ease: anim.default_easing,
                },
            },
        )?;
        summary.total_inserted += 1;
    }

    // 3. Built-in 11 Viral Caption Styles (10 `libass` P0 + `depth_hero` ONNX P1)
    for cap in crate::captions::viral::builtin_viral_caption_presets() {
        upsert_asset(
            &tx,
            &CreativeAssetRecord {
                id: cap.id,
                asset_type: CreativeAssetType::CaptionStyle,
                name: cap.name.clone(),
                description: format!("Zero-retranscribe {} short-form caption style.", cap.name),
                category: cap.category,
                tags_csv: cap.tags_csv,
                use_cases_csv: "reels,shorts,tiktok,talking_head".into(),
                renderer_tier: if cap.depth_behind_subject {
                    RendererTier::NativeRust
                } else {
                    RendererTier::Libass
                },
                duration_ms: None,
                license: "Ugli-Owned".into(),
                source_origin: "ugli-core/captions".into(),
                version: "1.0.0".into(),
                install_status: InstallStatus::Bundled,
                commercial_ok: true,
                preview_ref: None,
                params_schema: None,
                type_meta: CreativeTypeMeta::CaptionStyle {
                    preset_id: cap.slug,
                    group_mode: cap.group_mode,
                    active_highlight: cap.active_highlight,
                    depth_behind_subject: cap.depth_behind_subject,
                },
            },
        )?;
        summary.total_inserted += 1;
    }

    // 4. Built-in 8 Creative Style Packs + Saved User `.ugli-style.json` Brand Packs (CRE-10, Doc 23 §5.1)
    tx.execute(
        "DELETE FROM creative_assets WHERE asset_type = 'style_pack' AND install_status = 'user_custom'",
        [],
    )?;
    for sp in super::style_packs::builtin_style_packs() {
        upsert_asset(&tx, &sp.to_catalog_record())?;
        summary.total_inserted += 1;
    }
    if let Ok(user_packs) = super::style_packs::load_user_style_packs(None) {
        for up in user_packs {
            upsert_asset(&tx, &up.to_catalog_record())?;
            summary.total_inserted += 1;
        }
    }

    // 5. Built-in 25 Parameterized 9:16 Motion Graphic Templates (8 Native MotionScene v2 + 17 Audited Apache-2.0 HyperFrames compositions, GFX-06)
    for tpl in crate::graphics::builtin_motion_templates() {
        let is_native = tpl.engine == crate::model::graphic::GraphicsEngineId::UgliNative;
        upsert_asset(
            &tx,
            &CreativeAssetRecord {
                id: tpl.id.clone(),
                asset_type: CreativeAssetType::MotionTemplate,
                name: tpl.name.clone(),
                description: tpl.description.clone(),
                category: tpl.category.clone(),
                tags_csv: tpl.tags.join(","),
                use_cases_csv: "overlay,broll_callout,hook,data_story,9x16_reel".into(),
                renderer_tier: if is_native {
                    RendererTier::NativeRust
                } else {
                    RendererTier::Hyperframes
                },
                duration_ms: Some(tpl.default_duration_ms as i64),
                license: tpl.license.clone(),
                source_origin: if is_native {
                    "ugli-core/motion_scene_v2".into()
                } else {
                    "resources/hyperframes-templates".into()
                },
                version: "1.0.0".into(),
                install_status: InstallStatus::Bundled,
                commercial_ok: true,
                preview_ref: None,
                params_schema: serde_json::to_value(&tpl.manifest).ok(),
                type_meta: CreativeTypeMeta::MotionTemplate {
                    template_id: tpl.id,
                    engine: if is_native {
                        "motion_scene_v2".into()
                    } else {
                        "hyperframes".into()
                    },
                    aspect: "9:16".into(),
                    default_duration_ms: tpl.default_duration_ms as u32,
                },
            },
        )?;
        summary.total_inserted += 1;
    }

    // 6. Built-in Vector / Lottie Callout Stickers
    let vector_anims: &[(&str, &str, &str, bool, &str)] = &[
        (
            "arrow_point",
            "Hand-Drawn Pointer Arrow",
            "callouts",
            false,
            "arrow,pointer,callout,highlight,focus",
        ),
        (
            "check_success",
            "Animated Checkmark Badge",
            "status",
            false,
            "check,checkmark,success,verified,done",
        ),
        (
            "pulse_ring",
            "Focus Spotlight Pulse Ring",
            "callouts",
            true,
            "ring,pulse,spotlight,circle,attention",
        ),
    ];
    for (slug, name, cat, loopable, tags) in vector_anims {
        upsert_asset(
            &tx,
            &CreativeAssetRecord {
                id: format!("lottie.{slug}"),
                asset_type: CreativeAssetType::VectorAnim,
                name: (*name).into(),
                description: format!("Ugli-authored CC0 vector animation: {name}."),
                category: (*cat).into(),
                tags_csv: (*tags).into(),
                use_cases_csv: "callout,ui_pointer,badge".into(),
                renderer_tier: RendererTier::Lottie,
                duration_ms: Some(1200),
                license: "CC0-1.0".into(),
                source_origin: "ugli-core/vector_stickers".into(),
                version: "1.0.0".into(),
                install_status: InstallStatus::Bundled,
                commercial_ok: true,
                preview_ref: None,
                params_schema: None,
                type_meta: CreativeTypeMeta::VectorAnim {
                    asset_id: (*slug).into(),
                    format: "lottie_json".into(),
                    loopable: *loopable,
                },
            },
        )?;
        summary.total_inserted += 1;
    }
    for st in crate::captions::depth_hero::builtin_cc0_lottie_stickers() {
        upsert_asset(
            &tx,
            &CreativeAssetRecord {
                id: st.id.clone(),
                asset_type: CreativeAssetType::VectorAnim,
                name: st.name,
                description: st.description,
                category: st.category.to_ascii_lowercase(),
                tags_csv: st.tags_csv,
                use_cases_csv: "callout,sticker,badge,overlay".into(),
                renderer_tier: RendererTier::Lottie,
                duration_ms: Some(i64::from(st.duration_ms)),
                license: st.license,
                source_origin: "resources/hyperframes-templates/lottie-player/stickers".into(),
                version: "1.0.0".into(),
                install_status: InstallStatus::Bundled,
                commercial_ok: true,
                preview_ref: None,
                params_schema: None,
                type_meta: CreativeTypeMeta::VectorAnim {
                    asset_id: st.id,
                    format: "lottie_json".into(),
                    loopable: false,
                },
            },
        )?;
        summary.total_inserted += 1;
    }

    // 7. Built-in Video Effects (Color Filters + Seam Transitions)
    for preset in builtin_filter_presets() {
        upsert_asset(
            &tx,
            &CreativeAssetRecord {
                id: format!("vfx.filter.{}", preset.id),
                asset_type: CreativeAssetType::VideoEffect,
                name: preset.name.clone(),
                description: format!("{} ({} color look).", preset.name, preset.category),
                category: "color_grade".into(),
                tags_csv: format!("color,filter,grade,look,{},{}", preset.category, preset.id),
                use_cases_csv: "color_grade,shot_match,look".into(),
                renderer_tier: RendererTier::Ffmpeg,
                duration_ms: None,
                license: "Ugli-Owned".into(),
                source_origin: "ugli-core/color".into(),
                version: "1.0.0".into(),
                install_status: InstallStatus::Bundled,
                commercial_ok: true,
                preview_ref: None,
                params_schema: None,
                type_meta: CreativeTypeMeta::VideoEffect {
                    preset_id: preset.id,
                    effect_family: "color_filter".into(),
                    intensity_default: 1.0,
                },
            },
        )?;
        summary.total_inserted += 1;
    }
    for vfx in builtin_vfx_presets() {
        upsert_asset(
            &tx,
            &CreativeAssetRecord {
                id: vfx.id.clone(),
                asset_type: CreativeAssetType::VideoEffect,
                name: vfx.name,
                description: vfx.description,
                category: vfx.category.to_ascii_lowercase(),
                tags_csv: format!(
                    "vfx,pixel,effect,{},{}",
                    vfx.category.to_ascii_lowercase(),
                    vfx.kind.id()
                ),
                use_cases_csv: "hook_punch,stylized_reel,keying,film_look".into(),
                renderer_tier: RendererTier::Ffmpeg,
                duration_ms: None,
                license: "Ugli-Owned".into(),
                source_origin: "ugli-core/vfx".into(),
                version: "1.0.0".into(),
                install_status: InstallStatus::Bundled,
                commercial_ok: true,
                preview_ref: None,
                params_schema: None,
                type_meta: CreativeTypeMeta::VideoEffect {
                    preset_id: vfx.id,
                    effect_family: "pixel_vfx".into(),
                    intensity_default: vfx.default_intensity,
                },
            },
        )?;
        summary.total_inserted += 1;
    }
    for tr in builtin_all_transition_presets() {
        let slug = serde_json::to_value(tr.kind)
            .ok()
            .and_then(|v| v.as_str().map(str::to_string))
            .unwrap_or_else(|| "cross_dissolve".into());
        upsert_asset(
            &tx,
            &CreativeAssetRecord {
                id: format!("vfx.transition.{slug}"),
                asset_type: CreativeAssetType::VideoEffect,
                name: tr.name.clone(),
                description: tr.description.clone(),
                category: "seam_transition".into(),
                tags_csv: format!("transition,seam,cut,xfade,{slug}"),
                use_cases_csv: "cut_seam,scene_change,broll_join".into(),
                renderer_tier: RendererTier::Ffmpeg,
                duration_ms: Some(i64::from(tr.default_duration_ms)),
                license: "Ugli-Owned".into(),
                source_origin: "ugli-core/transition".into(),
                version: "1.0.0".into(),
                install_status: InstallStatus::Bundled,
                commercial_ok: true,
                preview_ref: None,
                params_schema: None,
                type_meta: CreativeTypeMeta::VideoEffect {
                    preset_id: slug,
                    effect_family: "transition".into(),
                    intensity_default: 1.0,
                },
            },
        )?;
        summary.total_inserted += 1;
    }

    // 8. Seed Creative Resource Packs from `creative_dir` when present (or fallback built-ins)
    let mut loaded_sfx_pack = false;
    let mut loaded_music_pack = false;
    let mut loaded_font_pack = false;
    let mut loaded_icon_pack = false;

    if let Some(dir) = creative_dir {
        let sfx_manifest = dir.join("sfx").join("sfx_manifest.json");
        if sfx_manifest.is_file() {
            let n = seed_sfx_manifest(&tx, dir, &sfx_manifest)?;
            summary.sfx_count += n;
            summary.total_inserted += n;
            loaded_sfx_pack = n > 0;
        }
        let music_manifest = dir.join("music").join("music_manifest.json");
        if music_manifest.is_file() {
            let n = seed_music_manifest(&tx, dir, &music_manifest)?;
            summary.music_count += n;
            summary.total_inserted += n;
            loaded_music_pack = n > 0;
        }
        let fonts_manifest = dir.join("fonts").join("fonts_manifest.json");
        if fonts_manifest.is_file() {
            let n = seed_fonts_manifest(&tx, dir, &fonts_manifest)?;
            summary.font_count += n;
            summary.total_inserted += n;
            loaded_font_pack = n > 0;
        }
        let icons_manifest = dir.join("icons").join("lucide-icons.json");
        if icons_manifest.is_file() {
            let n = seed_icons_manifest(&tx, &icons_manifest)?;
            summary.icon_count += n;
            summary.total_inserted += n;
            loaded_icon_pack = n > 0;
        }
    }

    // Seed 6 built-in deterministic pure-Rust procedural SFX presets (`CRE-14`, `proc.*`)
    for proc_preset in crate::audio::proc_sfx::built_in_procedural_presets() {
        let sync_ms = crate::audio::proc_sfx::build_procedural_preset(&proc_preset.id, None, None)
            .and_then(|r| r.sync_at_ms)
            .unwrap_or_else(|| f64::from(proc_preset.default_duration_ms) * 0.5);
        let meets = crate::audio::proc_sfx::procedural_preset_meets(&proc_preset.id);
        upsert_asset(
            &tx,
            &CreativeAssetRecord {
                id: proc_preset.id.clone(),
                asset_type: CreativeAssetType::Sfx,
                name: proc_preset.name.clone(),
                description: proc_preset.description,
                category: "procedural".into(),
                tags_csv: format!(
                    "procedural,synth,{},{}",
                    proc_preset.category, proc_preset.id
                ),
                use_cases_csv: "riser,counter_roll,ui_tick,transition".into(),
                renderer_tier: RendererTier::NativeRust,
                duration_ms: Some(i64::from(proc_preset.default_duration_ms)),
                license: proc_preset.license,
                source_origin: "ugli-core/proc_sfx".into(),
                version: "1.0.0".into(),
                install_status: InstallStatus::Bundled,
                commercial_ok: true,
                preview_ref: None,
                params_schema: None,
                type_meta: CreativeTypeMeta::Sfx {
                    file: format!("procedural://{}", proc_preset.id),
                    sha256: String::new(),
                    sync_at_ms: sync_ms,
                    meets: meets.into(),
                    lufs: -16.0,
                    true_peak_dbtp: -1.5,
                    under_voiceover_db: -4.0,
                    sample_rate: 48_000,
                    channels: 2,
                },
            },
        )?;
        if !loaded_sfx_pack {
            summary.sfx_count += 1;
            summary.total_inserted += 1;
        }
    }

    // Always retain legacy Studio `sfx_*` & built-in music IDs for 100% backward compatibility
    for item in builtin_audio_library() {
        match item.kind {
            AudioClipKind::Sfx => {
                upsert_asset(
                    &tx,
                    &CreativeAssetRecord {
                        id: item.id.clone(),
                        asset_type: CreativeAssetType::Sfx,
                        name: item.title.clone(),
                        description: format!("{} ({})", item.title, item.mood),
                        category: item.category.clone(),
                        tags_csv: format!("sfx,foley,{},{},{}", item.category, item.mood, item.id),
                        use_cases_csv: "transition,ui_accent,callout".into(),
                        renderer_tier: RendererTier::Ffmpeg,
                        duration_ms: Some(i64::from(item.duration_ms)),
                        license: "CC0-1.0".into(),
                        source_origin: "ugli-core/audio_library".into(),
                        version: "1.0.0".into(),
                        install_status: InstallStatus::Bundled,
                        commercial_ok: true,
                        preview_ref: None,
                        params_schema: None,
                        type_meta: CreativeTypeMeta::Sfx {
                            file: format!("builtin://{}", item.id),
                            sha256: String::new(),
                            sync_at_ms: f64::from(item.duration_ms) * 0.25,
                            meets: "peak".into(),
                            lufs: -16.0,
                            true_peak_dbtp: -1.5,
                            under_voiceover_db: -4.0,
                            sample_rate: 48_000,
                            channels: 2,
                        },
                    },
                )?;
                if !loaded_sfx_pack {
                    summary.sfx_count += 1;
                    summary.total_inserted += 1;
                }
            }
            AudioClipKind::Music => {
                upsert_asset(
                    &tx,
                    &CreativeAssetRecord {
                        id: item.id.clone(),
                        asset_type: CreativeAssetType::Music,
                        name: item.title.clone(),
                        description: format!("{} ({})", item.title, item.mood),
                        category: item.category.clone(),
                        tags_csv: format!(
                            "music,bed,loop,{},{},{}",
                            item.category, item.mood, item.id
                        ),
                        use_cases_csv: "background_music,reel_bed".into(),
                        renderer_tier: RendererTier::Ffmpeg,
                        duration_ms: Some(i64::from(item.duration_ms)),
                        license: "CC0-1.0".into(),
                        source_origin: "ugli-core/audio_library".into(),
                        version: "1.0.0".into(),
                        install_status: InstallStatus::Bundled,
                        commercial_ok: true,
                        preview_ref: None,
                        params_schema: None,
                        type_meta: CreativeTypeMeta::Music {
                            file: format!("builtin://{}", item.id),
                            sha256: String::new(),
                            bpm: f64::from(item.bpm.unwrap_or(110)),
                            genre: item.category,
                            lufs: -15.0,
                            loopable: true,
                            sample_rate: 48_000,
                            composer: None,
                        },
                    },
                )?;
                if !loaded_music_pack {
                    summary.music_count += 1;
                    summary.total_inserted += 1;
                }
            }
        }
    }

    // Minimal baseline font & icon descriptors when `resources/creative/{fonts,icons}` isn't mounted yet
    if !loaded_font_pack {
        let baseline_fonts: &[(&str, &str, &str, bool, &str)] = &[
            (
                "font.inter",
                "Inter",
                "Minimal / UI Sans",
                true,
                "sans,clean,ui,body,tech,modern",
            ),
            (
                "font.space_grotesk",
                "Space Grotesk",
                "Tech Display Sans",
                true,
                "tech,saas,startup,headline,geometric",
            ),
            (
                "font.anton",
                "Anton",
                "Condensed Impact Hook",
                false,
                "bold,condensed,hook,viral,impact,depth_hero,heavy",
            ),
            (
                "font.montserrat",
                "Montserrat",
                "Geometric Creator Sans",
                true,
                "bold,creator,caption,clean,sans",
            ),
            (
                "font.poppins",
                "Poppins",
                "Friendly Explainer Sans",
                false,
                "educational,friendly,rounded,explainer",
            ),
            (
                "font.playfair_display",
                "Playfair Display",
                "Editorial Serif",
                true,
                "serif,editorial,cinematic,luxury,story",
            ),
            (
                "font.fraunces",
                "Fraunces",
                "Warm Display Serif",
                true,
                "serif,warm,editorial,lifestyle",
            ),
            (
                "font.jetbrains_mono",
                "JetBrains Mono",
                "Developer Monospace",
                true,
                "mono,code,terminal,cli,developer,tech",
            ),
        ];
        for (id, fam, cat, var, tags) in baseline_fonts {
            upsert_asset(
                &tx,
                &CreativeAssetRecord {
                    id: (*id).into(),
                    asset_type: CreativeAssetType::Font,
                    name: (*fam).into(),
                    description: format!("{fam} ({cat}, SIL OFL-1.1 offline creator family)."),
                    category: (*cat).into(),
                    tags_csv: (*tags).into(),
                    use_cases_csv: "headline,captions,lower_third".into(),
                    renderer_tier: RendererTier::NativeRust,
                    duration_ms: None,
                    license: "OFL-1.1".into(),
                    source_origin: "google/fonts".into(),
                    version: "1.0.0".into(),
                    install_status: InstallStatus::Bundled,
                    commercial_ok: true,
                    preview_ref: None,
                    params_schema: None,
                    type_meta: CreativeTypeMeta::Font {
                        family: (*fam).into(),
                        role: "creator".into(),
                        variable: *var,
                        scripts: vec!["Latin".into()],
                        recommended_pairings: vec!["font.inter".into()],
                        files: Vec::new(),
                    },
                },
            )?;
            summary.font_count += 1;
            summary.total_inserted += 1;
        }
    }

    if !loaded_icon_pack {
        let baseline_icons: &[(&str, &str, &str, &str)] = &[
            (
                "sparkles",
                " multimedia",
                "ai,magic,sparkles,launch,highlight",
                "<path d=\"M12 3v18\"/>",
            ),
            (
                "trending-up",
                "charts",
                "growth,stat,chart,saas,revenue,metric",
                "<path d=\"m22 7-8.5 8.5-5-5L2 17\"/>",
            ),
            (
                "zap",
                "energy",
                "fast,speed,lightning,power,instant",
                "<path d=\"M4 14 14 2l-2 8h8L10 22l2-8z\"/>",
            ),
        ];
        for (slug, cat, tags, svg) in baseline_icons {
            upsert_asset(
                &tx,
                &CreativeAssetRecord {
                    id: format!("icon.{slug}"),
                    asset_type: CreativeAssetType::Icon,
                    name: (*slug).into(),
                    description: format!("Lucide vector icon `{slug}`."),
                    category: cat.trim().into(),
                    tags_csv: (*tags).into(),
                    use_cases_csv: "badge,stat_card,callout".into(),
                    renderer_tier: RendererTier::NativeRust,
                    duration_ms: None,
                    license: "ISC".into(),
                    source_origin: "lucide-icons/lucide".into(),
                    version: "1.0.0".into(),
                    install_status: InstallStatus::Bundled,
                    commercial_ok: true,
                    preview_ref: None,
                    params_schema: None,
                    type_meta: CreativeTypeMeta::Icon {
                        slug: (*slug).into(),
                        view_box: "0 0 24 24".into(),
                        svg_body: (*svg).into(),
                    },
                },
            )?;
            summary.icon_count += 1;
            summary.total_inserted += 1;
        }
    }

    tx.commit()?;
    Ok(summary)
}

fn validate_manifest_relative_path<'a>(
    raw: &'a str,
    manifest_label: &str,
) -> Result<&'a str, CatalogError> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('/')
        || trimmed.starts_with('\\')
        || trimmed.contains(':')
        || trimmed.chars().any(|c| c == '\0' || c.is_control())
    {
        return Err(CatalogError::InvalidManifest(format!(
            "{manifest_label}: unsafe or absolute relative path `{raw}`"
        )));
    }
    if Path::new(trimmed).is_absolute()
        || trimmed
            .split(['/', '\\'])
            .any(|seg| seg == ".." || seg == ".")
    {
        return Err(CatalogError::InvalidManifest(format!(
            "{manifest_label}: path traversal forbidden in `{raw}`"
        )));
    }
    Ok(trimmed)
}

pub fn validate_commercial_license(
    raw: &str,
    manifest_label: &str,
) -> Result<String, CatalogError> {
    const APPROVED_ATOMS: &[&str] = &[
        "CC0-1.0",
        "OFL-1.1",
        "SIL OFL-1.1",
        "MIT",
        "ISC",
        "Apache-2.0",
        "BSD-2-Clause",
        "BSD-3-Clause",
        "CC-BY-4.0",
        "FTL",
        "Ugli-Owned",
    ];
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CatalogError::InvalidManifest(format!(
            "{manifest_label}: empty license string"
        )));
    }
    let upper = trimmed.to_ascii_uppercase();
    if upper.contains("GPL") || upper.contains("-NC") || upper.contains("NONCOMMERCIAL") {
        return Err(CatalogError::InvalidManifest(format!(
            "{manifest_label}: prohibited non-commercial or copyleft license `{trimmed}`"
        )));
    }
    let atoms: Vec<&str> = trimmed
        .split(" AND ")
        .flat_map(|p| p.split(" OR "))
        .map(|s| s.trim().trim_matches(['(', ')']))
        .filter(|s| !s.is_empty())
        .collect();
    if atoms.is_empty()
        || !atoms.iter().all(|atom| {
            APPROVED_ATOMS
                .iter()
                .any(|ok| ok.eq_ignore_ascii_case(atom))
        })
    {
        return Err(CatalogError::InvalidManifest(format!(
            "{manifest_label}: unapproved commercial license `{trimmed}`"
        )));
    }
    Ok(trimmed.to_owned())
}

fn seed_sfx_manifest(
    tx: &Transaction<'_>,
    creative_dir: &Path,
    manifest_path: &Path,
) -> Result<usize, CatalogError> {
    let bytes = fs::read(manifest_path)?;
    let root: Value = serde_json::from_slice(&bytes)
        .map_err(|e| CatalogError::InvalidManifest(format!("sfx_manifest.json: {e}")))?;
    let default_lic = root["license"].as_str().unwrap_or("CC0-1.0");
    let sounds = root["sounds"]
        .as_array()
        .ok_or_else(|| CatalogError::InvalidManifest("sfx_manifest missing `sounds`".into()))?;
    let mut count = 0usize;
    for s in sounds {
        let id = s["id"].as_str().unwrap_or_default();
        if id.is_empty() {
            continue;
        }
        let rel_file = validate_manifest_relative_path(
            s["file"].as_str().unwrap_or_default(),
            "sfx_manifest",
        )?;
        let license = validate_commercial_license(
            s["license"].as_str().unwrap_or(default_lic),
            "sfx_manifest",
        )?;
        let preview = creative_dir
            .join("sfx")
            .join(rel_file)
            .to_string_lossy()
            .into_owned();
        let tags = json_str_array_csv(&s["tags"]);
        let uses = json_str_array_csv(&s["use_for"]);
        let dur_ms = s["duration_sec"]
            .as_f64()
            .map(|sec| (sec * 1000.0).round() as i64);
        let source_pack = s["source_pack"].as_str().unwrap_or("wyzowl/sfx-kit");
        let commit = s["source_commit"].as_str().unwrap_or("");
        upsert_asset(
            tx,
            &CreativeAssetRecord {
                id: id.into(),
                asset_type: CreativeAssetType::Sfx,
                name: s["name"].as_str().unwrap_or(id).into(),
                description: s["description"].as_str().unwrap_or("").into(),
                category: s["category"].as_str().unwrap_or("general").into(),
                tags_csv: tags,
                use_cases_csv: uses,
                renderer_tier: RendererTier::Ffmpeg,
                duration_ms: dur_ms,
                license,
                source_origin: format!("{source_pack}@{commit}"),
                version: "1.0.0".into(),
                install_status: InstallStatus::Bundled,
                commercial_ok: true,
                preview_ref: Some(preview),
                params_schema: None,
                type_meta: CreativeTypeMeta::Sfx {
                    file: rel_file.into(),
                    sha256: s["sha256"].as_str().unwrap_or("").into(),
                    sync_at_ms: s["sync_at_ms"].as_f64().unwrap_or(0.0),
                    meets: s["meets"].as_str().unwrap_or("peak").into(),
                    lufs: s["lufs"].as_f64().unwrap_or(-16.0),
                    true_peak_dbtp: s["true_peak_dbtp"].as_f64().unwrap_or(-1.0),
                    under_voiceover_db: s["under_voiceover_db"].as_f64().unwrap_or(-4.0),
                    sample_rate: s["sample_rate"].as_u64().unwrap_or(48_000) as u32,
                    channels: s["channels"].as_u64().unwrap_or(2) as u16,
                },
            },
        )?;
        count += 1;
    }
    Ok(count)
}

fn seed_music_manifest(
    tx: &Transaction<'_>,
    creative_dir: &Path,
    manifest_path: &Path,
) -> Result<usize, CatalogError> {
    let bytes = fs::read(manifest_path)?;
    let root: Value = serde_json::from_slice(&bytes)
        .map_err(|e| CatalogError::InvalidManifest(format!("music_manifest.json: {e}")))?;
    let root_lic = validate_commercial_license(
        root["license"].as_str().unwrap_or("CC0-1.0"),
        "music_manifest",
    )?;
    let tracks = root["tracks"]
        .as_array()
        .ok_or_else(|| CatalogError::InvalidManifest("music_manifest missing `tracks`".into()))?;
    let mut count = 0usize;
    for t in tracks {
        let id = t["id"].as_str().unwrap_or_default();
        if id.is_empty() {
            continue;
        }
        let rel_file = validate_manifest_relative_path(
            t["file"].as_str().unwrap_or_default(),
            "music_manifest",
        )?;
        let license = match t["license"].as_str() {
            Some(lic) => validate_commercial_license(lic, "music_manifest")?,
            None => root_lic.clone(),
        };
        let preview = creative_dir
            .join("music")
            .join(rel_file)
            .to_string_lossy()
            .into_owned();
        let mut tags = json_str_array_csv(&t["tags"]);
        let mood = json_str_array_csv(&t["mood"]);
        if !mood.is_empty() {
            if !tags.is_empty() {
                tags.push(',');
            }
            tags.push_str(&mood);
        }
        let genre = t["genre"].as_str().unwrap_or("general");
        let dur_ms = t["duration_sec"]
            .as_f64()
            .map(|sec| (sec * 1000.0).round() as i64);
        let bpm = t["bpm"]
            .as_f64()
            .or_else(|| t["estimated_bpm"].as_f64())
            .unwrap_or(110.0);
        upsert_asset(
            tx,
            &CreativeAssetRecord {
                id: id.into(),
                asset_type: CreativeAssetType::Music,
                name: t["title"].as_str().unwrap_or(id).into(),
                description: format!(
                    "{} ({genre}, {bpm:.0} BPM CC0 stem).",
                    t["title"].as_str().unwrap_or(id)
                ),
                category: genre.into(),
                tags_csv: tags,
                use_cases_csv: "background_music,reel_bed,beat_sync".into(),
                renderer_tier: RendererTier::Ffmpeg,
                duration_ms: dur_ms,
                license,
                source_origin: "FreePD-CC0".into(),
                version: "1.0.0".into(),
                install_status: InstallStatus::Bundled,
                commercial_ok: true,
                preview_ref: Some(preview),
                params_schema: None,
                type_meta: CreativeTypeMeta::Music {
                    file: rel_file.into(),
                    sha256: t["sha256"].as_str().unwrap_or("").into(),
                    bpm,
                    genre: genre.into(),
                    lufs: t["lufs"].as_f64().unwrap_or(-14.5),
                    loopable: t["loopable"].as_bool().unwrap_or(true),
                    sample_rate: t["sample_rate"].as_u64().unwrap_or(48_000) as u32,
                    composer: t["composer"].as_str().map(str::to_string),
                },
            },
        )?;
        count += 1;
    }
    Ok(count)
}

fn seed_fonts_manifest(
    tx: &Transaction<'_>,
    creative_dir: &Path,
    manifest_path: &Path,
) -> Result<usize, CatalogError> {
    let bytes = fs::read(manifest_path)?;
    let root: Value = serde_json::from_slice(&bytes)
        .map_err(|e| CatalogError::InvalidManifest(format!("fonts_manifest.json: {e}")))?;
    let families = root["families"]
        .as_array()
        .ok_or_else(|| CatalogError::InvalidManifest("fonts_manifest missing `families`".into()))?;
    let commit = root["google_fonts_commit"].as_str().unwrap_or("");
    let mut count = 0usize;
    for f in families {
        let id = f["id"].as_str().unwrap_or_default();
        if id.is_empty() {
            continue;
        }
        let license = validate_commercial_license(
            f["license"].as_str().unwrap_or("OFL-1.1"),
            "fonts_manifest",
        )?;
        let family = f["family"].as_str().unwrap_or(id);
        let category = f["category"].as_str().unwrap_or("Sans");
        let role = f["role"].as_str().unwrap_or("creator");
        let scripts: Vec<String> = f["scripts"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let pairings: Vec<String> = f["recommended_pairings"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let mut files: Vec<String> = Vec::new();
        if let Some(faces) = f["faces"].as_array() {
            for face in faces {
                if let Some(raw_f) = face["file"].as_str() {
                    let clean_f = validate_manifest_relative_path(raw_f, "fonts_manifest")?;
                    files.push(clean_f.to_string());
                }
            }
        }
        let preview = files.first().map(|file| {
            creative_dir
                .join("fonts")
                .join(file)
                .to_string_lossy()
                .into_owned()
        });
        upsert_asset(
            tx,
            &CreativeAssetRecord {
                id: id.into(),
                asset_type: CreativeAssetType::Font,
                name: family.into(),
                description: format!(
                    "{family} ({category}, {role} font, scripts: {}).",
                    scripts.join("/")
                ),
                category: category.into(),
                tags_csv: format!("font,typography,{role},{category},{}", scripts.join(",")),
                use_cases_csv: "captions,headline,hook,lower_third".into(),
                renderer_tier: RendererTier::NativeRust,
                duration_ms: None,
                license,
                source_origin: format!("google/fonts@{commit}"),
                version: "1.0.0".into(),
                install_status: InstallStatus::Bundled,
                commercial_ok: true,
                preview_ref: preview,
                params_schema: None,
                type_meta: CreativeTypeMeta::Font {
                    family: family.into(),
                    role: role.into(),
                    variable: f["variable"].as_bool().unwrap_or(false),
                    scripts,
                    recommended_pairings: pairings,
                    files,
                },
            },
        )?;
        count += 1;
    }
    Ok(count)
}

fn seed_icons_manifest(tx: &Transaction<'_>, manifest_path: &Path) -> Result<usize, CatalogError> {
    let bytes = fs::read(manifest_path)?;
    let root: Value = serde_json::from_slice(&bytes)
        .map_err(|e| CatalogError::InvalidManifest(format!("lucide-icons.json: {e}")))?;
    let license = validate_commercial_license(
        root["license"].as_str().unwrap_or("ISC"),
        "lucide-icons.json",
    )?;
    let icons = root["icons"]
        .as_object()
        .ok_or_else(|| CatalogError::InvalidManifest("lucide-icons missing `icons` map".into()))?;
    let commit = root["commit"].as_str().unwrap_or("");
    let view_box = root["viewBox"].as_str().unwrap_or("0 0 24 24");
    let mut stmt = tx.prepare(UPSERT_ASSET_SQL)?;
    let mut count = 0usize;
    for (slug, entry) in icons {
        let tags = json_str_array_csv(&entry["tags"]);
        let cats: Vec<&str> = entry["categories"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .filter(|c| !c.starts_with("$extends:"))
                    .collect()
            })
            .unwrap_or_default();
        let primary_cat = cats.first().copied().unwrap_or("general");
        let clean_tags: String = tags
            .split(',')
            .filter(|t| !t.starts_with("$extends:"))
            .collect::<Vec<_>>()
            .join(",");
        upsert_asset_stmt(
            &mut stmt,
            &CreativeAssetRecord {
                id: format!("icon.{slug}"),
                asset_type: CreativeAssetType::Icon,
                name: slug.replace('-', " "),
                description: format!("Lucide vector icon `{slug}` ({primary_cat})."),
                category: primary_cat.into(),
                tags_csv: format!("icon,vector,svg,{slug},{clean_tags}"),
                use_cases_csv: cats.join(","),
                renderer_tier: RendererTier::NativeRust,
                duration_ms: None,
                license: license.clone(),
                source_origin: format!("lucide-icons/lucide@{commit}"),
                version: "1.0.0".into(),
                install_status: InstallStatus::Bundled,
                commercial_ok: true,
                preview_ref: None,
                params_schema: None,
                type_meta: CreativeTypeMeta::Icon {
                    slug: slug.clone(),
                    view_box: view_box.into(),
                    svg_body: entry["svg"].as_str().unwrap_or("").into(),
                },
            },
        )?;
        count += 1;
    }
    Ok(count)
}

fn json_str_array_csv(val: &Value) -> String {
    val.as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(",")
        })
        .unwrap_or_default()
}
