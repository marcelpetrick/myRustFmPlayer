# Behavior Record — reverse specification

This record follows [`oxidization.md`](../oxidization.md): it pins the reference,
lists every observable workflow, states what upstream does, how that is replayed,
and what the Rust rewrite does. Deviations are listed separately at the end and stay
open until accepted.

## Reference (preflight)

| Item | Value |
| --- | --- |
| Upstream repository | <https://github.com/marcelpetrick/myLastFmPlayer> |
| Pinned revision | `bf2abccd8960037e2ee510424eebd31f7e83b437` (2026-11-24) |
| Pinned release | `v0.0.214` (latest release at pin time) |
| Build and run | `python3 -m venv .venv && .venv/bin/pip install -e '.[dev]' && .venv/bin/my-lastfm-player` |
| Reference tests | `QT_QPA_PLATFORM=offscreen .venv/bin/python -m pytest` → **1056 passed, 6 skipped, 99.52 % coverage** (no baseline failures) |
| Reference screenshot | [`docs/reference/upstream-v0.0.214-empty.png`](reference/upstream-v0.0.214-empty.png) (Xvfb 1280×900, empty profile) |
| Runtime | Python 3.14, PyQt6 6.12.1, `yt-dlp`, `ffmpeg`, `ffprobe` |

### Targets

| Target | Upstream support | Rewrite status | Evidence |
| --- | --- | --- | --- |
| Linux x86_64 desktop (X11/Wayland) | supported | **native run verified** on X11 (Xvfb in the pipeline and CI) and in a manual session on a Manjaro Wayland desktop (2026-12-04: fetch, lookups, playback with continuation, now-playing and scrobble submission); whether winit used native Wayland or XWayland there was not recorded | `ui-smoke` stage, e2e test, manual run |
| Linux x86_64 container | — | **verified** (Debian trixie image, Xvfb inside) | `tools/docker_check.sh`, `docker` stage, Docker workflow |
| Embedded Linux | not supported upstream | not built; Slint and rodio support aarch64, no device available | — (unverified) |
| Windows 10/11 | not supported upstream (POSIX process groups, XDG paths) | not supported: process-group cancellation uses `killpg` | assessed, not ported |
| macOS | not supported upstream | not supported for the same reasons | assessed, not ported |

