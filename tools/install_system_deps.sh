#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Marcel Petrick <mail@marcelpetrick.it>
#
# install_system_deps.sh - install the native build and runtime dependencies.
#
# Usage: tools/install_system_deps.sh
#
# Supports Debian/Ubuntu (apt, used by GitHub Actions and the Docker build) and
# Arch/Manjaro (pacman). Installs the ALSA, fontconfig and xkbcommon development
# files Slint and the audio backend link against, the X11 libraries plus Xvfb for
# headless UI checks, and the runtime tools yt-dlp, ffmpeg and ffprobe.

set -euo pipefail

SUDO=""
if [[ "$(id -u)" -ne 0 ]]; then
    SUDO="sudo"
fi

if command -v apt-get >/dev/null 2>&1; then
    ${SUDO} apt-get update
    ${SUDO} env DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends \
        pkg-config libasound2-dev libfontconfig1-dev libxkbcommon-dev libxkbcommon-x11-0 \
        libx11-xcb1 libxcursor1 libxi6 libxrandr2 libwayland-client0 libgl1 \
        xvfb xauth x11-apps imagemagick ffmpeg python3 python3-pip pipx fonts-dejavu-core
    if ! command -v yt-dlp >/dev/null 2>&1; then
        pipx install yt-dlp
        pipx ensurepath
        if [[ -n "${GITHUB_PATH:-}" ]]; then
            printf '%s\n' "${HOME}/.local/bin" >>"${GITHUB_PATH}"
        fi
    fi
elif command -v pacman >/dev/null 2>&1; then
    ${SUDO} pacman -S --needed --noconfirm alsa-lib fontconfig libxkbcommon \
        xorg-server-xvfb xorg-xauth imagemagick ffmpeg yt-dlp
else
    printf 'Unsupported distribution: install ALSA, fontconfig, xkbcommon, Xvfb, ffmpeg, yt-dlp\n' >&2
    exit 1
fi
