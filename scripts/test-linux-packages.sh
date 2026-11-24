#!/usr/bin/env bash
# Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
# SPDX-License-Identifier: Apache-2.0
#
# Usage: scripts/test-linux-packages.sh <packages-dir> [linux/amd64|linux/arm64]
#
# Verifies every package's .sha256, then checks the Linux packages written by
# scripts/package-*.sh. Each package's metadata must carry the Cargo.toml
# version and name its architecture, and the package must install in each
# target distro container of its platform. After the install,
# `cscf --version` must print that version and the installed executable
# must be built for that platform. Installs run for both platforms, or only
# for the one given. Each package must also ship the repo's LICENSE and
# NOTICE, and each one with the executable must ship the repo's
# THIRD-PARTY-LICENSES. The RPM, npm and wheel metadata must name the
# Cargo.toml license. Needs Docker.

set -uo pipefail
# PACKAGE_KINDS names the package types this run must find, so each workflow
# tests just the packages it built. A type missing from the directory is a
# failure; a type not named is skipped.
shopt -s nullglob

if [ $# -lt 1 ] || [ $# -gt 2 ]; then
  echo "usage: $0 <packages-dir> [linux/amd64|linux/arm64]" >&2
  exit 2
fi
case "${2:-}" in
  "") PLATFORMS=(linux/amd64 linux/arm64) ;;
  linux/amd64 | linux/arm64) PLATFORMS=("$2") ;;
  *)
    echo "unknown platform $2, want linux/amd64 or linux/arm64" >&2
    exit 2
    ;;
esac
REPO_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
VERSION="$(sed -n 's/^version = "\(.*\)"$/\1/p' "$REPO_DIR/Cargo.toml" | head -n 1)"
LINUX_VERSION="${VERSION/-/\~}"
LICENSE_ID="$(sed -n 's/^license = "\(.*\)"$/\1/p' "$REPO_DIR/Cargo.toml" | head -n 1)"
sha256() {
  (sha256sum "$1" 2>/dev/null || shasum -a 256 "$1") | cut -d ' ' -f 1
}
LICENSE_SHA256="$(sha256 "$REPO_DIR/LICENSE")"
THIRD_PARTY_SHA256="$(sha256 "$REPO_DIR/THIRD-PARTY-LICENSES")"
NOTICE_SHA256="$(sha256 "$REPO_DIR/NOTICE")"
PACKAGES="$(cd "$1" && pwd)"
FAILURES=0

ALPINE=public.ecr.aws/docker/library/alpine:3.24
AMAZON_LINUX=public.ecr.aws/amazonlinux/amazonlinux:2023
SLES=public.ecr.aws/suse/bci-base:15.7
DEBIAN=public.ecr.aws/docker/library/debian:13
UBUNTU=public.ecr.aws/ubuntu/ubuntu:24.04
PYTHON_GLIBC=public.ecr.aws/docker/library/python:3.13.16-slim-trixie
PYTHON_MUSL=public.ecr.aws/docker/library/python:3.13.16-alpine3.24

check() {
  if [ "$2" = "$3" ]; then
    echo "PASS $1: $2"
  else
    echo "FAIL $1: got '$2', want '$3'"
    FAILURES=$((FAILURES + 1))
  fi
}

# Usage: ships <package> <repo file> <SHA-256 of the package copy> <SHA-256 of the repo file>
ships() {
  if [ "$3" = "$4" ]; then
    echo "PASS $1 ships the repo's $2"
  else
    echo "FAIL $1 $2: got '$3', want the repo's $2 ($4)"
    FAILURES=$((FAILURES + 1))
  fi
}

# Prints the first package in the packages directory that matches a glob.
package() {
  compgen -G "$PACKAGES/$1" | head -n 1
}

KINDS="${PACKAGE_KINDS:-rpm deb npm wheel}"
# Usage: expect <kind> <package file>
# Succeeds when the kind is wanted and found. Fails the run when it is wanted
# and missing, and skips it when it is not wanted.
expect() {
  case " $KINDS " in
    *" $1 "*) ;;
    *) return 1 ;;
  esac
  if [ -z "$2" ]; then
    echo "FAIL no $1 package in $PACKAGES"
    FAILURES=$((FAILURES + 1))
    return 1
  fi
}

