# myRustFmPlayer

[![Local Pipeline](https://github.com/marcelpetrick/myRustFmPlayer/actions/workflows/local-pipeline.yml/badge.svg?branch=main)](https://github.com/marcelpetrick/myRustFmPlayer/actions/workflows/local-pipeline.yml)
[![Docker](https://github.com/marcelpetrick/myRustFmPlayer/actions/workflows/docker.yml/badge.svg?branch=main)](https://github.com/marcelpetrick/myRustFmPlayer/actions/workflows/docker.yml)
[![Release](https://github.com/marcelpetrick/myRustFmPlayer/actions/workflows/release.yml/badge.svg)](https://github.com/marcelpetrick/myRustFmPlayer/actions/workflows/release.yml)
[![License: GPL v3 or later](https://img.shields.io/badge/license-GPLv3%20or%20later-blue.svg)](LICENSE)
[![Rust 1.100](https://img.shields.io/badge/Rust-1.100-dea584.svg)](https://www.rust-lang.org/)
[![Slint 1.19.1](https://img.shields.io/badge/Slint-1.19.1-2379f4.svg)](https://slint.dev/)
[![Coverage: 96.8%](https://img.shields.io/badge/coverage-96.8%25-brightgreen.svg)](localPipeline.sh)
[![Clippy: -D warnings](https://img.shields.io/badge/clippy-clean-brightgreen.svg)](localPipeline.sh)
[![Container: ghcr.io](https://img.shields.io/badge/container-ghcr.io-2496ed.svg)](https://github.com/marcelpetrick/myRustFmPlayer/pkgs/container/myrustfmplayer)

`myRustFmPlayer` is the Rust rewrite ("oxidization") of
[`myLastFmPlayer`](https://github.com/marcelpetrick/myLastFmPlayer): a Linux desktop
player that turns a Last.fm loved-track history into a local, playable music library.
It discovers tracks through the Last.fm Web API, finds playable sources on YouTube
through `yt-dlp`, downloads the audio and plays it from one Slint interface. It is a
drop-in replacement: it reads and writes the same library, caches and settings file.

**Author: Marcel Petrick <mail@marcelpetrick.it>**

**License: GPLv3 or later. See [`LICENSE`](LICENSE).**

**Note: project is generated with AI.**

## Interface

![myRustFmPlayer main window](docs/media/screenshot.png)

The screenshot is rendered by the real binary from a demo library
(`tools/make_demo_screenshot.sh`); the upstream reference is in
[`docs/reference/`](docs/reference/upstream-v0.0.214-empty.png).

## Product Status

Current version: `0.4.10` — feature-complete rewrite of upstream `v0.0.214`.

Every workflow of the pinned upstream release is ported and replayed by automated
checks; see the [behavior record](docs/BEHAVIOR_RECORD.md) for the workflow-by-workflow
evidence and the open deviations, and the [comparison report](docs/COMPARISON.md) for
measured differences (idle memory 37 MiB instead of 83 MiB).

| Upstream reference | Value |
| --- | --- |
| Repository | <https://github.com/marcelpetrick/myLastFmPlayer> |
| Revision | `bf2abccd8960037e2ee510424eebd31f7e83b437` |
| Release | `v0.0.214` |

## Features

- Fetches any user's public loved tracks through the Last.fm Web API, page by page,
  with partial results shown immediately; Pause/Resume and Stop for the fetch.
- Reuses a cached library when its size matches Last.fm's loved-track count and keeps
  working offline from the cache.
- Searches YouTube with a query ladder (exact, simplified artist, title only) and a
  shared lookup cache; downloads the best audio with a player-client retry ladder and
  jittered backoff; records file type and bitrate through `ffprobe`.
- One shared limit (1–5, default 5) for all YouTube checks and downloads; every track is
  independent, so one failure never stops the queue.
- Stop YouTube / Resume YouTube, username switching during work with clean
  cancellation, three independent progress displays.
- Re-checks `Not found` and `Failed` tracks on startup; a retry action per track that
  distinguishes YouTube check and download.
- Local playback with play, pause/resume, stop, seek (click, drag, keys), volume, mute,
  next and randomized continuation; Play on a missing track prepares it first.
- Artist artwork from the Last.fm artist page; clicking it opens the artist page in a
  private Firefox window or the default browser.
- Optional Last.fm desktop authentication, now-playing and scrobbling after a third of
  the track; unloving from the context menu with an explicit confirmation.
- Light, Dark, Lilac and Mint themes; English, Croatian, German, Mandarin and
  Ukrainian, switchable live.
- Keyboard: F5 fetch, Ctrl+F filter, Space play/pause, Ctrl+, preferences, Ctrl+Q quit.

## Installation

Runtime requirements: Linux x86_64, `yt-dlp`, `ffmpeg`, `ffprobe`, an X11 or Wayland
session and ALSA/PulseAudio/PipeWire for sound.

```sh
sudo pacman -S yt-dlp ffmpeg                          # Manjaro/Arch
sudo apt-get install ffmpeg && pipx install yt-dlp    # Debian/Ubuntu
```

### Release archive

Download `my-rust-fm-player-<version>-x86_64-linux.tar.gz` from the
[releases](https://github.com/marcelpetrick/myRustFmPlayer/releases), verify it with
`sha256sum -c SHA256SUMS` and run the contained `my-rust-fm-player`. Each release also
carries a CycloneDX SBOM (`*.cdx.json`).

### From source

```sh
tools/install_system_deps.sh          # build and runtime dependencies (apt or pacman)
cargo build --release --locked
./target/release/my-rust-fm-player
```

## Usage

Start the application, enter a Last.fm username and press **Fetch** (or F5). The loved
tracks appear page by page; YouTube checks start automatically and resolved tracks are
downloaded while later pages still arrive. Select a downloaded track and press
**Play** (or double-click it, press Enter in the table, or Space anywhere).

Pressing Play on a track that is not downloaded yet looks it up and downloads it
first, then plays it. **Stop YouTube** stops all checks and downloads; completed work
stays saved and the button turns into **Resume YouTube**. Right-click a row for
**Retry** and **Unlove on Last.fm…**.

Command-line options (upstream has none; running without options opens the window):

| Option | Effect |
| --- | --- |
| `--version` | print the version |
| `--self-check` | check `yt-dlp`, `ffmpeg`, `ffprobe`; exit 1 when one is missing |
| `--screenshot PATH` | render the window, save it as PNG and exit |
| `--help` | usage |

Environment variables:

| Variable | Effect |
| --- | --- |
| `LASTFM_API_KEY`, `LASTFM_API_SECRET` | override the bundled Last.fm application credentials |
| `MY_RUST_FM_PLAYER_AUDIO=null` | silent playback clock (no sound card needed) |
| `MY_RUST_FM_PLAYER_LASTFM_API_URL`, `MY_RUST_FM_PLAYER_LASTFM_BASE_URL` | point Last.fm traffic at another server (tests) |
| `RUST_LOG` | log filter, default `warn,my_rust_fm_player=info` |

### Last.fm credentials

The app ships with the same Last.fm desktop application credentials as upstream; they
identify the application, not a user. Public loved-track fetching needs only the API
key. Scrobbling and unloving need a user session: open **Preferences → Authenticate
with Last.fm**, authorize in the browser, then press **I've authorized**.

### Stored files

Shared with upstream under `~/.local/share/myLastFmPlayer/` (or
`$XDG_DATA_HOME/myLastFmPlayer/`):

| Path | Contents |
| --- | --- |
| `downloads/` | downloaded audio |
| `tracks/<user>.json`, `tracks/<user>.updates.jsonl` | per-user library and the journal of work in progress |
| `lookup-cache.json`, `download-cache.json` | shared lookup and download results |
| `lastfm-credentials.json` | optional Last.fm session |

Preferences live in upstream's `QSettings` file
`~/.config/Marcel Petrick/myLastFmPlayer.conf`; the rewrite reads and writes the same
keys and leaves keys it does not know untouched. Metadata is kept on quit unless
Preferences says otherwise; audio files are always kept.

## Docker

The image contains the player, `yt-dlp`, `ffmpeg`, fonts for all five languages and
Xvfb. It is published to `ghcr.io/marcelpetrick/myrustfmplayer`.

```sh
docker pull ghcr.io/marcelpetrick/myrustfmplayer:latest

# GUI on the host's X11 display, PulseAudio/PipeWire sound, persistent library:
xhost +local:
docker run --rm -it \
  -e DISPLAY -v /tmp/.X11-unix:/tmp/.X11-unix \
  -e PULSE_SERVER=unix:/run/user/1000/pulse/native -v /run/user/1000/pulse:/run/user/1000/pulse \
  -v "$HOME/.local/share/myLastFmPlayer:/home/player/.local/share/myLastFmPlayer" \
  ghcr.io/marcelpetrick/myrustfmplayer:latest

# Without a sound card:
docker run --rm -e DISPLAY -e MY_RUST_FM_PLAYER_AUDIO=null -v /tmp/.X11-unix:/tmp/.X11-unix \
  ghcr.io/marcelpetrick/myrustfmplayer:latest
```

Build and verify the image locally (also part of the pipeline):

```sh
tools/docker_check.sh my-rust-fm-player:local
```

## Quality gate and pipeline

Every commit is made through `tools/green_commit.sh`, which commits only after the
complete local pipeline passed, and GitHub Actions runs the very same script. (One
exception is on record: the first Docker workflow run, on `439fa46`, failed when the
GHCR package did not exist yet.)

```sh
./localPipeline.sh --noRun            # all stages, no final app launch
./localPipeline.sh --noRun --noDocker # skip the container stage
```

| Stage | Check |
| --- | --- |
| toolchain | rustc, cargo, rustfmt, clippy, cargo-llvm-cov, cargo-audit present |
| headers | every source file carries the GPL-3.0-or-later SPDX header |
| version | `Cargo.toml`, `Cargo.lock` and this README agree |
| format | `cargo fmt --check` |
| clippy | all targets, warnings are errors |
| audit | `cargo audit`: no known RustSec vulnerability in `Cargo.lock` (unmaintained notices are listed, not fatal) |
| tests | unit, integration and end-to-end tests under `cargo llvm-cov`, 100 % line coverage (gate) |
| docs | `cargo doc` with warnings as errors |
| release | `cargo build --release --locked` |
| smoke | `--version` and `--self-check` of the release binary |
| ui-smoke | the release binary renders headless under Xvfb and writes a screenshot |
| docker | image build, `--version`, `--self-check` and screenshot inside the container |

Tests:

- **Unit tests** in every module (model, storage, Last.fm, YouTube, downloads,
  playback, scrobbling, controller workflows, library view model, window glue on
  Slint's headless testing backend).
- **Integration tests**: [`tests/upstream_compat.rs`](tests/upstream_compat.rs) loads
  files written by the upstream Python code and checks byte-identical round trips;
  [`tests/translations.rs`](tests/translations.rs) requires every UI string to be
  translated in all catalogs.
- **End-to-end test**: [`tests/e2e_workflow.rs`](tests/e2e_workflow.rs) drives the
  production wiring through the window callbacks against a mock Last.fm server, a fake
  `yt-dlp` on `PATH`, the real `ffprobe` and real XDG directories.

**Mutation testing**: [`tools/mutation_test.sh`](tools/mutation_test.sh) runs
cargo-mutants; the [Mutation Testing](.github/workflows/mutation.yml) workflow splits
it into 16 parallel shards (on demand and weekly), because every mutant rebuilds the
crate including the generated UI. The latest score is recorded in
[`docs/COMPARISON.md`](docs/COMPARISON.md).

Helper scripts are documented in [`tools/README.md`](tools/README.md).

## Versioning

`MAJOR.MINOR.PATCH`; `Cargo.toml` is the source of truth. Every commit bumps PATCH and
features bump MINOR (`tools/bump_version.sh`, used by `tools/green_commit.sh`). The
first seven `feat:` commits of the bootstrap (v0.0.2–v0.0.8) only bumped PATCH; the
rule has been applied since v0.1.0. Builds made by `tools/package_release.sh` and the
Docker image append the first six characters of the commit
(`X.Y.Z+1a2b3c`); a plain `cargo build` without `MY_RUST_FM_PLAYER_BUILD_COMMIT`
prints `X.Y.Z` only. Commit messages follow Conventional Commits.

## Project layout

| Path | Contents |
| --- | --- |
| `src/model.rs`, `src/storage.rs` | immutable track model and the upstream-compatible JSON repository |
| `src/lastfm.rs`, `src/http.rs` | Last.fm loved tracks, counts, artist artwork |
| `src/youtube.rs`, `src/download.rs`, `src/work.rs` | lookup, downloads, shared limiter, cancellable processes |
| `src/playback.rs`, `src/scrobbling.rs` | ffmpeg/rodio and silent playback, Last.fm session and scrobbles |
| `src/controller.rs`, `src/ui_state.rs`, `src/library.rs` | UI-independent coordinator, displayed state, table view model |
| `src/app.rs`, `ui/*.slint` | Slint window, themed widgets, glue |
| `src/settings.rs`, `src/i18n.rs`, `src/themes.rs` | QSettings-compatible preferences, translations, palettes |
| `translations/` | gettext catalogs converted from upstream's Qt `.ts` files |
| `docs/` | behavior record, comparison, reference and README screenshots |
