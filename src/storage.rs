// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Marcel Petrick <mail@marcelpetrick.it>

//! JSON persistence: per-user track snapshots, the update journal, the shared
//! lookup and download caches and the Last.fm session.
//!
//! The directory layout and the file formats are identical to upstream
//! `myLastFmPlayer` (`~/.local/share/myLastFmPlayer/`), so the rewrite is a drop-in
//! replacement that reads and writes the same library. Snapshots are written
//! atomically (temporary file, `fsync`, rename); progress is appended to a journal
//! that is merged on load and compacted by the next snapshot.

use crate::model::{Track, TrackStatus};
use serde::Serialize;
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

/// Directory name below the XDG data home (shared with upstream).
pub const APP_DIR_NAME: &str = "myLastFmPlayer";
const TRACKS_DIR_NAME: &str = "tracks";
const CACHE_FILENAME: &str = "download-cache.json";
const LOOKUP_CACHE_FILENAME: &str = "lookup-cache.json";
const TRACK_UPDATE_SUFFIX: &str = ".updates.jsonl";
const CREDENTIALS_FILENAME: &str = "lastfm-credentials.json";
const DEFAULT_DOWNLOADS_DIR: &str = "downloads";

/// Raised when persisted application data cannot be read or written.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct StorageError(pub String);

/// Result alias for storage operations.
pub type StorageResult<T> = Result<T, StorageError>;

/// Repository that stores track lists and caches as JSON files.
///
/// All public operations serialize on one internal lock, so a journal append can
/// never interleave with a snapshot rewrite or a wipe.
#[derive(Debug)]
pub struct JsonTrackRepository {
    data_dir: PathBuf,
    downloads_dir: PathBuf,
    lock: Mutex<()>,
}

impl JsonTrackRepository {
    /// Create a repository rooted at `data_dir` (default: [`default_data_dir`]).
    #[must_use]
    pub fn new(data_dir: Option<PathBuf>, downloads_dir: Option<PathBuf>) -> Self {
        let data_dir = data_dir.unwrap_or_else(default_data_dir);
        let downloads_dir = downloads_dir.unwrap_or_else(|| data_dir.join(DEFAULT_DOWNLOADS_DIR));
        Self {
            data_dir,
            downloads_dir,
            lock: Mutex::new(()),
        }
    }

    /// Root data directory.
    #[must_use]
    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    /// Directory that receives downloaded audio.
    #[must_use]
    pub fn downloads_dir(&self) -> &Path {
        &self.downloads_dir
    }

    fn tracks_dir(&self) -> PathBuf {
        self.data_dir.join(TRACKS_DIR_NAME)
    }

    /// Shared download cache file.
    #[must_use]
    pub fn cache_path(&self) -> PathBuf {
        self.data_dir.join(CACHE_FILENAME)
    }

    /// Shared lookup cache file.
    #[must_use]
    pub fn lookup_cache_path(&self) -> PathBuf {
        self.data_dir.join(LOOKUP_CACHE_FILENAME)
    }

    /// Last.fm session file.
    #[must_use]
    pub fn credentials_path(&self) -> PathBuf {
        self.data_dir.join(CREDENTIALS_FILENAME)
    }

    fn guard(&self) -> MutexGuard<'_, ()> {
        // A panic while holding the lock leaves no partial state behind (all writes are
        // atomic renames or appended lines), so a poisoned lock is safe to reuse.
        self.lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Snapshot path for `username`.
    ///
    /// # Errors
    /// Fails when the username contains no safe character.
    pub fn user_tracks_path(&self, username: &str) -> StorageResult<PathBuf> {
        Ok(self
            .tracks_dir()
            .join(format!("{}.json", sanitize_path_component(username)?)))
    }

    /// Append-only journal path for `username`.
    ///
    /// # Errors
    /// Fails when the username contains no safe character.
    pub fn user_updates_path(&self, username: &str) -> StorageResult<PathBuf> {
        Ok(self.tracks_dir().join(format!(
            "{}{TRACK_UPDATE_SUFFIX}",
            sanitize_path_component(username)?
        )))
    }

    /// Load all stored tracks for `username`, with journaled updates applied.
    ///
    /// # Errors
    /// Fails when the snapshot is unreadable or malformed.
    pub fn load_tracks(&self, username: &str) -> StorageResult<Vec<Track>> {
        let _guard = self.guard();
        self.load_tracks_unlocked(username)
    }

    fn load_tracks_unlocked(&self, username: &str) -> StorageResult<Vec<Track>> {
        let path = self.user_tracks_path(username)?;
        let mut tracks = Vec::new();
        if path.exists() {
            let Value::Array(items) = read_json_file(&path)? else {
                return Err(StorageError(format!(
                    "{} must contain a JSON array of tracks",
                    path.display()
                )));
            };
            for item in &items {
                let track = Track::from_value(item)
                    .map_err(|error| StorageError(format!("{}: {error}", path.display())))?;
                tracks.push(normalize_download_file_state(track));
            }
        }
        let updates = self.load_track_updates(username)?;
        Ok(merge_track_updates(&tracks, &updates))
    }

    /// Atomically save `tracks` for `username` and drop the compacted journal.
    ///
    /// # Errors
    /// Fails when the snapshot cannot be written.
    pub fn save_tracks(&self, username: &str, tracks: &[Track]) -> StorageResult<()> {
        let _guard = self.guard();
        self.save_tracks_unlocked(username, tracks)
    }

