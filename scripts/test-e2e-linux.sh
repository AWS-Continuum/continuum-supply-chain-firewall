#!/usr/bin/env bash
# Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
# SPDX-License-Identifier: Apache-2.0
#
# Usage: scripts/test-e2e-linux.sh [linux/amd64|linux/arm64]
#        scripts/test-e2e-linux.sh build <platform> <tarball> [<cache-dir>]
#        scripts/test-e2e-linux.sh test <platform> <tarball> <distro>
#
# Runs the e2e tests in each target distro container, on both platforms or
# only the one given. The tests build once per platform as static musl
# binaries in rust:alpine, then run in each distro with the package managers
# that distro ships, and with CI=1 so a missing tool or unreachable registry
# fails instead of skipping. Needs Docker.
#
# "build" writes one platform's test binaries to a tarball, keeping the
# target directory and crate registry in <cache-dir> when one is given so a
# CI cache can carry them between runs. "test" runs them in one distro:
# amazonlinux, debian, ubuntu, sles or alpine. CI runs each distro in its own
# job this way. npm10, npm11 and npm12 run only the tests that use npm or
# Node.js, with the latest release of that npm major.

set -uo pipefail

DISTROS=(amazonlinux debian ubuntu sles alpine npm10 npm11 npm12)
usage() {
  local IFS='|'
  echo "usage: $0 [linux/amd64|linux/arm64]" >&2
  echo "       $0 build linux/amd64|linux/arm64 <tarball> [<cache-dir>]" >&2
  echo "       $0 test linux/amd64|linux/arm64 <tarball> ${DISTROS[*]}" >&2
  exit 2
}
MODE=all
case "${1:-}" in
  "") PLATFORMS=(linux/amd64 linux/arm64) ;;
  linux/amd64 | linux/arm64) PLATFORMS=("$1") ;;
  build)
    [ $# = 3 ] || [ $# = 4 ] || usage
    MODE=build PLATFORMS=("$2") TARBALL=$3 CACHE=${4:-}
    ;;
  test)
    [ $# = 4 ] || usage
    case " ${DISTROS[*]} " in
      *" $4 "*) ;;
      *) usage ;;
    esac
    MODE=test PLATFORMS=("$2") TARBALL=$3 DISTRO=$4
    ;;
  *) usage ;;
esac
case "${PLATFORMS[0]}" in
  linux/amd64 | linux/arm64) ;;
  *) usage ;;
esac
REPO_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
FAILURES=0

RUST=public.ecr.aws/docker/library/rust:alpine
ALPINE=public.ecr.aws/docker/library/alpine:3.24
AMAZON_LINUX=public.ecr.aws/amazonlinux/amazonlinux:2023
SLES=public.ecr.aws/suse/bci-base:15.7
DEBIAN=public.ecr.aws/docker/library/debian:13
UBUNTU=public.ecr.aws/ubuntu/ubuntu:24.04
NODE=public.ecr.aws/docker/library/node:24-alpine

# Builds the e2e test binary into the volume and lists it in /e2e/tests as
# "<name> <path>".
# The target directory is in a volume, not a bind mount, unless a cache
# directory is given: on Docker Desktop, rustc failed to find crate metadata
# written moments earlier on a bind mount.
build() {
  local platform=$1 volume=$2
  local mounts=(-v "$volume-registry:/usr/local/cargo/registry")
  if [ -n "${CACHE:-}" ]; then
    mkdir -p "$CACHE/target" "$CACHE/registry"
    mounts=(-v "$CACHE/target:/e2e/target" -v "$CACHE/registry:/usr/local/cargo/registry")
  fi
  "$REPO_DIR/scripts/docker-pull.sh" --platform "$platform" "$RUST"
  docker run --rm --pull never --platform "$platform" -v "$REPO_DIR:/src:ro" -w /src \
    -v "$volume:/e2e" "${mounts[@]}" \
    -e CARGO_TARGET_DIR=/e2e/target -e CARGO_PROFILE_DEV_DEBUG=0 -e CARGO_INCREMENTAL=0 \
    "$RUST" sh -c '
      set -eo pipefail
      apk add --no-cache -q build-base cmake perl linux-headers jq
      if ! cargo test --locked --no-run --test e2e --message-format=json 2>/e2e/build.log |
        jq -r "select(.profile.test == true and .executable != null) | \"\(.target.name) \(.executable)\"" >/e2e/tests; then
        tail -n 40 /e2e/build.log
        exit 1
      fi
      if [ "$(wc -l </e2e/tests)" -ne 1 ]; then
        echo "expected one e2e test binary, built:"
        cat /e2e/tests
        exit 1
      fi
      echo "built the e2e test binary"'
}

