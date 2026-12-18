#!/usr/bin/env bash
# Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
# SPDX-License-Identifier: Apache-2.0
#
# Usage: scripts/test-release-packages.sh <release-dir>
#
# Linux only. Checks the assets scripts/package-release.sh wrote: SHA256SUMS
# matches every asset, each archive holds exactly the executable and the
# license files, the macOS package is there and in SHA256SUMS, and this
# machine's archive gives a cscf that prints the Cargo.toml version.

set -uo pipefail

if [ $# -ne 1 ]; then
  echo "usage: $0 <release-dir>" >&2
  exit 2
fi
REPO_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
VERSION="$(sed -n 's/^version = "\(.*\)"$/\1/p' "$REPO_DIR/Cargo.toml" | head -n 1)"
RELEASE="$(cd "$1" && pwd)"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
FAILURES=0

fail() {
  echo "FAIL $1"
  FAILURES=$((FAILURES + 1))
}

if (cd "$RELEASE" && sha256sum -c --quiet SHA256SUMS); then
  echo "PASS SHA256SUMS"
else
  fail SHA256SUMS
fi
for asset in "$RELEASE"/*; do
  name="$(basename "$asset")"
  if [ "$name" != SHA256SUMS ] && ! grep -q "  $name\$" "$RELEASE/SHA256SUMS"; then
    fail "$name is missing from SHA256SUMS"
  fi
done

for target in x86_64-unknown-linux-musl aarch64-unknown-linux-musl x86_64-apple-darwin \
  aarch64-apple-darwin x86_64-pc-windows-msvc aarch64-pc-windows-msvc; do
  case "$target" in
    *-windows-*)
      archive="$RELEASE/cscf-$VERSION-$target.zip" executable=cscf.exe
      list() { unzip -Z1 "$1"; }
      ;;
    *)
      archive="$RELEASE/cscf-$VERSION-$target.tar.gz" executable=cscf
      list() { tar -tzf "$1"; }
      ;;
  esac
  if [ ! -f "$archive" ]; then
    fail "no $(basename "$archive")"
    continue
  fi
  expected="$(printf '%s\n' "$executable" LICENSE NOTICE THIRD-PARTY-LICENSES | sort)"
  if [ "$(list "$archive" | sort)" = "$expected" ]; then
    echo "PASS $(basename "$archive") contents"
  else
    fail "$(basename "$archive") holds $(list "$archive" | tr '\n' ' ')"
  fi
done

pkg="continuum-supply-chain-firewall-$VERSION.pkg"
if [ -f "$RELEASE/$pkg" ] && grep -q "  $pkg\$" "$RELEASE/SHA256SUMS"; then
  echo "PASS $pkg in SHA256SUMS"
else
  fail "$pkg is missing or not in SHA256SUMS"
fi

case "$(uname -m)" in
  x86_64) host=x86_64-unknown-linux-musl ;;
  aarch64) host=aarch64-unknown-linux-musl ;;
  *) host="" ;;
esac
if [ -n "$host" ] && tar -C "$WORK" -xzf "$RELEASE/cscf-$VERSION-$host.tar.gz" cscf; then
  output="$("$WORK/cscf" --version 2>&1)"
  if [ "$output" = "cscf $VERSION" ]; then
    echo "PASS $host: $output"
  else
    fail "$host: $output"
  fi
else
  fail "couldn't extract cscf for $(uname -m)"
fi

echo "== $FAILURES failed"
[ "$FAILURES" = 0 ]