    fn save_tracks_unlocked(&self, username: &str, tracks: &[Track]) -> StorageResult<()> {
        let path = self.user_tracks_path(username)?;
        atomic_write_json(&path, &tracks_value(tracks.iter()))?;
        remove_if_exists(&self.user_updates_path(username)?)
    }

    /// Durably journal one result without rewriting the full snapshot.
    ///
    /// # Errors
    /// Fails when the journal cannot be written.
    pub fn append_track_update(&self, username: &str, track: &Track) -> StorageResult<()> {
        self.append_track_updates(username, std::slice::from_ref(track))
    }

    /// Durably journal a batch of results with one flush to stable storage.
    ///
    /// # Errors
    /// Fails when the journal cannot be written.
    pub fn append_track_updates(&self, username: &str, tracks: &[Track]) -> StorageResult<()> {
        if tracks.is_empty() {
            return Ok(());
        }
        let path = self.user_updates_path(username)?;
        let _guard = self.guard();
        let write = || -> io::Result<()> {
            fs::create_dir_all(self.tracks_dir())?;
            let mut file = fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)?;
            let mut buffer = Vec::new();
            for track in tracks {
                buffer.extend_from_slice(python_compact_json(&track.to_value()).as_bytes());
                buffer.push(b'\n');
            }
            file.write_all(&buffer)?;
            file.flush()?;
            file.sync_all()
        };
        write()
            .map_err(|error| StorageError(format!("Could not write {}: {error}", path.display())))
    }

    /// Merge `updates` into the stored tracks for `username`, save and return them.
    ///
    /// # Errors
    /// Fails when the snapshot cannot be read or written.
    pub fn merge_tracks(&self, username: &str, updates: &[Track]) -> StorageResult<Vec<Track>> {
        let _guard = self.guard();
        let merged = merge_track_updates(&self.load_tracks_unlocked(username)?, updates);
        self.save_tracks_unlocked(username, &merged)?;
        Ok(merged)
    }

    /// Delete the stored snapshot and journal for `username`.
    ///
    /// # Errors
    /// Fails when a file exists but cannot be removed.
    pub fn delete_tracks(&self, username: &str) -> StorageResult<()> {
        let _guard = self.guard();
        remove_if_exists(&self.user_tracks_path(username)?)?;
        remove_if_exists(&self.user_updates_path(username)?)
    }

    fn load_track_updates(&self, username: &str) -> StorageResult<Vec<Track>> {
        let path = self.user_updates_path(username)?;
        if !path.exists() {
            return Ok(Vec::new());
        }
        let text = fs::read_to_string(&path)
            .map_err(|error| StorageError(format!("Could not read {}: {error}", path.display())))?;
        let mut updates = Vec::new();
        for (index, line) in text.lines().enumerate() {
            let parsed = serde_json::from_str::<Value>(line)
                .map_err(|error| error.to_string())
                .and_then(|value| {
                    if value.is_object() {
                        Track::from_value(&value).map_err(|error| error.to_string())
                    } else {
                        Err("track update must be a JSON object".to_owned())
                    }
                });
            match parsed {
                Ok(track) => updates.push(normalize_download_file_state(track)),
                Err(error) => log::warn!(
                    "Ignoring invalid track update {}:{}: {error}",
                    path.display(),
                    index + 1
                ),
            }
        }
        Ok(updates)
    }

    /// Delete credentials, track lists and caches; downloaded audio is kept.
    ///
    /// Deletion errors are logged and skipped so one file cannot abort the cleanup.
    pub fn wipe(&self) {
        let _guard = self.guard();
        let mut targets = vec![
            self.credentials_path(),
            self.cache_path(),
            self.lookup_cache_path(),
        ];
        if let Ok(entries) = fs::read_dir(self.tracks_dir()) {
            targets.extend(entries.filter_map(Result::ok).map(|entry| entry.path()));
        }
        for path in targets {
            if path.is_file()
                && let Err(error) = fs::remove_file(&path)
            {
                log::warn!("Could not delete {} during wipe: {error}", path.display());
            }
        }
    }

    /// Load cached downloaded tracks keyed by cache key.
    ///
    /// # Errors
    /// Fails when the cache file is unreadable or malformed.
    pub fn load_download_cache(&self) -> StorageResult<HashMap<String, Track>> {
        let path = self.cache_path();
        let tracks = read_track_array(&path, "cached tracks")?;
        Ok(tracks
            .into_iter()
            .map(normalize_download_file_state)
            .filter(|track| track.local_path.is_some())
            .map(|track| (track.cache_key(), track))
            .collect())
    }

    /// Persist downloaded tracks that have a local file path.
    ///
    /// # Errors
    /// Fails when the cache cannot be written.
    pub fn save_download_cache(&self, tracks: &[Track]) -> StorageResult<()> {
        let cached: BTreeMap<String, Track> = tracks
            .iter()
            .cloned()
            .map(normalize_download_file_state)
            .filter(|track| track.local_path.is_some())
            .map(|track| (track.cache_key(), track))
            .collect();
        let _guard = self.guard();
        atomic_write_json(&self.cache_path(), &tracks_value(cached.values()))
    }

    /// Merge completed downloads into the shared cache without dropping other users.
    ///
    /// # Errors
    /// Fails when the cache cannot be read or written.
    pub fn merge_download_cache(&self, tracks: &[Track]) -> StorageResult<()> {
        let _guard = self.guard();
        let mut merged: BTreeMap<String, Track> = self.load_download_cache()?.into_iter().collect();
        for track in tracks {
            if track
                .local_path
                .as_deref()
                .is_some_and(|path| Path::new(path).is_file())
            {
                merged.insert(track.cache_key(), track.clone());
            }
        }
        atomic_write_json(&self.cache_path(), &tracks_value(merged.values()))
    }

    /// Return `tracks` with cached local download paths restored.
    ///
    /// # Errors
    /// Fails when the download cache cannot be read.
    pub fn mark_cached_downloads(&self, tracks: Vec<Track>) -> StorageResult<Vec<Track>> {
        let cache = self.load_download_cache()?;
        Ok(tracks
            .into_iter()
            .map(|track| match cache.get(&track.cache_key()) {
                None => track,
                // Like upstream's `a or b`, an empty string counts as missing.
                Some(cached) => Track {
                    youtube_url: non_empty(track.youtube_url.clone())
                        .or_else(|| cached.youtube_url.clone()),
                    local_path: cached.local_path.clone(),
                    status: TrackStatus::Downloaded,
                    error: None,
                    file_type: non_empty(track.file_type.clone())
                        .or_else(|| cached.file_type.clone()),
                    bitrate_kbps: track
                        .bitrate_kbps
                        .filter(|bitrate| *bitrate != 0)
                        .or(cached.bitrate_kbps),
                    ..track
                },
            })
            .collect())
    }

    /// Load cached YouTube lookup results keyed by cache key.
    ///
    /// # Errors
    /// Fails when the cache file is unreadable or malformed.
    pub fn load_lookup_cache(&self) -> StorageResult<HashMap<String, Track>> {
        let tracks = read_track_array(&self.lookup_cache_path(), "cached lookups")?;
        Ok(tracks
            .into_iter()
            .map(|track| (track.cache_key(), track))
            .collect())
    }

    /// Persist tracks with a resolved URL or a known-missing lookup state.
    ///
    /// # Errors
    /// Fails when the cache cannot be read or written.
    pub fn save_lookup_cache(&self, tracks: &[Track]) -> StorageResult<()> {
        let _guard = self.guard();
        let mut merged: BTreeMap<String, Track> = self.load_lookup_cache()?.into_iter().collect();
        for track in tracks {
            if track
                .youtube_url
                .as_deref()
                .is_some_and(|url| !url.is_empty())
                || track.status == TrackStatus::NotFound
            {
                merged.insert(track.cache_key(), track.clone());
            }
        }
        atomic_write_json(&self.lookup_cache_path(), &tracks_value(merged.values()))
    }

    /// Drop cached `Not found` lookups so they are searched again; return how many.
    ///
    /// # Errors
    /// Fails when the cache cannot be read or written.
    pub fn clear_not_found_lookups(&self) -> StorageResult<usize> {
        let _guard = self.guard();
        let cache: BTreeMap<String, Track> = self.load_lookup_cache()?.into_iter().collect();
        let before = cache.len();
        let kept: BTreeMap<String, Track> = cache
            .into_iter()
            .filter(|(_, track)| track.status != TrackStatus::NotFound)
            .collect();
        let removed = before - kept.len();
        if removed > 0 {
            atomic_write_json(&self.lookup_cache_path(), &tracks_value(kept.values()))?;
        }
        Ok(removed)
    }

    /// Drop the cached `Not found` lookup of one track so a manual retry really
    /// searches again; return whether an entry was removed.
    ///
    /// # Errors
    /// Fails when the cache cannot be read or written.
    pub fn forget_not_found_lookup(&self, cache_key: &str) -> StorageResult<bool> {
        let _guard = self.guard();
        let mut cache: BTreeMap<String, Track> = self.load_lookup_cache()?.into_iter().collect();
        if !cache
            .get(cache_key)
            .is_some_and(|track| track.status == TrackStatus::NotFound)
        {
            return Ok(false);
        }
        cache.remove(cache_key);
        atomic_write_json(&self.lookup_cache_path(), &tracks_value(cache.values()))?;
        Ok(true)
    }

    /// Return `tracks` with cached YouTube lookup results restored.
    ///
    /// # Errors
    /// Fails when the lookup cache cannot be read.
    pub fn mark_cached_lookups(&self, tracks: Vec<Track>) -> StorageResult<Vec<Track>> {
        let cache = self.load_lookup_cache()?;
        Ok(tracks
            .into_iter()
            .map(|track| match cache.get(&track.cache_key()) {
                None => track,
                Some(cached) if cached.youtube_url.as_deref().is_some_and(|u| !u.is_empty()) => {
                    Track {
                        youtube_url: track
                            .youtube_url
                            .clone()
                            .filter(|url| !url.is_empty())
                            .or_else(|| cached.youtube_url.clone()),
                        status: if track.status == TrackStatus::Downloaded {
                            track.status
                        } else {
                            TrackStatus::Queued
                        },
                        error: None,
                        ..track
                    }
                }
                Some(cached) if cached.status == TrackStatus::NotFound => Track {
                    youtube_url: None,
                    status: TrackStatus::NotFound,
                    lookup_attempts: track.lookup_attempts.max(cached.lookup_attempts),
                    error: cached.error.clone(),
                    ..track
                },
                Some(_) => track,
            })
            .collect())
    }

    /// Load the persisted Last.fm session; empty when absent or corrupt.
    #[must_use]
    pub fn load_credentials(&self) -> Map<String, Value> {
        match read_json_file(&self.credentials_path()) {
            Ok(Value::Object(map)) => map,
            _ => Map::new(),
        }
    }

    /// Atomically persist the Last.fm session.
    ///
    /// # Errors
    /// Fails when the file cannot be written.
    pub fn save_credentials(&self, credentials: &Map<String, Value>) -> StorageResult<()> {
        let _guard = self.guard();
        atomic_write_json(
            &self.credentials_path(),
            &Value::Object(credentials.clone()),
        )
    }
}

