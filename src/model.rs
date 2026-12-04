// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Marcel Petrick <mail@marcelpetrick.it>

//! Immutable track model, status lifecycle, cache keys and merge rules.
//!
//! The JSON shape is byte-compatible with the upstream `myLastFmPlayer` model so
//! both applications can share one data directory.

use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value};
use std::fmt;

/// Separator between artist and title inside a cache key (ASCII unit separator).
pub const CACHE_KEY_SEPARATOR: char = '\u{1f}';
/// Longest allowed audio file name including the extension.
pub const MAX_FILENAME_LENGTH: usize = 240;
/// Characters reserved for the longest common audio extension (`.webm`, `.opus`).
const EXTENSION_RESERVE: usize = 5;
const FALLBACK_FILENAME: &str = "Unknown Track";

/// Track lifecycle states used by fetch, lookup, download and playback workflows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum TrackStatus {
    /// Discovered on Last.fm, not yet looked up.
    #[default]
    Fetched,
    /// Resolved to a YouTube URL and waiting for download.
    Queued,
    /// A YouTube lookup is running.
    Searching,
    /// The lookup command failed (transient).
    LookupFailed,
    /// A download is running.
    Downloading,
    /// The audio file exists locally.
    Downloaded,
    /// All download attempts failed.
    Failed,
    /// Every lookup query returned no result.
    NotFound,
}

impl TrackStatus {
    /// Every status in declaration order.
    pub const ALL: [Self; 8] = [
        Self::Fetched,
        Self::Queued,
        Self::Searching,
        Self::LookupFailed,
        Self::Downloading,
        Self::Downloaded,
        Self::Failed,
        Self::NotFound,
    ];

    /// The persisted (and English display) value of the status.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Fetched => "Fetched",
            Self::Queued => "Queued",
            Self::Searching => "Searching",
            Self::LookupFailed => "Lookup failed",
            Self::Downloading => "Downloading",
            Self::Downloaded => "Downloaded",
            Self::Failed => "Failed",
            Self::NotFound => "Not found",
        }
    }

    /// Parse a persisted status value.
    ///
    /// # Errors
    /// Returns a message naming the unknown value.
    pub fn parse(value: &str) -> Result<Self, String> {
        Self::ALL
            .into_iter()
            .find(|status| status.as_str() == value)
            .ok_or_else(|| format!("Track field 'status' has an unknown value: {value:?}"))
    }

    /// Rank used by [`Track::merge_preserving`]: a merge never moves a status backwards.
    #[must_use]
    pub const fn rank(self) -> u8 {
        match self {
            Self::Fetched => 0,
            Self::Searching => 1,
            Self::LookupFailed => 2,
            Self::Queued => 3,
            Self::Downloading => 4,
            Self::Failed => 5,
            Self::NotFound => 6,
            Self::Downloaded => 7,
        }
    }
}

impl fmt::Display for TrackStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Error raised when a track violates its invariants.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct TrackError(pub String);

/// Immutable representation of one Last.fm track and its local processing state.
///
/// Invariants (checked by [`Track::new`] and deserialization): `artist` and `title`
/// are non-empty. Counters and the bitrate are unsigned by construction.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Track {
    /// Artist name as reported by Last.fm.
    pub artist: String,
    /// Track title as reported by Last.fm.
    pub title: String,
    /// Last.fm track page.
    pub lastfm_url: Option<String>,
    /// Loved-at time as `YYYYMMDD-HHMMSS` (UTC).
    pub loved_at: Option<String>,
    /// Resolved YouTube watch URL.
    pub youtube_url: Option<String>,
    /// Downloaded audio file.
    pub local_path: Option<String>,
    /// Lifecycle status.
    pub status: TrackStatus,
    /// Number of exhausted YouTube lookups.
    pub lookup_attempts: u32,
    /// Number of failed download attempts.
    pub download_attempts: u32,
    /// Last error message, if any.
    pub error: Option<String>,
    /// Detected audio container, e.g. `WEBM`.
    pub file_type: Option<String>,
    /// Detected bitrate in kbit/s.
    pub bitrate_kbps: Option<u32>,
}

