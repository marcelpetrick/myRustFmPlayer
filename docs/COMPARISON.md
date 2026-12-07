# Comparison report

Machine-readable data: [`comparison.json`](comparison.json). Regenerate the numbers with
`tools/compare_code_size.sh ../myLastFmPlayer` and
`tools/measure_runtime.sh target/release/my-rust-fm-player <upstream my-lastfm-player>`;
screenshots, startup time and idle CPU with
`tools/compare_look_and_feel.sh <upstream my-lastfm-player>`.

## Revisions and environment

| Item | Upstream | Rewrite |
| --- | --- | --- |
| Revision | `bf2abcc` (v0.0.214) | `fb1992f` (v0.4.10) + docs, measured as v0.4.11 |
| Toolchain | Python 3.14.10, PyQt6 6.12.1 | rustc 1.100.1, Slint 1.19.1 |
| Machine | Intel i9-12900H (20 threads), 31 GiB RAM, Manjaro Linux x86_64 (same host for both) | same |
| Display | Xvfb 1280×900×24, empty XDG profile | same |

## Performance and resources

| Measure | Upstream | Rewrite | Change |
| --- | --- | --- | --- |
| Idle peak RSS after start, empty profile (`measure_runtime.sh`, median of 5) | 94 MiB | 35 MiB | −63 % |
| Idle peak RSS, populated demo library (median of 3) | 94 MiB | 38 MiB | −60 % |
| Time to first window (median of 3; runs) | 213 ms (201–219) | 208 ms (201–235) | no meaningful difference |
| Idle CPU, 10 s after the window settled (median of 3, one core = 100 %) | 0.2 % | 0.1 % | −0.1 points |
| Deliverable | wheel + Python 3.14 + PyQt6/Qt 6 runtime | one 27.6 MB (27 572 288 bytes) static-ish binary (+ system ALSA/fontconfig/xkbcommon) | — |
| Container image | — | 734 MB (Debian trixie, ffmpeg, Noto CJK + emoji fonts, Xvfb) | — |

Throughput of lookups and downloads is bounded by `yt-dlp` and the network in both
programs; both use the same 1–5 process limit, so no difference is claimed.
Time to first window is measured until the top-level window with the application title
exists on the X server; startup and idle CPU use the populated demo library (light,
English) with a stub `yt-dlp`, so both programs sit in the same "Searching" state.

## Code size (non-blank lines, identical rules)

| Part | Upstream | Rewrite | Change |
| --- | --- | --- | --- |
| Production | 7 468 (Python) | 10 902 (Rust + Slint) | +46 % |
| Tests | 14 390 | 7 571 | −47 % |

Moved into dependencies: HTTP (`ureq`), audio output (`rodio`/`cpal`), image decoding
(`image`), UI toolkit (Slint). Upstream's large test volume comes from its mutation-
testing suites (99.8 % mutation score); the rewrite reaches 100 % line coverage (enforced by the pipeline) with
unit, integration (byte-level compatibility) and end-to-end tests.

## Look and feel

Produced by `tools/compare_look_and_feel.sh`: each program runs under its own Xvfb
(1280×900) with the same demo library, settings (`[window]` 1120×720, upstream's default
size) and a stub `yt-dlp`; the screen is captured 6 s after the window appears. Upstream
left, rewrite right.

![Light theme, English](media/compare-light-en.png)
![Dark theme, English](media/compare-dark-en.png)
![Light theme, German](media/compare-light-de.png)

Parity: same menus (Main/Language/Help), username row with Fetch/Pause/Stop, playlist
count, dependency line with Stop YouTube, filter with Reset/Retry, the five-column table
(Artist, Title, Loved at, Status, File), Playback group (Play/Pause/Stop/Next, position
slider, volume, Mute, Randomize), the three stage progress bars with Clear log, the log
panel and the status bar; log lines and German texts match word for word (both leave the
status name "Searching" untranslated inside log lines). No artwork is shown in either
while nothing plays.

Differences:

* Fixed after the first comparison run (the images above show the fixed state):
  the dark theme's menu bar was dark on dark (Slint's built-in menu now follows the theme
  through `Palette.color-scheme`); the dependency status emoji rendered grey (a coloured
  dot now carries the status, because the software renderer draws colour emoji
  monochrome); German progress bars said "Idle" at startup (the language is now applied
  before the labels are created); the sort indicator now uses Qt's ▲/▼ convention.
* Remaining: 🟢/🔴 inside log lines are still grey glyphs in the rewrite.
* Layout split: the rewrite gives the table about four rows and the log less height;
  upstream at the same window size shows only about 1½ table rows and a taller log.
* Table rendering: upstream has cell grid lines and scrollbar arrow buttons; the rewrite
  has alternating row shading, cell padding, no grid and a thin scrollbar. 
* Fonts: same sans family, the rewrite renders slightly larger text and taller menu and
  button rows; slider handles are round instead of square.
* Upstream's dark filter placeholder is nearly invisible; the rewrite's is readable.
* Dialogs (Preferences, About, Unlove) are panels inside the main window instead of
  separate windows ([D1](BEHAVIOR_RECORD.md)); About and feedback texts are plain text
  instead of HTML ([D7](BEHAVIOR_RECORD.md)). Neither shows in these idle screenshots.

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
