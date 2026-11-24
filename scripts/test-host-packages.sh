#!/usr/bin/env bash
# Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
# SPDX-License-Identifier: Apache-2.0
#
# Usage: scripts/test-host-packages.sh <packages-dir>
#
# For the macOS and Windows GitHub runners. Installs this machine's npm package
# and wheel into a temporary prefix and venv, and on macOS the PKG into
# /usr/local/bin with sudo, so don't run it on your own Mac. Each install must
# give a cscf that prints the Cargo.toml version.

set -uo pipefail

if [ $# -ne 1 ]; then
  echo "usage: $0 <packages-dir>" >&2
  exit 2
fi
REPO_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
VERSION="$(sed -n 's/^version = "\(.*\)"$/\1/p' "$REPO_DIR/Cargo.toml" | head -n 1)"
PACKAGES="$(cd "$1" && pwd)"
WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
FAILURES=0

check() {
  local output
  output="$("$2" --version 2>&1)"
  if [ "$output" = "cscf $VERSION" ]; then
    echo "PASS $1: $output"
  else
    echo "FAIL $1: $output"
    FAILURES=$((FAILURES + 1))
  fi
}

case "$(uname -s)" in
  Darwin) KINDS="${PACKAGE_KINDS:-npm wheel pkg}" ;;
  *) KINDS="${PACKAGE_KINDS:-npm wheel}" ;;
esac
# Usage: expect <kind> <package glob>
# Succeeds when the kind is wanted and found. Fails the run when it is wanted
# and missing, and skips it when it is not wanted.
expect() {
  case " $KINDS " in
    *" $1 "*) ;;
    *) return 1 ;;
  esac
  if ! compgen -G "$2" >/dev/null; then
    echo "FAIL no $1 package matching $2"
    FAILURES=$((FAILURES + 1))
    return 1
  fi
}

cpu="$(node -p process.arch)"
case "$(uname -s)" in
  Darwin)
    os=darwin python=python3 venv_bin=bin npm_bin="$WORK/npm/bin"
    case "$cpu" in
      x64) wheel_tag=macosx_10_12_x86_64 ;;
      arm64) wheel_tag=macosx_11_0_arm64 ;;
    esac
    if expect pkg "$PACKAGES/continuum-supply-chain-firewall-$VERSION.pkg"; then
      sudo installer -pkg "$PACKAGES/continuum-supply-chain-firewall-$VERSION.pkg" \
        -target / >/dev/null
      check pkg /usr/local/bin/cscf
    fi
    ;;
  MINGW* | MSYS*)
    os=win32 python=python venv_bin=Scripts npm_bin="$WORK/npm"
    case "$cpu" in
      x64) wheel_tag=win_amd64 ;;
      arm64) wheel_tag=win_arm64 ;;
    esac
    ;;
  *)
    echo "for the macOS and Windows runners only" >&2
    exit 2
    ;;
esac

if expect npm "$PACKAGES/*continuum-supply-chain-firewall-$VERSION.tgz"; then
  npm install -g --prefix "$WORK/npm" --no-audit --no-fund \
    "$PACKAGES"/*continuum-supply-chain-firewall-"$VERSION".tgz >/dev/null
  check "npm ($os-$cpu)" "$npm_bin/cscf"
fi

if expect wheel "$PACKAGES/aws_continuum_supply_chain_firewall-*-$wheel_tag.whl"; then
  "$python" -m venv "$WORK/venv"
  "$WORK/venv/$venv_bin/pip" install --no-index -q \
    "$PACKAGES"/aws_continuum_supply_chain_firewall-*-"$wheel_tag".whl
  check "wheel ($wheel_tag)" "$WORK/venv/$venv_bin/cscf"
fi

echo "== $FAILURES failed"
[ "$FAILURES" = 0 ]
