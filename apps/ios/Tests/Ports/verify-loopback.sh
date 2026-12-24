#!/bin/sh
# Run the exact production Swift rule path + Rust port_forward::run with a
# synthetic authenticated QUIC peer, HTTP server, and a separate TCP consumer.
# Local-only. Does not launch/sign into the app or use any real host/account.
set -eu
here="$(cd "$(dirname "$0")" && pwd)"
root="$(cd "$here/../../../.." && pwd)"
tmp="$(mktemp -d "${TMPDIR:-/tmp}/gdesk-ports-probe.XXXXXXXX")"
trap 'rm -rf "$tmp"' EXIT
cp "$here/PortsProbe.swift.fixture" "$tmp/PortsProbe.swift"
xcrun --sdk macosx swiftc -parse-as-library -swift-version 5 \
   "$root/apps/ios/GDesk/Tools/Ports/PortsToolModel.swift" "$tmp/PortsProbe.swift" -o "$tmp/probe"
cd "$root"
GDESK_PORTS_SWIFT_PROBE="$tmp/probe" cargo test --offline --locked -p gdesk-mobile-controller --lib \
    tests::ios_ports_contract::swift_rules_real_tcp_and_quic -- --exact --ignored --nocapture
