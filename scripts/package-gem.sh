#!/usr/bin/env bash
# Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
# SPDX-License-Identifier: Apache-2.0
#
# Usage: scripts/package-gem.sh <dist-dir> <out-dir>
#
# Writes a continuum-supply-chain-firewall gem for each built executable. The
# Linux executables are static, so the linux gems also run on Alpine.
#
# With GEM_DEV_NUMBER set, the version gets a .dev.<number> suffix, so a test
# registry that takes each version once can take every build.

# shellcheck source=scripts/package-common.sh
source "$(dirname "${BASH_SOURCE[0]}")/package-common.sh"

# RubyGems spells a Cargo pre-release 1.2.3-rc.1 as 1.2.3.pre.rc.1.
if [[ ! "$VERSION" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.]+)?$ ]]; then
  echo "no RubyGems form for version $VERSION" >&2
  exit 1
fi
GEM_VERSION="${VERSION/-/.pre.}"
if [ -n "${GEM_DEV_NUMBER:-}" ]; then
  GEM_VERSION="$GEM_VERSION.dev.$GEM_DEV_NUMBER"
fi

built=0
while read -r target platform; do
  binary="$(binary_for "$target")"
  [ -n "$binary" ] || continue
  gem="$(in_container public.ecr.aws/docker/library/ruby:4.0.5-alpine3.24 \
    ruby scripts/make-gem.rb "$binary" "$GEM_VERSION" "$PACKAGE_LICENSE" "$platform" "$OUT_DIR")"
  write_checksum "$gem"
  echo "$gem"
  built=1
done <<PLATFORMS
x86_64-unknown-linux-musl x86_64-linux
aarch64-unknown-linux-musl aarch64-linux
x86_64-apple-darwin x86_64-darwin
aarch64-apple-darwin arm64-darwin
x86_64-pc-windows-msvc x64-mingw-ucrt
aarch64-pc-windows-msvc aarch64-mingw-ucrt
PLATFORMS
if [ "$built" = 0 ]; then
  echo "no executables in $DIST_DIR" >&2
  exit 1
fi
