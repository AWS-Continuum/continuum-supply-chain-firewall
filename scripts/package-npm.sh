#!/usr/bin/env bash
# Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
# SPDX-License-Identifier: Apache-2.0
#
# Usage: scripts/package-npm.sh <dist-dir> <out-dir>
#
# The package name comes from npm/package.json. This writes one package holding
# the launcher and every built executable at vendor/<os>-<cpu>/cscf[.exe].

# shellcheck source=scripts/package-common.sh
source "$(dirname "${BASH_SOURCE[0]}")/package-common.sh"

STAGE="$OUT_DIR/npm-stage"
trap 'rm -rf "$STAGE"' EXIT
rm -rf "$STAGE"
mkdir -p "$STAGE"
cp -R "$REPO_DIR/npm" "$STAGE/package"
install -m 644 "$REPO_DIR/LICENSE" "$REPO_DIR/NOTICE" "$REPO_DIR/THIRD-PARTY-LICENSES" "$REPO_DIR/README.md" "$STAGE/package/"

BUILT=""
MISSING=""
while read -r target platform; do
  binary="$(binary_for "$target")"
  if [ -z "$binary" ]; then
    MISSING="$MISSING $platform"
    continue
  fi
  mkdir -p "$STAGE/package/vendor/$platform"
  install -m 755 "$binary" "$STAGE/package/vendor/$platform/"
  BUILT="$BUILT $platform"
done <<EOF
x86_64-unknown-linux-musl linux-x64
aarch64-unknown-linux-musl linux-arm64
x86_64-apple-darwin darwin-x64
aarch64-apple-darwin darwin-arm64
x86_64-pc-windows-msvc win32-x64
aarch64-pc-windows-msvc win32-arm64
EOF
if [ -z "$BUILT" ]; then
  echo "no executables in $DIST_DIR" >&2
  exit 1
fi
if [ -n "$MISSING" ]; then
  echo "the npm package has no executable for:$MISSING (an error under CI)" >&2
  [ -z "${CI:-}" ] || exit 1
fi

export STAGE
# shellcheck disable=SC2016 # expanded by the container's shell
in_container -e STAGE -e VERSION -e PACKAGE_DESCRIPTION -e PACKAGE_LICENSE \
  public.ecr.aws/docker/library/node:24.22.0-alpine3.24 sh -euc '
    cd "$STAGE/package"
    npm pkg set version="$VERSION" description="$PACKAGE_DESCRIPTION" license="$PACKAGE_LICENSE"
    npm pack --silent --pack-destination "$STAGE" >/dev/null'

for package in "$STAGE"/*.tgz; do
  mv "$package" "$OUT_DIR/"
  write_checksum "$OUT_DIR/$(basename "$package")"
  echo "$OUT_DIR/$(basename "$package")"
done