/// XDG-style data directory: `$XDG_DATA_HOME/myLastFmPlayer` or
/// `~/.local/share/myLastFmPlayer`.
#[must_use]
pub fn default_data_dir() -> PathBuf {
    data_dir_from(
        std::env::var_os("XDG_DATA_HOME").map(PathBuf::from),
        std::env::var_os("HOME").map(PathBuf::from),
    )
}

fn data_dir_from(xdg_data_home: Option<PathBuf>, home: Option<PathBuf>) -> PathBuf {
    match xdg_data_home.filter(|path| !path.as_os_str().is_empty()) {
        Some(path) => path.join(APP_DIR_NAME),
        None => home
            .unwrap_or_else(|| PathBuf::from("."))
            .join(".local")
            .join("share")
            .join(APP_DIR_NAME),
    }
}

/// Normalize `value` for use as one path component.
///
/// Alphanumeric characters and `.-_` are kept, everything else becomes `_`, and
/// leading/trailing `.` and `_` are removed.
///
/// # Errors
/// Fails when no safe character remains.
pub fn sanitize_path_component(value: &str) -> StorageResult<String> {
    let safe: String = value
        .chars()
        .map(|character| {
            if character.is_alphanumeric() || ".-_".contains(character) {
                character
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = safe.trim_matches(|character| character == '.' || character == '_');
    if trimmed.is_empty() {
        return Err(StorageError(
            "Path component must contain at least one safe character".into(),
        ));
    }
    Ok(trimmed.to_owned())
}

/// Return `existing` with matching `updates` merged, appending new tracks.
///
/// Matching updates go through [`Track::merge_preserving`], so a lower-ranked
/// incoming snapshot never overwrites resolved state.
#[must_use]
pub fn merge_track_updates(existing: &[Track], updates: &[Track]) -> Vec<Track> {
    let updates_by_key: HashMap<String, &Track> = updates
        .iter()
        .map(|track| (track.cache_key(), track))
        .collect();
    let mut seen = HashSet::new();
    let mut merged: Vec<Track> = existing
        .iter()
        .map(|track| {
            let key = track.cache_key();
            let result = match updates_by_key.get(&key) {
                Some(incoming) => Track::merge_preserving(track, incoming),
                None => track.clone(),
            };
            seen.insert(key);
            result
        })
        .collect();
    // Updates for keys not in `existing` are appended in order, once per key with
    // the last update winning. Upstream appends every such update, so a key that
    // occurs twice would give two rows; see deviation D9 in BEHAVIOR_RECORD.md.
    let mut appended = HashSet::new();
    for track in updates {
        let key = track.cache_key();
        if !seen.contains(&key) && appended.insert(key.clone()) {
            merged.push((*updates_by_key[&key]).clone());
        }
    }
    merged
}

fn non_empty(value: Option<String>) -> Option<String> {
    value.filter(|text| !text.is_empty())
}

fn normalize_download_file_state(track: Track) -> Track {
    // An empty path is "no path", exactly like upstream's `if not track.local_path`.
    match track.local_path.as_deref().filter(|path| !path.is_empty()) {
        Some(path) if Path::new(path).is_file() => track,
        Some(_) => track_needing_download(track),
        None if track.status == TrackStatus::Downloaded => track_needing_download(track),
        None => track,
    }
}

fn track_needing_download(track: Track) -> Track {
    let status = if track
        .youtube_url
        .as_deref()
        .is_some_and(|url| !url.is_empty())
    {
        TrackStatus::Queued
    } else {
        TrackStatus::Fetched
    };
    Track {
        local_path: None,
        status,
        file_type: None,
        bitrate_kbps: None,
        error: None,
        ..track
    }
}

fn tracks_value<'a>(tracks: impl Iterator<Item = &'a Track>) -> Value {
    Value::Array(tracks.map(Track::to_value).collect())
}

fn read_track_array(path: &Path, what: &str) -> StorageResult<Vec<Track>> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    let Value::Array(items) = read_json_file(path)? else {
        return Err(StorageError(format!(
            "{} must contain a JSON array of {what}",
            path.display()
        )));
    };
    items
        .iter()
        .map(|item| {
            Track::from_value(item)
                .map_err(|error| StorageError(format!("{}: {error}", path.display())))
        })
        .collect()
}

fn read_json_file(path: &Path) -> StorageResult<Value> {
    let text = fs::read_to_string(path)
        .map_err(|error| StorageError(format!("Could not read {}: {error}", path.display())))?;
    serde_json::from_str(&text)
        .map_err(|error| StorageError(format!("{} contains invalid JSON: {error}", path.display())))
}

fn remove_if_exists(path: &Path) -> StorageResult<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(StorageError(format!(
            "Could not delete {}: {error}",
            path.display()
        ))),
        _ => Ok(()),
    }
}

