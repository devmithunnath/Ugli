#!/usr/bin/env bash
# Cross-platform LGPLv2.1 FFmpeg + ffprobe builder.
# Builds standalone static `ffmpeg` & `ffprobe` across:
#   darwin-arm64 | darwin-x64 | linux-x64 | linux-arm64 | win32-x64
# Strictly enforces `--disable-gpl --disable-nonfree --disable-version3` while enabling:
#   `--enable-zlib` (PNG alpha), `--enable-libvpx` (BSD-3-Clause VP9 Alpha WebM),
#   `--enable-libass` (ISC viral captions), `--enable-libopenh264` (BSD-2-Clause CPU fallback),
#   and per-OS hardware H.264 encoders (`videotoolbox`, `nvenc`, `amf`, `vaapi`, `mf`, `d3d11va`).
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
TARGET="${1:-}"
OUT_DIR="${2:-}"

detect_host_target() {
    case "$(uname -s)-$(uname -m)" in
        Darwin-arm64)  printf 'darwin-arm64' ;;
        Darwin-x86_64) printf 'darwin-x64' ;;
        Linux-x86_64)  printf 'linux-x64' ;;
        Linux-aarch64) printf 'linux-arm64' ;;
        MINGW*-x86_64|MSYS*-x86_64) printf 'win32-x64' ;;
        *) printf 'unknown' ;;
    esac
}

HOST_TARGET="$(detect_host_target)"
if [[ -z "$TARGET" ]]; then
    if [[ "$HOST_TARGET" == "unknown" ]]; then
        printf 'Specify target: darwin-arm64 | darwin-x64 | linux-x64 | linux-arm64 | win32-x64\n' >&2
        exit 1
    fi
    TARGET="$HOST_TARGET"
fi

if [[ "$TARGET" == "--print-flags" ]]; then
    PLATFORM="${2:-darwin-arm64}"
    BASE_FLAGS=(
        --disable-autodetect --disable-gpl --disable-nonfree --disable-version3
        --disable-shared --enable-static --disable-network --disable-doc
        --disable-debug --disable-ffplay --disable-sdl2
        --enable-zlib --enable-libvpx --enable-libass --enable-libopenh264
        --pkg-config-flags=--static
    )
    case "$PLATFORM" in
        darwin-arm64) OS_FLAGS=(--arch=arm64 --target-os=darwin "--extra-cflags=-arch arm64 -mmacosx-version-min=13.0" "--extra-ldflags=-arch arm64 -mmacosx-version-min=13.0" --enable-videotoolbox --enable-audiotoolbox) ;;
        darwin-x64)   OS_FLAGS=(--arch=x86_64 --target-os=darwin "--extra-cflags=-arch x86_64 -mmacosx-version-min=13.0" "--extra-ldflags=-arch x86_64 -mmacosx-version-min=13.0" --enable-videotoolbox --enable-audiotoolbox) ;;
        linux-x64)    OS_FLAGS=(--arch=x86_64 --target-os=linux --enable-nvenc --enable-amf --enable-vaapi) ;;
        linux-arm64)  OS_FLAGS=(--arch=aarch64 --target-os=linux --enable-vaapi) ;;
        win32-x64)    OS_FLAGS=(--arch=x86_64 --target-os=mingw32 --enable-nvenc --enable-amf --enable-mf --enable-d3d11va) ;;
        *) printf 'Unknown platform: %s\n' "$PLATFORM" >&2; exit 1 ;;
    esac
    printf '%s\n' "${BASE_FLAGS[@]}" "${OS_FLAGS[@]}"
    exit 0
fi

VERSION=9.0.2
SHA256=8c3850283eb25fa026482078a04051e0be17347b09ef81a0849bec15a96e002e
URL="https://ffmpeg.org/releases/ffmpeg-${VERSION}.tar.xz"
CACHE="$ROOT/target/media-cross/$TARGET"
OUTPUT="${OUT_DIR:-$CACHE/bin}"
NOTICES="${OUT_DIR:-$CACHE}/FFmpegLicenses"

mkdir -p "$CACHE" "$OUTPUT" "$NOTICES"

# Bash 3.2-compatible array population (macOS `/bin/bash` lacks Bash 4+ `mapfile`)
FLAGS=()
while IFS= read -r flag_line; do
    [[ -n "$flag_line" ]] && FLAGS+=("$flag_line")
done < <("${BASH_SOURCE[0]}" --print-flags "$TARGET")

ARCHIVE="$ROOT/target/media/ffmpeg-${VERSION}.tar.xz"
mkdir -p "$(dirname "$ARCHIVE")"
if [[ ! -f "$ARCHIVE" ]]; then
    curl --fail --location --proto '=https' --tlsv1.2 "$URL" -o "$ARCHIVE.part"
    mv "$ARCHIVE.part" "$ARCHIVE"
