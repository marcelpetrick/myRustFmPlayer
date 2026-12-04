#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Marcel Petrick <mail@marcelpetrick.it>
#
# compare_look_and_feel.sh - side-by-side screenshots and startup/idle figures of
# upstream (PyQt6) and the rewrite (Slint) on the same demo library.
#
# Usage: tools/compare_look_and_feel.sh UPSTREAM_COMMAND [REWRITE_BINARY] [RUNS]
#        e.g. tools/compare_look_and_feel.sh ~/upvenv/bin/my-lastfm-player
#        (defaults: target/release/my-rust-fm-player, 3 runs)
#
# Every launch gets its own Xvfb (1280x900x24, started with -displayfd, never the
# user's display) and throw-away XDG data/config directories holding the demo
# library of tools/make_demo_screenshot.sh. A stub yt-dlp on PATH keeps both
# programs offline. Only processes started here are stopped, by PID.
#
# Writes docs/media/compare-<theme>-<lang>.png for light/en, dark/en and light/de
# (upstream left, rewrite right, black screen border trimmed, max 1600 px wide)
# and prints JSON: time until the main window exists on the X server (RUNS runs),
# CPU used in the 10 s after the window settled, and peak RSS (VmHWM) at the end.
# Needs Xvfb, ImageMagick (magick), ffmpeg and python3.

set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
upstream="${1:?usage: compare_look_and_feel.sh UPSTREAM_COMMAND [REWRITE_BINARY] [RUNS]}"
rewrite="${2:-target/release/my-rust-fm-player}"
runs="${3:-3}"
settle_s=6
idle_s=10
work="$(mktemp -d)"  # honours TMPDIR
started=()

