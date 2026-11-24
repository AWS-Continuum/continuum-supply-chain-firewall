#!/usr/bin/env bash
# Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
# SPDX-License-Identifier: Apache-2.0
#
# Usage: scripts/docker-pull.sh [--if-missing] [--platform <platform>] <image>
#
# Pulls an image, retrying a failed pull up to 4 more times with waits of
# about 5, 10, 20 and 40 seconds. ECR Public allows 1 image pull per second
# without a login and answers the others with "toomanyrequests: Rate
# exceeded", and GitHub runners hit that limit. "Data limit exceeded" means
# the anonymous monthly transfer quota for the runner's IP is used up, which
# no retry outlasts, so that fails at once; logging in to public.ecr.aws
# avoids both limits.
#
# With --if-missing, it pulls only when no copy for the platform is present
# locally, as `docker run` does. When a pull fails but a copy for the platform
# is present locally, it uses that copy.

set -uo pipefail

USAGE="usage: $0 [--if-missing] [--platform <platform>] <image>"
IF_MISSING=no
PLATFORM=""
while [ $# -gt 1 ]; do
  case "$1" in
    --if-missing)
      IF_MISSING=yes
      shift
      ;;
    --platform)
      PLATFORM=$2
      shift 2
      ;;
    *) break ;;
  esac
done
if [ $# -ne 1 ] || [ -z "$1" ] || [ "${1#-}" != "$1" ]; then
  echo "$USAGE" >&2
  exit 2
fi
IMAGE=$1
ATTEMPTS=5
PLATFORM_ARGS=()
if [ -n "$PLATFORM" ]; then
  PLATFORM_ARGS=(--platform "$PLATFORM")
fi

# Whether a copy of the image for the platform is present locally; without
# --platform, any copy counts. `docker image inspect --platform` exits 0 with
# an empty platform when only another platform's copy is present, which is
# why the platform it prints is compared.
has_local_copy() {
  if [ -z "$PLATFORM" ]; then
    docker image inspect "$IMAGE" >/dev/null 2>&1
  else
    [ "$(docker image inspect --platform "$PLATFORM" --format '{{.Os}}/{{.Architecture}}' "$IMAGE" 2>/dev/null)" = "$PLATFORM" ]
  fi
}

if [ "$IF_MISSING" = yes ] && has_local_copy; then
  exit 0
fi

delay=5
for ((attempt = 1; attempt <= ATTEMPTS; attempt++)); do
  if error="$(docker pull -q ${PLATFORM_ARGS[@]+"${PLATFORM_ARGS[@]}"} "$IMAGE" 2>&1 >/dev/null)"; then
    exit 0
  fi
  echo "$error" >&2
  if has_local_copy; then
    echo "docker pull $IMAGE failed, using the local copy" >&2
    exit 0
  fi
  if [[ "$error" == *"Data limit exceeded"* ]]; then
    echo "docker pull $IMAGE failed: the anonymous ECR Public data limit is used up; log in to public.ecr.aws" >&2
    exit 1
  fi
  if [ "$attempt" -lt "$ATTEMPTS" ]; then
    pause=$((delay + RANDOM % 5))
    echo "docker pull $IMAGE failed (attempt $attempt of $ATTEMPTS), retrying in ${pause}s" >&2
    sleep "$pause"
    delay=$((delay * 2))
  fi
done
echo "docker pull $IMAGE failed $ATTEMPTS times" >&2
exit 1
