#!/bin/bash
# Build private static text-rendering libraries. No host font provider is linked.
set -eo pipefail
root="$1"
mkdir -p "$root"
cd "$root"
if [[ ! -x tools/bin/meson ]]; then
  python3 -m venv tools
  tools/bin/pip install meson==1.7.2 ninja==1.11.1.4
fi
export PATH="$PWD/tools/bin:$PATH" PKG_CONFIG_LIBDIR="$PWD/install/lib/pkgconfig" MACOSX_DEPLOYMENT_TARGET=26.0
unset PKG_CONFIG_PATH
build() {
  local lib="$1" upstream="$2" tag="$3" digest="$4"; shift 4
  if [[ ! -f "$lib.tar.gz" ]]; then
    curl --fail --location --retry 2 --proto '=https' "https://codeload.github.com/$upstream/tar.gz/refs/tags/$tag" -o "$lib.tar.gz.part"
    mv "$lib.tar.gz.part" "$lib.tar.gz"
  fi
  printf '%s  %s\n' "$digest" "$lib.tar.gz" | shasum -a 256 -c -
  if [[ ! -d "$lib" ]]; then mkdir "$lib"; tar -xzf "$lib.tar.gz" -C "$lib" --strip-components=1; fi
  meson setup "build-$lib" "$lib" --prefix="$PWD/install" --libdir=lib --default-library=static --buildtype=release --wrap-mode=nofallback -Dauto_features=disabled "$@"
  meson compile -C "build-$lib" -j 8
  meson install -C "build-$lib"
}
build freetype freetype/freetype VER-2-13-3 bc5c898e4756d373e0d991bab053036c5eb2aa7c0d5c67e8662ddc6da40c4103
build fribidi fribidi/fribidi v1.0.16 5a1d187a33daa58fcee2ad77f0eb9d136dd6fa4096239199ba31e850d397e8a8 -Ddocs=false -Dtests=false -Dbin=false
build harfbuzz harfbuzz/harfbuzz 10.4.0 0d25a3f74af4e8744700ac19050af5a80ae330378a5802a5cd71e523bb6fda1f -Dtests=disabled
build libass libass/libass 0.17.3 26fbfb7a7bd3e6d5c713f8a65a12b36084d1dde6efaed8a9996489054c4aeca0 -Drequire-system-font-provider=false
