//! Progressive-Disclosure `ugli-video` & `ugli-lite` Skills, Forbidden-String Hygiene,
//! Offline `SIL OFL-1.1` Font ID Accuracy, Commercial Legal Notices & Cross-OS Skill Sync (`GFX-11`).

use std::{fs, path::PathBuf};
use ugli_core::{
    settings::{McpClientTarget, register_mcp_client_at, sync_bundled_skills_to_dir},
    typography::canonical_font_id,
};
use uuid::Uuid;

const EXPECTED_REFERENCES: &[&str] = &[
    "editing-workflow.md",
    "creative-direction.md",
    "graphics-selection.md",
    "captions.md",
    "audio-and-sfx.md",
    "visual-effects.md",
    "hyperframes.md",
    "remotion.md",
    "manim.md",
    "rendering.md",
    "quality-verification.md",
];

const FORBIDDEN_SKILL_STRINGS: &[&str] = &[
    "heygen",
    "framey",
    "libx264",
    "elevenlabs_api_key",
    "__ugli_vars__",
    "data-duration-ms",
];

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("workspace root")
        .to_path_buf()
}

fn estimate_tokens(text: &str) -> usize {
    // Conservative BPE token upper-bound (~3.8 UTF-8 bytes/token).
    ((text.len() as f64) / 3.8).ceil() as usize
}

/// Extracts concrete `font.<slug>` tokens (ignoring wildcard placeholders like `font.*`)
/// and verifies every single one resolves in Ugli's offline `SIL OFL-1.1` font catalog.
fn assert_all_referenced_font_ids_exist(label: &str, markdown: &str) {
    let mut rest = markdown;
    while let Some(idx) = rest.find("font.") {
        let after = &rest[idx + "font.".len()..];
        let slug: String = after
            .chars()
            .take_while(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '_')
            .collect();
        if !slug.is_empty() && slug != "custom" {
            let token = format!("font.{slug}");
            assert!(
                canonical_font_id(&token).is_some(),
                "`{label}` references unbundled font ID `{token}` not in offline OFL-1.1 pack"
            );
        }
        rest = &after[slug.len()..];
    }
}

#[test]
fn ugli_video_and_lite_skills_respect_token_budgets_valid_fonts_and_zero_forbidden_strings() {
    let root = repo_root();
    let video_skill_path = root.join("core/skills/ugli-video/SKILL.md");
    let video_notice_path = root.join("core/skills/ugli-video/NOTICE.md");
    let lite_skill_path = root.join("core/skills/ugli-composite/SKILL.md");
    let refs_dir = root.join("core/skills/ugli-video/references");

    let video_skill = fs::read_to_string(&video_skill_path).expect("read ugli-video/SKILL.md");
    let video_notice = fs::read_to_string(&video_notice_path).expect("read ugli-video/NOTICE.md");
    let lite_skill = fs::read_to_string(&lite_skill_path).expect("read ugli-composite/SKILL.md");

    let video_tokens = estimate_tokens(&video_skill);
    let lite_tokens = estimate_tokens(&lite_skill);
    assert!(
        video_tokens < 1_800,
        "ugli-video/SKILL.md must stay < 1,800 tokens, got {video_tokens} ({} bytes)",
        video_skill.len()
    );
    assert!(
        lite_tokens < 1_200,
        "ugli-composite/SKILL.md must stay < 1,200 tokens, got {lite_tokens} ({} bytes)",
        lite_skill.len()
    );

    // Verify all 11 progressive-disclosure reference guides exist, are non-empty, linked from `SKILL.md`,
    // contain zero forbidden strings, and only reference real bundled `font.<slug>` IDs.
    for &ref_name in EXPECTED_REFERENCES {
        let ref_path = refs_dir.join(ref_name);
        assert!(ref_path.is_file(), "missing reference guide `{ref_name}`");
        let content = fs::read_to_string(&ref_path).expect("read reference guide");
        assert!(
            content.trim().len() >= 250,
            "reference guide `{ref_name}` is unexpectedly short"
        );
        assert!(
            video_skill.contains(&format!("references/{ref_name}")),
            "ugli-video/SKILL.md must link `references/{ref_name}`"
        );
        assert_all_referenced_font_ids_exist(ref_name, &content);

        let lower = content.to_ascii_lowercase();
        for &forbidden in FORBIDDEN_SKILL_STRINGS {
            assert!(
                !lower.contains(forbidden),
                "forbidden string `{forbidden}` found in `references/{ref_name}`"
            );
        }
    }

    for (label, body) in [
        ("ugli-video/SKILL.md", &video_skill),
        ("ugli-video/NOTICE.md", &video_notice),
        ("ugli-composite/SKILL.md", &lite_skill),
    ] {
        assert_all_referenced_font_ids_exist(label, body);
        let lower = body.to_ascii_lowercase();
        for &forbidden in FORBIDDEN_SKILL_STRINGS {
            assert!(
                !lower.contains(forbidden),
                "forbidden string `{forbidden}` found in `{label}`"
            );
        }
    }
}

