#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Marcel Petrick <mail@marcelpetrick.it>
#
# legacy_replay.sh - replay an existing user's workflow on legacy (upstream) data.
#
# Usage: tools/legacy_replay.sh BINARY [UPSTREAM_CHECKOUT]
#
# 1. builds a throw-away profile from tests/fixtures/upstream (files written by the
#    upstream Python code) and an upstream-style settings file naming the user;
# 2. starts BINARY --screenshot under Xvfb: it loads the library, runs the startup
#    re-check (a stub yt-dlp answers "offline", so no network is used and tracks are
#    edited) and saves the library on quit;
# 3. checks that the window rendered and that the library is still valid JSON with
#    every track;
# 4. with UPSTREAM_CHECKOUT, reopens the edited library with upstream's own
#    storage layer (my_lastfm_player.storage) and compares the tracks.

set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

binary="$(realpath "${1:?usage: legacy_replay.sh BINARY [UPSTREAM_CHECKOUT]}")"
upstream="${2:-}"
user="compat_user"
sandbox="$(mktemp -d)"
trap 'rm -rf "${sandbox}"' EXIT

data="${sandbox}/data/myLastFmPlayer"
mkdir -p "${data}" "${sandbox}/config/Marcel Petrick" "${sandbox}/bin"
cp -r tests/fixtures/upstream/. "${data}/"
printf '[lastfm]\nlastusername=%s\n' "${user}" >"${sandbox}/config/Marcel Petrick/myLastFmPlayer.conf"
printf '#!/bin/sh\necho "ERROR: offline replay" >&2\nexit 1\n' >"${sandbox}/bin/yt-dlp"
chmod +x "${sandbox}/bin/yt-dlp"
# Expected library size: the snapshot plus journal entries for new keys.
before="$(python3 - "${data}/tracks/${user}" <<'PY'
import json, sys
base = sys.argv[1]
keys = {(t["artist"], t["title"]) for t in json.load(open(base + ".json"))}
with open(base + ".updates.jsonl", encoding="utf-8") as journal:
    for line in journal:
        if line.strip():
            t = json.loads(line)
            keys.add((t["artist"], t["title"]))
print(len(keys))
PY
)"

env -u WAYLAND_DISPLAY PATH="${sandbox}/bin:${PATH}" \
    XDG_DATA_HOME="${sandbox}/data" XDG_CONFIG_HOME="${sandbox}/config" \
    MY_RUST_FM_PLAYER_AUDIO=null RUST_LOG=warn \
    timeout 90 xvfb-run -a -s "-screen 0 1280x900x24" \
    "${binary}" --screenshot "${sandbox}/legacy.png"

size="$(stat -c %s "${sandbox}/legacy.png" 2>/dev/null || echo 0)"
if [[ "${size}" -lt 20000 ]]; then
    printf 'legacy replay: window screenshot missing or blank (%s bytes)\n' "${size}" >&2
    exit 1
fi
after="$(python3 -c 'import json,sys; print(len(json.load(open(sys.argv[1]))))' \
    "${data}/tracks/${user}.json")"
if [[ "${after}" -ne "${before}" ]]; then
    printf 'legacy replay: %s tracks before, %s after\n' "${before}" "${after}" >&2
    exit 1
fi

if [[ -n "${upstream}" ]]; then
    python3 - "$(realpath "${upstream}")" "${sandbox}/data/myLastFmPlayer" "${user}" "${after}" <<'PY'
import sys
upstream, data_dir, user, expected = sys.argv[1], sys.argv[2], sys.argv[3], int(sys.argv[4])
sys.path.insert(0, upstream)
from pathlib import Path
from my_lastfm_player.storage import JsonTrackRepository

tracks = JsonTrackRepository(data_dir=Path(data_dir)).load_tracks(user)
assert len(tracks) == expected, f"upstream reads {len(tracks)} tracks, expected {expected}"
print("upstream reopened:", ", ".join(f"{t.artist} [{t.status}]" for t in tracks))
PY
fi
printf 'legacy replay ok: %s tracks, screenshot %s bytes%s\n' "${after}" "${size}" \
    "${upstream:+, reopened by upstream}"
