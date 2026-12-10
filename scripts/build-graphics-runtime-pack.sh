#!/usr/bin/env bash
# Offline "Ugli Graphics Runtime Pack" Builder.
#
# Packages a staged runtime tree (portable Node 22.19.0 + frozen `@hyperframes/cli@0.10.18`
# + `chrome-headless-shell@158.0.8127.88` + localized SIL OFL-1.1 fonts) into a reproducible
# per-OS `.tar.gz` (and optional `.tar.zst`) archive with a per-file SHA-256 `manifest.json`.
#
# Usage:
#   scripts/build-graphics-runtime-pack.sh \
#     --target <darwin-arm64|darwin-x64|win32-x64|linux-x64|linux-arm64> \
#     --from-staged <staged-runtime-dir> \
#     --out-dir <output-dir> \
#     [--version 1.0.0]

set -euo pipefail

TARGET=""
STAGED_DIR=""
OUT_DIR=""
VERSION="1.0.0"

while [[ $# -gt 0 ]]; do
  case "$1" in
    --target)
      TARGET="${2:-}"
      shift 2
      ;;
    --from-staged)
      STAGED_DIR="${2:-}"
      shift 2
      ;;
    --out-dir)
      OUT_DIR="${2:-}"
      shift 2
      ;;
    --version)
      VERSION="${2:-}"
      shift 2
      ;;
    *)
      echo "Unknown option: $1" >&2
      exit 2
      ;;
  esac
done

case "$TARGET" in
  darwin-arm64|darwin-x64|win32-x64|linux-x64|linux-arm64) ;;
  *)
    echo "Error: --target must be one of darwin-arm64, darwin-x64, win32-x64, linux-x64, linux-arm64" >&2
    exit 2
    ;;
esac

if [[ -z "$STAGED_DIR" || ! -d "$STAGED_DIR" ]]; then
  echo "Error: --from-staged <dir> must point to an existing staged runtime directory" >&2
  exit 2
fi

if [[ -z "$OUT_DIR" ]]; then
  echo "Error: --out-dir <dir> is required" >&2
  exit 2
fi

mkdir -p "$OUT_DIR"
ARCHIVE_NAME="ugli-graphics-runtime-v1-${TARGET}.tar.gz"
ARCHIVE_PATH="${OUT_DIR}/${ARCHIVE_NAME}"
MANIFEST_PATH="${OUT_DIR}/manifest.json"

python3 - "$STAGED_DIR" "$ARCHIVE_PATH" "$MANIFEST_PATH" "$TARGET" "$VERSION" <<'PY'
import gzip
import hashlib
import io
import json
import os
import stat
import sys
import tarfile

staged_dir, archive_path, manifest_path, target, version = sys.argv[1:6]
staged_dir = os.path.abspath(staged_dir)

files_meta = []
all_rel_paths = []
for root, dirs, files in os.walk(staged_dir):
    dirs.sort()
    files.sort()
    for name in files:
        full = os.path.join(root, name)
        if os.path.islink(full):
            raise RuntimeError(f"Refusing symlink in Graphics Runtime Pack: {full}")
        rel = os.path.relpath(full, staged_dir).replace(os.sep, "/")
        all_rel_paths.append((rel, full))

buf = io.BytesIO()
with gzip.GzipFile(filename="", mode="wb", fileobj=buf, mtime=0) as gz:
    with tarfile.open(mode="w", fileobj=gz, format=tarfile.USTAR_FORMAT) as tf:
        for rel, full in all_rel_paths:
            with open(full, "rb") as fh:
                data = fh.read()
            sha = hashlib.sha256(data).hexdigest()
            st = os.stat(full)
            is_exec = bool(st.st_mode & stat.S_IXUSR) or rel.endswith(".exe")
            ti = tarfile.TarInfo(name=rel)
            ti.size = len(data)
            ti.mtime = 0
            ti.uid = 0
            ti.gid = 0
            ti.uname = "root"
            ti.gname = "root"
            ti.mode = 0o755 if is_exec else 0o644
            ti.type = tarfile.REGTYPE
            tf.addfile(ti, io.BytesIO(data))
            files_meta.append({
                "relPath": rel,
                "sha256": sha,
                "executable": is_exec,
            })

archive_bytes = buf.getvalue()
with open(archive_path, "wb") as out_f:
    out_f.write(archive_bytes)

archive_sha = hashlib.sha256(archive_bytes).hexdigest()
manifest = {
    "schemaVersion": 1,
    "packId": "ugli-graphics-runtime-v1",
    "version": version,
    "targetTriple": target,
    "archiveFileName": os.path.basename(archive_path),
    "archiveSha256": archive_sha,
    "ed25519SignatureHex": os.environ.get("UGLI_PACK_ED25519_SIG_HEX", "0" * 128),
    "pinnedVersions": {
        "node": "22.19.0",
        "hyperframesCli": "0.10.18",
        "chromeHeadlessShell": "158.0.8127.88",
    },
    "files": files_meta,
}
with open(manifest_path, "w", encoding="utf-8") as mf:
    json.dump(manifest, mf, indent=2)
    mf.write("\n")

print(f"Built {archive_path} ({len(archive_bytes)} bytes, sha256={archive_sha}, files={len(files_meta)})")
PY
