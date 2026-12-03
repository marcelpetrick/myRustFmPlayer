// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Marcel Petrick <mail@marcelpetrick.it>

//! Data-directory compatibility with upstream `myLastFmPlayer` v0.0.214.
//!
//! The fixtures in `tests/fixtures/upstream/` were written by the upstream Python
//! storage layer (`tools/generate_compat_fixtures.py`). Loading them and writing them
//! back must reproduce the upstream bytes, so both applications can share one library.

use my_rust_fm_player::model::{Track, TrackStatus};
use my_rust_fm_player::storage::{JsonTrackRepository, python_compact_json};
use std::fs;
use std::path::{Path, PathBuf};

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/upstream")
}

fn copy_fixtures() -> (tempfile::TempDir, JsonTrackRepository) {
    let dir = tempfile::TempDir::new().unwrap();
    fs::create_dir_all(dir.path().join("tracks")).unwrap();
    for name in [
        "lookup-cache.json",
        "lastfm-credentials.json",
        "tracks/compat_user.json",
        "tracks/compat_user.updates.jsonl",
    ] {
        fs::copy(fixture_dir().join(name), dir.path().join(name)).unwrap();
    }
    let repository = JsonTrackRepository::new(Some(dir.path().to_path_buf()), None);
    (dir, repository)
}

#[test]
fn upstream_snapshot_and_journal_load() {
    let (_dir, repository) = copy_fixtures();
    let tracks = repository.load_tracks("compat_user").unwrap();
    let names: Vec<(&str, TrackStatus)> = tracks
        .iter()
        .map(|track| (track.artist.as_str(), track.status))
        .collect();
    assert_eq!(
        names,
        vec![
            ("Ärzte", TrackStatus::Fetched),
            ("AC/DC", TrackStatus::Queued),
            ("Nobody", TrackStatus::NotFound),
            ("中文", TrackStatus::Failed),
            ("Late", TrackStatus::Searching),
        ]
    );
    assert_eq!(tracks[0].loved_at.as_deref(), Some("20240101-120000"));
    assert_eq!(tracks[3].error.as_deref(), Some("HTTP 403\nretry"));
    assert_eq!(tracks[3].download_attempts, 3);
}

#[test]
fn resaving_upstream_snapshot_is_byte_identical() {
    let (dir, repository) = copy_fixtures();
    let snapshot_path = dir.path().join("tracks/compat_user.json");
    let original = fs::read(&snapshot_path).unwrap();
    let journal = dir.path().join("tracks/compat_user.updates.jsonl");
    fs::remove_file(&journal).unwrap();
    let tracks = repository.load_tracks("compat_user").unwrap();
    repository.save_tracks("compat_user", &tracks).unwrap();
    assert_eq!(fs::read(&snapshot_path).unwrap(), original);
}

#[test]
fn journal_lines_match_upstream_bytes() {
    let original =
        fs::read_to_string(fixture_dir().join("tracks/compat_user.updates.jsonl")).unwrap();
    let late = Track::new("Late", "Arrival")
        .unwrap()
        .with_status(TrackStatus::Searching, None);
    assert_eq!(
        format!("{}\n", python_compact_json(&late.to_value())),
        original
    );
}

#[test]
fn resaving_upstream_lookup_cache_is_byte_identical() {
    let (dir, repository) = copy_fixtures();
    let path = dir.path().join("lookup-cache.json");
    let original = fs::read(&path).unwrap();
    repository.save_lookup_cache(&[]).unwrap();
    assert_eq!(fs::read(&path).unwrap(), original);
}

#[test]
fn resaving_upstream_credentials_is_byte_identical() {
    let (dir, repository) = copy_fixtures();
    let path = dir.path().join("lastfm-credentials.json");
    let original = fs::read(&path).unwrap();
    let credentials = repository.load_credentials();
    repository.save_credentials(&credentials).unwrap();
    assert_eq!(fs::read(&path).unwrap(), original);
}