stop_started() {
    local pid children
    # Stop the started processes and their descendants (stub yt-dlp), newest first.
    for ((i = ${#started[@]} - 1; i >= 0; i--)); do
        pid="${started[i]}"
        children="$(descendants "${pid}")"
        kill ${children} "${pid}" 2>/dev/null || true
        wait "${pid}" 2>/dev/null || true
    done
    started=()
}
descendants() {
    local child
    for child in $(pgrep -P "$1" || true); do
        descendants "${child}"
        printf '%s ' "${child}"
    done
}
trap 'stop_started; rm -rf "${work}"' EXIT

# xwin.py DISPLAY PREFIX TIMEOUT_S: wait until a top-level window whose name starts
# with PREFIX exists; print the milliseconds elapsed since the epoch nanoseconds
# given in $START_NS. Plain libX11 via ctypes, so no xdotool/xwininfo is needed.
cat >"${work}/xwin.py" <<'PY'
import ctypes, ctypes.util, os, sys, time
x = ctypes.cdll.LoadLibrary(ctypes.util.find_library("X11"))
x.XOpenDisplay.restype = ctypes.c_void_p
x.XOpenDisplay.argtypes = [ctypes.c_char_p]
x.XDefaultRootWindow.restype = ctypes.c_ulong
x.XDefaultRootWindow.argtypes = [ctypes.c_void_p]
x.XQueryTree.argtypes = [ctypes.c_void_p, ctypes.c_ulong] + [ctypes.POINTER(ctypes.c_ulong)] * 2 + [
    ctypes.POINTER(ctypes.POINTER(ctypes.c_ulong)), ctypes.POINTER(ctypes.c_uint)]
x.XFetchName.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.POINTER(ctypes.c_char_p)]
x.XFree.argtypes = [ctypes.c_void_p]
display, prefix, deadline = sys.argv[1].encode(), sys.argv[2].encode(), time.time() + float(sys.argv[3])
dpy = None
while time.time() < deadline:
    dpy = dpy or x.XOpenDisplay(display)
    if dpy:
        root, parent, kids, n = ctypes.c_ulong(), ctypes.c_ulong(), ctypes.POINTER(ctypes.c_ulong)(), ctypes.c_uint()
        if x.XQueryTree(dpy, x.XDefaultRootWindow(dpy), ctypes.byref(root), ctypes.byref(parent), ctypes.byref(kids), ctypes.byref(n)):
            for i in range(n.value):
                name = ctypes.c_char_p()
                if x.XFetchName(dpy, kids[i], ctypes.byref(name)) and name.value:
                    if name.value.startswith(prefix):
                        print((time.time_ns() - int(os.environ["START_NS"])) // 1_000_000)
                        sys.exit(0)
            if n.value:
                x.XFree(kids)
    time.sleep(0.01)
sys.exit(1)
PY

# Demo library and settings, identical to tools/make_demo_screenshot.sh.
make_sandbox() {
    local sandbox="$1" theme="$2" lang="$3" data
    data="${sandbox}/data/myLastFmPlayer"
    mkdir -p "${data}/tracks" "${sandbox}/config/Marcel Petrick" "${sandbox}/bin"
    cp -r "${work}/downloads" "${data}/downloads"
    sed "s#@DOWNLOADS@#${data}/downloads#g" "${work}/demo.json.in" >"${data}/tracks/demo.json"
    cat >"${sandbox}/config/Marcel Petrick/myLastFmPlayer.conf" <<INI
[appearance]
language=${lang}
theme=${theme}

[lastfm]
lastusername=demo

[window]
width=1120
height=720
INI
    # A yt-dlp that never answers: startup re-checks stay "Searching", offline.
    printf '#!/bin/sh\nsleep 30\n' >"${sandbox}/bin/yt-dlp"
    chmod +x "${sandbox}/bin/yt-dlp"
}

mkdir -p "${work}/downloads"
for spec in "Wilco - Hummingbird:440" "Weezer - My Name Is Jonas:550" "Ween - Japanese Cowboy:660"; do
    ffmpeg -v error -f lavfi -i "sine=frequency=${spec##*:}:duration=3" -c:a libvorbis "${work}/downloads/${spec%:*}.ogg"
done
cat >"${work}/demo.json.in" <<'JSON'
[
  {"artist": "Zach Gill", "title": "Silent Night", "lastfm_url": null, "loved_at": "20231224-201500", "youtube_url": null, "local_path": null, "status": "Fetched", "lookup_attempts": 0, "download_attempts": 0, "error": null, "file_type": null, "bitrate_kbps": null},
  {"artist": "Wolf Parade", "title": "I'll Believe in Anything", "lastfm_url": null, "loved_at": "20231102-101010", "youtube_url": "https://www.youtube.com/watch?v=x1", "local_path": null, "status": "Downloading", "lookup_attempts": 0, "download_attempts": 0, "error": null, "file_type": null, "bitrate_kbps": null},
  {"artist": "Wilco", "title": "Hummingbird", "lastfm_url": null, "loved_at": "20230915-083000", "youtube_url": "https://www.youtube.com/watch?v=x2", "local_path": "@DOWNLOADS@/Wilco - Hummingbird.ogg", "status": "Downloaded", "lookup_attempts": 0, "download_attempts": 0, "error": null, "file_type": "WEBM", "bitrate_kbps": 129},
  {"artist": "Weezer", "title": "My Name Is Jonas", "lastfm_url": null, "loved_at": "20230801-120000", "youtube_url": "https://www.youtube.com/watch?v=x3", "local_path": "@DOWNLOADS@/Weezer - My Name Is Jonas.ogg", "status": "Downloaded", "lookup_attempts": 0, "download_attempts": 0, "error": null, "file_type": "M4A", "bitrate_kbps": 128},
  {"artist": "Ween", "title": "Japanese Cowboy", "lastfm_url": null, "loved_at": "20230704-090000", "youtube_url": "https://www.youtube.com/watch?v=x4", "local_path": "@DOWNLOADS@/Ween - Japanese Cowboy.ogg", "status": "Downloaded", "lookup_attempts": 0, "download_attempts": 0, "error": null, "file_type": "WEBM", "bitrate_kbps": 160},
  {"artist": "Vusi Mahlasela", "title": "When You Come Back", "lastfm_url": null, "loved_at": "20230512-181500", "youtube_url": "https://www.youtube.com/watch?v=x5", "local_path": null, "status": "Queued", "lookup_attempts": 0, "download_attempts": 0, "error": null, "file_type": null, "bitrate_kbps": null},
  {"artist": "The Unknowns", "title": "Lost Demo", "lastfm_url": null, "loved_at": "20230411-070000", "youtube_url": null, "local_path": null, "status": "Not found", "lookup_attempts": 3, "download_attempts": 0, "error": null, "file_type": null, "bitrate_kbps": null},
  {"artist": "Talking Heads", "title": "This Must Be the Place", "lastfm_url": null, "loved_at": "20230310-221500", "youtube_url": "https://www.youtube.com/watch?v=x6", "local_path": null, "status": "Failed", "lookup_attempts": 0, "download_attempts": 3, "error": "ERROR: HTTP Error 403: Forbidden", "file_type": null, "bitrate_kbps": null}
]
JSON

# run_app NAME COMMAND THEME LANG PREFIX SHOT: start Xvfb and the app, wait for the
# window, optionally screenshot (SHOT non-empty) or measure idle CPU/RSS.
# Prints "startup_ms [cpu_percent rss_mib]".
run_app() {
    local name="$1" command="$2" theme="$3" lang="$4" prefix="$5" shot="$6"
    local sandbox="${work}/${name}-$$-${RANDOM}" fdfile display app ms t0 t1 hz rss
    make_sandbox "${sandbox}" "${theme}" "${lang}"
    fdfile="${sandbox}/display"
    Xvfb -displayfd 3 -screen 0 1280x900x24 -nolisten tcp 3>"${fdfile}" >/dev/null 2>&1 &
    started+=($!)
    for _ in $(seq 100); do [[ -s "${fdfile}" ]] && break; sleep 0.05; done
    display=":$(tr -d '[:space:]' <"${fdfile}")"
    START_NS="$(date +%s%N)"
    export START_NS
    env -u WAYLAND_DISPLAY DISPLAY="${display}" PATH="${sandbox}/bin:${PATH}" \
        XDG_DATA_HOME="${sandbox}/data" XDG_CONFIG_HOME="${sandbox}/config" \
        QT_QPA_PLATFORM=xcb MY_RUST_FM_PLAYER_AUDIO=null RUST_LOG=off \
        ${command} >"${sandbox}/app.log" 2>&1 &
    app=$!
    started+=("${app}")
    ms="$(python3 "${work}/xwin.py" "${display}" "${prefix}" 30)" || {
        echo "${name}: no window '${prefix}' within 30 s" >&2
        cat "${sandbox}/app.log" >&2
        stop_started
        exit 1
    }
    sleep "${settle_s}"
    if [[ -n "${shot}" ]]; then
        import -display "${display}" -window root "${shot}"
        printf '%s\n' "${ms}"
    else
        hz="$(getconf CLK_TCK)"
        t0="$(awk '{print $14 + $15}' "/proc/${app}/stat")"
        sleep "${idle_s}"
        t1="$(awk '{print $14 + $15}' "/proc/${app}/stat")"
        rss="$(awk '/VmHWM/ {print int($2 / 1024)}' "/proc/${app}/status")"
        awk -v ms="${ms}" -v d="$((t1 - t0))" -v hz="${hz}" -v s="${idle_s}" -v rss="${rss}" \
            'BEGIN { printf "%s %.2f %s\n", ms, 100 * d / hz / s, rss }'
    fi
    stop_started
    rm -rf "${sandbox}"
}

rewrite_version="$("${rewrite}" --version | awk '{print $NF}')"
upstream_label="upstream v0.0.214 (PyQt6)"
rewrite_label="rewrite v${rewrite_version} (Slint)"
mkdir -p docs/media
for combo in light:en dark:en light:de; do
    theme="${combo%:*}" lang="${combo#*:}"
    run_app upstream "${upstream}" "${theme}" "${lang}" "myLastFmPlayer v" "${work}/up.png" >/dev/null
    run_app rewrite "${rewrite}" "${theme}" "${lang}" "myRustFmPlayer v" "${work}/re.png" >/dev/null
    for side in up re; do
        magick "${work}/${side}.png" -fuzz 2% -trim +repage "${work}/${side}-trim.png"
    done
    magick montage -pointsize 26 -background '#d0d0d0' \
        -label "${upstream_label}" "${work}/up-trim.png" \
        -label "${rewrite_label}" "${work}/re-trim.png" \
        -tile 2x1 -geometry +12+12 "${work}/pair.png"
    magick "${work}/pair.png" -resize '1600x>' -strip -dither None -colors 256 \
        "PNG8:docs/media/compare-${theme}-${lang}.png"
    echo "wrote docs/media/compare-${theme}-${lang}.png" >&2
done

# series NAME COMMAND PREFIX: RUNS launches (light/en); JSON with per-run values and medians.
series() {
    local name="$1" command="$2" prefix="$3" lines
    lines="$(for _ in $(seq "${runs}"); do run_app "${name}" "${command}" light en "${prefix}" ""; done)"
    printf '%s\n' "${lines}" | awk '
        function median(a, n,   i, j, t) {
            for (i = 1; i <= n; i++) for (j = i + 1; j <= n; j++) if (a[j] < a[i]) { t = a[i]; a[i] = a[j]; a[j] = t }
            return a[int((n + 1) / 2)]
        }
        function list(a, n,   i, s) { s = a[1]; for (i = 2; i <= n; i++) s = s ", " a[i]; return "[" s "]" }
        { ms[NR] = $1; cpu[NR] = $2; rss[NR] = $3 }
        END {
            printf "{\"startup_ms\": %s, \"startup_ms_median\": %s, ", list(ms, NR), median(ms, NR)
            printf "\"idle_cpu_percent\": %s, \"idle_cpu_percent_median\": %s, ", list(cpu, NR), median(cpu, NR)
            printf "\"idle_peak_rss_mib\": %s, \"idle_peak_rss_mib_median\": %s}", list(rss, NR), median(rss, NR)
        }'
}

upstream_json="$(series upstream "${upstream}" "myLastFmPlayer v")"
rewrite_json="$(series rewrite "${rewrite}" "myRustFmPlayer v")"
printf '{\n  "runs": %s,\n  "settle_seconds": %s,\n  "idle_window_seconds": %s,\n  "rewrite_version": "%s",\n  "upstream": %s,\n  "rewrite": %s\n}\n' \
    "${runs}" "${settle_s}" "${idle_s}" "${rewrite_version}" "${upstream_json}" "${rewrite_json}"