impl Track {
    /// Create a freshly fetched track.
    ///
    /// # Errors
    /// Fails when `artist` or `title` is empty.
    pub fn new(artist: impl Into<String>, title: impl Into<String>) -> Result<Self, TrackError> {
        let track = Self {
            artist: artist.into(),
            title: title.into(),
            ..Self::default()
        };
        track.validate()?;
        Ok(track)
    }

    fn validate(&self) -> Result<(), TrackError> {
        if self.artist.is_empty() {
            return Err(TrackError("Track artist must not be empty".into()));
        }
        if self.title.is_empty() {
            return Err(TrackError("Track title must not be empty".into()));
        }
        Ok(())
    }

    /// Stable key used for persistence and cache lookups.
    #[must_use]
    pub fn cache_key(&self) -> String {
        build_track_cache_key(&self.artist, &self.title)
    }

    /// Sanitized base file name (without extension) used for downloads.
    #[must_use]
    pub fn audio_base_name(&self) -> String {
        build_audio_base_name(&self.artist, &self.title)
    }

    /// Return a copy with `status` and `error` applied.
    #[must_use]
    pub fn with_status(&self, status: TrackStatus, error: Option<String>) -> Self {
        Self {
            status,
            error,
            ..self.clone()
        }
    }

    /// Return a copy with the lookup attempt count increased by one.
    #[must_use]
    pub fn increment_lookup_attempt(&self, error: Option<String>) -> Self {
        Self {
            lookup_attempts: self.lookup_attempts.saturating_add(1),
            error,
            ..self.clone()
        }
    }

    /// Return a copy with the download attempt count increased by one.
    #[must_use]
    pub fn increment_download_attempt(&self, error: Option<String>) -> Self {
        Self {
            download_attempts: self.download_attempts.saturating_add(1),
            error,
            ..self.clone()
        }
    }

    /// Merge two snapshots: the status never goes backwards and `None` in `new`
    /// preserves the value of `old`.
    ///
    /// A `Not found` track recovers when a later lookup produced a URL, because
    /// `Not found` outranks every pre-download status.
    #[must_use]
    pub fn merge_preserving(old: &Self, new: &Self) -> Self {
        let advances = new.status.rank() > old.status.rank();
        let recovers = old.status == TrackStatus::NotFound
            && new
                .youtube_url
                .as_deref()
                .is_some_and(|url| !url.is_empty());
        Self {
            artist: new.artist.clone(),
            title: new.title.clone(),
            lastfm_url: new.lastfm_url.clone().or_else(|| old.lastfm_url.clone()),
            loved_at: new.loved_at.clone().or_else(|| old.loved_at.clone()),
            youtube_url: new.youtube_url.clone().or_else(|| old.youtube_url.clone()),
            local_path: new.local_path.clone().or_else(|| old.local_path.clone()),
            status: if advances || recovers {
                new.status
            } else {
                old.status
            },
            lookup_attempts: old.lookup_attempts.max(new.lookup_attempts),
            download_attempts: old.download_attempts.max(new.download_attempts),
            error: new.error.clone(),
            file_type: new.file_type.clone().or_else(|| old.file_type.clone()),
            bitrate_kbps: new.bitrate_kbps.or(old.bitrate_kbps),
        }
    }

