// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Marcel Petrick <mail@marcelpetrick.it>

//! End-to-end test of the production wiring.
//!
//! Everything below the window is real: the ureq HTTP client talks to a local mock
//! Last.fm server, `yt-dlp` is a script on `PATH` that "downloads" a genuine Ogg file,
//! the real `ffprobe` measures it, the JSON library lands in a temporary
//! `XDG_DATA_HOME` and the settings in a temporary `XDG_CONFIG_HOME`. The window runs
//! on Slint's headless testing backend and is driven only through its callbacks, the
//! way a user would: type a username, press Fetch, wait, select, play, stop, quit.
//! Only one `#[test]` exists here because it changes process-wide environment.

use my_rust_fm_player::app::{self, MainWindow};
use my_rust_fm_player::settings::AppSettings;
use my_rust_fm_player::storage::JsonTrackRepository;
use slint::Model;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

fn loved_page(page: u32) -> String {
    let tracks = if page == 1 {
        r#"[{"name": "First Song", "artist": {"name": "Alpha"}, "url": "https://www.last.fm/music/Alpha/_/First", "date": {"uts": "1700000000"}},
            {"name": "Second Song", "artist": {"name": "Beta"}, "date": {"uts": "1700000100"}}]"#
    } else {
        r#"[{"name": "Third Song", "artist": {"name": "Gamma"}, "date": {"uts": "1700000200"}}]"#
    };
    format!(
        r#"{{"lovedtracks": {{"track": {tracks}, "@attr": {{"page": "{page}", "totalPages": "2", "total": "3"}}}}}}"#
    )
}

fn start_mock_lastfm() -> String {
    let server = tiny_http::Server::http("127.0.0.1:0").expect("mock server binds");
    let address = format!(
        "http://{}",
        server.server_addr().to_ip().expect("ip address")
    );
    let base = address.clone();
    std::thread::spawn(move || {
        for mut request in server.incoming_requests() {
            let mut body = String::new();
            let _ = request.as_reader().read_to_string(&mut body);
            let url = request.url().to_owned();
            let query = format!("{url}&{body}");
            let reply = if query.contains("method=user.getLovedTracks") {
                loved_page(if query.contains("page=2") { 2 } else { 1 })
            } else if query.contains("method=artist.getInfo") {
                format!(r#"{{"artist": {{"url": "{base}/music/Alpha", "image": []}}}}"#)
            } else if url.starts_with("/music/") {
                format!(r#"<html><meta property="og:image" content="{base}/img/alpha.png"></html>"#)
            } else {
                r#"{"error": 3, "message": "Invalid method"}"#.to_owned()
            };
            let _ = request.respond(tiny_http::Response::from_string(reply));
        }
    });
    address
}

fn write_fake_ytdlp(bin: &Path, audio: &Path) {
    let script = format!(
        r#"#!/bin/sh
# Fake yt-dlp for the end-to-end test: search answers with an id, download copies audio.
last=""
output=""
previous=""
for argument in "$@"; do
    if [ "$previous" = "--output" ]; then output="$argument"; fi
    previous="$argument"
    last="$argument"
done
case "$last" in
    ytsearch1:*)
        id=$(printf '%s' "${{last#ytsearch1:}}" | tr ' ' '_')
        printf '{{"entries": [{{"id": "%s"}}]}}\n' "$id"
        ;;
    *)
        target=$(printf '%s' "$output" | sed 's/%(ext)s/ogg/')
        cp '{audio}' "$target"
        ;;
esac
"#,
        audio = audio.display()
    );
    let path = bin.join("yt-dlp");
    std::fs::write(&path, script).unwrap();
    Command::new("chmod").arg("+x").arg(&path).status().unwrap();
}

