#!/usr/bin/env bash
# Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
# SPDX-License-Identifier: Apache-2.0
#
# Usage: scripts/package-pkg.sh <dist-dir> <out-dir>
#
# macOS only. Joins the x86_64 and arm64 executables into one universal binary
# and writes continuum-supply-chain-firewall-<version>.pkg, which installs
# /usr/local/bin/cscf and the repo's LICENSE, NOTICE and THIRD-PARTY-LICENSES
# in /usr/local/share/doc/continuum-supply-chain-firewall.
# The package is unsigned; signing and notarization are a separate task.

# shellcheck source=scripts/package-common.sh
source "$(dirname "${BASH_SOURCE[0]}")/package-common.sh"

X86_64="$(binary_for x86_64-apple-darwin)"
ARM64="$(binary_for aarch64-apple-darwin)"
if [ -z "$X86_64" ] || [ -z "$ARM64" ]; then
  echo "need both macOS executables in $DIST_DIR" >&2
  exit 1
fi

STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT
ROOT="$STAGE/root"
mkdir -p "$ROOT/usr/local/bin" "$ROOT/usr/local/share/doc/$PACKAGE_NAME"
lipo -create -output "$ROOT/usr/local/bin/cscf" "$X86_64" "$ARM64"
chmod 755 "$ROOT/usr/local/bin/cscf"
install -m 644 "$REPO_DIR/LICENSE" "$REPO_DIR/NOTICE" "$REPO_DIR/THIRD-PARTY-LICENSES" \
  "$ROOT/usr/local/share/doc/$PACKAGE_NAME/"

PACKAGE="$OUT_DIR/$PACKAGE_NAME-$VERSION.pkg"
pkgbuild --quiet --root "$ROOT" --install-location / \
  --identifier "com.amazon.aws.$PACKAGE_NAME" --version "$VERSION" "$PACKAGE"

# pkgbuild stores each extended attribute on a staged file as a ._ entry in
# the payload. macOS adds com.apple.provenance to files created from some
# terminal apps.
STRAY="$(pkgutil --payload-files "$PACKAGE" | grep '/\._' || true)"
if [ -n "$STRAY" ]; then
  echo "$PACKAGE has ._ entries from extended attributes on the staged files (an error under CI):" >&2
  echo "$STRAY" >&2
  [ -z "${CI:-}" ] || exit 1
fi
write_checksum "$PACKAGE"
echo "$PACKAGE"
