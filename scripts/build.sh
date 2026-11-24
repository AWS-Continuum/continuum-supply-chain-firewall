#!/usr/bin/env bash
# Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
# SPDX-License-Identifier: Apache-2.0
#
# Build the release cscf executable for one Rust target.
#
# Usage: scripts/build.sh <rust-target> [<vendored-dir>]
#
# Writes dist/cscf-<rust-target>/cscf (cscf.exe on Windows) and cscf.sha256
# next to it. Linux musl targets build in a rust:alpine container and need
# only Docker; other targets build with the host's cargo.
#
# With <vendored-dir>, a repo-relative directory from `cargo vendor`, the build
# runs offline and takes every crates.io crate from that directory.

set -euo pipefail

TARGET="${1:?usage: scripts/build.sh <rust-target> [<vendored-dir>]}"
VENDORED_DIR="${2:-}"
REPO_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$REPO_DIR"

case "$TARGET" in
  x86_64-unknown-linux-musl) DOCKER_PLATFORM=linux/amd64 ;;
  aarch64-unknown-linux-musl) DOCKER_PLATFORM=linux/arm64 ;;
  *) DOCKER_PLATFORM="" ;;
esac

case "$TARGET" in
  *-windows-*) EXECUTABLE=cscf.exe ;;
  *) EXECUTABLE=cscf ;;
esac

DIST_DIR="dist/cscf-$TARGET"
mkdir -p "$DIST_DIR"

CARGO_SOURCE_ARGS=()
if [ -n "$VENDORED_DIR" ]; then
  CARGO_SOURCE_ARGS=(
    --offline
    --config 'source.crates-io.replace-with="vendored-sources"'
    --config "source.vendored-sources.directory=\"$VENDORED_DIR\""
  )
fi

if [ -n "$DOCKER_PLATFORM" ]; then
  RUST_IMAGE=public.ecr.aws/docker/library/rust:alpine
  "$REPO_DIR/scripts/docker-pull.sh" --if-missing --platform "$DOCKER_PLATFORM" "$RUST_IMAGE"
  # Keep the target directory inside the container: on a Docker Desktop bind
  # mount, rustc failed to find crate metadata written moments earlier.
  docker run --rm --pull never --platform "$DOCKER_PLATFORM" \
    -v "$REPO_DIR:/src:ro" -v "$REPO_DIR/$DIST_DIR:/out" -w /src \
    -e CARGO_TARGET_DIR=/tmp/target \
    -e HOST_OWNER="$(id -u):$(id -g)" \
    "$RUST_IMAGE" sh -c '
      apk add --no-cache build-base cmake perl linux-headers &&
        cargo build --release --locked "$@" &&
        install -m 755 /tmp/target/release/cscf /out/ &&
        chown "$HOST_OWNER" /out/cscf' sh ${CARGO_SOURCE_ARGS[@]+"${CARGO_SOURCE_ARGS[@]}"}
else
  if [ "$TARGET" = x86_64-pc-windows-msvc ]; then
    # aws-lc needs NASM for this target; fall back to its prebuilt objects
    # when NASM is not installed.
    export AWS_LC_SYS_PREBUILT_NASM=1
  fi
  cargo build --release --locked --target "$TARGET" ${CARGO_SOURCE_ARGS[@]+"${CARGO_SOURCE_ARGS[@]}"}
  cp "target/$TARGET/release/$EXECUTABLE" "$DIST_DIR/"
fi

cd "$DIST_DIR"
if command -v sha256sum >/dev/null; then
  sha256sum "$EXECUTABLE" >cscf.sha256
else
  shasum -a 256 "$EXECUTABLE" >cscf.sha256
fi
