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

# nfpm has no ECR Public image, so it comes from its GitHub release. The
# checksums are from the release's checksums.txt.
NFPM_VERSION=2.48.0
NFPM_SHA256_X86_64=6d7f9a28b2f397934403950fcbba83f598b08d02edbe79a0815b3b4897341750
NFPM_SHA256_ARM64=a9a75213763783b7669719e505474c748c5ad7dc66591a195619deb50f85c2f4

# Builds a deb or rpm with nfpm for each Linux executable in the dist directory.
nfpm_packages() {
  local packager=$1 target output package built=0
  export NFPM_VERSION NFPM_SHA256_X86_64 NFPM_SHA256_ARM64 OUT_DIR PACKAGER="$packager"
  for target in x86_64-unknown-linux-musl aarch64-unknown-linux-musl; do
    BINARY="$(binary_for "$target")"
    [ -n "$BINARY" ] || continue
    case "$target" in
      x86_64-*) ARCH=amd64 ;;
      aarch64-*) ARCH=arm64 ;;
    esac
    export ARCH BINARY
    # shellcheck disable=SC2016 # expanded by the container's shell
    output="$(in_container -e ARCH -e BINARY -e VERSION -e PACKAGE_NAME -e PACKAGE_DESCRIPTION \
      -e OUT_DIR -e PACKAGER -e NFPM_VERSION -e NFPM_SHA256_X86_64 -e NFPM_SHA256_ARM64 \
      public.ecr.aws/docker/library/alpine:3.24 sh -euc '
        case "$(uname -m)" in
          x86_64) arch=x86_64 sum=$NFPM_SHA256_X86_64 ;;
          aarch64) arch=arm64 sum=$NFPM_SHA256_ARM64 ;;
          *) echo "no nfpm release for $(uname -m)" >&2; exit 1 ;;
        esac
        wget -q -O /tmp/nfpm.tar.gz \
          "https://github.com/goreleaser/nfpm/releases/download/v$NFPM_VERSION/nfpm_${NFPM_VERSION}_Linux_$arch.tar.gz"
        echo "$sum  /tmp/nfpm.tar.gz" | sha256sum -c -s - ||
          { echo "nfpm $NFPM_VERSION download does not match its checksum" >&2; exit 1; }
        tar -xzf /tmp/nfpm.tar.gz -C /tmp nfpm
        /tmp/nfpm package --config packaging/nfpm.yaml --packager "$PACKAGER" --target "$OUT_DIR/"')"
    package="${output##*created package: }"
    write_checksum "$package"
    echo "$package"
    built=1
  done
  if [ "$built" = 0 ]; then
    echo "no Linux executables in $DIST_DIR" >&2
    exit 1
  fi
}
