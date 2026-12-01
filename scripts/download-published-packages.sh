#!/usr/bin/env bash
# Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
# SPDX-License-Identifier: Apache-2.0
#
# Usage: scripts/download-published-packages.sh <packages-dir>
#
# Downloads the Cargo.toml version's npm package from npmjs.com and its wheels
# from PyPI into <packages-dir>, each with a .sha256 file, so
# scripts/test-host-packages.sh and scripts/test-linux-packages.sh test what
# the registries serve. npm pack checks the tarball against the registry's
# integrity hash, and each wheel must match the SHA-256 PyPI lists for it.

set -euo pipefail

if [ $# -ne 1 ]; then
  echo "usage: $0 <packages-dir>" >&2
  exit 2
fi
REPO_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
VERSION="$(sed -n 's/^version = "\(.*\)"$/\1/p' "$REPO_DIR/Cargo.toml" | head -n 1)"
mkdir -p "$1"
PACKAGES="$(cd "$1" && pwd)"
sha256() {
  (sha256sum "$1" 2>/dev/null || shasum -a 256 "$1") | cut -d ' ' -f 1
}

tarball="$(npm pack --silent --registry https://registry.npmjs.org/ \
  --pack-destination "$PACKAGES" "@aws-continuum/continuum-supply-chain-firewall@$VERSION")"
echo "$(sha256 "$PACKAGES/$tarball")  $tarball" >"$PACKAGES/$tarball.sha256"
echo "$tarball"

python3 - "$VERSION" "$PACKAGES" <<'EOF'
import hashlib, json, pathlib, sys, urllib.request

version, packages = sys.argv[1], pathlib.Path(sys.argv[2])
url = f"https://pypi.org/pypi/aws-continuum-supply-chain-firewall/{version}/json"
with urllib.request.urlopen(url) as response:
    wheels = [f for f in json.load(response)["urls"] if f["filename"].endswith(".whl")]
if not wheels:
    sys.exit(f"PyPI has no wheels for {version}")
for wheel in wheels:
    with urllib.request.urlopen(wheel["url"]) as response:
        data = response.read()
    digest = hashlib.sha256(data).hexdigest()
    if digest != wheel["digests"]["sha256"]:
        sys.exit(f"{wheel['filename']}: got SHA-256 {digest}, PyPI lists {wheel['digests']['sha256']}")
    (packages / wheel["filename"]).write_bytes(data)
    (packages / f"{wheel['filename']}.sha256").write_text(f"{digest}  {wheel['filename']}\n")
    print(wheel["filename"])
EOF
