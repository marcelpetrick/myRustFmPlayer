#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Marcel Petrick <mail@marcelpetrick.it>
#
# measure_runtime.sh - compare idle memory of the rewrite and of upstream.
#
# Usage: tools/measure_runtime.sh REWRITE_BINARY UPSTREAM_COMMAND [RUNS]
#
# Starts each program RUNS times (default 5) under its own Xvfb with empty XDG
# directories, waits 5 s for the window to settle, reads the peak resident set
# size (VmHWM) of the process and stops it. Prints JSON with median and range in
# MiB, plus the size of the rewrite binary. Both programs see the same screen size,
# fonts and an empty library.

set -euo pipefail
rewrite="${1:?usage: measure_runtime.sh REWRITE_BINARY UPSTREAM_COMMAND [RUNS]}"
upstream="${2:?usage: measure_runtime.sh REWRITE_BINARY UPSTREAM_COMMAND [RUNS]}"
runs="${3:-5}"

measure_once() {
    local command="$1" sandbox pid hwm
    sandbox="$(mktemp -d)"
    mkdir -p "${sandbox}/data" "${sandbox}/config"
    env -u WAYLAND_DISPLAY XDG_DATA_HOME="${sandbox}/data" XDG_CONFIG_HOME="${sandbox}/config" \
        QT_QPA_PLATFORM=xcb MY_RUST_FM_PLAYER_AUDIO=null RUST_LOG=off \
        xvfb-run -a -s "-screen 0 1280x900x24" ${command} >/dev/null 2>&1 &
    local runner=$!
    sleep 5
    # The measured program is the child of xvfb-run that is not the X server.
    pid=""
    for child in $(pgrep -P "${runner}" || true); do
        if [[ "$(cat "/proc/${child}/comm" 2>/dev/null)" != "Xvfb" ]]; then
            pid="${child}"
        fi
    done
    hwm="$(awk '/VmHWM/ {print $2}' "/proc/${pid}/status" 2>/dev/null || echo 0)"
    pkill -P "${runner}" >/dev/null 2>&1 || true
    kill "${pid}" >/dev/null 2>&1 || true
    wait "${runner}" 2>/dev/null || true
    rm -rf "${sandbox}"
    printf '%s\n' "$((hwm / 1024))"
}

series() {
    local command="$1" values=()
    for _ in $(seq "${runs}"); do
        values+=("$(measure_once "${command}")")
    done
    printf '%s\n' "${values[@]}" | sort -n | awk '
        { v[NR] = $1 }
        END { printf "{\"median_mib\": %s, \"min_mib\": %s, \"max_mib\": %s}", v[int((NR + 1) / 2)], v[1], v[NR] }'
}

binary_size="$(stat -c %s "${rewrite}")"
printf '{\n  "runs": %s,\n  "rewrite_idle_peak_rss": %s,\n  "upstream_idle_peak_rss": %s,\n  "rewrite_binary_bytes": %s\n}\n' \
    "${runs}" "$(series "${rewrite}")" "$(series "${upstream}")" "${binary_size}"