    /// Serialize to the upstream JSON object (fixed key order).
    #[must_use]
    pub fn to_value(&self) -> Value {
        let mut map = Map::new();
        map.insert("artist".into(), Value::from(self.artist.clone()));
        map.insert("title".into(), Value::from(self.title.clone()));
        map.insert("lastfm_url".into(), Value::from(self.lastfm_url.clone()));
        map.insert("loved_at".into(), Value::from(self.loved_at.clone()));
        map.insert("youtube_url".into(), Value::from(self.youtube_url.clone()));
        map.insert("local_path".into(), Value::from(self.local_path.clone()));
        map.insert("status".into(), Value::from(self.status.as_str()));
        map.insert("lookup_attempts".into(), Value::from(self.lookup_attempts));
        map.insert(
            "download_attempts".into(),
            Value::from(self.download_attempts),
        );
        map.insert("error".into(), Value::from(self.error.clone()));
        map.insert("file_type".into(), Value::from(self.file_type.clone()));
        map.insert("bitrate_kbps".into(), Value::from(self.bitrate_kbps));
        Value::Object(map)
    }

    /// Deserialize from a persisted JSON value with the upstream validation rules.
    ///
    /// Libraries written before the lookup/download counters were split carry a
    /// single `retry_count`, which is read as the download-attempt count.
    ///
    /// # Errors
    /// Fails when a required field is missing or a field has the wrong type.
    pub fn from_value(value: &Value) -> Result<Self, TrackError> {
        let Value::Object(data) = value else {
            return Err(TrackError("track must be a JSON object".into()));
        };
        let status = match data.get("status") {
            None => TrackStatus::Fetched,
            Some(Value::String(text)) => TrackStatus::parse(text).map_err(TrackError)?,
            Some(other) => {
                return Err(TrackError(format!(
                    "Track field 'status' has an unknown value: {other}"
                )));
            }
        };
        let download_attempts = if data.contains_key("download_attempts") {
            attempts(data, "download_attempts")?
        } else {
            attempts(data, "retry_count")?
        };
        let track = Self {
            artist: require_string(data, "artist")?,
            title: require_string(data, "title")?,
            lastfm_url: optional_string(data, "lastfm_url")?,
            loved_at: optional_string(data, "loved_at")?,
            youtube_url: optional_string(data, "youtube_url")?,
            local_path: optional_string(data, "local_path")?,
            status,
            lookup_attempts: attempts(data, "lookup_attempts")?,
            download_attempts,
            error: optional_string(data, "error")?,
            file_type: optional_string(data, "file_type")?,
            bitrate_kbps: optional_int(data, "bitrate_kbps")?,
        };
        track.validate()?;
        Ok(track)
    }
}

impl Serialize for Track {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.to_value().serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Track {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        Self::from_value(&value).map_err(D::Error::custom)
    }
}

fn require_string(data: &Map<String, Value>, key: &str) -> Result<String, TrackError> {
    match data.get(key) {
        Some(Value::String(text)) if !text.is_empty() => Ok(text.clone()),
        _ => Err(TrackError(format!(
            "Track field {key:?} must be a non-empty string"
        ))),
    }
}

fn optional_string(data: &Map<String, Value>, key: &str) -> Result<Option<String>, TrackError> {
    match data.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(text)) => Ok(Some(text.clone())),
        Some(_) => Err(TrackError(format!(
            "Track field {key:?} must be a string or null"
        ))),
    }
}

fn optional_int(data: &Map<String, Value>, key: &str) -> Result<Option<u32>, TrackError> {
    match data.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(number)) => number
            .as_u64()
            .and_then(|value| u32::try_from(value).ok())
            .map(Some)
            .ok_or_else(|| {
                TrackError(format!(
                    "Track field {key:?} must be a non-negative integer or null"
                ))
            }),
        Some(_) => Err(TrackError(format!(
            "Track field {key:?} must be an integer or null"
        ))),
    }
}

fn attempts(data: &Map<String, Value>, key: &str) -> Result<u32, TrackError> {
    let invalid = || TrackError(format!("Track {key} must be a non-negative integer"));
    match data.get(key) {
        None => Ok(0),
        Some(Value::Number(number)) => number
            .as_u64()
            .and_then(|value| u32::try_from(value).ok())
            .ok_or_else(invalid),
        Some(Value::String(text)) => text.trim().parse::<u32>().map_err(|_| invalid()),
        Some(_) => Err(invalid()),
    }
}