#[test]
fn legal_notices_and_cross_os_skill_sync_cover_all_bundled_skills_and_references() {
    let root = repo_root();
    let skill_notice =
        fs::read_to_string(root.join("core/skills/ugli-video/NOTICE.md")).expect("read NOTICE.md");
    assert!(skill_notice.contains("43cfc566833548093455c9d4a46bd69913b7e552"));
    assert!(skill_notice.contains("8c543af4"));
    assert!(skill_notice.contains("MIT License"));
    assert!(skill_notice.contains("Apache License 2.0"));

    let root_notices = fs::read_to_string(root.join("THIRD_PARTY_NOTICES.md"))
        .expect("read THIRD_PARTY_NOTICES.md");
    for required in [
        "OFL-1.1",
        "resources/creative/fonts/LICENSES",
        "Barlow Condensed",
        "Merriweather",
        "CC-BY-4.0",
        "FTL",
        "LGPL-2.1",
        "Apache-2.0",
        "chrome-headless-shell",
        "BSD-3-Clause",
        "GSAP",
        "velato",
        "43cfc566833548093455c9d4a46bd69913b7e552",
        "8c543af4",
        "DeepFilterNet3",
        "wyzowl/sfx-kit",
        "Kevin MacLeod",
        "CC0-1.0",
        "Lucide",
        "ISC",
    ] {
        assert!(
            root_notices.contains(required),
            "THIRD_PARTY_NOTICES.md missing required attribution `{required}`"
        );
    }

    // Verify `sync_bundled_skills_to_dir` and `register_mcp_client_at` sync `ugli-video` (+ `NOTICE.md`
    // + all 11 `references/*.md`) and `ugli-lite` into isolated Claude, Codex, and Antigravity homes!
    let temp_home = std::env::temp_dir().join(format!("ugli-gfx11-sync-{}", Uuid::now_v7()));
    fs::create_dir_all(&temp_home).unwrap();
    let fake_bin = temp_home.join("ugli-mcp");
    fs::write(&fake_bin, "#!/bin/sh\nexit 0\n").unwrap();

    for client in [
        McpClientTarget::ClaudeCode,
        McpClientTarget::Codex,
        McpClientTarget::Antigravity,
    ] {
        register_mcp_client_at(client, &temp_home, &fake_bin).expect("register client");
        let skills_root = client.skills_root(&temp_home).expect("skills_root");
        assert!(skills_root.join("ugli/SKILL.md").is_file());
        assert!(skills_root.join("ugli-composite/SKILL.md").is_file());
        assert!(skills_root.join("ugli-video/SKILL.md").is_file());
        assert!(skills_root.join("ugli-video/NOTICE.md").is_file());
        for &ref_name in EXPECTED_REFERENCES {
            assert!(
                skills_root
                    .join("ugli-video/references")
                    .join(ref_name)
                    .is_file(),
                "synced skills_root for {:?} missing `ugli-video/references/{ref_name}`",
                client
            );
        }
    }

    // Idempotent direct directory sync test.
    let standalone_skills = temp_home.join("custom_skills_dir");
    sync_bundled_skills_to_dir(&standalone_skills).expect("sync_bundled_skills_to_dir");
    assert!(
        standalone_skills
            .join("ugli-video/references/hyperframes.md")
            .is_file()
    );

    let _ = fs::remove_dir_all(&temp_home);
}