# Writes the test list, the test binaries and cscf from the volume to a
# tarball under their /e2e paths, which the tests have compiled in.
pack() {
  local platform=$1 volume=$2 tarball=$3 mounts=()
  if [ -n "${CACHE:-}" ]; then
    mounts=(-v "$CACHE/target:/e2e/target:ro")
  fi
  docker run --rm --pull never --platform "$platform" -v "$volume:/e2e:ro" "${mounts[@]}" -w /e2e "$RUST" \
    sh -c 'tar -cf - tests target/debug/cscf $(cut -d " " -f 2 tests | sed "s|^/e2e/||")' >"$tarball"
}

# Runs in each distro container with the install command as $1 and the test
# binary's filter arguments as $2, such as `--skip nuget::`. Prints the distro
# on an "OS" line, the tool versions, a PASS or FAIL line for the test binary,
# then DONE. The list is read on fd 3 and the tests get no stdin, which keeps a
# test from reading the rest of the list. A test binary that runs past 15
# minutes is stopped; BusyBox's timeout exits 143 where coreutils' exits 124.
# shellcheck disable=SC2016 # expanded by the container's shell
RUN='
. /etc/os-release
echo "OS $PRETTY_NAME ($(uname -m))"
if ! sh -c "$1" >/tmp/install.log 2>&1; then
  tail -n 20 /tmp/install.log
  echo "FAIL installing the package managers"
  exit 1
fi
for tool in node npm pip3 go mvn java ruby gem cargo dotnet; do
  if ! command -v "$tool" >/dev/null; then
    version="not installed"
  elif [ "$tool" = go ]; then
    version="$(go version)"
  elif [ "$tool" = mvn ]; then
    version="$(mvn -B --version | head -n 1)"
  elif [ "$tool" = java ]; then
    version="$(java -version 2>&1 | head -n 1)"
  else
    version="$("$tool" --version 2>&1 | head -n 1)"
  fi
  echo "$tool: $version"
done
if [ ! -s /e2e/tests ]; then
  echo "FAIL no test binaries in /e2e/tests"
  exit 1
fi
while read -r name executable <&3; do
  timeout 900 "$executable" $2 </dev/null >"/tmp/$name.log" 2>&1
  status=$?
  if [ "$status" = 0 ]; then
    echo "PASS $name: $(grep "^test result" "/tmp/$name.log")"
  elif [ "$status" = 124 ] || [ "$status" = 143 ]; then
    echo "FAIL $name: timed out after 15 minutes"
    tail -n 20 "/tmp/$name.log"
  else
    echo "FAIL $name:"
    grep -E -A1 "^test .* FAILED|panicked at|^test result" "/tmp/$name.log" | head -n 40
  fi
done 3</e2e/tests
echo DONE'

# Counts each FAIL line, plus one failure when the run stops early without
# one, as when the image is missing or the container is killed.
distro_test() {
  local platform=$1 volume=$2 image=$3 install=$4 filter=$5 output
  "$REPO_DIR/scripts/docker-pull.sh" --platform "$platform" "$image"
  # The tests reach the mock decision service as cscf.localhost, which the AWS
  # SDK prefixes to data-cscf.localhost. Containers don't resolve subdomains of
  # localhost, so map it in /etc/hosts.
  output="$(docker run --rm --pull never --platform "$platform" -v "$volume:/e2e:ro" -w /tmp -e CI=1 \
    --add-host data-cscf.localhost:127.0.0.1 \
    "$image" sh -c "$RUN" sh "$install" "$filter" 2>&1)"
  echo "-- $image ($platform): $(echo "$output" | sed -n 's/^OS //p')"
  echo "$output" | grep -v -e '^OS ' -e '^DONE$' | sed 's/^/   /'
  FAILURES=$((FAILURES + $(echo "$output" | grep -c '^FAIL')))
  if [ "$(echo "$output" | tail -n 1)" != DONE ] && ! echo "$output" | grep -q '^FAIL'; then
    echo "   FAIL the container stopped before the last test"
    FAILURES=$((FAILURES + 1))
  fi
}

