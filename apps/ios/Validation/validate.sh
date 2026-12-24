#!/bin/bash
# Offline tests by default; target stdlibs, Xcode and one simulator runtime installed separately.
set -eo pipefail
# System Bash 3.2 treats an empty quoted array as unbound under set -u.
here="$(cd "$(dirname "$0")" && pwd)"
root="$(cd "$here/../../.." && pwd)"
app="$root/apps/ios/GDesk.xcodeproj"
cargo_dir="${CARGO_TARGET_DIR:-$root/target}"
case "$cargo_dir" in /*) ;; *) cargo_dir="$root/$cargo_dir" ;; esac
export CARGO_TARGET_DIR="$cargo_dir"
cd "$root"
usage() { echo "Usage: $0 preflight|host|sim-build|sim-test|device-archive-unsigned" >&2; exit 64; }
need_xcode() {
  if ! xcodebuild -version >/dev/null 2>&1; then
    echo "Full Xcode required. Set DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer; Command Line Tools are insufficient." >&2; exit 69
  fi
  xcodebuild -version
}
target() {
  local triple="$1"
  if ! rustup target list --installed | grep -Fxq "$triple"; then
    echo "Install the official target with: rustup target add $triple" >&2; exit 69
  fi
}
build_rust() {
  local triple="$1" mode="$2"
  local arg=()
  if [[ $mode == release ]]; then arg=(--release); fi
  target "$triple"
  if [[ "${GDESK_CARGO_ALLOW_NETWORK:-0}" == 1 ]]; then
    cargo build --locked -p gdesk-ios-bridge --target "$triple" "${arg[@]}"
  else
    cargo build --offline --locked -p gdesk-ios-bridge --target "$triple" "${arg[@]}"
  fi
  [[ -s "$cargo_dir/$triple/$mode/libgdesk_ios_bridge.a" ]] || { echo "Missing compiled static library for $triple" >&2; exit 1; }
}
xc() {
  xcodebuild -project "$app" -scheme GDesk -derivedDataPath "$derived" -disableAutomaticPackageResolution "$@" "GDESK_RUST_LIB_DIR=$rustlib"
}
owned_sims=()
cleanup_sims() {
  for id in "${owned_sims[@]}"; do
    xcrun simctl shutdown "$id" >/dev/null 2>&1 || true
    xcrun simctl delete "$id" >/dev/null 2>&1 || true
  done
}
simtest() {
  local family="$1" options type runtime id
  options="$(xcrun simctl list -j | python3 "$here/select_sim.py" "$family")"
  type="$(printf '%s\n' "$options" | sed -n '1p')"
  runtime="$(printf '%s\n' "$options" | sed -n '2p')"
  id="$(xcrun simctl create "GDesk-QA-$family-$$" "$type" "$runtime")"
  owned_sims+=("$id")
  xcrun simctl boot "$id"
  xcrun simctl bootstatus "$id" -b
  xc -configuration Debug -destination "platform=iOS Simulator,id=$id" -parallel-testing-enabled NO \
    -resultBundlePath "$out/$family.xcresult" -only-testing:GDeskTests -only-testing:GDeskUITests test
  xcrun simctl shutdown "$id"
}
case "${1:-}" in
  preflight)
    need_xcode
    for sdk in iphoneos iphonesimulator; do xcrun --sdk "$sdk" --show-sdk-version; done
    git rev-parse HEAD
    rustc -Vv
    rustup target list --installed
    for family in iPhone iPad; do xcrun simctl list -j | python3 "$here/select_sim.py" "$family"; done
    ;;
  host)
    cargo test --locked --offline -p protocol --test ios_compat
    PYTHONDONTWRITEBYTECODE=1 python3 -m unittest discover -s "$here" -p 'test_*.py'
    # Loopback FFI tests added alongside the production Rust core; no production auth or WAN.
    cargo test --locked --offline -p protocol -p gdesk-mobile-controller -p gdesk-ios-bridge --lib
    # The production Swift rule model drives an actual local TLS/QUIC
    # forwarding fixture. This test is ignored in standard Rust runs because
    # it requires a just-built Swift executable.
    sh apps/ios/Tests/Ports/verify-loopback.sh
    "$here/host_ffi.sh"
    python3 "$here/check_project.py"
    sh apps/ios/Tests/Domain/test.sh
    sh apps/ios/Tests/Interaction/run-host.sh
    sh apps/ios/Tests/Media/run.sh
    if [ -d "${GDESK_CATALYST_SDK:-/Library/Developer/CommandLineTools/SDKs/MacOSX26.5.sdk}/System/iOSSupport/System/Library/Frameworks" ]; then
      sh apps/ios/Tests/Domain/typecheck-catalyst.sh
      sh apps/ios/Tests/Interaction/run-catalyst-ime.sh
    else
      echo "SKIP host-only Catalyst typecheck / offscreen IME: compatible UIKit SDK not installed."
    fi
    ;;
  sim-build|sim-test|device-archive-unsigned)
    need_xcode
    export IPHONEOS_DEPLOYMENT_TARGET=17.0
    test -d "$app" || { echo "GDesk Xcode project is missing from this checkout" >&2; exit 69; }
    out="$(mktemp -d "${TMPDIR:-/tmp}/gdesk-ios-evidence.XXXXXXXX")"
    derived="${GDESK_DERIVED_DATA:-$out/DerivedData}"
    echo "Evidence folder: $out"
    if [[ "$1" == device-archive-unsigned ]]; then
      # Verifies the physical-device ABI. It does not sign or install on a real device.
      triple=aarch64-apple-ios
      build_rust "$triple" release; rustlib="$cargo_dir/$triple/release"
      xc -configuration Release -destination 'generic/platform=iOS' -archivePath "$out/GDesk-unsigned.xcarchive" \
        CODE_SIGNING_ALLOWED=NO CODE_SIGNING_REQUIRED=NO archive
    else
      case "$(uname -m)" in arm64) triple=aarch64-apple-ios-sim;; x86_64) triple=x86_64-apple-ios;; *) exit 69;; esac
      build_rust "$triple" debug; rustlib="$cargo_dir/$triple/debug"
      if [[ "$1" == sim-build ]]; then
        xc -configuration Debug -destination 'generic/platform=iOS Simulator' "ARCHS=$(uname -m)" ONLY_ACTIVE_ARCH=YES build
      else
        trap cleanup_sims EXIT
        trap 'exit 130' INT; trap 'exit 143' TERM
        simtest iPhone
        simtest iPad
      fi
    fi
    ;;
  *) usage;;
esac
