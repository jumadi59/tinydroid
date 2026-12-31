#!/bin/bash
# bundle.sh [image-dir] [out.app]: package a built macOS Tinydroid binary into a Tinydroid.app bundle
# with Info.plist, High-DPI support, URL scheme registration, bundled ANGLE Metal Frameworks,
# Hardened Runtime entitlements (MAP_JIT), and ad-hoc or Developer ID code signing.
#
# Optional env vars:
#   TINYDROID_BIN       path to built binary (default: target/release/tinydroid)
#   TINYDROID_BIN_X64   second arch binary to combine via lipo into a universal2 binary
#   TINYDROID_ANGLE     dir with libEGL.dylib + libGLESv2.dylib, or "none" to omit (default: ~/tinydroid-tools/angle)
#   CODESIGN_ID         Developer ID Application identity (default: "-" ad-hoc signing)
set -euo pipefail
R=$(cd "$(dirname "$0")/../.." && pwd)
IMG=${1:-$R/image}
OUT=${2:-$R/target/Tinydroid.app}
BIN=${TINYDROID_BIN:-$R/target/release/tinydroid}
ENT="$R/tools/mac/entitlements.plist"
[ -x "$BIN" ] || { echo "missing binary: $BIN (build with: cargo build --release -p tinydroid --no-default-features)"; exit 1; }
[ -d "$IMG/system" ] || { echo "missing system image: $IMG"; exit 1; }
VER=$(sed -n 's/^version *= *"\([^"]*\)".*/\1/p' "$R/host/Cargo.toml" | head -n 1)
VER=${VER:-0.1.0}
rm -rf "$OUT"
mkdir -p "$OUT/Contents/MacOS" "$OUT/Contents/Frameworks" "$OUT/Contents/Resources"
if [ -n "${TINYDROID_BIN_X64:-}" ] && [ -x "$TINYDROID_BIN_X64" ]; then
    lipo -create "$BIN" "$TINYDROID_BIN_X64" -output "$OUT/Contents/MacOS/tinydroid"
else
    cp "$BIN" "$OUT/Contents/MacOS/tinydroid"
fi
chmod 755 "$OUT/Contents/MacOS/tinydroid"
cp -R "$IMG" "$OUT/Contents/Resources/image"
cp "$R/LICENSE" "$R/NOTICE" "$R/README.md" "$OUT/Contents/Resources/"
python3 -B "$R/tools/mac/icon.py" "$OUT/Contents/Resources/Tinydroid.icns"

ANGLE_DIR=${TINYDROID_ANGLE:-${TOOLS:-$HOME/tinydroid-tools}/angle}
SIGN_ID=${CODESIGN_ID:--}
SIGN_ARGS=(--force --sign "$SIGN_ID")
if [ "$SIGN_ID" != "-" ]; then
    SIGN_ARGS+=(--options runtime --timestamp)
fi

if [ "$ANGLE_DIR" != "none" ] && [ -f "$ANGLE_DIR/libEGL.dylib" ] && [ -f "$ANGLE_DIR/libGLESv2.dylib" ]; then
    cp "$ANGLE_DIR/libEGL.dylib" "$ANGLE_DIR/libGLESv2.dylib" "$OUT/Contents/Frameworks/"
    [ -f "$ANGLE_DIR/LICENSE" ] && cp "$ANGLE_DIR/LICENSE" "$OUT/Contents/Resources/ANGLE-LICENSE.txt"
    chmod 755 "$OUT/Contents/Frameworks/libEGL.dylib" "$OUT/Contents/Frameworks/libGLESv2.dylib"
    install_name_tool -id "@loader_path/libGLESv2.dylib" "$OUT/Contents/Frameworks/libGLESv2.dylib" 2>/dev/null || true
    install_name_tool -id "@loader_path/libEGL.dylib" "$OUT/Contents/Frameworks/libEGL.dylib" 2>/dev/null || true
    for ref in $(otool -L "$OUT/Contents/Frameworks/libEGL.dylib" | awk '/libGLESv2\.dylib/ { print $1 }'); do
        [ "$ref" = "@loader_path/libGLESv2.dylib" ] || install_name_tool -change "$ref" "@loader_path/libGLESv2.dylib" "$OUT/Contents/Frameworks/libEGL.dylib" 2>/dev/null || true
    done
    codesign "${SIGN_ARGS[@]}" "$OUT/Contents/Frameworks/libGLESv2.dylib" "$OUT/Contents/Frameworks/libEGL.dylib"
fi

cat > "$OUT/Contents/Info.plist" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleDevelopmentRegion</key><string>en</string>
    <key>CFBundleExecutable</key><string>tinydroid</string>
    <key>CFBundleIconFile</key><string>Tinydroid</string>
    <key>CFBundleIdentifier</key><string>id.tinydroid.host</string>
    <key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
    <key>CFBundleName</key><string>Tinydroid</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleShortVersionString</key><string>${VER}</string>
    <key>CFBundleVersion</key><string>${VER}</string>
    <key>LSMinimumSystemVersion</key><string>13.0</string>
    <key>NSHighResolutionCapable</key><true/>
    <key>NSPrincipalClass</key><string>NSApplication</string>
    <key>CFBundleURLTypes</key>
    <array>
        <dict>
            <key>CFBundleURLName</key><string>Tinydroid Return Link</string>
            <key>CFBundleURLSchemes</key>
            <array>
                <string>tinydroid</string>
            </array>
        </dict>
    </array>
</dict>
</plist>
EOF

# Sign the executable and bundle with MAP_JIT + unsigned executable memory entitlements
codesign "${SIGN_ARGS[@]}" --entitlements "$ENT" "$OUT/Contents/MacOS/tinydroid"
codesign "${SIGN_ARGS[@]}" --entitlements "$ENT" "$OUT"
echo "Built and signed ($SIGN_ID) $OUT"
