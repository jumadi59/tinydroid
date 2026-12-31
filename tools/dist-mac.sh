#!/bin/bash
# dist-mac.sh <image dir> <out.dmg> [--universal]: build a ready-to-distribute macOS .dmg package
# (Tinydroid.app + ANGLE Metal Frameworks + pre-warmed platform indexes) and place
# openjdk-classes-src.tar.gz beside it for GPLv2 compliance, matching tools/dist.sh and tools/dist-win.sh.
#
# Optional env vars:
#   CODESIGN_ID             Developer ID Application identity (default: ad-hoc "-")
#   NOTARY_PROFILE          xcrun notarytool keychain profile for notarization + stapling
#   TINYDROID_ANGLE         dir with libEGL.dylib + libGLESv2.dylib, or "none"
#   TINYDROID_SKIP_PREWARM  set to 1 to skip running target/quick/tinydroid for index pre-warming
set -euo pipefail
R=$(cd "$(dirname "$0")/.." && pwd)
cd "$R"
UNI=0
ARGS=()
for arg in "$@"; do
    case "$arg" in
        --universal) UNI=1 ;;
        *) ARGS+=("$arg") ;;
    esac
done
I=$(python3 -c 'import os,sys; print(os.path.realpath(sys.argv[1]))' "${ARGS[0]:-image}")
VER=$(sed -n 's/^version *= *"\([^"]*\)".*/\1/p' host/Cargo.toml | head -n 1)
ARCH=$([ "$UNI" = 1 ] && echo universal || uname -m)
O=$(python3 -c 'import os,sys; print(os.path.abspath(sys.argv[1]))' "${ARGS[1]:-target/tinydroid-v${VER}-macos-${ARCH}.dmg}")
mkdir -p "$(dirname "$O")"

# GPLv2 source archive beside the DMG + full locale table check
bash tools/licences.sh "$I" "$(dirname "$O")"
python3 -B tools/mkimage.py --world "$I"

# Embed version-specific Java/ICU payload (host/src/own.rs)
rm -rf target/own target/own.zip
I18N=apex/com.android.i18n/etc/icu
mkdir -p target/own/system/framework target/own/system/app "target/own/$I18N"
cp target/tinydroid.dex target/own/system/framework/
cp target/home.apk target/own/system/app/
cp java/icu/translit66l.dat "target/own/$I18N/"
(cd target/own && zip -q -9 ../own.zip system/framework/tinydroid.dex system/app/home.apk "$I18N/translit66l.dat")
export TINYDROID_OWN="$R/target/own.zip"

REMAP="--remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}/registry/src=/cargo"
if [ "$UNI" = 1 ]; then
    cargo build --release -p tinydroid --no-default-features --target aarch64-apple-darwin \
        --config "target.aarch64-apple-darwin.rustflags=['$REMAP']"
    cargo build --release -p tinydroid --no-default-features --target x86_64-apple-darwin \
        --config "target.x86_64-apple-darwin.rustflags=['$REMAP']"
    export TINYDROID_BIN="$R/target/aarch64-apple-darwin/release/tinydroid"
    export TINYDROID_BIN_X64="$R/target/x86_64-apple-darwin/release/tinydroid"
else
    HOST_TRIPLE=$(rustc -vV | awk '/^host:/ { print $2 }')
    cargo build --release -p tinydroid --no-default-features \
        --config "target.${HOST_TRIPLE}.rustflags=['$REMAP']"
    export TINYDROID_BIN="$R/target/release/tinydroid"
fi

T=$(mktemp -d)
trap 'rm -rf "$T"' EXIT
IMG="$T/image"
cp -a "$I" "$IMG"
cp target/tinydroid.dex "$IMG/system/framework/"
mkdir -p "$IMG/system/app"
cp target/home.apk "$IMG/system/app/"
cp java/icu/translit66l.dat "$IMG/$I18N/"
python3 -B tools/words.py "$IMG"
python3 -B tools/arrange.py "$IMG"

# Pre-warm class and method-fact indexes for fast first boot
if [ "${TINYDROID_SKIP_PREWARM:-0}" != 1 ]; then
    cargo build --profile quick -p tinydroid
    target/quick/tinydroid --sys "$IMG" --data "$T/storage" --no-adb --script "wait 12000" > "$T/log" 2>&1 || { tail -10 "$T/log"; exit 1; }
    for x in classes facts; do
        rm -f "$IMG/system/framework/$x-"*.idx
        IDX=$(ls -S "$T/storage/data/cache/$x-"*.idx 2>/dev/null | head -n 1 || true)
        [ -n "$IDX" ] && mv "$IDX" "$IMG/system/framework/"
    done
    mkdir -p "$IMG/system/etc/apps"
    mv "$T/storage/data/system/apps/system-app-home.apk."{txt,png} "$IMG/system/etc/apps/" 2>/dev/null || true
fi

APP="$T/Tinydroid.app"
bash tools/mac/bundle.sh "$IMG" "$APP"
bash tools/mac/dmg.sh "$APP" "$O"