/// Write `value` as indented JSON plus a newline, atomically.
///
/// The output matches Python's `json.dump(..., ensure_ascii=False, indent=2)`.
///
/// # Errors
/// Fails when the directory, the temporary file or the rename fails.
pub fn atomic_write_json(path: &Path, value: &Value) -> StorageResult<()> {
    let fail =
        |error: io::Error| StorageError(format!("Could not write {}: {error}", path.display()));
    let parent = path.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(parent).map_err(fail)?;
    let name = path
        .file_name()
        .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
    let mut temp = tempfile::Builder::new()
        .prefix(&format!(".{name}."))
        .suffix(".tmp")
        .tempfile_in(parent)
        .map_err(fail)?;
    // A `Value` always serializes; `{:#}` is serde_json's pretty printer (2 spaces).
    let mut text = format!("{value:#}");
    text.push('\n');
    temp.write_all(text.as_bytes()).map_err(fail)?;
    temp.as_file().sync_all().map_err(fail)?;
    temp.persist(path).map_err(|error| fail(error.error))?;
    Ok(())
}

/// Serialize like Python's `json.dumps(value, ensure_ascii=False)`, whose default
/// separators are `", "` and `": "`.
#[must_use]
pub fn python_compact_json(value: &Value) -> String {
    let mut out = Vec::new();
    let mut serializer = serde_json::Serializer::with_formatter(&mut out, PythonFormatter);
    // Serializing a `Value` into memory cannot fail.
    value
        .serialize(&mut serializer)
        .expect("serializing a JSON value into memory cannot fail");
    String::from_utf8(out).expect("serde_json emits UTF-8")
}

