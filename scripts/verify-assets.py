#!/usr/bin/env python3
"""Verify local creative payloads against their attribution and catalog manifests."""
import hashlib
import json
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
CREATIVE = ROOT / "resources/creative"


def read(path):
    return json.loads(path.read_text(encoding="utf-8"))


def verify(path, digest):
    if hashlib.sha256(path.read_bytes()).hexdigest() != digest:
        raise ValueError(f"SHA-256 mismatch for {path.relative_to(ROOT)}")


notices = read(CREATIVE / "THIRD_PARTY_CREATIVE_NOTICES.json")
for manifest in notices["manifests"].values():
    verify(CREATIVE / manifest["path"], manifest["sha256"])
for catalog, key in [("music", "tracks"), ("sfx", "sounds")]:
    directory = CREATIVE / catalog
    items = read(directory / f"{catalog}_manifest.json")[key]
    for item in items:
        verify(directory / item["file"], item["sha256"])
    print(f"Verified {len(items)} {catalog} files")
fonts = CREATIVE / "fonts"
for family in read(fonts / "fonts_manifest.json")["families"]:
    verify(fonts / family["license_file"], family["license_sha256"])
    for face in family["faces"]:
        verify(fonts / face["file"], face["sha256"])
for item in notices["lottie_stickers"]:
    verify(ROOT / item["repo_path"], item["sha256"])
for item in notices["hyperframes_motion_templates"]:
    for kind in ("entry", "manifest"):
        verify(ROOT / item[f"{kind}_path"], item[f"{kind}_sha256"])
for item in [*notices["sound_effects_collections"], notices["vector_icons"]]:
    verify(CREATIVE / item["license_file"], item["license_sha256"])
print("Verified catalog manifests, fonts, icons, collection licenses, stickers and templates")
