#!/usr/bin/env bash
set -euo pipefail

# Package a signed macOS KMLink.app bundle into a compressed drag-to-Applications .dmg installer.
# Usage: ./scripts/dmg.sh [app_path] [output_dmg_path]

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
APP="${1:-$ROOT/dist/KMLink.app}"

if [ ! -d "$APP" ] || [ ! -f "$APP/Contents/Info.plist" ]; then
    echo "Error: 未找到有效的 macOS 应用包：$APP" >&2
    exit 1
fi

VER="$(/usr/libexec/PlistBuddy -c 'Print :CFBundleShortVersionString' "$APP/Contents/Info.plist")"
OUT="${2:-$ROOT/dist/kmlink-v${VER}-macos-arm64.dmg}"
VOL_NAME="KMLink ${VER}"

mkdir -p "$(dirname "$OUT")"
rm -f "$OUT"

TMP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/kmlink-dmg.XXXXXX")"
STAGE="$TMP_DIR/stage"
RW_DMG="$TMP_DIR/rw.dmg"
MOUNT_DIR="$TMP_DIR/mnt"
ATTACHED_DEV=""

cleanup() {
    if [ -n "$ATTACHED_DEV" ]; then
        hdiutil detach "$ATTACHED_DEV" -quiet >/dev/null 2>&1 || hdiutil detach "$ATTACHED_DEV" -force -quiet >/dev/null 2>&1 || true
    fi
    rm -rf "$TMP_DIR"
}
trap cleanup EXIT

mkdir -p "$STAGE" "$MOUNT_DIR"
ditto "$APP" "$STAGE/KMLink.app"
ln -s /Applications "$STAGE/Applications"

ICON_SRC="$APP/Contents/Resources/AppIcon.icns"
if [ -f "$ICON_SRC" ] && command -v SetFile >/dev/null 2>&1; then
    cp "$ICON_SRC" "$STAGE/.VolumeIcon.icns"
    hdiutil create \
        -volname "$VOL_NAME" \
        -srcfolder "$STAGE" \
        -fs HFS+ \
        -fsargs "-c c=64,a=16,e=16" \
        -format UDRW \
        -ov "$RW_DMG" >/dev/null

    ATTACHED_DEV="$(hdiutil attach -readwrite -noverify -noautoopen -nobrowse -mountpoint "$MOUNT_DIR" "$RW_DMG" | awk '/^\/dev\// {print $1; exit}')"
    if [ -n "$ATTACHED_DEV" ]; then
        SetFile -a C "$MOUNT_DIR" || true
        sync
        hdiutil detach "$ATTACHED_DEV" -quiet || hdiutil detach "$ATTACHED_DEV" -force -quiet
        ATTACHED_DEV=""
    fi

    hdiutil convert "$RW_DMG" -format UDZO -imagekey zlib-level=9 -ov -o "$OUT" >/dev/null
else
    hdiutil create \
        -volname "$VOL_NAME" \
        -srcfolder "$STAGE" \
        -fs HFS+ \
        -format UDZO \
        -imagekey zlib-level=9 \
        -ov "$OUT" >/dev/null
fi

echo "Done: $OUT"
