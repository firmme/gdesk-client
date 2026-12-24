#!/bin/sh
# Offline host sanity pass; DOES NOT compile for or boot an iOS Simulator.
set -eu
IOS="$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)"
SDK="${GDESK_CATALYST_SDK:-/Library/Developer/CommandLineTools/SDKs/MacOSX26.5.sdk}"
TMP="$(mktemp -d "${TMPDIR:-/tmp}/gdesk-catalyst.XXXXXXXX")"
trap 'rm -rf "$TMP"' EXIT
test -d "$SDK/System/iOSSupport/System/Library/Frameworks" || { echo "Mac Catalyst 26.5 SDK not installed; select another compatible SDK with GDESK_CATALYST_SDK."; exit 2; }
ARCH=$(uname -m)
swiftc -typecheck -swift-version 5 -module-name GDesk -target "$ARCH-apple-ios17.0-macabi" \
  -sdk "$SDK" -Fsystem "$SDK/System/iOSSupport/System/Library/Frameworks" \
  -I "$SDK/System/iOSSupport/usr/include" -I "$SDK/System/iOSSupport/usr/lib/swift" \
  -module-cache-path "$TMP/module-cache" -import-objc-header "$IOS/bridge/include/GDeskMobile.h" \
  "$IOS"/GDesk/App/*.swift "$IOS"/GDesk/SessionUI/*.swift "$IOS"/GDesk/Platform/*.swift \
  "$IOS"/GDesk/Interaction/*.swift "$IOS"/GDesk/Media/*.swift "$IOS"/GDesk/Tools/*/*.swift
echo "PASS Swift typecheck against Apple Catalyst SDK (not iOS build or E2E)"
