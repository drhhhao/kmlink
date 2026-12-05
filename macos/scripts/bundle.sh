#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
SKIP_UI_BUILD=0

for arg in "$@"; do
    case "$arg" in
        --skip-ui-build) SKIP_UI_BUILD=1 ;;
    esac
done

# Locate shared React frontend directory (supports both monorepo kmlink/macos + kmlink/ui and standalone copies)
UI_DIR="${UI_DIR:-}"
if [ -z "$UI_DIR" ]; then
    if [ -d "$ROOT/../ui" ]; then
        UI_DIR="$(cd "$ROOT/../ui" && pwd)"
    elif [ -d "$ROOT/ui" ]; then
        UI_DIR="$(cd "$ROOT/ui" && pwd)"
    fi
fi

WEB_DIST=""
cd "$ROOT"

if [ -n "$UI_DIR" ] && [ -f "$UI_DIR/package.json" ] && [ "$SKIP_UI_BUILD" -eq 0 ]; then
    if command -v npm >/dev/null 2>&1; then
        echo "[1/4] Building shared React frontend ($UI_DIR/dist)..."
        if [ ! -d "$UI_DIR/node_modules" ]; then
            npm --prefix "$UI_DIR" ci
        fi
        npm --prefix "$UI_DIR" run build
    elif [ -f "$UI_DIR/dist/index.html" ]; then
        echo "[1/4] npm not found; reusing prebuilt frontend ($UI_DIR/dist)..."
    else
        echo "Error: 未检测到 npm 且缺少预构建的 $UI_DIR/dist/index.html。请安装 Node.js 或先在构建机执行 npm --prefix ui run build。" >&2
        exit 1
    fi
else
    echo "[1/4] Using prebuilt shared frontend..."
fi

if [ -n "$UI_DIR" ] && [ -f "$UI_DIR/dist/index.html" ]; then
    WEB_DIST="$UI_DIR/dist"
elif [ -f "$ROOT/Resources/web/index.html" ]; then
    WEB_DIST="$ROOT/Resources/web"
else
    echo "Error: 未找到共享前端产物 index.html（已检查 ../ui/dist、./ui/dist、./Resources/web）。" >&2
    exit 1
fi

echo "[2/4] Building KMLink (release)..."
swift build -c release

BIN_DIR="$(swift build -c release --show-bin-path)"
BIN="$BIN_DIR/KMLink"
APP="$ROOT/dist/KMLink.app"

echo "[3/4] Assembling $APP..."
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources/web"
cp "$BIN" "$APP/Contents/MacOS/KMLink"
chmod +x "$APP/Contents/MacOS/KMLink"
cp -R "$WEB_DIST/." "$APP/Contents/Resources/web/"
if [ -f "$ROOT/Resources/AppIcon.icns" ]; then
    cp "$ROOT/Resources/AppIcon.icns" "$APP/Contents/Resources/AppIcon.icns"
fi

cat > "$APP/Contents/Info.plist" << 'EOF'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleDevelopmentRegion</key>
    <string>zh_CN</string>
    <key>CFBundleExecutable</key>
    <string>KMLink</string>
    <key>CFBundleIconFile</key>
    <string>AppIcon</string>
    <key>CFBundleIdentifier</key>
    <string>com.kmlink.macos</string>
    <key>CFBundleInfoDictionaryVersion</key>
    <string>6.0</string>
    <key>CFBundleName</key>
    <string>KMLink</string>
    <key>CFBundleDisplayName</key>
    <string>KMLink</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleShortVersionString</key>
    <string>0.2.4</string>
    <key>CFBundleVersion</key>
    <string>0.2.4</string>
    <key>LSMinimumSystemVersion</key>
    <string>13.0</string>
    <key>LSUIElement</key>
    <true/>
    <key>NSHighResolutionCapable</key>
    <true/>
    <key>NSAudioCaptureUsageDescription</key>
    <string>kmlink 需要采集系统音频以实现两台电脑间的实时声音互通。</string>
    <key>NSLocalNetworkUsageDescription</key>
    <string>kmlink 需要在局域网内连接你的其他电脑以同步键鼠、剪贴板、文件与声音。</string>
</dict>
</plist>
EOF

echo "[4/4] Signing bundle (ad-hoc)..."
codesign --force --deep --sign - "$APP"

echo "Done: $APP"
