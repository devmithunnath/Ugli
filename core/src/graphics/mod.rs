//! Motion Graphics Rendering Infrastructure (`GFX-04` & `GFX-05`).
//!
//! Provides the minimal `GraphicsRendererAdapter` trait, Tier 0 pure-Rust `UgliNativeGraphicsAdapter`,
//! Tier 1 telemetry-free `HyperFramesCliAdapter` (`@hyperframes/cli@0.10.18`), content-addressed
//! 10-input `blake3` render cache, and revision-fenced background render job manager.

pub mod adapter;
pub mod cache;
pub mod hyperframes;
pub mod installer;
pub mod jobs;
pub mod sandbox;
pub mod templates;

pub use installer::{
    CORE_CREATIVE_PACK_ID, CoreCreativeBootstrapReport, DEFAULT_GRAPHICS_RUNTIME_PACK_BASE_URL,
    GRAPHICS_RUNTIME_PACK_ID, GraphicsInstallProgress, InstalledPackReceipt, McpHostHealthRow,
    PINNED_NODE_RUNTIME_VERSION, PackFileDigest, PinnedRuntimeVersions, RuntimeDoctorReport,
    RuntimePackManifest, RuntimeTargetTriple, UGLI_RELEASE_ED25519_PUBKEY_HEX,
    UninstallRuntimeReport, bootstrap_core_creative_pack, check_lite_runtime_health,
    decode_hex_fixed, encode_hex, install_graphics_runtime_from_local,
    install_graphics_runtime_from_remote, install_graphics_runtime_from_remote_in,
    install_graphics_runtime_from_remote_with_progress, install_signed_runtime_pack,
    remote_pack_auto_download_enabled, seed_creative_catalog_cache,
    uninstall_managed_runtime_packs,
};

pub use adapter::{
    EngineStatus, GraphicValidationInput, GraphicsError, GraphicsRendererAdapter,
    IsolatedRenderRequest, MotionTemplateSummary, RenderProgressTick, RenderQualityTier,
    RenderedArtifact, RenderedContainerFormat, UgliNativeGraphicsAdapter, ValidationReport,
    extract_qa_stills_10_50_85, verify_rendered_graphic_output,
};
pub use cache::{
    DEFAULT_MAX_GRAPHICS_CACHE_BYTES, GraphicCacheKeyInputs, GraphicRenderCache,
    collect_normalized_source_tree, compute_graphic_blake3_cache_key,
};
pub use hyperframes::{
    CHROME_HEADLESS_SHELL_PINNED_VERSION, HYPERFRAMES_PINNED_VERSION, HyperFramesCliAdapter,
    ResolvedHyperFramesRuntime, static_validate_hyperframes_composition,
};
pub use jobs::{
    DEFAULT_DRAFT_TIMEOUT, DEFAULT_FINAL_TIMEOUT, GraphicsJobLifecycle, GraphicsJobManager,
    GraphicsJobSnapshot, compute_asset_revision_fence_digest, preferred_container_for_tier,
    sweep_orphaned_graphic_jobs, target_dimensions_for_tier,
};
pub use sandbox::{
    EphemeralGraphicsJail, MAX_COMPOSITION_SOURCE_FILES, MAX_COMPOSITION_TOTAL_BYTES,
    OsSandboxBackend, SandboxCapability, SandboxSelftestReport, V8_HEAP_LIMIT_MB,
    build_macos_seatbelt_profile, build_sandboxed_command, cached_sandbox_capability,
    check_custom_code_capability, ensure_custom_code_sandbox_ready, run_sandbox_startup_selftest,
    scan_untrusted_composition_dir, scan_untrusted_composition_sources,
};
pub use templates::{
    build_native_template_scene_json, builtin_hyperframes_motion_templates,
    builtin_hyperframes_template_html, builtin_motion_templates, builtin_native_motion_templates,
    find_builtin_motion_template, instantiate_motion_template,
    is_content_verified_builtin_hyperframes_dir, is_content_verified_builtin_hyperframes_files,
    locate_hyperframes_templates_root, sync_graphic_template_sources_on_disk,
};