Runtime requirements (Linux x86_64): glibc of the build host or newer (the release
archive is built on GitHub's `ubuntu-latest`; a local Manjaro build needs glibc 2.43),
plus `libasound`, `libfontconfig`/`libfreetype` and `libxkbcommon` at run time and
`yt-dlp`, `ffmpeg`, `ffprobe` on `PATH`. Test environments: Manjaro (developer
machine), `ubuntu-latest` (CI), Debian trixie (container).

## Behavior table

Evidence column: *U* = upstream test/source that defines the behavior, *R* = Rust
check that replays it. "Rust result" is the outcome of the replay on this revision.

| Workflow | Given | When | Then, as observed upstream | Evidence and replay | Rust result |
| --- | --- | --- | --- | --- | --- |
| Data dir layout | XDG_DATA_HOME set or not | app stores data | `$XDG_DATA_HOME/myLastFmPlayer/` or `~/.local/share/myLastFmPlayer/` with `tracks/`, `downloads/`, two caches, credentials | U `storage.py`; R `storage::tests::paths_follow_upstream_layout`, `default_data_dir_prefers_xdg` | pass |
| Snapshot format | library written by upstream | rewrite loads and re-saves it | byte-identical JSON (`indent=2`, UTF-8, trailing newline) | U fixtures from `tools/generate_compat_fixtures.py`; R `tests/upstream_compat.rs` | pass (byte identity) |
| Legacy round trip | library, journal, caches and credentials written by upstream | the packaged binary opens it, re-checks and saves it; upstream reopens it | upstream's `JsonTrackRepository` loads every track the rewrite saved | R `tools/legacy_replay.sh` (run by `package_release.sh` in the release workflow against upstream `bf2abcc`) | pass |
| Journal format | work in progress | one result appended | `json.dumps` line with `", "`/`": "` separators, fsync | R `journal_lines_match_upstream_bytes` | pass (byte identity) |
| Legacy `retry_count` | old library | load | read as download attempts | U `models.py`; R `from_value_applies_defaults_and_legacy_retry_count` | pass |
| Missing audio file | track `Downloaded`, file deleted | load | becomes `Queued` (URL) or `Fetched` | R `missing_local_files_requeue_tracks` | pass |
| Merge rules | lower-ranked update | merge | status never moves back; `None` keeps old; `Not found` recovers with URL | R `merge_never_moves_status_backwards…`, `merge_recovers_not_found…` | pass |
| Settings | upstream QSettings INI | rewrite starts | same file/keys read; unknown keys (binary geometry) preserved; quoting kept | R `upstream_file_is_read_and_unknown_keys_survive` | pass |
| Credentials | bundled key/secret, env overrides | start | `LASTFM_API_KEY/SECRET` override, trimmed | R `bundled_defaults_and_overrides` | pass |
| Dependency check | tools on PATH or not | start / language change | `🟢 Dependencies installed: …` / `🔴 Missing dependencies: …` | R `reports_installed_and_missing_tools`, ui test | pass |
| Fetch pagination | user with 2 pages | Fetch | partial results per page, progress `Fetched n/total tracks`, page delay, full merge | R `fetches_all_pages_with_progress`, `fetch_runs_the_whole_pipeline`, e2e | pass |
| Fetch retries | transient 5xx/transport/JSON errors | fetch | retried (8×, 2 s); 404 and API errors fail at once | R `retries_transient_failures_only` | pass |
| Count preflight | cache size == Last.fm total | Fetch | cache reused, no pagination; mismatch or unknown → fresh fetch; offline → cache | R `matching_cache_skips_pagination…`, `count_mismatch_or_unknown…` | pass |
| Pause/Stop fetch | fetch active | Pause/Resume/Stop | blocks before next page; stop keeps partial result | R `pause_resume_and_stop_fetch`, `pause_blocks_until_resume` | pass |
| Lookup ladder | track | lookup | queries: exact, simplified artist, title; cache first; `Not found` after 3 empty passes; command failure `Lookup failed` | R `query_ladder_and_simplification`, `resolve_track_outcomes`, `eligibility_rules` | pass |
| Download ladder | resolved track | download | `bestaudio/bestaudio*/best`, player-client ladder `"" → web_embedded,android_vr → tv_downgraded,android,web_creator`, 1–5 s jitter, `Failed` after 3 | R `retries_with_player_clients_then_fails` | pass |
| ffprobe metadata | downloaded file | probe | preferred format name, bitrate rounded half-even to kbps | R `downloads_and_probes`, `probe_parsing` | pass |
| Shared limit | lookup + download | concurrent work | one 1..5 limit across both; per-key serialization, namespaced keys | R `limiter_counts_clamps_and_serializes_keys`, `run_bounded_respects…` | pass |
| Cancellation | external process running | Stop/quit | SIGTERM to process group, SIGKILL after 2 s; cancelled lookups → `Fetched`, downloads → `Queued` | R `system_runner_times_out_and_cancels`, `cancellation_requeues` | pass |
| Stop/Resume YouTube | lookup/download active | Stop YouTube | `Stopping YouTube…` until workers end, then `Resume YouTube` if work remains | R `stop_and_resume_youtube_work` | pass |
| Username switch | work active for A | type B | old work cancelled, field editable, progress reset, late updates ignored | R `username_change_cancels_and_isolates_old_work` | pass |
| Startup re-check | `Not found`/`Failed` tracks saved | start | not-found cache cleared and re-searched, failed downloads re-queued, updates visible | R `startup_rechecks_stuck_tracks`, `restored_username_is_the_committed_identity` | pass |
| Retry action | failed row selected | Retry | lookup failure/`Not found` → YouTube check; download failure with URL → download only | R `not_found_failed_and_retry_paths`, `retry_actions_distinguish…` | pass |
| Table | library | sort/filter/select | initial sort Artist **descending** (header quirk), case-insensitive; filter on artist/title/status/error; selection survives refresh | R `library::tests::*`, ui test `table_selection…` | pass |
| Playback | downloaded track | Play/Pause/Resume/Stop/Seek/Next | one track at a time; paused → Play resumes; continuation next-in-view (wraps) or random | R `playback_controls_and_continuation`, `service_state_machine`, e2e | pass |
| Prepare on Play | track not downloaded | Play | priority lookup and/or download of that track, then plays | R `playing_an_unavailable_track…`, `queued_track_with_url…` | pass |
| Scrobbling | connected | play | now-playing on start; scrobble once ⅓ played since last seek | R `scrobbling_now_playing_threshold_and_artist_image` | pass |
| Desktop auth | API credentials | Authenticate / I've authorized / Disconnect | browser opens auth URL; session persisted on close; generations ignore stale answers | R `web_auth_flow`, `stale_auth_answers_are_ignored`, `preferences_authentication_flow` | pass |
| Unlove | own list, connected, idle | context menu → confirm | confirmation names account, Cancel default; success removes row, failure keeps it | R `unlove_rules_and_flow`, ui test | pass |
| Artist artwork | playing track | artwork loads | `og:image` → `twitter:image` → header background → API image; placeholder skipped; cached per artist; click opens Firefox private window or default browser | R `artist_image_prefers_page_image`, `page_image_candidates…` | pass |
| Themes | — | Theme menu | Light/Dark/Lilac/Mint palettes, persisted | R `palettes_match_upstream_roles`, ui test | pass |
| Languages | — | Language menu | live switch en/hr/de/zh/uk; every used string translated | R `tests/translations.rs`, `every_catalog_is_complete…` | pass |
| Retention | keep-data off | quit | caches, track lists and credentials deleted; audio kept | R `wipe_removes_metadata_but_keeps_audio`, `data_folder_table_and_shutdown` | pass |
| Quit | work running | quit | workers cancelled and joined (bounded), username and window size saved | R `shutdown_cancels_running_work`, ui `quit_saves_window_size…` | pass |

**Readiness decision:** every workflow in the table is *ready*: its replay passes on
this revision, and the remaining differences are the deviations below. Workflows that
depend on Last.fm account features (scrobbling, artist artwork through `artist.getInfo`)
were also exercised against the live service in the manual run; the bundled API key
received "error 33: Pro Required" / HTTP 403 there, a property of the key's account
that affects upstream identically.

## Deviations (open until accepted)

| # | Area | Upstream | Rewrite | Reason |
| --- | --- | --- | --- | --- |
| D1 | Dialogs | separate Qt dialogs | modal panels inside the main window | single-window Slint UI, works identically headless and in tests |
| D2 | Window geometry | binary `@ByteArray` geometry | `window/width` + `window/height` keys (upstream's key untouched) | Qt's geometry blob is Qt-specific |
| D3 | Playback engine | Qt Multimedia | `ffmpeg` decodes to PCM, `rodio` outputs; seeking restarts the decoder | no Qt; same container coverage using the already required ffmpeg |
| D4 | User-Agent | contains the author's e-mail | product, version and project URL only | do not send personal data to external services |
| D5 | Sphinx docs, mypy, pylint, mutmut | Python tooling | rustdoc, clippy (`-D warnings`), the type system; no mutation testing yet | language change; mutation testing (cargo-mutants) is a follow-up |
| D6 | `--screenshot` | — | loads the remembered user's saved library before capturing | diagnostic option only; normal start is unchanged |
| D7 | Rich text | HTML in About/feedback | plain text | Slint `Text` has no HTML |
| D8 | Commit hygiene | — | commit `859dfa6` also carries the table-geometry and demo-screenshot changes | a `git stash` of untracked files failed silently; history kept as pushed |
| D9 | Journal merge | an update whose key is not in the snapshot is appended once per occurrence (duplicate rows possible) | appended once per key, last update wins | duplicate rows in the table have no meaning; files stay readable by upstream |
| D10 | Menu colours in Lilac/Mint | `QApplication.setPalette` tints menus too | the menu bar and context menus use Slint's light palette in Lilac and Mint (Dark is dark) | Slint's `Palette` colours are read-only; only `color-scheme` can be set |
| D11 | Disabled "Unlove" reason | tooltip on the disabled menu item | a second, disabled menu item shows the reason | Slint menu items have no tooltips |
| D12 | Feedback log | `QPlainTextEdit`: wrapped, selectable, copyable, 500 lines | wrapped, 500 lines, not selectable | Slint `Text` has no selection; the full log is also on stderr (`RUST_LOG`) |

## Upstream defects found during the rewrite

Logged as the guide requires. Each is fixed in the rewrite and covered by a test;
none has security implications beyond robustness.

| # | Upstream location (v0.0.214) | Defect | Rewrite |
| --- | --- | --- | --- |
| U1 | `controller.py:1642-1675`, `storage.py:302-314` | "Retry YouTube Check" on a `Not found` track with three attempts does nothing: the cached miss is restored before the search | the cached miss is dropped and attempts reset; R `not_found_failed_and_retry_paths` |
| U2 | `controller.py:1337-1339`, `workers.py:325` | a bulk download worker that fails keeps the "download active" flag, so automatic downloads stop until the username changes | flag released when the last download worker ends; R `failed_bulk_download_does_not_block_later_downloads` |