struct PythonFormatter;

impl serde_json::ser::Formatter for PythonFormatter {
    fn begin_array_value<W: ?Sized + Write>(
        &mut self,
        writer: &mut W,
        first: bool,
    ) -> io::Result<()> {
        if first {
            Ok(())
        } else {
            writer.write_all(b", ")
        }
    }

    fn begin_object_key<W: ?Sized + Write>(
        &mut self,
        writer: &mut W,
        first: bool,
    ) -> io::Result<()> {
        if first {
            Ok(())
        } else {
            writer.write_all(b", ")
        }
    }

    fn begin_object_value<W: ?Sized + Write>(&mut self, writer: &mut W) -> io::Result<()> {
        writer.write_all(b": ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::TempDir;

    fn repo() -> (TempDir, JsonTrackRepository) {
        let dir = TempDir::new().unwrap();
        let repository = JsonTrackRepository::new(Some(dir.path().to_path_buf()), None);
        (dir, repository)
    }

    fn track(artist: &str, title: &str) -> Track {
        Track::new(artist, title).unwrap()
    }

    fn audio_file(dir: &Path, name: &str) -> String {
        let path = dir.join(name);
        fs::write(&path, b"audio").unwrap();
        path.to_string_lossy().into_owned()
    }

    #[test]
    fn paths_follow_upstream_layout() {
        let (dir, repository) = repo();
        assert_eq!(repository.data_dir(), dir.path());
        assert_eq!(repository.downloads_dir(), dir.path().join("downloads"));
        assert_eq!(
            repository.user_tracks_path("a b").unwrap(),
            dir.path().join("tracks/a_b.json")
        );
        assert_eq!(
            repository.user_updates_path("x").unwrap(),
            dir.path().join("tracks/x.updates.jsonl")
        );
        assert_eq!(
            repository.cache_path(),
            dir.path().join("download-cache.json")
        );
        assert_eq!(
            repository.lookup_cache_path(),
            dir.path().join("lookup-cache.json")
        );
        assert_eq!(
            repository.credentials_path(),
            dir.path().join("lastfm-credentials.json")
        );
        let custom = JsonTrackRepository::new(Some(dir.path().into()), Some("/music".into()));
        assert_eq!(custom.downloads_dir(), Path::new("/music"));
        assert!(repository.user_tracks_path("..").is_err());
    }

    #[test]
    fn default_data_dir_prefers_xdg() {
        assert_eq!(
            data_dir_from(Some("/x".into()), Some("/h".into())),
            PathBuf::from("/x/myLastFmPlayer")
        );
        assert_eq!(
            data_dir_from(Some(PathBuf::new()), Some("/h".into())),
            PathBuf::from("/h/.local/share/myLastFmPlayer")
        );
        assert_eq!(
            data_dir_from(None, None),
            PathBuf::from("./.local/share/myLastFmPlayer")
        );
        assert!(default_data_dir().ends_with(APP_DIR_NAME));
    }

    #[test]
    fn sanitize_path_component_rules() {
        assert_eq!(sanitize_path_component("_.ab c-d.").unwrap(), "ab_c-d");
        assert_eq!(sanitize_path_component("Ünï").unwrap(), "Ünï");
        assert!(sanitize_path_component("/..").is_err());
    }

    #[test]
    fn save_and_load_round_trip_with_python_format() {
        let (_dir, repository) = repo();
        let tracks = vec![track("Ä", "b"), track("c", "d")];
        repository.save_tracks("user", &tracks).unwrap();
        assert_eq!(repository.load_tracks("user").unwrap(), tracks);
        let text = fs::read_to_string(repository.user_tracks_path("user").unwrap()).unwrap();
        assert!(text.starts_with("[\n  {\n    \"artist\": \"Ä\",\n"));
        assert!(text.ends_with("}\n]\n"));
        assert_eq!(
            repository.load_tracks("nobody").unwrap(),
            Vec::<Track>::new()
        );
    }

    #[test]
    fn journal_merges_on_load_and_is_compacted_by_save() {
        let (_dir, repository) = repo();
        repository.save_tracks("u", &[track("a", "b")]).unwrap();
        repository.append_track_updates("u", &[]).unwrap();
        let queued = Track {
            youtube_url: Some("https://y/1".into()),
            status: TrackStatus::Queued,
            ..track("a", "b")
        };
        repository.append_track_update("u", &queued).unwrap();
        repository
            .append_track_update("u", &track("new", "one"))
            .unwrap();
        let journal = repository.user_updates_path("u").unwrap();
        let first_line = fs::read_to_string(&journal).unwrap();
        assert!(first_line.starts_with("{\"artist\": \"a\", \"title\": \"b\", "));
        fs::OpenOptions::new()
            .append(true)
            .open(&journal)
            .unwrap()
            .write_all(b"not json\n[1]\n{\"artist\": \"\"}\n")
            .unwrap();
        // Evaluate the warning's arguments too (no logger is installed).
        log::set_max_level(log::LevelFilter::Trace);
        let loaded = repository.load_tracks("u").unwrap();
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded[0].status, TrackStatus::Queued);
        assert_eq!(loaded[1].artist, "new");
        repository.save_tracks("u", &loaded).unwrap();
        assert!(!journal.exists());
    }

    #[test]
    fn journal_only_library_loads() {
        let (_dir, repository) = repo();
        repository
            .append_track_update("solo", &track("a", "b"))
            .unwrap();
        assert_eq!(repository.load_tracks("solo").unwrap().len(), 1);
    }

    #[test]
    fn load_rejects_non_array_and_invalid_items() {
        let (_dir, repository) = repo();
        let path = repository.user_tracks_path("u").unwrap();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "{}").unwrap();
        assert!(
            repository
                .load_tracks("u")
                .unwrap_err()
                .to_string()
                .contains("JSON array")
        );
        fs::write(&path, "[{\"artist\": 1}]").unwrap();
        assert!(repository.load_tracks("u").is_err());
        fs::write(&path, "[").unwrap();
        assert!(
            repository
                .load_tracks("u")
                .unwrap_err()
                .to_string()
                .contains("invalid JSON")
        );
    }

