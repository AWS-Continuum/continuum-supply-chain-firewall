#!/usr/bin/env bash
# Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
# SPDX-License-Identifier: Apache-2.0
#
# Usage: scripts/package-deb.sh <dist-dir> <out-dir>
#
# Writes continuum-supply-chain-firewall_<version>_<amd64|arm64>.deb for each
# Linux executable.

# shellcheck source=scripts/package-common.sh
source "$(dirname "${BASH_SOURCE[0]}")/package-common.sh"

nfpm_packages deb
