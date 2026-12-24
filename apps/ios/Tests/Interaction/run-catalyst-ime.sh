#!/bin/sh
set -eu
cd "$(dirname "$0")/../.."
bin="$(mktemp -t gdesk-input-ime)"
trap 'rm -f "$bin"' EXIT HUP INT TERM
sdk="$(xcrun --sdk macosx --show-sdk-path)"
if [ -n "${IOS_SUPPORT_SDK:-}" ]; then sdk="$IOS_SUPPORT_SDK"; fi
target="$(uname -m)-apple-ios17.0-macabi"
xcrun swiftc -D GDESK_IME_CATALYST_TEST -swift-version 5 -sdk "$sdk" -target "$target" \
  -Fsystem "$sdk/System/iOSSupport/System/Library/Frameworks" -I "$sdk/System/iOSSupport/usr/lib/swift" \
  -L "$sdk/System/iOSSupport/usr/lib" GDesk/Interaction/NativeIME.swift \
  Tests/Interaction/CatalystIMEHostTests.swift -o "$bin"
"$bin"
