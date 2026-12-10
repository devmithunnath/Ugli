#!/bin/bash
# Build the two standalone LGPL tools from pinned, unmodified upstream source.
set -euo pipefail
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
VERSION=9.0.2
SHA256=8c3850283eb25fa026482078a04051e0be17347b09ef81a0849bec15a96e002e
URL="https://ffmpeg.org/releases/ffmpeg-${VERSION}.tar.xz"
VPX_VERSION=1.15.0
VPX_SHA256=e935eded7d81631a538bfae703fd1e293aad1c7fd3407ba00440c95105d2011e
VPX_URL="https://codeload.github.com/webmproject/libvpx/tar.gz/refs/tags/v${VPX_VERSION}"
CACHE="$ROOT/target/media"
ARCHIVE="$CACHE/ffmpeg-${VERSION}.tar.xz"
SOURCE="$CACHE/ffmpeg-${VERSION}"
OUTPUT="$CACHE/bin"
NOTICES="$CACHE/FFmpegLicenses"
FLAGS=(--arch=arm64 --target-os=darwin --disable-autodetect --disable-gpl --disable-nonfree
       --disable-version3 --disable-shared --enable-static --disable-network --disable-doc
       --disable-debug --disable-ffplay --disable-sdl2 --enable-videotoolbox --enable-audiotoolbox
       --enable-zlib --enable-libvpx --enable-libass --pkg-config-flags=--static --extra-libs=-lc++
       --cc=clang --extra-cflags=-mmacosx-version-min=26.0 --extra-ldflags=-mmacosx-version-min=26.0)
if [[ "$(uname -s)" != Darwin || "$(uname -m)" != arm64 ]]; then
    printf '%s\n' 'The bundled media tools require Apple Silicon macOS and Xcode.' >&2
    exit 1
fi
mkdir -p "$CACHE"
CAPTION_LIBS="$CACHE/caption-libs"
"$ROOT/scripts/build-caption-libs.sh" "$CAPTION_LIBS"
VPX_ARCHIVE="$CAPTION_LIBS/libvpx-${VPX_VERSION}.tar.gz"
VPX_SRC="$CAPTION_LIBS/libvpx-${VPX_VERSION}"
if [[ ! -f "$VPX_ARCHIVE" ]]; then
    curl --fail --location --proto '=https' --tlsv1.2 "$VPX_URL" -o "$VPX_ARCHIVE.part"
    mv "$VPX_ARCHIVE.part" "$VPX_ARCHIVE"
fi
printf '%s  %s\n' "$VPX_SHA256" "$VPX_ARCHIVE" | shasum -a 256 -c -
if [[ ! -f "$CAPTION_LIBS/install/lib/pkgconfig/vpx.pc" || ! -f "$CAPTION_LIBS/install/libvpx-LICENSE.txt" ]]; then
    rm -rf "$VPX_SRC" && mkdir -p "$VPX_SRC"
    tar -xzf "$VPX_ARCHIVE" -C "$VPX_SRC" --strip-components=1
    (cd "$VPX_SRC" && CFLAGS="-mmacosx-version-min=26.0" CXXFLAGS="-mmacosx-version-min=26.0" \
        ./configure --target=arm64-darwin23-gcc --prefix="$CAPTION_LIBS/install" \
        --disable-shared --enable-static --disable-examples --disable-tools \
        --disable-docs --disable-unit-tests --enable-vp9-highbitdepth && \
        make -j "$(sysctl -n hw.logicalcpu)" && make install)
    cp "$VPX_SRC/LICENSE" "$CAPTION_LIBS/install/libvpx-LICENSE.txt"
fi
export PKG_CONFIG_LIBDIR="$CAPTION_LIBS/install/lib/pkgconfig"
unset PKG_CONFIG_PATH
if [[ ! -f "$ARCHIVE" ]]; then
    curl --fail --location --proto '=https' --tlsv1.2 "$URL" -o "$ARCHIVE.part"
    mv "$ARCHIVE.part" "$ARCHIVE"
fi
printf '%s  %s\n' "$SHA256" "$ARCHIVE" | shasum -a 256 -c -
BUILD_KEY="$(printf '%s\n' "$SHA256" "${FLAGS[@]}" "$(xcrun clang --version)" | shasum -a 256 | cut -d ' ' -f 1)"
if [[ ! -f "$SOURCE/.ugli-build-key" || "$(cat "$SOURCE/.ugli-build-key")" != "$BUILD_KEY" ]]; then
    rm -rf "$SOURCE"
    tar -xJf "$ARCHIVE" -C "$CACHE"
    (cd "$SOURCE" && ./configure "${FLAGS[@]}" && make -j "$(sysctl -n hw.logicalcpu)" ffmpeg ffprobe)
    printf '%s\n' "$BUILD_KEY" > "$SOURCE/.ugli-build-key"
