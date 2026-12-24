#!/bin/bash
set -eo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
root="$(cd "$here/../../.." && pwd)"
cd "$root"
if [[ $(uname -s) != Darwin ]]; then
  echo "Host Swift/C ABI probe requires macOS (Rust unit tests can run separately)." >&2
  exit 69
fi
export MACOSX_DEPLOYMENT_TARGET="${MACOSX_DEPLOYMENT_TARGET:-$(sw_vers -productVersion | cut -d . -f 1,2)}"
cargo build --locked --offline -p gdesk-ios-bridge
target="${CARGO_TARGET_DIR:-$root/target}"
case "$target" in /*) ;; *) target="$root/$target";; esac
tmp="$(mktemp -d "${TMPDIR:-/tmp}/gdesk-swift-ffi.XXXXXXXX")"
# Build outside Xcode with the same C import and callback signature; no SDK substitution.
xcrun --sdk macosx swiftc -module-cache-path "$tmp/modules" \
  -import-objc-header "$root/apps/ios/bridge/include/GDeskMobile.h" \
  "$root/apps/ios/GDesk/Platform/Transport.swift" "$here/swift/TransportInterop.swift" \
  "$target/debug/libgdesk_ios_bridge.a" -framework Security \
  -framework CoreFoundation -liconv -o "$tmp/transport-interop"
"$tmp/transport-interop"