APT_TOOLS="apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq \
--no-install-recommends ca-certificates npm python3-pip golang-go maven default-jdk-headless ruby cargo git"

# SUSE's CDN can serve a repo index and its signature from different updates
# for a while, and zypper rejects the pair. A later download matches.
zypper_install() {
  # shellcheck disable=SC2016 # expanded by the container's shell
  printf 'delay=60
until zypper -q --non-interactive install %s; do
  [ "$delay" -le 480 ] || exit 1
  echo "zypper install failed, retrying in ${delay}s" >&2
  zypper -q --non-interactive clean --all
  sleep "$delay"
  delay=$((delay * 2))
done' "$*"
}

# Runs the e2e tests in the distro named $3 against the binaries in $2, a
# volume or a host directory.
test_distro() {
  local platform=$1 binaries=$2
  case "$3" in
    amazonlinux)
      distro_test "$platform" "$binaries" "$AMAZON_LINUX" "dnf install -y -q nodejs22 nodejs22-npm \
python3-pip python3-setuptools golang maven-amazon-corretto21 ruby3.2 ruby3.2-rubygems cargo git dotnet-sdk-8.0" ""
      ;;
    debian) distro_test "$platform" "$binaries" "$DEBIAN" "$APT_TOOLS" "--skip nuget::" ;;
    ubuntu) distro_test "$platform" "$binaries" "$UBUNTU" "$APT_TOOLS dotnet-sdk-8.0" "" ;;
    sles)
      distro_test "$platform" "$binaries" "$SLES" "$(zypper_install nodejs22 npm22 \
        python3-pip go maven java-21-openjdk-devel ruby cargo git)" "--skip nuget::"
      ;;
    alpine)
      distro_test "$platform" "$binaries" "$ALPINE" "apk add --no-cache -q nodejs npm py3-pip go maven \
openjdk21-jdk ruby cargo git dotnet8-sdk" ""
      ;;
    npm10 | npm11 | npm12)
      distro_test "$platform" "$binaries" "$NODE" "apk add --no-cache -q git && \
npm install -g -q npm@${3#npm}" \
        "npm:: npm_launcher:: missing_region:: throttle::"
      ;;
  esac
}

if [ "$MODE" = test ]; then
  BINARIES="$(mktemp -d)"
  trap 'rm -rf "$BINARIES"' EXIT
  echo "== e2e tests on ${PLATFORMS[0]}"
  if tar -xf "$TARBALL" -C "$BINARIES"; then
    test_distro "${PLATFORMS[0]}" "$BINARIES" "$DISTRO"
  else
    echo "FAIL unpacking $TARBALL"
    FAILURES=$((FAILURES + 1))
  fi
else
  for platform in "${PLATFORMS[@]}"; do
    volume="cscf-e2e-${platform#linux/}"
    echo "== build on $platform"
    if ! build "$platform" "$volume"; then
      echo "FAIL build on $platform"
      FAILURES=$((FAILURES + 1))
      continue
    fi
    if [ "$MODE" = build ]; then
      if ! pack "$platform" "$volume" "$TARBALL"; then
        echo "FAIL packing the test binaries into $TARBALL"
        FAILURES=$((FAILURES + 1))
      fi
      continue
    fi
    echo "== e2e tests on $platform"
    for distro in "${DISTROS[@]}"; do
      test_distro "$platform" "$volume" "$distro"
    done
  done
fi

echo "== $FAILURES failed"
[ "$FAILURES" = 0 ]
