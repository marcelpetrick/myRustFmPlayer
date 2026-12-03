#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Marcel Petrick <mail@marcelpetrick.it>
#
# docker_check.sh - build the container image and prove that it works.
#
# Usage: tools/docker_check.sh [IMAGE_TAG] [SCREENSHOT.png]
#
# 1. docker build (the commit hash is passed as BUILD_COMMIT)
# 2. --version prints the product banner
# 3. --self-check finds yt-dlp, ffmpeg and ffprobe inside the image
# 4. the GUI renders headless under the image's own Xvfb and writes a screenshot
#    (default: target/pipeline/docker-ui.png), which must not be blank
# The image is kept so it can be run or pushed afterwards.

set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

tag="${1:-my-rust-fm-player:local}"
screenshot="${2:-target/pipeline/docker-ui.png}"
commit="$(git rev-parse --short=6 HEAD 2>/dev/null || true)"

docker build --build-arg "BUILD_COMMIT=${commit}" -t "${tag}" .
docker run --rm "${tag}" --version
docker run --rm "${tag}" --self-check

out_dir="$(mktemp -d)"
trap 'rm -rf "${out_dir}"' EXIT
chmod 777 "${out_dir}"
# xvfb-run waits forever for Xvfb's ready signal inside containers, so the
# X server is started directly; --init reaps it and timeout bounds the run.
timeout 180 docker run --rm --init -v "${out_dir}:/out" -e RUST_LOG=warn \
    -e MY_RUST_FM_PLAYER_AUDIO=null --entrypoint sh "${tag}" -c \
    'Xvfb :99 -screen 0 1280x900x24 -nolisten tcp >/dev/null 2>&1 & sleep 2;
     DISPLAY=:99 timeout 60 my-rust-fm-player --screenshot /out/docker-ui.png'

mkdir -p "$(dirname "${screenshot}")"
cp "${out_dir}/docker-ui.png" "${screenshot}"
size="$(stat -c %s "${screenshot}")"
if [[ "${size}" -lt 20000 ]]; then
    printf 'container screenshot is only %s bytes; the window looks blank\n' "${size}" >&2
    exit 1
fi
printf 'docker check ok: %s, screenshot %s (%s bytes)\n' "${tag}" "${screenshot}" "${size}"
