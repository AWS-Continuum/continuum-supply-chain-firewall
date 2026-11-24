#!/usr/bin/env bash
# Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
# SPDX-License-Identifier: Apache-2.0
#
# Usage: scripts/test-gems.sh <packages-dir> [linux/amd64|linux/arm64]
#
# Verifies every gem's .sha256, then installs the gem for the platform it runs
# on and runs `cscf --version`. The gem must carry the Cargo.toml version and
# the repo's LICENSE, NOTICE and THIRD-PARTY-LICENSES. Without a platform it
# installs on this machine, for the macOS and Windows GitHub runners. With one
# it installs in a Ruby container of that platform, on glibc and on Alpine, and
# needs Docker.

set -uo pipefail

if [ $# -lt 1 ] || [ $# -gt 2 ]; then
  echo "usage: $0 <packages-dir> [linux/amd64|linux/arm64]" >&2
  exit 2
fi
case "${2:-}" in
  "" | linux/amd64 | linux/arm64) PLATFORM="${2:-}" ;;
  *)
    echo "unknown platform $2, want linux/amd64 or linux/arm64" >&2
    exit 2
    ;;
esac
REPO_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
VERSION="$(sed -n 's/^version = "\(.*\)"$/\1/p' "$REPO_DIR/Cargo.toml" | head -n 1)"
GEM_VERSION="${VERSION/-/.pre.}"
PACKAGES="$(cd "$1" && pwd)"
FAILURES=0

RUBY_GLIBC=public.ecr.aws/docker/library/ruby:4.0.5-slim-trixie
RUBY_MUSL=public.ecr.aws/docker/library/ruby:4.0.5-alpine3.24

echo "== checksums"
while read -r line; do
  case "$line" in
    *": OK") echo "PASS ${line%: OK} checksum" ;;
    *"WARNING: "*) ;;
    *)
      echo "FAIL $line"
      FAILURES=$((FAILURES + 1))
      ;;
  esac
done < <(
  cd "$PACKAGES" || exit
  if command -v sha256sum >/dev/null; then
    sha256sum -c ./*.sha256 2>&1
  else
    shasum -a 256 -c ./*.sha256 2>&1
  fi
)

# Picks the gem whose platform matches this machine and checks its version and
# licenses. Arguments: <packages-dir> <gem version> <repo dir>.
PICK='
require "digest"
require "rubygems/package"
require "tmpdir"
dir, version, repo = ARGV
gem = Dir[File.join(dir, "*.gem")].find { |file| Gem::Package.new(file).spec.platform === Gem::Platform.local }
abort "no gem for #{Gem::Platform.local}" unless gem
spec = Gem::Package.new(gem).spec
abort "#{File.basename(gem)} is version #{spec.version}, want #{version}" unless spec.version.to_s == version
Dir.mktmpdir do |out|
  Gem::Package.new(gem).extract_files(out)
  %w[LICENSE NOTICE THIRD-PARTY-LICENSES].each do |name|
    abort "#{File.basename(gem)} ships a different #{name}" unless Digest::SHA256.file(File.join(out, name)).hexdigest == Digest::SHA256.file(File.join(repo, name)).hexdigest
  end
end
puts gem
'

# Installs into a temporary GEM_HOME and prints the command's output. $1 is
# PICK, then the arguments PICK takes.
# shellcheck disable=SC2016 # expanded by the shell that runs it
INSTALL='
set -eu
work="$(mktemp -d)"
if command -v cygpath >/dev/null; then work="$(cygpath -m "$work")"; fi
gem_file="$(ruby -e "$1" "$2" "$3" "$4")"
export GEM_HOME="$work/gems" GEM_PATH="$work/gems"
gem install --local --no-document --bindir "$work/bin" "$gem_file" >/dev/null
case "$(uname -s)" in
  MINGW* | MSYS*) run="ruby $work/bin/cscf" ;;
  *) run="$work/bin/cscf" ;;
esac
echo "$(basename "$gem_file"): $($run --version)"
'

# Usage: install_test <label> <command prefix...>
install_test() {
  local label=$1 output
  shift
  output="$("$@" sh -c "$INSTALL" sh "$PICK" "$PACKAGES" "$GEM_VERSION" "$REPO_DIR" 2>&1)"
  if [ "$(echo "$output" | tail -n 1 | sed 's/^[^:]*: //')" = "cscf $VERSION" ]; then
    echo "PASS $label: $(echo "$output" | tail -n 1)"
  else
    echo "FAIL $label:"
    echo "    ${output//$'\n'/$'\n'    }"
    FAILURES=$((FAILURES + 1))
  fi
}

if [ -z "$PLATFORM" ]; then
  echo "== install on this machine"
  if command -v cygpath >/dev/null; then
    PACKAGES="$(cygpath -m "$PACKAGES")"
    REPO_DIR="$(cygpath -m "$REPO_DIR")"
  fi
  install_test "gem ($(ruby -e 'print Gem::Platform.local'))" env
else
  echo "== install on $PLATFORM"
  for image in "$RUBY_GLIBC" "$RUBY_MUSL"; do
    "$REPO_DIR/scripts/docker-pull.sh" --platform "$PLATFORM" "$image"
    install_test "gem on $image ($PLATFORM)" \
      docker run --rm --pull never --platform "$PLATFORM" -v "$PACKAGES:$PACKAGES:ro" -v "$REPO_DIR:$REPO_DIR:ro" "$image"
  done
fi

echo "== $FAILURES failed"
[ "$FAILURES" = 0 ]
