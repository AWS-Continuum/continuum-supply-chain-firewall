#!/usr/bin/env bash
# Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
# SPDX-License-Identifier: Apache-2.0
#
# Generate the Decision API client in src/decision/client from the Smithy model
# in codegen/, with the public smithy-rs code generator.
#
# Usage: scripts/generate-decision-client.sh
#        scripts/generate-decision-client.sh --from <generated crate>
#
# With --from, installs a crate the generator already produced instead of
# running it.
#
# Needs Docker, which runs Gradle, and the host's cargo with rustfmt, which
# formats the generated code. Gradle downloads the generator from Maven Central
# and the Gradle Plugin Portal. The module is the generated output with only the
# rewrites below. To change it, change the model or codegen/smithy-build.json
# and run this again.
#
# The generator writes a standalone crate. crates.io accepts a crate only when
# every dependency is on crates.io, so the client is installed as the module
# crate::decision::client instead: its crate-root paths are rewritten, and its
# dependencies must be in Cargo.toml.

set -euo pipefail

REPO_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
WORK_DIR="$REPO_DIR/target/decision-client-codegen"
DEST="$REPO_DIR/src/decision/client"
GENERATED="$WORK_DIR/project/build/smithyprojections/decision-client-codegen/decision-client/rust-client-codegen"

# Copies the generated crate in $1 to $DEST as a module of this crate.
install() {
  local crate=$1 version dependency missing=()
  version="$(sed -n 's/^version = "\(.*\)"$/\1/p' "$crate/Cargo.toml" | head -n 1)"
  # [dependencies.NAME] tables, up to the first table after them.
  while read -r dependency; do
    grep -Eq "^$dependency = " "$REPO_DIR/Cargo.toml" || missing+=("$dependency")
  done < <(sed -n 's/^\[dependencies\.\(.*\)\]$/\1/p' "$crate/Cargo.toml")
  if [ "${#missing[@]}" -gt 0 ]; then
    echo "Cargo.toml lacks the client's dependencies: ${missing[*]}" >&2
    echo "Add them with the versions and features in $crate/Cargo.toml." >&2
    exit 1
  fi

  # Copy next to the old module first. A failed copy leaves the old one in place.
  rm -rf "$DEST.new"
  mkdir -p "$(dirname "$DEST")"
  cp -R "$crate/src" "$DEST.new"
  mv "$DEST.new/lib.rs" "$DEST.new/mod.rs"
  # Doc examples use the client from outside, so they name this crate's
  # module. Code uses it from inside. Edition 2024 reserves `gen`.
  find "$DEST.new" -name '*.rs' -exec perl -pi -e '
    if (m{^\s*//[/!]}) {
      s/continuum_supply_chain_decision_client/continuum_supply_chain_firewall::decision::client/g;
      s/\bcrate::/crate::decision::client::/g;
    } else {
      s/\bcrate::/crate::decision::client::/g;
      s/continuum_supply_chain_decision_client/crate::decision::client/g;
      s/\bgen\b/r#gen/g;
    }' {} +
  # The user agent keeps naming the client's own version, not cscf's.
  perl -pi -e "s/env!\(\"CARGO_PKG_VERSION\"\)/\"$version\"/" "$DEST.new/meta.rs"
  # A crate-level attribute, which a module can't carry.
  perl -ni -e 'print unless /^#!\[cfg_attr\(docsrs, feature\(doc_cfg\)\)\]$/' "$DEST.new/mod.rs"
  # The generated code follows the generator's style, not the lints in
  # Cargo.toml.
  perl -pi -e 'print "#![allow(unreachable_pub, unexpected_cfgs, elided_lifetimes_in_paths, missing_debug_implementations, clippy::all)]\n" if $. == 1' "$DEST.new/mod.rs"
  rm -rf "$DEST"
  mv "$DEST.new" "$DEST"
  (cd "$REPO_DIR" && cargo fmt)
  echo "installed the client in $DEST"
}

case "${1:-}" in
  --from)
    [ $# = 2 ] || { echo "usage: $0 [--from <generated crate>]" >&2; exit 2; }
    install "$(cd "$2" && pwd)"
    exit
    ;;
  "") ;;
  *)
    echo "usage: $0 [--from <generated crate>]" >&2
    exit 2
    ;;
esac

# Gradle 8.14.3 on JDK 17. The digest keeps the image from changing under the tag.
GRADLE_IMAGE="public.ecr.aws/docker/library/gradle:8.14.3-jdk17@sha256:ce50078d456e497bc86b76d386503e84aa45416d85069ad66bc072bf07566b25"

# Build a copy under target/, which keeps Gradle's output out of codegen/.
# The Gradle cache in gradle-home is kept between runs.
rm -rf "$WORK_DIR/project"
mkdir -p "$WORK_DIR/gradle-home" "$WORK_DIR/no-integration-tests"
cp -R "$REPO_DIR/codegen" "$WORK_DIR/project"

# The AWS SDK generator stops unless INTEGRATION_TEST_DIR names a directory
# that exists. It looks there for SDK integration tests. This client has none,
# and an empty directory is enough.
docker run --rm --user "$(id -u):$(id -g)" \
  -v "$WORK_DIR:/work" -w /work/project \
  -e GRADLE_USER_HOME=/work/gradle-home \
  -e INTEGRATION_TEST_DIR=/work/no-integration-tests \
  "$GRADLE_IMAGE" \
  gradle --no-daemon --console=plain smithyBuild

install "$GENERATED"
