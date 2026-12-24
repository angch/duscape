#!/usr/bin/env bash
# Runs on Linux or macOS with Docker, without contacting an existing desktop session.
set -euo pipefail
repo=$(cd "$(dirname "$0")/../.." && pwd)
mkdir -p "$repo/target/wayland-validation"
docker build -t duscape-wayland-tests "$repo/fixtures/wayland"
docker run --rm \
    --mount "type=bind,source=$repo,target=/source,readonly" \
    --mount "type=bind,source=$repo/target/wayland-validation,target=/out" \
    --volume duscape-wayland-registry:/usr/local/cargo/registry \
    --volume duscape-wayland-target:/target \
    --tmpfs /tmp:rw,size=512m \
    duscape-wayland-tests
