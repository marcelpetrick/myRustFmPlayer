#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Marcel Petrick <mail@marcelpetrick.it>
#
# ui_smoke.sh - start the real binary headless and save a screenshot of its window.
#
# Usage: tools/ui_smoke.sh BINARY OUTPUT.png
#
# Runs BINARY --screenshot OUTPUT.png under a virtual X server (xvfb-run) with
# throw-away XDG data/config directories, so neither the user's library nor their
# settings are touched. Fails when the process fails, times out (60 s) or the PNG
# is missing or implausibly small (a blank window).

set -euo pipefail

binary="${1:?usage: ui_smoke.sh BINARY OUTPUT.png}"
output="${2:?usage: ui_smoke.sh BINARY OUTPUT.png}"
sandbox="$(mktemp -d)"
trap 'rm -rf "${sandbox}"' EXIT
mkdir -p "${sandbox}/data" "${sandbox}/config" "$(dirname "${output}")"
rm -f "${output}"

runner=()
if [[ -z "${DISPLAY:-}" || "${UI_SMOKE_FORCE_XVFB:-1}" == "1" ]]; then
    runner=(xvfb-run -a -s "-screen 0 1280x900x24")
fi

env -u WAYLAND_DISPLAY XDG_DATA_HOME="${sandbox}/data" XDG_CONFIG_HOME="${sandbox}/config" \
    RUST_LOG=warn timeout 60 "${runner[@]}" "${binary}" --screenshot "${output}"

if [[ ! -s "${output}" ]]; then
    printf 'no screenshot was written to %s\n' "${output}" >&2
    exit 1
fi
size="$(stat -c %s "${output}")"
if [[ "${size}" -lt 20000 ]]; then
    printf 'screenshot %s is only %s bytes; the window looks blank\n' "${output}" "${size}" >&2
    exit 1
fi
printf 'ui smoke ok: %s (%s bytes)\n' "${output}" "${size}"
