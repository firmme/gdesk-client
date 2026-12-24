#!/bin/sh
set -eu
cd "$(dirname "$0")/../.."
test_binary="$(mktemp -t gdesk-input-tests)"
trap 'rm -f "$test_binary"' EXIT HUP INT TERM
xcrun swiftc -D GDESK_INPUT_HOST_TESTS \
  GDesk/Interaction/InputWire.swift GDesk/Interaction/InputEngine.swift \
  Tests/Interaction/HostTests.swift -o "$test_binary"
"$test_binary"
