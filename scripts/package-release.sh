#!/usr/bin/env bash
# Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
# SPDX-License-Identifier: Apache-2.0
#
# Usage: scripts/package-release.sh <dist-dir> <out-dir>
#
# Linux only (GNU tar). Writes the GitHub Release assets: one archive per Rust
# target, cscf-<version>-<target>.tar.gz or .zip for Windows, holding the
# executable and the repo's LICENSE, NOTICE and THIRD-PARTY-LICENSES; the macOS
# installer continuum-supply-chain-firewall-<version>.pkg from the dist dir;
# and SHA256SUMS over all of them instead of one .sha256 file per asset.

# shellcheck source=scripts/package-common.sh
source "$(dirname "${BASH_SOURCE[0]}")/package-common.sh"

TARGETS=(
  x86_64-unknown-linux-musl
  aarch64-unknown-linux-musl
  x86_64-apple-darwin
  aarch64-apple-darwin
  x86_64-pc-windows-msvc
  aarch64-pc-windows-msvc
)
LICENSE_FILES=(LICENSE NOTICE THIRD-PARTY-LICENSES)
MACOS_PACKAGE="$DIST_DIR/$PACKAGE_NAME-$VERSION.pkg"

for target in "${TARGETS[@]}"; do
  if [ -z "$(binary_for "$target")" ]; then
    echo "missing the $target executable in $DIST_DIR" >&2
    exit 1
  fi
done
if [ ! -f "$MACOS_PACKAGE" ]; then
  echo "missing the macOS package $(basename "$MACOS_PACKAGE") in $DIST_DIR" >&2
  exit 1
fi
if [ -n "$(ls -A "$OUT_DIR")" ]; then
  echo "$OUT_DIR is not empty" >&2
  exit 1
fi

# A fixed timestamp, owner and mode keep the archives the same on every run.
MTIME="$(git -C "$REPO_DIR" log -1 --format=%cI)"

STAGE="$(mktemp -d)"
trap 'rm -rf "$STAGE"' EXIT

for target in "${TARGETS[@]}"; do
  binary="$(binary_for "$target")"
  name="cscf-$VERSION-$target"
  dir="$STAGE/$name"
  mkdir "$dir"
  install -m 755 "$binary" "$dir/"
  for file in "${LICENSE_FILES[@]}"; do
    install -m 644 "$REPO_DIR/$file" "$dir/"
  done
  touch -d "$MTIME" "$dir"/*
  case "$target" in
    *-windows-*)
      # zip stores local time, so pin the time zone.
      (cd "$dir" && TZ=UTC zip -q -X "$OUT_DIR/$name.zip" -- "$(basename "$binary")" "${LICENSE_FILES[@]}")
      ;;
    *)
      tar -C "$dir" --sort=name --owner=0 --group=0 --numeric-owner --mtime="$MTIME" \
        -cf - "$(basename "$binary")" "${LICENSE_FILES[@]}" | gzip -n >"$OUT_DIR/$name.tar.gz"
      ;;
  esac
done
install -m 644 "$MACOS_PACKAGE" "$OUT_DIR/"

(cd "$OUT_DIR" && sha256sum -- * >SHA256SUMS)