/// Build the exact cache key for `artist` and `title`.
#[must_use]
pub fn build_track_cache_key(artist: &str, title: &str) -> String {
    format!("{artist}{CACHE_KEY_SEPARATOR}{title}")
}

/// Build a safe base file name (no extension) for `artist` and `title`.
#[must_use]
pub fn build_audio_base_name(artist: &str, title: &str) -> String {
    let base = sanitize_filename_part(&format!("{artist} - {title}"));
    let max_base = MAX_FILENAME_LENGTH - EXTENSION_RESERVE;
    if base.chars().count() <= max_base {
        return base;
    }
    let truncated: String = base.chars().take(max_base).collect();
    truncated.trim_end().to_owned()
}

/// Sanitize one file-name component and return a non-empty fallback if needed.
///
/// Whitespace runs collapse to one space, the characters `<>:"/\|?*` and control
/// characters become `_`, and leading/trailing spaces and dots are removed.
#[must_use]
pub fn sanitize_filename_part(value: &str) -> String {
    let mut collapsed = String::with_capacity(value.len());
    let mut in_whitespace = false;
    for character in value.chars() {
        if character.is_whitespace() {
            if !in_whitespace {
                collapsed.push(' ');
            }
            in_whitespace = true;
            continue;
        }
        in_whitespace = false;
        collapsed.push(character);
    }
    let replaced: String = collapsed
        .chars()
        .map(|character| {
            if matches!(
                character,
                '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*'
            ) || u32::from(character) < 0x20
            {
                '_'
            } else {
                character
            }
        })
        .collect();
    let trimmed = replaced.trim_matches(|character| character == ' ' || character == '.');
    if trimmed.is_empty() {
        FALLBACK_FILENAME.to_owned()
    } else {
        trimmed.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn track(artist: &str, title: &str) -> Track {
        Track::new(artist, title).unwrap()
    }

    #[test]
    fn status_round_trips_and_ranks() {
        for status in TrackStatus::ALL {
            assert_eq!(TrackStatus::parse(status.as_str()), Ok(status));
            assert_eq!(status.to_string(), status.as_str());
        }
        assert!(TrackStatus::parse("Bogus").unwrap_err().contains("Bogus"));
        let ranks: Vec<u8> = [
            TrackStatus::Fetched,
            TrackStatus::Searching,
            TrackStatus::LookupFailed,
            TrackStatus::Queued,
            TrackStatus::Downloading,
            TrackStatus::Failed,
            TrackStatus::NotFound,
            TrackStatus::Downloaded,
        ]
        .iter()
        .map(|status| status.rank())
        .collect();
        assert_eq!(ranks, (0..8).collect::<Vec<u8>>());
        assert_eq!(TrackStatus::default(), TrackStatus::Fetched);
    }

    #[test]
    fn new_rejects_empty_artist_or_title() {
        assert_eq!(
            Track::new("", "t").unwrap_err().to_string(),
            "Track artist must not be empty"
        );
        assert_eq!(
            Track::new("a", "").unwrap_err().to_string(),
            "Track title must not be empty"
        );
    }

    #[test]
    fn cache_key_and_base_name() {
        let t = track("AC/DC", "Back: In Black?");
        assert_eq!(t.cache_key(), "AC/DC\u{1f}Back: In Black?");
        assert_eq!(t.audio_base_name(), "AC_DC - Back_ In Black_");
    }

    #[test]
    fn sanitize_handles_whitespace_controls_dots_and_fallback() {
        assert_eq!(sanitize_filename_part("  a \t\n b  "), "a b");
        assert_eq!(sanitize_filename_part("x\u{1}y"), "x_y");
        assert_eq!(sanitize_filename_part("..name.."), "name");
        assert_eq!(sanitize_filename_part(" . "), "Unknown Track");
        assert_eq!(sanitize_filename_part("<>:\"/\\|?*"), "_________");
    }

    #[test]
    fn base_name_is_truncated_and_trimmed() {
        let long_title = format!("{} tail", "x".repeat(300));
        let name = build_audio_base_name("A", &long_title);
        assert_eq!(name.chars().count(), 235);
        let spaced = format!("{} {}", "y".repeat(233), "z".repeat(20));
        let name = build_audio_base_name("B", &spaced);
        // "B - " (4) + 231 y = 235 characters, no trailing space to strip.
        assert_eq!(name.chars().count(), 235);
        let ends_on_space = format!("{} zz", "y".repeat(230));
        // "C - " + 230 y = 234 chars, then a space at 235 which is trimmed.
        assert_eq!(
            build_audio_base_name("C", &ends_on_space).chars().count(),
            234
        );
        let exact = "q".repeat(231);
        assert_eq!(build_audio_base_name("D", &exact).chars().count(), 235);
    }

    #[test]
    fn copy_helpers_update_fields() {
        let t = track("a", "b");
        let failed = t.with_status(TrackStatus::Failed, Some("boom".into()));
        assert_eq!(failed.status, TrackStatus::Failed);
        assert_eq!(failed.error.as_deref(), Some("boom"));
        let looked = t.increment_lookup_attempt(Some("x".into()));
        assert_eq!(looked.lookup_attempts, 1);
        assert_eq!(looked.error.as_deref(), Some("x"));
        let downloaded = t.increment_download_attempt(None);
        assert_eq!(downloaded.download_attempts, 1);
        assert_eq!(downloaded.error, None);
        let replaced = failed.increment_download_attempt(Some("new".into()));
        assert_eq!(replaced.error.as_deref(), Some("new"));
        assert_eq!(failed.increment_download_attempt(None).error, None);
        // Hostile saved counters saturate instead of overflowing.
        let maxed = Track {
            lookup_attempts: u32::MAX,
            download_attempts: u32::MAX,
            ..t
        };
        assert_eq!(
            maxed.increment_lookup_attempt(None).lookup_attempts,
            u32::MAX
        );
        assert_eq!(
            maxed.increment_download_attempt(None).download_attempts,
            u32::MAX
        );
    }

    #[test]
    fn merge_never_moves_status_backwards_and_preserves_values() {
        let old = Track {
            youtube_url: Some("u".into()),
            local_path: Some("/p".into()),
            lastfm_url: Some("l".into()),
            loved_at: Some("d".into()),
            file_type: Some("WEBM".into()),
            bitrate_kbps: Some(128),
            status: TrackStatus::Downloaded,
            lookup_attempts: 2,
            download_attempts: 1,
            ..track("a", "b")
        };
        let new = Track {
            error: Some("e".into()),
            download_attempts: 3,
            ..track("a", "b")
        };
        let merged = Track::merge_preserving(&old, &new);
        assert_eq!(merged.status, TrackStatus::Downloaded);
        assert_eq!(merged.youtube_url.as_deref(), Some("u"));
        assert_eq!(merged.local_path.as_deref(), Some("/p"));
        assert_eq!(merged.lastfm_url.as_deref(), Some("l"));
        assert_eq!(merged.loved_at.as_deref(), Some("d"));
        assert_eq!(merged.file_type.as_deref(), Some("WEBM"));
        assert_eq!(merged.bitrate_kbps, Some(128));
        assert_eq!(merged.lookup_attempts, 2);
        assert_eq!(merged.download_attempts, 3);
        assert_eq!(merged.error.as_deref(), Some("e"));

        let advanced = Track::merge_preserving(
            &track("a", "b"),
            &track("a", "b").with_status(TrackStatus::Queued, None),
        );
        assert_eq!(advanced.status, TrackStatus::Queued);
    }

    #[test]
    fn merge_recovers_not_found_with_url_only() {
        let not_found = track("a", "b").with_status(TrackStatus::NotFound, None);
        let queued = Track {
            youtube_url: Some("https://y".into()),
            status: TrackStatus::Queued,
            ..track("a", "b")
        };
        assert_eq!(
            Track::merge_preserving(&not_found, &queued).status,
            TrackStatus::Queued
        );
        let empty_url = Track {
            youtube_url: Some(String::new()),
            ..queued.clone()
        };
        assert_eq!(
            Track::merge_preserving(&not_found, &empty_url).status,
            TrackStatus::NotFound
        );
        let fetched = track("a", "b");
        assert_eq!(
            Track::merge_preserving(&not_found, &fetched).status,
            TrackStatus::NotFound
        );
    }

    #[test]
    fn json_round_trip_keeps_upstream_key_order() {
        let t = Track {
            bitrate_kbps: Some(160),
            file_type: Some("WEBM".into()),
            status: TrackStatus::Downloaded,
            ..track("Ärtist", "Tïtle")
        };
        let text = serde_json::to_string(&t).unwrap();
        assert_eq!(
            text,
            "{\"artist\":\"Ärtist\",\"title\":\"Tïtle\",\"lastfm_url\":null,\"loved_at\":null,\
             \"youtube_url\":null,\"local_path\":null,\"status\":\"Downloaded\",\
             \"lookup_attempts\":0,\"download_attempts\":0,\"error\":null,\
             \"file_type\":\"WEBM\",\"bitrate_kbps\":160}"
        );
        let back: Track = serde_json::from_str(&text).unwrap();
        assert_eq!(back, t);
    }

    #[test]
    fn from_value_applies_defaults_and_legacy_retry_count() {
        let t = Track::from_value(&json!({"artist": "a", "title": "b", "retry_count": 2})).unwrap();
        assert_eq!(t.status, TrackStatus::Fetched);
        assert_eq!(t.download_attempts, 2);
        let t = Track::from_value(
            &json!({"artist": "a", "title": "b", "retry_count": 2, "download_attempts": 1}),
        )
        .unwrap();
        assert_eq!(t.download_attempts, 1);
        let t = Track::from_value(&json!({"artist": "a", "title": "b", "lookup_attempts": "3"}))
            .unwrap();
        assert_eq!(t.lookup_attempts, 3);
    }

    #[test]
    fn from_value_rejects_invalid_shapes() {
        let cases = [
            (json!([]), "track must be a JSON object"),
            (
                json!({"title": "b"}),
                "\"artist\" must be a non-empty string",
            ),
            (json!({"artist": "", "title": "b"}), "\"artist\" must be"),
            (json!({"artist": "a", "title": 1}), "\"title\" must be"),
            (
                json!({"artist": "a", "title": "b", "status": "x"}),
                "unknown value",
            ),
            (
                json!({"artist": "a", "title": "b", "status": 3}),
                "unknown value",
            ),
            (
                json!({"artist": "a", "title": "b", "error": 3}),
                "string or null",
            ),
            (
                json!({"artist": "a", "title": "b", "bitrate_kbps": true}),
                "integer or null",
            ),
            (
                json!({"artist": "a", "title": "b", "bitrate_kbps": -1}),
                "non-negative integer or null",
            ),
            (
                json!({"artist": "a", "title": "b", "lookup_attempts": -1}),
                "lookup_attempts must be a non-negative integer",
            ),
            (
                json!({"artist": "a", "title": "b", "lookup_attempts": "x"}),
                "lookup_attempts must be",
            ),
            (
                json!({"artist": "a", "title": "b", "lookup_attempts": []}),
                "lookup_attempts must be",
            ),
        ];
        for (value, message) in cases {
            let error = Track::from_value(&value).unwrap_err().to_string();
            assert!(error.contains(message), "{error} should contain {message}");
        }
        assert!(serde_json::from_str::<Track>("{\"artist\": 1}").is_err());
    }
}
