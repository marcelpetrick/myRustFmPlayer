// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Marcel Petrick <mail@marcelpetrick.it>

//! `my_rust_fm_player` is the Rust rewrite of `myLastFmPlayer`.
//!
//! It turns a Last.fm loved-track history into a local, playable music library:
//! tracks are discovered through the Last.fm Web API, resolved on YouTube through
//! `yt-dlp`, downloaded locally and played back from one Slint interface.

pub mod app;
pub mod app_credentials;
pub mod cli;
pub mod controller;
pub mod dependencies;
pub mod download;
pub mod http;
pub mod i18n;
pub mod lastfm;
pub mod library;
pub mod model;
pub mod playback;
pub mod random;
pub mod scrobbling;
pub mod settings;
pub mod storage;
pub mod themes;
pub mod ui_state;
pub mod version;
pub mod work;
pub mod youtube;