fn wait_for(
    window: &MainWindow,
    controller: &app::SharedController,
    what: &str,
    done: impl Fn(&MainWindow) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut revision = app::SyncState::default();
    while Instant::now() < deadline {
        controller.borrow_mut().tick();
        app::sync(window, &controller.borrow(), &mut revision);
        if done(window) {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let log: Vec<String> = window
        .get_feedback()
        .iter()
        .map(|line| line.text.to_string())
        .collect();
    panic!(
        "timed out waiting for {what}; feedback:\n{}",
        log.join("\n")
    );
}

#[test]
fn user_fetches_downloads_and_plays_loved_tracks() {
    i_slint_backend_testing::init_no_event_loop();
    let sandbox = tempfile::TempDir::new().unwrap();
    let bin = sandbox.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let audio = sandbox.path().join("tone.ogg");
    assert!(
        Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "sine=frequency=330:duration=1",
                "-c:a",
                "libvorbis"
            ])
            .arg(&audio)
            .status()
            .unwrap()
            .success()
    );
    write_fake_ytdlp(&bin, &audio);
    let mock = start_mock_lastfm();
    let path = std::env::var("PATH").unwrap_or_default();
    // SAFETY: this test binary has a single test, so no other thread reads the
    // environment while it is being changed.
    unsafe {
        std::env::set_var("PATH", format!("{}:{path}", bin.display()));
        std::env::set_var("XDG_DATA_HOME", sandbox.path().join("data"));
        std::env::set_var("XDG_CONFIG_HOME", sandbox.path().join("config"));
        std::env::set_var("MY_RUST_FM_PLAYER_LASTFM_API_URL", format!("{mock}/2.0/"));
        std::env::set_var("MY_RUST_FM_PLAYER_LASTFM_BASE_URL", &mock);
        std::env::set_var("MY_RUST_FM_PLAYER_AUDIO", "null");
    }

    let settings = Arc::new(AppSettings::open(None));
    assert!(settings.path().starts_with(sandbox.path()));
    let ui = app::initial_ui_state(&settings);
    let (window, controller) = app::build(
        app::production_services(Arc::clone(&settings), no_audio_device),
        ui,
    )
    .unwrap();
    assert!(
        window.get_dependency_ok(),
        "fake yt-dlp plus real ffmpeg/ffprobe are on PATH"
    );

    // Type the username and press Fetch.
    window.set_username("e2e-user".into());
    window.invoke_username_edited("e2e-user".into());
    window.invoke_username_committed();
    window.invoke_fetch();
    wait_for(&window, &controller, "three downloaded tracks", |window| {
        let rows: Vec<_> = window.get_rows().iter().collect();
        rows.len() == 3
            && rows.iter().all(|row| row.status == "Downloaded")
            && window.get_fetch_enabled()
    });
    let rows: Vec<_> = window.get_rows().iter().collect();
    assert_eq!(rows[0].artist, "Gamma", "Artist descending like upstream");
    assert!(
        rows.iter().all(|row| row.file.starts_with("OGG")),
        "ffprobe metadata: {:?}",
        rows[0].file
    );
    assert_eq!(window.get_track_count_text(), "Playlist: 3 titles");
    assert_eq!(window.get_stages().row_data(0).unwrap().value, 100);

    // The library is persisted in upstream's layout.
    let data_dir: PathBuf = sandbox.path().join("data/myLastFmPlayer");
    let repository = JsonTrackRepository::new(Some(data_dir.clone()), None);
    let stored = repository.load_tracks("e2e-user").unwrap();
    assert_eq!(stored.len(), 3);
    assert!(stored.iter().all(|track| {
        track
            .local_path
            .as_deref()
            .is_some_and(|p| Path::new(p).is_file())
    }));
    assert_eq!(repository.load_download_cache().unwrap().len(), 3);
    assert_eq!(repository.load_lookup_cache().unwrap().len(), 3);

    // Select Alpha and play it; the silent backend runs the real timeline.
    let alpha = rows
        .iter()
        .find(|row| row.artist == "Alpha")
        .unwrap()
        .cache_key
        .clone();
    window.invoke_select(alpha);
    window.invoke_play();
    wait_for(&window, &controller, "playback", |window| {
        window.get_playback_active()
    });
    assert_eq!(window.get_now_playing(), "Alpha — First Song");
    window.invoke_pause();
    wait_for(&window, &controller, "pause", |window| {
        window.get_playback_paused()
    });
    window.invoke_play();
    wait_for(
        &window,
        &controller,
        "continuation after the end of the track",
        |window| window.get_now_playing() == "Gamma — Third Song",
    );
    window.invoke_stop();
    wait_for(&window, &controller, "stop", |window| {
        !window.get_playback_active()
    });

    // A restart with the same username reuses the cache without paging Last.fm.
    window.invoke_fetch();
    wait_for(&window, &controller, "cached library", |window| {
        window
            .get_feedback()
            .iter()
            .any(|line| line.text.contains("cached track count matches"))
    });

    window.invoke_quit();
    assert_eq!(AppSettings::open(None).last_username(), "e2e-user");
}

/// The e2e run uses the silent backend (`MY_RUST_FM_PLAYER_AUDIO=null`) and never
/// opens a device.
fn no_audio_device() -> Result<
    Box<dyn my_rust_fm_player::playback::AudioOutput>,
    my_rust_fm_player::playback::PlaybackError,
> {
    Err(my_rust_fm_player::playback::device_error(
        "not used in the e2e test",
    ))
}
