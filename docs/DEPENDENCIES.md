# Dependencies: choices, pins and alternatives

Every crate is pinned with `=` in `Cargo.toml`, and `Cargo.lock` is committed. The
reason is reproducibility. The data files are shared with upstream byte for byte, so a
silent minor update (for example, a change to serde_json's float or escape formatting)
could break compatibility without any build failure. Upgrades are deliberate: bump the
pin, run `./localPipeline.sh` (which includes the byte-level compatibility tests and
`cargo audit`), and commit only when it is green.

| Crate | Pin | Purpose | Why this one | Alternatives evaluated |
| --- | --- | --- | --- | --- |
| slint (+ slint-build, i-slint-backend-testing) | 1.19.1 | UI toolkit | required by the guide; the software renderer works headless (Xvfb, containers), and the testing backend drives the real window in unit tests | — (fixed by the guide) |
| ureq | 3.6.0 | HTTP for Last.fm | blocking API fits the worker threads; rustls, so there is no OpenSSL runtime dependency | reqwest (would pull in tokio for blocking calls), attohttpc (smaller ecosystem) |
| rodio | 0.23.0 | audio output | thin layer over cpal (ALSA, PulseAudio/PipeWire via ALSA); the `playback` feature only, decoding is ffmpeg's job | symphonia decoding (does not cover every container yt-dlp produces, e.g. Opus in WebM), GStreamer (large native dependency), libmpv (extra runtime library) |
| serde, serde_json | 1.0.229 / 1.0.157 | JSON library, caches, journal | `preserve_order` keeps upstream's key order; with a custom formatter, the output is byte-identical to Python's `json.dump(indent=2)` and `json.dumps` | simd-json (no gain at these sizes) |
| image | 0.25.10 | decode artist artwork | JPEG/PNG/WebP/GIF only, without default features | Slint's own image loading (needs a file path; artwork arrives as bytes) |
| regex | 1.13.2 | artist simplification, HTML image extraction | same patterns as upstream's `re` | hand-written parsers (harder to compare with upstream) |
| md-5 | 0.11.0 | Last.fm API signatures | Last.fm mandates MD5 | — |
| tempfile | 3.27.0 | atomic writes (same folder, rename) | matches upstream's atomic JSON writes; settings are written the way QSaveFile does | manual temp names (race-prone) |
| thiserror | 2.0.21 | error types | — | anyhow (the library code wants typed errors) |
| log, env_logger | 0.4.35 / 0.11.12 | logging (`RUST_LOG`) | minimal | tracing (more than needed) |
| libc | 0.2.191 | `killpg` for process-group cancellation | the only POSIX call not covered by std | nix (larger API surface for one call) |
| tiny_http (dev) | 0.12.0 | mock Last.fm server in the e2e test | synchronous, tiny | wiremock (async runtime) |

Native runtime components that are not crates: `yt-dlp`, `ffmpeg`/`ffprobe`, ALSA,
fontconfig/freetype, xkbcommon. The release SBOM (`*.cdx.json`) covers the crates.
The container's Debian packages and its pinned yt-dlp version are listed in the
`Dockerfile`; there is no SBOM of the container image yet.

## Advisory status

`cargo audit` runs in every pipeline run and fails on any known vulnerability.
At v0.4.x it reports none, plus seven "unmaintained" notices for transitive crates
pulled in by Slint and zbus (bincode, chrono, pin-utils, ttf-parser, zbus_names,
zvariant, zvariant_derive). None has a maintained replacement that the direct
dependencies accept yet; they are revisited whenever Slint is upgraded.
