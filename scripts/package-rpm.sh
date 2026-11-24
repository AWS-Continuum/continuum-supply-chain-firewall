#!/usr/bin/env bash
# Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
# SPDX-License-Identifier: Apache-2.0
#
# Usage: scripts/package-rpm.sh <dist-dir> <out-dir>
#
# Writes continuum-supply-chain-firewall-<version>-1.<x86_64|aarch64>.rpm for
# each Linux executable.

# shellcheck source=scripts/package-common.sh
source "$(dirname "${BASH_SOURCE[0]}")/package-common.sh"

nfpm_packages rpm