echo "== checksums"
while read -r line; do
  case "$line" in
    *": OK") echo "PASS ${line%: OK} checksum" ;;
    *)
      echo "FAIL $line"
      FAILURES=$((FAILURES + 1))
      ;;
  esac
done < <(
  "$REPO_DIR/scripts/docker-pull.sh" "$ALPINE"
  docker run --rm --pull never -v "$PACKAGES:$PACKAGES:ro" -w "$PACKAGES" "$ALPINE" sh -c 'sha256sum -c ./*.sha256 2>&1'
)

echo "== metadata"
for image in "$AMAZON_LINUX" "$DEBIAN" "$PYTHON_MUSL"; do
  "$REPO_DIR/scripts/docker-pull.sh" "$image"
done
while read -r file version arch; do
  check "$file version" "$version" "$LINUX_VERSION"
  case "$file" in
    *"$arch"*) echo "PASS $file architecture: $arch" ;;
    *) check "$file architecture" "$arch" "the one in the file name" ;;
  esac
done < <(
  docker run --rm --pull never -v "$PACKAGES:$PACKAGES:ro" "$AMAZON_LINUX" sh -c '
    for f in "$@"; do
      info="$(rpm -qip "$f")"
      echo "${f##*/} $(echo "$info" | sed -n "s/^Version *: //p") $(echo "$info" | sed -n "s/^Architecture *: //p")"
    done' sh "$PACKAGES"/*.rpm
  docker run --rm --pull never -v "$PACKAGES:$PACKAGES:ro" "$DEBIAN" sh -c '
    for f in "$@"; do
      info="$(dpkg-deb -I "$f")"
      echo "${f##*/} $(echo "$info" | sed -n "s/^ Version: //p") $(echo "$info" | sed -n "s/^ Architecture: //p")"
    done' sh "$PACKAGES"/*.deb
)
while read -r file version platforms; do
  check "$file version" "$version" "$VERSION"
  echo "INFO $file executables: $platforms"
done < <(
  docker run --rm --pull never -v "$PACKAGES:$PACKAGES:ro" "$PYTHON_MUSL" python3 -c '
import json, sys, tarfile
for path in sys.argv[1:]:
    with tarfile.open(path) as archive:
        manifest = json.load(archive.extractfile("package/package.json"))
        vendored = sorted({name.split("/")[2] for name in archive.getnames()
                           if name.startswith("package/vendor/") and name.count("/") == 3})
    print(path.rsplit("/", 1)[-1], manifest["version"], ",".join(vendored) or "none")
' "$PACKAGES"/*.tgz
)
while read -r file version tags; do
  case "$VERSION" in
    *-*) echo "INFO $file version: $version" ;;
    *) check "$file version" "$version" "$VERSION" ;;
  esac
  echo "INFO $file tags: $tags"
done < <(
  docker run --rm --pull never -v "$PACKAGES:$PACKAGES:ro" "$PYTHON_MUSL" python3 -c '
import sys, zipfile
for path in sys.argv[1:]:
    with zipfile.ZipFile(path) as wheel:
        info = {name.rsplit("/", 1)[-1]: wheel.read(name).decode()
                for name in wheel.namelist() if ".dist-info/" in name}
    version = next(line[9:] for line in info["METADATA"].splitlines() if line.startswith("Version: "))
    tags = [line[5:] for line in info["WHEEL"].splitlines() if line.startswith("Tag: ")]
    print(path.rsplit("/", 1)[-1], version, " ".join(tags))
' "$PACKAGES"/*.whl
)

