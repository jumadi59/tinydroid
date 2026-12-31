#!/bin/bash
# angle.sh [out-dir] [--universal]: fetch prebuilt ANGLE (Metal backend: libEGL.dylib + libGLESv2.dylib)
# for macOS into ~/tinydroid-tools/angle (or out-dir) and normalize @loader_path install names.
set -euo pipefail
TAG="chromium-7151_rev2"
OUT=""
ARCH=$(uname -m)
for arg in "$@"; do
    case "$arg" in
        --universal) ARCH="universal" ;;
        --arm64) ARCH="arm64" ;;
        --x64|--x86_64) ARCH="x64" ;;
        *) OUT="$arg" ;;
    esac
done
case "$ARCH" in
    arm64) ASSET="angle-macos-arm64.tar.gz" ;;
    x86_64|x64) ASSET="angle-macos-x64.tar.gz" ;;
    universal) ASSET="angle-macos-universal.tar.gz" ;;
    *) echo "unsupported arch: $ARCH"; exit 1 ;;
esac
OUT=${OUT:-${TOOLS:-$HOME/tinydroid-tools}/angle}
URL="https://github.com/kivy/angle-builder/releases/download/${TAG}/${ASSET}"
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
echo "Fetching ANGLE (${TAG}, ${ARCH}) -> ${OUT}"
curl -fsSL -o "$TMP/angle.tar.gz" "$URL"
tar -xzf "$TMP/angle.tar.gz" -C "$TMP"
mkdir -p "$OUT"
cp "$TMP/libEGL.dylib" "$TMP/libGLESv2.dylib" "$OUT/"
[ -f "$TMP/LICENSE" ] && cp "$TMP/LICENSE" "$OUT/LICENSE"
chmod 755 "$OUT/libEGL.dylib" "$OUT/libGLESv2.dylib"
# Rewrite install names to @loader_path so dlopen() works from any directory without DYLD_LIBRARY_PATH
install_name_tool -id "@loader_path/libGLESv2.dylib" "$OUT/libGLESv2.dylib"
install_name_tool -id "@loader_path/libEGL.dylib" "$OUT/libEGL.dylib"
for ref in $(otool -L "$OUT/libEGL.dylib" | awk '/libGLESv2\.dylib/ { print $1 }'); do
    if [ "$ref" != "@loader_path/libGLESv2.dylib" ]; then
        install_name_tool -change "$ref" "@loader_path/libGLESv2.dylib" "$OUT/libEGL.dylib"
    fi
done
codesign --force --sign - "$OUT/libGLESv2.dylib" "$OUT/libEGL.dylib" 2>/dev/null || true
echo "Installed ANGLE Metal libraries in $OUT:"
file "$OUT/libEGL.dylib" "$OUT/libGLESv2.dylib"
otool -L "$OUT/libEGL.dylib"
