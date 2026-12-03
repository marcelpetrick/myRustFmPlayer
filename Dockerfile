# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Marcel Petrick <mail@marcelpetrick.it>
#
# Container image of myRustFmPlayer: a release build of the GUI plus its runtime
# tools (yt-dlp, ffmpeg, ffprobe), fonts for all five UI languages and Xvfb for
# headless checks. See README.md ("Docker") for running it against the host's X11
# or Wayland display and sound server.

FROM rust:1.100.1-slim-trixie AS build
RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        pkg-config libasound2-dev libfontconfig1-dev libxkbcommon-dev \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /src
COPY Cargo.toml Cargo.lock build.rs ./
COPY src ./src
COPY ui ./ui
COPY translations ./translations
ARG BUILD_COMMIT=""
ENV MY_RUST_FM_PLAYER_BUILD_COMMIT=${BUILD_COMMIT}
RUN cargo build --release --locked --bin my-rust-fm-player

FROM debian:trixie-slim
ARG YT_DLP_VERSION=2026.10.26
LABEL org.opencontainers.image.title="myRustFmPlayer" \
      org.opencontainers.image.description="Rust rewrite of myLastFmPlayer: Last.fm loved tracks, YouTube lookup, local downloads and playback" \
      org.opencontainers.image.source="https://github.com/marcelpetrick/myRustFmPlayer" \
      org.opencontainers.image.licenses="GPL-3.0-or-later"
RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        ca-certificates ffmpeg python3 python3-venv \
        libasound2 libpulse0 libfontconfig1 libxkbcommon0 libxkbcommon-x11-0 \
        libx11-6 libx11-xcb1 libxcursor1 libxi6 libxrandr2 libwayland-client0 libwayland-cursor0 \
        fonts-dejavu-core fonts-noto-cjk fonts-noto-color-emoji \
        xvfb xauth xdg-utils \
    && python3 -m venv /opt/yt-dlp \
    && /opt/yt-dlp/bin/pip install --no-cache-dir "yt-dlp==${YT_DLP_VERSION}" \
    && ln -s /opt/yt-dlp/bin/yt-dlp /usr/local/bin/yt-dlp \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --create-home --uid 1000 player
COPY --from=build /src/target/release/my-rust-fm-player /usr/local/bin/my-rust-fm-player
USER player
WORKDIR /home/player
ENV XDG_DATA_HOME=/home/player/.local/share \
    XDG_CONFIG_HOME=/home/player/.config
VOLUME ["/home/player/.local/share/myLastFmPlayer"]
ENTRYPOINT ["my-rust-fm-player"]
