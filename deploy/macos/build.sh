#!/bin/bash
set -euo pipefail
cd "$(dirname "$0")/../.."
export MACOSX_DEPLOYMENT_TARGET=14.0
signing_identity=489423F80AAFE25506C67570AD2D6087FF1FA930
if ! security find-identity -v -p codesigning | grep -Fi "$signing_identity" >/dev/null; then
    echo "GDesk release signing identity not available in this Mac keychain; no ad-hoc release will be built." >&2
    exit 1
fi
if command -v brew >/dev/null && brew --prefix --installed opus >/dev/null 2>&1; then
    export OPUS_LIB_DIR="$(brew --prefix opus)"
fi
cargo build --locked --release -p gdesk-desktop
app=dist/GDesk.app
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
install -m644 apps/desktop/assets/gdesk.icns "$app/Contents/Resources/GDesk.icns"
install -m755 "${CARGO_TARGET_DIR:-target}/release/gdesk-desktop" "$app/Contents/MacOS/GDesk"
version=$(awk -F'"' '/^version *=/{print $2;exit}' apps/desktop/Cargo.toml)
cat >"$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key><string>GDesk</string>
    <key>CFBundleDisplayName</key><string>GDesk</string>
    <key>CFBundleIconFile</key><string>GDesk.icns</string>
    <key>CFBundleExecutable</key><string>GDesk</string>
    <key>CFBundleIdentifier</key><string>fun.gblg.udphole</string>
    <key>CFBundlePackageType</key><string>APPL</string>
    <key>CFBundleShortVersionString</key><string>$version</string>
    <key>CFBundleVersion</key><string>$version</string>
    <key>LSMinimumSystemVersion</key><string>$MACOSX_DEPLOYMENT_TARGET</string>
    <key>NSHighResolutionCapable</key><true/>
    <key>NSScreenCaptureUsageDescription</key><string>在您允许远程桌面连接后共享所选显示器。</string>
    <key>NSAudioCaptureUsageDescription</key><string>远程桌面启用声音时共享系统音频。</string>
    <key>NSLocalNetworkUsageDescription</key><string>与已授权的局域网设备建立直连。</string>
</dict>
</plist>
PLIST
plutil -lint "$app/Contents/Info.plist"
codesign --force --sign "$signing_identity" "$app"
codesign --verify --strict --deep "$app"
echo "已生成 $app"
arch=$(uname -m)
case "$arch" in
    arm64) ;;
    x86_64) arch=x64 ;;
    *) echo "Unsupported CPU: $arch" >&2; exit 1 ;;
esac
ditto -c -k --norsrc --noextattr --keepParent "$app" "dist/GDesk-macOS-$arch.zip"
