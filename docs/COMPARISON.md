# Comparison report

Machine-readable data: [`comparison.json`](comparison.json). Regenerate the numbers with
`tools/compare_code_size.sh ../myLastFmPlayer` and
`tools/measure_runtime.sh target/release/my-rust-fm-player <upstream my-lastfm-player>`.

## Revisions and environment

| Item | Upstream | Rewrite |
| --- | --- | --- |
| Revision | `bf2abcc` (v0.0.214) | `main` at the commit carrying this report |
| Toolchain | Python 3.14.10, PyQt6 6.12.1 | rustc 1.100.1, Slint 1.19.1 |
| Machine | Manjaro Linux x86_64 (same host for both) | same |
| Display | Xvfb 1280×900×24, empty XDG profile | same |

## Performance and resources

| Measure | Upstream | Rewrite | Change |
| --- | --- | --- | --- |
| Idle peak RSS after start (median of 3) | 83 MiB | 37 MiB | −55 % |
| Deliverable | wheel + Python 3.14 + PyQt6/Qt 6 runtime | one 25.3 MB static-ish binary (+ system ALSA/fontconfig/xkbcommon) | — |
| Container image | — | 732 MB (Debian trixie, ffmpeg, Noto CJK + emoji fonts, Xvfb) | — |

Throughput of lookups and downloads is bounded by `yt-dlp` and the network in both
programs; both use the same 1–5 process limit, so no difference is claimed.

## Code size (non-blank lines, identical rules)

| Part | Upstream | Rewrite | Change |
| --- | --- | --- | --- |
| Production | 7 468 (Python) | 10 381 (Rust + Slint) | +39 % |
| Tests | 14 390 | 5 152 | −64 % |

Moved into dependencies: HTTP (`ureq`), audio output (`rodio`/`cpal`), image decoding
(`image`), UI toolkit (Slint). Upstream's large test volume comes from its mutation-
testing suites (99.8 % mutation score); the rewrite reaches 96.8 % line coverage with
unit, integration (byte-level compatibility) and end-to-end tests.

## Effort

| Measure | Value |
| --- | --- |
| Elapsed time (first to last commit of the rewrite) | about 1 h 30 min of commits (2026-12-03 23:10 → 2026-12-04), plus preflight |
| Human hours | unknown (supervision only) |
| Agent model | Claude (Opus 5.5) |
| Tokens (input/output/cached, incl. retries) | unknown — not exposed to the agent |

## Outcome

* All workflows in [`BEHAVIOR_RECORD.md`](BEHAVIOR_RECORD.md) replay successfully.
* Compatibility: data directory and settings file are shared with upstream; snapshots,
  journal lines, lookup cache and credentials are byte-identical after a round trip.
* Open deviations D1–D8 are listed in the behavior record.
* Tooling obstacles: `xvfb-run` hangs inside containers (Xvfb is started directly);
  Slint's palette is read-only, so a small themed widget set replaces std-widgets.
* Lessons: build the UI-independent `UiState` first — it made the controller fully
  testable before any Slint code existed.