    #[test]
    fn unreadable_journal_is_an_error() {
        let (_dir, repository) = repo();
        let journal = repository.user_updates_path("u").unwrap();
        fs::create_dir_all(&journal).unwrap();
        assert!(
            repository
                .load_tracks("u")
                .unwrap_err()
                .to_string()
                .contains("Could not read")
        );
        assert!(
            repository
                .append_track_update("u", &track("a", "b"))
                .is_err()
        );
        // A directory where the snapshot belongs cannot be deleted as a file.
        assert!(repository.delete_tracks("u").is_err());
    }

    #[test]
    fn merge_and_delete_tracks() {
        let (_dir, repository) = repo();
        repository.save_tracks("u", &[track("a", "b")]).unwrap();
        let merged = repository
            .merge_tracks(
                "u",
                &[
                    track("a", "b").with_status(TrackStatus::Queued, None),
                    track("c", "d"),
                ],
            )
            .unwrap();
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].status, TrackStatus::Queued);
        repository
            .append_track_update("u", &track("e", "f"))
            .unwrap();
        repository.delete_tracks("u").unwrap();
        assert!(repository.load_tracks("u").unwrap().is_empty());
        repository.delete_tracks("u").unwrap();
    }

    #[test]
    fn forget_not_found_lookup_removes_only_that_miss() {
        let (_dir, repository) = repo();
        let miss = track("m", "1").with_status(TrackStatus::NotFound, None);
        let hit = Track {
            youtube_url: Some("https://y/h".into()),
            ..track("h", "2")
        };
        repository
            .save_lookup_cache(&[miss.clone(), hit.clone()])
            .unwrap();
        assert!(
            !repository
                .forget_not_found_lookup(&hit.cache_key())
                .unwrap()
        );
        assert!(!repository.forget_not_found_lookup("absent").unwrap());
        assert!(
            repository
                .forget_not_found_lookup(&miss.cache_key())
                .unwrap()
        );
        let cache = repository.load_lookup_cache().unwrap();
        assert_eq!(cache.len(), 1);
        assert!(cache.contains_key(&hit.cache_key()));
    }

    #[test]
    fn missing_local_files_requeue_tracks() {
        let (dir, repository) = repo();
        let present = audio_file(dir.path(), "x.webm");
        let tracks = vec![
            Track {
                local_path: Some(present.clone()),
                status: TrackStatus::Downloaded,
                ..track("ok", "1")
            },
            Track {
                local_path: Some("/missing/file".into()),
                youtube_url: Some("u".into()),
                status: TrackStatus::Downloaded,
                file_type: Some("WEBM".into()),
                bitrate_kbps: Some(1),
                error: Some("e".into()),
                ..track("gone", "2")
            },
            Track {
                status: TrackStatus::Downloaded,
                ..track("nopath", "3")
            },
            track("plain", "4"),
            // An empty path is "no path": a failed track keeps status and error.
            Track {
                local_path: Some(String::new()),
                status: TrackStatus::Failed,
                error: Some("kept".into()),
                ..track("empty", "5")
            },
        ];
        repository.save_tracks("u", &tracks).unwrap();
        let loaded = repository.load_tracks("u").unwrap();
        assert_eq!(loaded[0].local_path.as_deref(), Some(present.as_str()));
        assert_eq!(loaded[1].status, TrackStatus::Queued);
        assert_eq!(loaded[1].local_path, None);
        assert_eq!(loaded[1].file_type, None);
        assert_eq!(loaded[1].bitrate_kbps, None);
        assert_eq!(loaded[1].error, None);
        assert_eq!(loaded[2].status, TrackStatus::Fetched);
        assert_eq!(loaded[3], track("plain", "4"));
        assert_eq!(loaded[4].status, TrackStatus::Failed);
        assert_eq!(loaded[4].error.as_deref(), Some("kept"));
    }

    #[test]
    fn download_cache_save_merge_and_mark() {
        let (dir, repository) = repo();
        assert!(repository.load_download_cache().unwrap().is_empty());
        let file = audio_file(dir.path(), "a.webm");
        let downloaded = Track {
            local_path: Some(file.clone()),
            youtube_url: Some("https://y/a".into()),
            status: TrackStatus::Downloaded,
            file_type: Some("WEBM".into()),
            bitrate_kbps: Some(130),
            ..track("a", "b")
        };
        repository
            .save_download_cache(&[downloaded.clone(), track("no", "file")])
            .unwrap();
        assert_eq!(repository.load_download_cache().unwrap().len(), 1);

        let other_file = audio_file(dir.path(), "c.webm");
        let other = Track {
            local_path: Some(other_file),
            status: TrackStatus::Downloaded,
            ..track("c", "d")
        };
        let missing = Track {
            local_path: Some("/nope".into()),
            ..track("e", "f")
        };
        repository
            .merge_download_cache(&[other, missing, track("g", "h")])
            .unwrap();
        let cache = repository.load_download_cache().unwrap();
        assert_eq!(cache.len(), 2);

        let marked = repository
            .mark_cached_downloads(vec![
                Track {
                    bitrate_kbps: Some(0),
                    error: Some("old".into()),
                    youtube_url: Some(String::new()),
                    file_type: Some(String::new()),
                    ..track("a", "b")
                },
                track("x", "y"),
            ])
            .unwrap();
        assert_eq!(marked[0].status, TrackStatus::Downloaded);
        assert_eq!(marked[0].local_path.as_deref(), Some(file.as_str()));
        assert_eq!(marked[0].youtube_url.as_deref(), Some("https://y/a"));
        assert_eq!(marked[0].file_type.as_deref(), Some("WEBM"));
        assert_eq!(marked[0].bitrate_kbps, Some(130));
        assert_eq!(marked[0].error, None);
        assert_eq!(marked[1], track("x", "y"));
        let own = repository
            .mark_cached_downloads(vec![Track {
                youtube_url: Some("https://own/a".into()),
                file_type: Some("OPUS".into()),
                ..track("a", "b")
            }])
            .unwrap();
        assert_eq!(own[0].youtube_url.as_deref(), Some("https://own/a"));
        assert_eq!(own[0].file_type.as_deref(), Some("OPUS"));

        fs::write(repository.cache_path(), "{}").unwrap();
        assert!(repository.load_download_cache().is_err());
        assert!(repository.mark_cached_downloads(vec![]).is_err());
        assert!(repository.merge_download_cache(&[]).is_err());
    }

    #[test]
    fn lookup_cache_save_mark_and_clear() {
        let (_dir, repository) = repo();
        assert_eq!(repository.clear_not_found_lookups().unwrap(), 0);
        assert!(
            !repository.lookup_cache_path().exists(),
            "nothing removed, nothing written"
        );
        let resolved = Track {
            youtube_url: Some("https://y/1".into()),
            status: TrackStatus::Queued,
            ..track("a", "b")
        };
        let not_found = Track {
            status: TrackStatus::NotFound,
            lookup_attempts: 2,
            error: Some("none".into()),
            ..track("c", "d")
        };
        let second_miss = Track {
            status: TrackStatus::NotFound,
            lookup_attempts: 3,
            ..track("e", "f")
        };
        repository
            .save_lookup_cache(&[resolved, not_found, track("plain", "x"), second_miss])
            .unwrap();
        assert_eq!(repository.load_lookup_cache().unwrap().len(), 3);

        let marked = repository
            .mark_cached_lookups(vec![
                track("a", "b"),
                Track {
                    status: TrackStatus::Downloaded,
                    ..track("a", "b")
                },
                Track {
                    youtube_url: Some("https://own".into()),
                    ..track("a", "b")
                },
                Track {
                    lookup_attempts: 5,
                    ..track("c", "d")
                },
                track("zz", "top"),
                // Stale state on a cached hit or miss is replaced by the cache.
                Track {
                    error: Some("stale".into()),
                    ..track("a", "b")
                },
                Track {
                    youtube_url: Some("https://stale".into()),
                    lookup_attempts: 1,
                    ..track("e", "f")
                },
            ])
            .unwrap();
        assert_eq!(marked[0].status, TrackStatus::Queued);
        assert_eq!(marked[0].youtube_url.as_deref(), Some("https://y/1"));
        assert_eq!(marked[1].status, TrackStatus::Downloaded);
        assert_eq!(marked[2].youtube_url.as_deref(), Some("https://own"));
        assert_eq!(marked[3].status, TrackStatus::NotFound);
        assert_eq!(marked[3].lookup_attempts, 5);
        assert_eq!(marked[3].error.as_deref(), Some("none"));
        assert_eq!(marked[4], track("zz", "top"));
        assert_eq!(marked[5].error, None);
        assert_eq!(marked[6].youtube_url, None);
        assert_eq!(
            marked[6].lookup_attempts, 3,
            "the larger attempt count wins"
        );

        assert_eq!(repository.clear_not_found_lookups().unwrap(), 2);
        let kept = repository.load_lookup_cache().unwrap();
        assert_eq!(kept.len(), 1);
        assert!(kept.contains_key(&track("a", "b").cache_key()));
    }

    #[test]
    fn lookup_cache_entry_without_url_or_not_found_is_ignored() {
        let (_dir, repository) = repo();
        atomic_write_json(
            &repository.lookup_cache_path(),
            &json!([{"artist": "a", "title": "b", "status": "Failed"}]),
        )
        .unwrap();
        let marked = repository
            .mark_cached_lookups(vec![track("a", "b")])
            .unwrap();
        assert_eq!(marked[0], track("a", "b"));
        fs::write(repository.lookup_cache_path(), "3").unwrap();
        assert!(repository.mark_cached_lookups(vec![]).is_err());
        assert!(repository.save_lookup_cache(&[]).is_err());
        assert!(repository.clear_not_found_lookups().is_err());
    }

    #[test]
    fn credentials_round_trip_and_tolerate_corruption() {
        let (_dir, repository) = repo();
        assert!(repository.load_credentials().is_empty());
        let mut credentials = Map::new();
        credentials.insert("username".into(), json!("me"));
        repository.save_credentials(&credentials).unwrap();
        assert_eq!(repository.load_credentials(), credentials);
        fs::write(repository.credentials_path(), "[]").unwrap();
        assert!(repository.load_credentials().is_empty());
        fs::write(repository.credentials_path(), "{").unwrap();
        assert!(repository.load_credentials().is_empty());
    }

    #[test]
    fn wipe_removes_metadata_but_keeps_audio() {
        let (dir, repository) = repo();
        fs::create_dir_all(repository.downloads_dir()).unwrap();
        let audio = audio_file(repository.downloads_dir(), "song.webm");
        repository.save_tracks("u", &[track("a", "b")]).unwrap();
        repository
            .append_track_update("u", &track("c", "d"))
            .unwrap();
        repository.save_credentials(&Map::new()).unwrap();
        repository.save_lookup_cache(&[]).unwrap();
        repository.save_download_cache(&[]).unwrap();
        fs::create_dir_all(dir.path().join("tracks/subdir")).unwrap();
        repository.wipe();
        assert!(Path::new(&audio).is_file());
        assert!(!repository.credentials_path().exists());
        assert!(!repository.cache_path().exists());
        assert!(!repository.lookup_cache_path().exists());
        assert!(repository.load_tracks("u").unwrap().is_empty());
        assert!(dir.path().join("tracks/subdir").is_dir());
        // Wiping an empty directory is a no-op.
        repo().1.wipe();
    }

    #[test]
    fn wipe_skips_files_it_cannot_delete() {
        use std::os::unix::fs::PermissionsExt;
        let (dir, repository) = repo();
        repository.save_tracks("u", &[track("a", "b")]).unwrap();
        repository.save_credentials(&Map::new()).unwrap();
        let tracks_dir = dir.path().join("tracks");
        fs::set_permissions(&tracks_dir, fs::Permissions::from_mode(0o555)).unwrap();
        log::set_max_level(log::LevelFilter::Trace);
        repository.wipe();
        fs::set_permissions(&tracks_dir, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(!repository.credentials_path().exists());
        assert_eq!(repository.load_tracks("u").unwrap().len(), 1);
    }

    #[test]
    fn caches_reject_invalid_items() {
        let (_dir, repository) = repo();
        fs::write(repository.cache_path(), "[{\"artist\": 1}]").unwrap();
        let error = repository.load_download_cache().unwrap_err().to_string();
        assert!(
            error.starts_with(&format!("{}: ", repository.cache_path().display())),
            "{error}"
        );
    }

    #[test]
    fn merge_track_updates_appends_new_keys_once_with_last_value() {
        let existing = vec![track("a", "b")];
        let updates = vec![
            track("n", "1"),
            track("a", "b").with_status(TrackStatus::Queued, None),
            track("n", "1").with_status(TrackStatus::Queued, None),
        ];
        let merged = merge_track_updates(&existing, &updates);
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].status, TrackStatus::Queued);
        assert_eq!(merged[1].status, TrackStatus::Queued);
    }

    #[test]
    fn python_compact_json_matches_json_dumps() {
        assert_eq!(
            python_compact_json(&json!({"a": [1, 2], "b": {"c": "ü"}, "d": []})),
            "{\"a\": [1, 2], \"b\": {\"c\": \"ü\"}, \"d\": []}"
        );
    }

    #[test]
    fn atomic_write_reports_unwritable_targets() {
        let dir = TempDir::new().unwrap();
        let blocker = dir.path().join("file");
        fs::write(&blocker, "x").unwrap();
        let error = atomic_write_json(&blocker.join("child.json"), &json!(1)).unwrap_err();
        assert!(error.to_string().contains("Could not write"));
        let target_dir = dir.path().join("dir.json");
        fs::create_dir_all(target_dir.join("inner")).unwrap();
        assert!(atomic_write_json(&target_dir, &json!(1)).is_err());
    }
}
