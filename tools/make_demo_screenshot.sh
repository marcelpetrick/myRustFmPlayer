#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Marcel Petrick <mail@marcelpetrick.it>
#
# make_demo_screenshot.sh - render the README screenshot from a demo library.
#
# Usage: tools/make_demo_screenshot.sh [THEME] [OUTPUT.png]
#        (defaults: lilac, docs/media/screenshot.png)
#
# Builds a throw-away XDG data/config directory with a small library in every
# status (downloaded tracks point to real audio files generated with ffmpeg),
# remembers the user "demo", selects THEME, and runs the release binary with
# --screenshot under Xvfb. A stub yt-dlp keeps it offline; nothing outside the
# temporary directory is touched.

set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
theme="${1:-lilac}"
output="${2:-docs/media/screenshot.png}"
sandbox="$(mktemp -d)"
trap 'rm -rf "${sandbox}"' EXIT
data="${sandbox}/data/myLastFmPlayer"
mkdir -p "${data}/tracks" "${data}/downloads" "${sandbox}/config/Marcel Petrick"

audio() {
    ffmpeg -v error -f lavfi -i "sine=frequency=$2:duration=3" -c:a libvorbis "${data}/downloads/$1.ogg"
    printf '%s' "${data}/downloads/$1.ogg"
}
a="$(audio "Wilco - Hummingbird" 440)"
b="$(audio "Weezer - My Name Is Jonas" 550)"
c="$(audio "Ween - Japanese Cowboy" 660)"

cat >"${data}/tracks/demo.json" <<JSON
[
  {"artist": "Zach Gill", "title": "Silent Night", "lastfm_url": null, "loved_at": "20231224-201500", "youtube_url": null, "local_path": null, "status": "Fetched", "lookup_attempts": 0, "download_attempts": 0, "error": null, "file_type": null, "bitrate_kbps": null},
  {"artist": "Wolf Parade", "title": "I'll Believe in Anything", "lastfm_url": null, "loved_at": "20231102-101010", "youtube_url": "https://www.youtube.com/watch?v=x1", "local_path": null, "status": "Downloading", "lookup_attempts": 0, "download_attempts": 0, "error": null, "file_type": null, "bitrate_kbps": null},
  {"artist": "Wilco", "title": "Hummingbird", "lastfm_url": null, "loved_at": "20230915-083000", "youtube_url": "https://www.youtube.com/watch?v=x2", "local_path": "${a}", "status": "Downloaded", "lookup_attempts": 0, "download_attempts": 0, "error": null, "file_type": "WEBM", "bitrate_kbps": 129},
  {"artist": "Weezer", "title": "My Name Is Jonas", "lastfm_url": null, "loved_at": "20230801-120000", "youtube_url": "https://www.youtube.com/watch?v=x3", "local_path": "${b}", "status": "Downloaded", "lookup_attempts": 0, "download_attempts": 0, "error": null, "file_type": "M4A", "bitrate_kbps": 128},
  {"artist": "Ween", "title": "Japanese Cowboy", "lastfm_url": null, "loved_at": "20230704-090000", "youtube_url": "https://www.youtube.com/watch?v=x4", "local_path": "${c}", "status": "Downloaded", "lookup_attempts": 0, "download_attempts": 0, "error": null, "file_type": "WEBM", "bitrate_kbps": 160},
  {"artist": "Vusi Mahlasela", "title": "When You Come Back", "lastfm_url": null, "loved_at": "20230512-181500", "youtube_url": "https://www.youtube.com/watch?v=x5", "local_path": null, "status": "Queued", "lookup_attempts": 0, "download_attempts": 0, "error": null, "file_type": null, "bitrate_kbps": null},
  {"artist": "The Unknowns", "title": "Lost Demo", "lastfm_url": null, "loved_at": "20230411-070000", "youtube_url": null, "local_path": null, "status": "Not found", "lookup_attempts": 3, "download_attempts": 0, "error": null, "file_type": null, "bitrate_kbps": null},
  {"artist": "Talking Heads", "title": "This Must Be the Place", "lastfm_url": null, "loved_at": "20230310-221500", "youtube_url": "https://www.youtube.com/watch?v=x6", "local_path": null, "status": "Failed", "lookup_attempts": 0, "download_attempts": 3, "error": "ERROR: HTTP Error 403: Forbidden", "file_type": null, "bitrate_kbps": null}
]
JSON

cat >"${sandbox}/config/Marcel Petrick/myLastFmPlayer.conf" <<INI
[appearance]
language=en
theme=${theme}

[lastfm]
lastusername=demo

[window]
width=1100
height=820
INI

# A yt-dlp that never answers: the startup re-check shows live "Searching" rows
# without any network access.
mkdir -p "${sandbox}/bin"
printf '#!/bin/sh\nsleep 30\n' >"${sandbox}/bin/yt-dlp"
chmod +x "${sandbox}/bin/yt-dlp"

mkdir -p "$(dirname "${output}")"
PATH="${sandbox}/bin:${PATH}" env -u WAYLAND_DISPLAY XDG_DATA_HOME="${sandbox}/data" XDG_CONFIG_HOME="${sandbox}/config" \
    MY_RUST_FM_PLAYER_AUDIO=null RUST_LOG=warn \
    xvfb-run -a -s "-screen 0 1280x900x24" target/release/my-rust-fm-player --screenshot "${output}"
printf 'demo screenshot: %s\n' "${output}"