fi
if command -v shasum >/dev/null 2>&1; then
    printf '%s  %s\n' "$SHA256" "$ARCHIVE" | shasum -a 256 -c -
else
    printf '%s  %s\n' "$SHA256" "$ARCHIVE" | sha256sum -c -
fi

SOURCE="$CACHE/ffmpeg-${VERSION}"
rm -rf "$SOURCE"
tar -xJf "$ARCHIVE" -C "$CACHE"

JOBS=4
if command -v sysctl >/dev/null 2>&1; then
    JOBS="$(sysctl -n hw.logicalcpu 2>/dev/null || echo 4)"
elif command -v nproc >/dev/null 2>&1; then
    JOBS="$(nproc)"
fi

# On macOS, Apple `ld` always prefers `.dylib` over `.a` in the same `-L` directory even when
# `--pkg-config-flags=--static` is passed. Stage a static-only lib/pkgconfig prefix with zero
# `.dylib` files so Homebrew dynamic libraries can never leak into distributed binaries.
if [[ "$TARGET" == darwin-* ]] && command -v brew >/dev/null 2>&1; then
    BREW_PREFIX="$(brew --prefix)"
    STATIC_STAGE="$CACHE/static-deps"
    rm -rf "$STATIC_STAGE"
    mkdir -p "$STATIC_STAGE/lib" "$STATIC_STAGE/pkgconfig"
    for dir in "$BREW_PREFIX/lib" "$BREW_PREFIX"/opt/*/lib; do
        [[ -d "$dir" ]] || continue
        for archive in "$dir"/*.a; do
            [[ -f "$archive" ]] || continue
            ln -sf "$archive" "$STATIC_STAGE/lib/$(basename "$archive")"
        done
    done
    for pcdir in "$BREW_PREFIX/lib/pkgconfig" "$BREW_PREFIX"/opt/*/lib/pkgconfig; do
        [[ -d "$pcdir" ]] || continue
        for pc in "$pcdir"/*.pc; do
            [[ -f "$pc" ]] || continue
            sed -E "s|^(libdir=).*|\1$STATIC_STAGE/lib|; s|-L[^ ]*/lib|-L$STATIC_STAGE/lib|g" \
                "$pc" > "$STATIC_STAGE/pkgconfig/$(basename "$pc")"
        done
    done
    export PKG_CONFIG_LIBDIR="$STATIC_STAGE/pkgconfig"
    export PKG_CONFIG_PATH=""
fi

(cd "$SOURCE" && ./configure "${FLAGS[@]}" && make -j "$JOBS" ffmpeg ffprobe)

EXE_EXT=""
[[ "$TARGET" == win32-* ]] && EXE_EXT=".exe"

install -m 755 "$SOURCE/ffmpeg${EXE_EXT}" "$OUTPUT/ffmpeg${EXE_EXT}"
install -m 755 "$SOURCE/ffprobe${EXE_EXT}" "$OUTPUT/ffprobe${EXE_EXT}"
cp "$SOURCE/COPYING.LGPLv2.1" "$NOTICES/"
cp "$SOURCE/LICENSE.md" "$NOTICES/FFmpeg-LICENSE.md"

if [[ "$TARGET" == "$HOST_TARGET" ]]; then
    LICENSE_OUT="$("$OUTPUT/ffmpeg${EXE_EXT}" -L 2>&1 || true)"
    if ! grep -q 'GNU Lesser General Public License' <<<"$LICENSE_OUT"; then
        printf 'Expected LGPLv2.1 build, got:\n%s\n' "$LICENSE_OUT" >&2
        exit 1
    fi
    if grep -q 'GNU General Public License version' <<<"$LICENSE_OUT"; then
        printf 'GPL contamination detected — refusing build!\n' >&2
        exit 1
    fi
else
    CONFIG_H="$SOURCE/ffbuild/config.h"
    if [[ ! -f "$CONFIG_H" ]] || ! grep -q '^#define CONFIG_GPL 0$' "$CONFIG_H" || ! grep -q '^#define CONFIG_NONFREE 0$' "$CONFIG_H" || ! grep -q '^#define CONFIG_VERSION3 0$' "$CONFIG_H"; then
        printf 'Cross-target GPL/nonfree contamination detected in %s — refusing build!\n' "$CONFIG_H" >&2
        exit 1
    fi
fi

printf 'Built LGPLv2.1 FFmpeg %s (%s) -> %s\n' "$VERSION" "$TARGET" "$OUTPUT"
