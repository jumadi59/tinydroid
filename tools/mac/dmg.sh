#!/bin/bash
# dmg.sh [Tinydroid.app] [out.dmg]: create a compressed, drag-to-Applications macOS .dmg disk image
# with Tinydroid's launcher icon (.VolumeIcon.icns), custom Finder layout & drag-arrow background.
#
# Optional env vars:
#   CODESIGN_ID       Developer ID Application identity to sign the DMG
#   NOTARY_PROFILE    xcrun notarytool keychain profile name for Apple notarization + stapling
#   DMG_NO_FINDER     set to 1 to skip optional Finder AppleScript window layout (e.g. headless CI)
set -euo pipefail
R=$(cd "$(dirname "$0")/../.." && pwd)
APP=${1:-$R/target/Tinydroid.app}
VER=$(sed -n 's/^version *= *"\([^"]*\)".*/\1/p' "$R/host/Cargo.toml" | head -n 1)
VER=${VER:-0.1.0}
ARCH=$(uname -m)
if [ -x "$APP/Contents/MacOS/tinydroid" ] && lipo -info "$APP/Contents/MacOS/tinydroid" 2>/dev/null | grep -q "arm64.*x86_64\|x86_64.*arm64"; then
    ARCH="universal"
fi
OUT=${2:-$R/target/tinydroid-v${VER}-macos-${ARCH}.dmg}
[ -d "$APP/Contents" ] || { echo "missing app bundle: $APP"; exit 1; }

WORK=$(mktemp -d)
STAGE="$WORK/src"
mkdir -p "$STAGE"
MNT=""
cleanup() {
    [ -n "$MNT" ] && hdiutil detach "$MNT" -force >/dev/null 2>&1 || true
    rm -rf "$WORK"
}
trap cleanup EXIT

cp -a "$APP" "$STAGE/Tinydroid.app"
ln -s /Applications "$STAGE/Applications"
cp "$R/LICENSE" "$R/NOTICE" "$R/README.md" "$STAGE/"
mkdir -p "$STAGE/.background"

# Generate/copy launcher icon for volume (.VolumeIcon.icns) and drag-to-Applications background
ICON="$STAGE/.VolumeIcon.icns"
BG="$STAGE/.background/bg.png"
if [ -f "$APP/Contents/Resources/Tinydroid.icns" ]; then
    cp "$APP/Contents/Resources/Tinydroid.icns" "$ICON"
    python3 -B "$R/tools/mac/icon.py" --dmg-bg "$BG"
else
    python3 -B "$R/tools/mac/icon.py" "$ICON" --dmg-bg "$BG"
fi

VOL="Tinydroid ${VER}"
RW="$WORK/rw.dmg"
mkdir -p "$(dirname "$OUT")"
rm -f "$OUT"
# Build writable image with headroom for HFS+ catalog & .DS_Store, then compress to UDZO
SIZE_MB=$(du -sm "$STAGE" | awk '{ print $1 + 48 }')
hdiutil create -volname "$VOL" -srcfolder "$STAGE" -size "${SIZE_MB}m" -ov -format UDRW -fs HFS+ "$RW" >/dev/null
MNT="$WORK/mnt"
mkdir -p "$MNT"
hdiutil attach -readwrite -noverify -noautoopen -mountpoint "$MNT" "$RW" >/dev/null

# Mark volume as having a custom .VolumeIcon.icns (SetFile comes with Xcode Command Line Tools)
SETFILE=$(command -v SetFile || xcrun -f SetFile 2>/dev/null || true)
if [ -n "$SETFILE" ] && [ -x "$SETFILE" ]; then
    "$SETFILE" -a C "$MNT"
    "$SETFILE" -a V "$MNT/.VolumeIcon.icns" "$MNT/.background" 2>/dev/null || true
fi

# Best-effort Finder window geometry & icon positions when running in a macOS GUI session
if [ "${DMG_NO_FINDER:-0}" != 1 ] && [ -z "${CI:-}" ]; then
    osascript >/dev/null 2>&1 <<OSA || true
tell application "Finder"
    set d to POSIX file "$MNT" as alias
    open d
    set w to container window of d
    set current view of w to icon view
    set toolbar visible of w to false
    set statusbar visible of w to false
    set bounds of w to {200, 120, 800, 480}
    set opts to the icon view options of w
    set arrangement of opts to not arranged
    set icon size of opts to 104
    set background picture of opts to file ".background:bg.png" of d
    set position of item "Tinydroid.app" of d to {165, 185}
    set position of item "Applications" of d to {435, 185}
    set position of item "README.md" of d to {190, 315}
    set position of item "LICENSE" of d to {300, 315}
    set position of item "NOTICE" of d to {410, 315}
    close w
    open d
    update d without registering applications
    delay 1
    close w
end tell
OSA
fi

sync
hdiutil detach "$MNT" >/dev/null
MNT=""
hdiutil convert "$RW" -format UDZO -imagekey zlib-level=9 -o "$OUT" >/dev/null

if [ -n "${CODESIGN_ID:-}" ] && [ "$CODESIGN_ID" != "-" ]; then
    codesign --force --sign "$CODESIGN_ID" --timestamp "$OUT"
fi
if [ -n "${NOTARY_PROFILE:-}" ]; then
    xcrun notarytool submit "$OUT" --keychain-profile "$NOTARY_PROFILE" --wait
    xcrun stapler staple "$OUT"
fi
hdiutil verify "$OUT"
shasum -a 256 "$OUT"
ls -lh "$OUT"
