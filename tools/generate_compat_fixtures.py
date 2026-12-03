#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Marcel Petrick <mail@marcelpetrick.it>
"""generate_compat_fixtures.py - write data files with the *upstream* Python code.

Usage:
    python3 tools/generate_compat_fixtures.py UPSTREAM_CHECKOUT OUTPUT_DIR

Runs the pinned upstream ``my_lastfm_player`` storage layer (import path taken from
UPSTREAM_CHECKOUT) to produce a track snapshot, an update journal, both caches and a
credentials file. The Rust integration test ``tests/upstream_compat.rs`` loads these
fixtures and checks that re-saving them is byte-identical, which proves the rewrite
is a drop-in replacement for the data directory. Re-run this only when the upstream
revision recorded in docs/BEHAVIOR_RECORD.md changes.
"""

from __future__ import annotations

import sys
from pathlib import Path


def main() -> int:
    if len(sys.argv) != 3:
        print(__doc__)
        return 2
    upstream, output = Path(sys.argv[1]).resolve(), Path(sys.argv[2]).resolve()
    sys.path.insert(0, str(upstream))
    from my_lastfm_player.models import Track, TrackStatus  # noqa: PLC0415
    from my_lastfm_player.storage import JsonTrackRepository  # noqa: PLC0415

    output.mkdir(parents=True, exist_ok=True)
    repository = JsonTrackRepository(data_dir=output)
    tracks = [
        Track("Ärzte", "Schrei nach Liebe", "https://www.last.fm/music/x", "20240101-120000"),
        Track(
            "AC/DC",
            "Back In Black",
            youtube_url="https://www.youtube.com/watch?v=abc",
            status=TrackStatus.QUEUED,
            lookup_attempts=1,
        ),
        Track("Nobody", "Nothing", status=TrackStatus.NOT_FOUND, lookup_attempts=3,
              error="no result"),
        Track("中文", "歌 \"quoted\"\ttab", status=TrackStatus.FAILED, download_attempts=3,
              youtube_url="https://www.youtube.com/watch?v=def", error="HTTP 403\nretry"),
    ]
    repository.save_tracks("compat_user", tracks)
    repository.append_track_update(
        "compat_user", Track("Late", "Arrival", status=TrackStatus.SEARCHING)
    )
    repository.save_lookup_cache(tracks)
    repository.save_credentials(
        {"username": "compat_user", "session_key": "", "scrobbling_enabled": True}
    )
    print(f"fixtures written to {output}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