# Each line: <file> TAB <license in the metadata, or - for the DEB, whose
# control file has no license field> TAB <SHA-256 of the LICENSE it ships>
# TAB <SHA-256 of its THIRD-PARTY-LICENSES> TAB <SHA-256 of its NOTICE>.
echo "== license"
CHECKED=0
while IFS=$'\t' read -r file license sum third notice; do
  CHECKED=$((CHECKED + 1))
  [ "$license" = - ] || check "$file license" "$license" "$LICENSE_ID"
  ships "$file" LICENSE "$sum" "$LICENSE_SHA256"
  [ "$third" = - ] || ships "$file" THIRD-PARTY-LICENSES "$third" "$THIRD_PARTY_SHA256"
  ships "$file" NOTICE "$notice" "$NOTICE_SHA256"
done < <(
  docker run --rm --pull never -v "$PACKAGES:$PACKAGES:ro" "$AMAZON_LINUX" python3 -c '
import hashlib, io, subprocess, sys, tarfile
for path in sys.argv[1:]:
    license = subprocess.run(["rpm", "-qp", "--qf", "%{LICENSE}", path],
                             capture_output=True, text=True).stdout.strip() or "none"
    with open(path, "rb") as rpm:
        archive = subprocess.run(["rpm2archive", "-"], stdin=rpm, capture_output=True).stdout
    digests = []
    with tarfile.open(fileobj=io.BytesIO(archive), mode="r:gz") as tar:
        for name in ("LICENSE", "THIRD-PARTY-LICENSES", "NOTICE"):
            try:
                data = tar.extractfile("./opt/aws/continuum/share/doc/continuum-supply-chain-firewall/" + name).read()
                digests.append(hashlib.sha256(data).hexdigest())
            except KeyError:
                digests.append("missing")
    print(path.rsplit("/", 1)[-1], license, *digests, sep="\t")
' "$PACKAGES"/*.rpm
  # shellcheck disable=SC2016 # expanded in the container
  docker run --rm --pull never -v "$PACKAGES:$PACKAGES:ro" "$DEBIAN" sh -c '
    for f in "$@"; do
      printf "%s\t-" "${f##*/}"
      for name in LICENSE THIRD-PARTY-LICENSES NOTICE; do
        if dpkg-deb --fsys-tarfile "$f" | tar -xOf - "./opt/aws/continuum/share/doc/continuum-supply-chain-firewall/$name" >/tmp/file 2>/dev/null; then
          printf "\t%s" "$(sha256sum </tmp/file | cut -d " " -f 1)"
        else
          printf "\tmissing"
        fi
      done
      printf "\n"
    done' sh "$PACKAGES"/*.deb
  docker run --rm --pull never -v "$PACKAGES:$PACKAGES:ro" "$PYTHON_MUSL" python3 -c '
import hashlib, json, sys, tarfile, zipfile
NAMES = ("LICENSE", "THIRD-PARTY-LICENSES", "NOTICE")
def digest(data):
    return hashlib.sha256(data).hexdigest() if data is not None else "missing"
for path in sys.argv[1:]:
    if path.endswith(".tgz"):
        with tarfile.open(path) as archive:
            members = archive.getnames()
            manifest = json.load(archive.extractfile("package/package.json"))
            files = {name: archive.extractfile("package/" + name).read()
                     for name in NAMES if "package/" + name in members}
        license = manifest.get("license") or "none"
        third = digest(files.get(NAMES[1]))
    else:
        with zipfile.ZipFile(path) as wheel:
            info = {name.rsplit("/", 1)[-1]: name for name in wheel.namelist() if ".dist-info/" in name}
            metadata = wheel.read(info["METADATA"]).decode()
            files = {name: wheel.read(info[name]) for name in NAMES if name in info}
        license = next((line[9:] for line in metadata.splitlines() if line.startswith("License: ")), "") or "none"
        third = digest(files.get(NAMES[1]))
    print(path.rsplit("/", 1)[-1], license, digest(files.get(NAMES[0])), third,
          digest(files.get(NAMES[2])), sep="\t")
' "$PACKAGES"/*.tgz "$PACKAGES"/*.whl
)
check "packages with a license check" "$CHECKED" "$( (compgen -G "$PACKAGES/*.rpm"
  compgen -G "$PACKAGES/*.deb"; compgen -G "$PACKAGES/*.tgz"; compgen -G "$PACKAGES/*.whl") | wc -l | tr -d ' ')"

# Runs in each install container with the install command as $1. Prints the
# distro, the ELF machine byte of the installed executable, and its version.
# shellcheck disable=SC2016 # expanded by the container's shell
CHECK='
. /etc/os-release
echo "$PRETTY_NAME ($(uname -m))"
if ! sh -c "$1" >/tmp/install.log 2>&1; then
  tail -n 20 /tmp/install.log
  exit 1
fi
binary="$(readlink -f "$(command -v cscf)")"
case "$binary" in
  *.js) binary="${binary%/bin/cscf.js}/vendor/$(node -p "process.platform + \"-\" + process.arch")/cscf" ;;
esac
echo "machine $(od -An -tx1 -j18 -N1 "$binary" | tr -d " ")"
cscf --version'

install_test() {
  local kind=$1 platform=$2 image=$3 install=$4 machine output
  case "$platform" in
    linux/amd64) machine=3e ;;
    linux/arm64) machine=b7 ;;
  esac
  "$REPO_DIR/scripts/docker-pull.sh" --platform "$platform" "$image"
  output="$(docker run --rm --pull never --platform "$platform" -v "$PACKAGES:$PACKAGES:ro" "$image" \
    sh -c "$CHECK" sh "$install" 2>&1)"
  if [ "$(echo "$output" | tail -n 1)" = "cscf $VERSION" ] &&
    [ "$(echo "$output" | sed -n 's/^machine //p')" = "$machine" ]; then
    echo "PASS $kind on $image ($platform): $(echo "$output" | head -n 1), $(echo "$output" | tail -n 1)"
  else
    echo "FAIL $kind on $image ($platform):"
    echo "    ${output//$'\n'/$'\n'    }"
    FAILURES=$((FAILURES + 1))
  fi
}

APT_NPM="apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y -qq npm"
for platform in "${PLATFORMS[@]}"; do
  case "$platform" in
    linux/amd64) arch=x86_64 deb=amd64 ;;
    linux/arm64) arch=aarch64 deb=arm64 ;;
  esac
  echo "== install on $platform"
  rpm="$(package "continuum-supply-chain-firewall-*.$arch.rpm")"
  if expect rpm "$rpm"; then
    for image in "$AMAZON_LINUX" "$SLES"; do
      install_test rpm "$platform" "$image" "rpm -i $rpm"
    done
  fi
  deb="$(package "continuum-supply-chain-firewall_*_$deb.deb")"
  if expect deb "$deb"; then
    for image in "$DEBIAN" "$UBUNTU"; do
      install_test deb "$platform" "$image" "dpkg -i $deb"
    done
  fi
  npm_package="$(package "*continuum-supply-chain-firewall-$VERSION.tgz")"
  if expect npm "$npm_package"; then
    npm_install="npm install -g --no-audit --no-fund $npm_package"
    install_test npm "$platform" "$AMAZON_LINUX" "dnf install -y -q nodejs22 nodejs22-npm && $npm_install"
    install_test npm "$platform" "$SLES" \
      "zypper -q --non-interactive install nodejs22 npm22 && $npm_install"
    install_test npm "$platform" "$DEBIAN" "$APT_NPM && $npm_install"
    install_test npm "$platform" "$UBUNTU" "$APT_NPM && $npm_install"
    install_test npm "$platform" "$ALPINE" "apk add --no-cache -q nodejs npm && $npm_install"
  fi
  pip_install="pip install --no-index --root-user-action=ignore -q"
  manylinux_wheel="$(package "aws_continuum_supply_chain_firewall-*-manylinux*_$arch.whl")"
  if expect wheel "$manylinux_wheel"; then
    install_test wheel "$platform" "$PYTHON_GLIBC" "$pip_install $manylinux_wheel"
  fi
  musllinux_wheel="$(package "aws_continuum_supply_chain_firewall-*-musllinux*_$arch.whl")"
  if expect wheel "$musllinux_wheel"; then
    install_test wheel "$platform" "$PYTHON_MUSL" "$pip_install $musllinux_wheel"
  fi
done

echo "== $FAILURES failed"
[ "$FAILURES" = 0 ]
