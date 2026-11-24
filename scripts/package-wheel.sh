#!/usr/bin/env bash
# Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
# SPDX-License-Identifier: Apache-2.0
#
# Usage: scripts/package-wheel.sh <dist-dir> <out-dir>
#
# With WHEEL_DEV_NUMBER set, the version gets a .dev<number> suffix, so a test
# registry that takes each version once can take every build.
#
# Writes an aws-continuum-supply-chain-firewall wheel for each platform tag of
# each built executable. The Linux executables are static, so one build
# serves both manylinux and musllinux. macOS tags use Rust's minimum
# deployment targets.

# shellcheck source=scripts/package-common.sh
source "$(dirname "${BASH_SOURCE[0]}")/package-common.sh"

# PEP 440 spells the pre-releases 1.2.3-alpha.1, -beta.1 and -rc.1 as
# 1.2.3a1, 1.2.3b1 and 1.2.3rc1. Other Cargo versions have no wheel form here.
if [[ ! "$VERSION" =~ ^([0-9]+\.[0-9]+\.[0-9]+)(-(alpha|beta|rc)\.([0-9]+))?$ ]]; then
  echo "no PEP 440 form for version $VERSION" >&2
  exit 1
fi
case "${BASH_REMATCH[3]}" in
  alpha) WHEEL_VERSION="${BASH_REMATCH[1]}a${BASH_REMATCH[4]}" ;;
  beta) WHEEL_VERSION="${BASH_REMATCH[1]}b${BASH_REMATCH[4]}" ;;
  rc) WHEEL_VERSION="${BASH_REMATCH[1]}rc${BASH_REMATCH[4]}" ;;
  *) WHEEL_VERSION="${BASH_REMATCH[1]}" ;;
esac
if [ -n "${WHEEL_DEV_NUMBER:-}" ]; then
  WHEEL_VERSION="$WHEEL_VERSION.dev$WHEEL_DEV_NUMBER"
fi

built=0
while read -r target tags; do
  binary="$(binary_for "$target")"
  [ -n "$binary" ] || continue
  for tag in $tags; do
    wheel="$(in_container public.ecr.aws/docker/library/python:3.13.16-alpine3.24 \
      python3 scripts/make-wheel.py "$binary" "$WHEEL_VERSION" "$PACKAGE_LICENSE" "$tag" "$OUT_DIR")"
    write_checksum "$wheel"
    echo "$wheel"
  done
  built=1
done <<EOF
x86_64-unknown-linux-musl manylinux_2_17_x86_64.manylinux2014_x86_64 musllinux_1_2_x86_64
aarch64-unknown-linux-musl manylinux_2_17_aarch64.manylinux2014_aarch64 musllinux_1_2_aarch64
x86_64-apple-darwin macosx_10_12_x86_64
aarch64-apple-darwin macosx_11_0_arm64
x86_64-pc-windows-msvc win_amd64
aarch64-pc-windows-msvc win_arm64
EOF
if [ "$built" = 0 ]; then
  echo "no executables in $DIST_DIR" >&2
  exit 1
fi
