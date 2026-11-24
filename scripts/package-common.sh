# Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
# SPDX-License-Identifier: Apache-2.0

# shellcheck shell=bash
# Shared by the scripts/package-*.sh scripts. Source it; don't run it.
#
# Every script takes <dist-dir> <out-dir>: a directory laid out like the
# Build task's dist/ (cscf-<rust-target>/cscf[.exe]) and a directory
# to write packages into, each with a <package>.sha256 checksum file.

set -euo pipefail

REPO_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
PACKAGE_NAME=continuum-supply-chain-firewall
PACKAGE_DESCRIPTION="Continuum For Software Supply Chain blocks malicious packages at install time."
VERSION="$(sed -n 's/^version = "\(.*\)"$/\1/p' "$REPO_DIR/Cargo.toml" | head -n 1)"
PACKAGE_LICENSE="$(sed -n 's/^license = "\(.*\)"$/\1/p' "$REPO_DIR/Cargo.toml" | head -n 1)"
export PACKAGE_NAME PACKAGE_DESCRIPTION VERSION PACKAGE_LICENSE

if [ -z "$PACKAGE_LICENSE" ]; then
  echo "no license in $REPO_DIR/Cargo.toml" >&2
  exit 1
fi

if [ $# -ne 2 ]; then
  echo "usage: $0 <dist-dir> <out-dir>" >&2
  exit 2
fi
mkdir -p "$2"
DIST_DIR="$(cd "$1" && pwd)"
OUT_DIR="$(cd "$2" && pwd)"

# Prints the built executable for a Rust target, or nothing if it wasn't built.
binary_for() {
  local executable=cscf
  case "$1" in
    *-windows-*) executable=cscf.exe ;;
  esac
  if [ -f "$DIST_DIR/cscf-$1/$executable" ]; then
    echo "$DIST_DIR/cscf-$1/$executable"
  fi
}

# Writes <file>.sha256 next to the file, in the format `sha256sum -c` reads.
write_checksum() {
  local dir file
  dir="$(dirname "$1")"
  file="$(basename "$1")"
  if command -v sha256sum >/dev/null; then
    (cd "$dir" && sha256sum "$file" >"$file.sha256")
  else
    (cd "$dir" && shasum -a 256 "$file" >"$file.sha256")
  fi
}

# Usage: in_container [-e NAME]... <image> [args...]
# Pulls the image with scripts/docker-pull.sh if it isn't present locally,
# then runs it as the host user, with the repo, the dist directory and the
# output directory mounted at their host paths. Each -e passes that variable on.
in_container() {
  local env_args=()
  while [ "$1" = -e ]; do
    env_args+=(-e "$2")
    shift 2
  done
  "$REPO_DIR/scripts/docker-pull.sh" --if-missing "$1" || return
  docker run --rm --pull never --user "$(id -u):$(id -g)" -e HOME=/tmp ${env_args[@]+"${env_args[@]}"} \
    -v "$REPO_DIR:$REPO_DIR:ro" -v "$DIST_DIR:$DIST_DIR:ro" -v "$OUT_DIR:$OUT_DIR" \
    -w "$REPO_DIR" "$@"
}
