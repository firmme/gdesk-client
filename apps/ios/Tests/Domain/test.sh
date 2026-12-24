#!/bin/sh
set -eu
ROOT="$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)"
TMP="$(mktemp -d "${TMPDIR:-/tmp}/gdesk-ios-domain.XXXXXXXX")"
trap 'rm -rf "$TMP"' EXIT
swiftc -module-cache-path "$TMP/module-cache" "$ROOT/GDesk/App/Domain.swift" "$ROOT/Tests/Domain/main.swift" -o "$TMP/domain-tests"
"$TMP/domain-tests"
