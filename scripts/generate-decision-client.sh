#!/usr/bin/env bash
# Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
# SPDX-License-Identifier: Apache-2.0
#
# Generate the Decision API client in vendor/continuum-supply-chain-decision-client
# from the Smithy model in codegen/, with the public smithy-rs code generator.
#
# Usage: scripts/generate-decision-client.sh
#
# Needs Docker, which runs Gradle, and the host's cargo with rustfmt, which
# formats the generated code. Gradle downloads the generator from Maven Central
# and the Gradle Plugin Portal. The vendored crate is exactly the generated
# output. To change it, change the model or codegen/smithy-build.json and run
# this again.

set -euo pipefail

REPO_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
WORK_DIR="$REPO_DIR/target/decision-client-codegen"
DEST="$REPO_DIR/vendor/continuum-supply-chain-decision-client"
GENERATED="$WORK_DIR/project/build/smithyprojections/decision-client-codegen/decision-client/rust-client-codegen"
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

# The generator runs this cargo fmt command itself when cargo is on its PATH.
# The Gradle image has no cargo, which is why the build warns "Failed to run
# cargo fmt". The empty config file stops rustfmt from picking up a
# rustfmt.toml from the repo or from the user's home.
: >"$WORK_DIR/rustfmt.toml"
(cd "$GENERATED" && cargo fmt -- --config-path "$WORK_DIR/rustfmt.toml" --config max_width=150)

# Copy next to the old crate first. A failed copy leaves the old one in place.
rm -rf "$DEST.new"
cp -R "$GENERATED" "$DEST.new"
rm -rf "$DEST"
mv "$DEST.new" "$DEST"
echo "generated $DEST"