fi
# Always restore resources from the verified build cache after clean checkouts.
mkdir -p "$OUTPUT" "$NOTICES"
install -m 755 "$SOURCE/ffmpeg" "$OUTPUT/ffmpeg"
install -m 755 "$SOURCE/ffprobe" "$OUTPUT/ffprobe"
cp "$SOURCE/COPYING.LGPLv2.1" "$NOTICES/"
cp "$CAPTION_LIBS/fribidi/COPYING" "$NOTICES/FriBidi-LICENSE.txt"
cp "$CAPTION_LIBS/libass/COPYING" "$NOTICES/libass-LICENSE.txt"
cp "$CAPTION_LIBS/harfbuzz/COPYING" "$NOTICES/HarfBuzz-LICENSE.txt"
cp "$CAPTION_LIBS/freetype/docs/FTL.TXT" "$NOTICES/FreeType-LICENSE.txt"
cp "$CAPTION_LIBS/install/libvpx-LICENSE.txt" "$NOTICES/libvpx-LICENSE.txt"
cp "$SOURCE/LICENSE.md" "$NOTICES/FFmpeg-LICENSE.md"
cp "$ARCHIVE" "$NOTICES/"
mkdir -p "$NOTICES/sources"
cp "$CAPTION_LIBS/"{libass,harfbuzz,fribidi,freetype}.tar.gz "$VPX_ARCHIVE" "$NOTICES/sources/"
cp "$ROOT/scripts/build-caption-libs.sh" "$NOTICES/sources/"
cat > "$NOTICES/NOTICE.txt" <<NOTICE
Ugli includes FFmpeg and ffprobe ${VERSION}, Copyright (c) the FFmpeg developers.
These separate executable programs use FFmpeg libraries under the GNU Lesser
General Public License version 2.1 or later. They are not linked into Ugli.

The exact, unmodified corresponding source is included alongside this notice as
ffmpeg-${VERSION}.tar.xz. COPYING.LGPLv2.1 contains the license; FFmpeg-LICENSE.md
describes upstream licensing. Build commands are in BUILD.txt. You may rebuild
and replace these executables under the applicable license terms.

Upstream: https://ffmpeg.org/
Source: ${URL}
Source SHA-256: ${SHA256}
Optional subtitle rendering uses static libass, FriBidi, HarfBuzz and FreeType.
Pinned sources and build options are in scripts/build-caption-libs.sh.
External autodetection is disabled.
NOTICE
{
    printf 'Source: %s\nSHA-256: %s\n\n' "$URL" "$SHA256"
    printf './configure'; printf ' %q' "${FLAGS[@]}"; printf '\nmake -j 4 ffmpeg ffprobe\n\n'
    xcrun clang --version
    printf '\nFinal signed executable SHA-256 checksums are in SHA256SUMS.\n'
} > "$NOTICES/BUILD.txt"
# Assert configuration and binary architecture before declaring this build usable.
"$OUTPUT/ffmpeg" -L > "$CACHE/license-check.txt" 2>&1
if ! tr '\n' ' ' < "$CACHE/license-check.txt" | grep -q 'GNU Lesser General Public License'; then
    printf '%s\n' 'Unexpected FFmpeg license; refusing this build.' >&2; exit 1
fi
for tool in ffmpeg ffprobe; do
    [[ "$(lipo -archs "$OUTPUT/$tool")" == arm64 ]]
    "$OUTPUT/$tool" -version | sed -n '1p'
    # Only Apple system frameworks/libraries are permitted at runtime.
    otool -L "$OUTPUT/$tool" | tail -n +2 | awk '{print $1}' | while read -r dependency; do
        case "$dependency" in /usr/lib/*|/System/Library/*) ;; *) printf 'Unexpected dependency: %s\n' "$dependency" >&2; exit 1 ;; esac
    done
    codesign --force --sign - --timestamp=none "$OUTPUT/$tool"
done
# Checksums describe the final signed executable bytes shipped in Resources/bin.
(cd "$OUTPUT" && shasum -a 256 ffmpeg ffprobe) > "$NOTICES/SHA256SUMS"
printf 'Bundled media tools and source: %s\n' "$OUTPUT"
