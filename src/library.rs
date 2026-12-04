// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Marcel Petrick <mail@marcelpetrick.it>

//! The visible track library: sorting, filtering, selection and the derived
//! row texts. This is the UI-independent part of upstream's `TrackTableModel`
//! plus `TrackFilterProxyModel`; the Slint table only renders [`Library::rows`].

use crate::i18n::{tr, trf};
use crate::model::{Track, TrackStatus};
use std::path::Path;

/// Table columns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Column {
    /// Artist name.
    Artist,
    /// Title.
    Title,
    /// Loved-at time.
    LovedAt,
    /// Translated status.
    Status,
    /// File type and bitrate.
    File,
}

impl Column {
    /// Column from its index (0..=4).
    #[must_use]
    pub const fn from_index(index: usize) -> Option<Self> {
        match index {
            0 => Some(Self::Artist),
            1 => Some(Self::Title),
            2 => Some(Self::LovedAt),
            3 => Some(Self::Status),
            4 => Some(Self::File),
            _ => None,
        }
    }

    /// Translated header label.
    #[must_use]
    pub fn header(self) -> String {
        tr(
            "TrackTableModel",
            match self {
                Self::Artist => "Artist",
                Self::Title => "Title",
                Self::LovedAt => "Loved at",
                Self::Status => "Status",
                Self::File => "File",
            },
        )
    }
}

/// One rendered table row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    /// Identity of the track.
    pub cache_key: String,
    /// Cell texts in column order.
    pub cells: [String; 5],
    /// Failure explanation, if any.
    pub tooltip: String,
    /// Whether this row is the playing track (shown bold).
    pub playing: bool,
    /// Whether this row is selected.
    pub selected: bool,
}

/// Retry action offered for the selected track.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RetryAction {
    /// Button text.
    pub label: String,
    /// Button tooltip.
    pub tooltip: String,
}

/// The library shown in the table.
#[derive(Debug, Clone)]
pub struct Library {
    tracks: Vec<Track>,
    sort_column: Column,
    sort_ascending: bool,
    filter: String,
    selected: Option<String>,
    playing: Option<String>,
}

impl Default for Library {
    fn default() -> Self {
        Self {
            tracks: Vec::new(),
            // Upstream enables sorting on an untouched header, which sorts the first
            // column descending; the rewrite keeps that initial order.
            sort_column: Column::Artist,
            sort_ascending: false,
            filter: String::new(),
            selected: None,
            playing: None,
        }
    }
}

impl Library {
    /// All tracks in source order.
    #[must_use]
    pub fn tracks(&self) -> &[Track] {
        &self.tracks
    }

    /// Replace the tracks; the selection survives when its track still exists.
    pub fn set_tracks(&mut self, tracks: Vec<Track>) {
        self.tracks = tracks;
        if let Some(key) = &self.selected
            && !self.tracks.iter().any(|track| &track.cache_key() == key)
        {
            self.selected = None;
        }
    }

    /// Replace one track identified by its cache key; returns whether it existed.
    pub fn update_track(&mut self, track: &Track) -> bool {
        let key = track.cache_key();
        match self
            .tracks
            .iter_mut()
            .find(|existing| existing.cache_key() == key)
        {
            Some(existing) => {
                *existing = track.clone();
                true
            }
            None => false,
        }
    }

    /// Track by cache key.
    #[must_use]
    pub fn track(&self, cache_key: &str) -> Option<&Track> {
        self.tracks
            .iter()
            .find(|track| track.cache_key() == cache_key)
    }

    /// Current sort.
    #[must_use]
    pub const fn sort(&self) -> (Column, bool) {
        (self.sort_column, self.sort_ascending)
    }

    /// Sort by `column`; the same column again toggles the direction.
    pub fn sort_by(&mut self, column: Column) {
        if self.sort_column == column {
            self.sort_ascending = !self.sort_ascending;
        } else {
            self.sort_column = column;
            self.sort_ascending = true;
        }
    }

    /// Current filter text.
    #[must_use]
    pub fn filter(&self) -> &str {
        &self.filter
    }

    /// Apply a case-insensitive filter over artist, title, status and error.
    pub fn set_filter(&mut self, text: &str) {
        text.trim().to_lowercase().clone_into(&mut self.filter);
    }

    /// Whether a filter is active.
    #[must_use]
    pub fn has_filter(&self) -> bool {
        !self.filter.is_empty()
    }

    /// Selected cache key.
    #[must_use]
    pub fn selected_key(&self) -> Option<&str> {
        self.selected.as_deref()
    }

    /// Selected track.
    #[must_use]
    pub fn selected_track(&self) -> Option<&Track> {
        self.selected.as_deref().and_then(|key| self.track(key))
    }

    /// Select a track (or clear the selection).
    pub fn select(&mut self, cache_key: Option<&str>) {
        self.selected = cache_key
            .filter(|key| self.track(key).is_some())
            .map(str::to_owned);
    }

    /// Mark the playing track.
    pub fn set_playing(&mut self, cache_key: Option<&str>) {
        self.playing = cache_key.map(str::to_owned);
    }

    /// Playing cache key.
    #[must_use]
    pub fn playing_key(&self) -> Option<&str> {
        self.playing.as_deref()
    }

    fn matches(&self, track: &Track) -> bool {
        if self.filter.is_empty() {
            return true;
        }
        track.artist.to_lowercase().contains(&self.filter)
            || track.title.to_lowercase().contains(&self.filter)
            || translated_status(track.status)
                .to_lowercase()
                .contains(&self.filter)
            || track
                .error
                .as_deref()
                .unwrap_or("")
                .to_lowercase()
                .contains(&self.filter)
    }

    /// Visible tracks in display order (filtered and stably sorted).
    #[must_use]
    pub fn visible(&self) -> Vec<&Track> {
        let column = self.sort_column;
        // Lowercase each sort key once instead of twice per comparison.
        let mut keyed: Vec<(String, &Track)> = self
            .tracks
            .iter()
            .filter(|track| self.matches(track))
            .map(|track| (cell_text(track, column).to_lowercase(), track))
            .collect();
        keyed.sort_by(|left, right| {
            let ordering = left.0.cmp(&right.0);
            if self.sort_ascending {
                ordering
            } else {
                ordering.reverse()
            }
        });
        keyed.into_iter().map(|(_, track)| track).collect()
    }

    /// Rendered rows in display order.
    #[must_use]
    pub fn rows(&self) -> Vec<Row> {
        self.visible()
            .into_iter()
            .map(|track| {
                let key = track.cache_key();
                Row {
                    cells: [
                        cell_text(track, Column::Artist),
                        cell_text(track, Column::Title),
                        cell_text(track, Column::LovedAt),
                        cell_text(track, Column::Status),
                        cell_text(track, Column::File),
                    ],
                    tooltip: failure_tooltip(track),
                    playing: self.playing.as_deref() == Some(key.as_str()),
                    selected: self.selected.as_deref() == Some(key.as_str()),
                    cache_key: key,
                }
            })
            .collect()
    }

    /// The visible track after `cache_key`, wrapping around. When `cache_key` is
    /// filtered out, the first visible track follows (only while a filter is active).
    #[must_use]
    pub fn next_track_after(&self, cache_key: &str) -> Option<Track> {
        let visible = self.visible();
        if visible.is_empty() {
            return None;
        }
        if let Some(position) = visible
            .iter()
            .position(|track| track.cache_key() == cache_key)
        {
            return Some(visible[(position + 1) % visible.len()].clone());
        }
        self.has_filter().then(|| visible[0].clone())
    }

    /// A random visible track other than `cache_key`.
    #[must_use]
    pub fn random_track_excluding(
        &self,
        cache_key: &str,
        choose: &mut dyn FnMut(usize) -> usize,
    ) -> Option<Track> {
        let candidates: Vec<&Track> = self
            .visible()
            .into_iter()
            .filter(|track| track.cache_key() != cache_key)
            .collect();
        if candidates.is_empty() {
            return None;
        }
        Some(candidates[choose(candidates.len()).min(candidates.len() - 1)].clone())
    }

    /// The first visible downloaded track, or a random one when `choose` is given.
    #[must_use]
    pub fn first_or_random_downloaded(
        &self,
        choose: Option<&mut dyn FnMut(usize) -> usize>,
    ) -> Option<Track> {
        let downloaded: Vec<&Track> = self
            .visible()
            .into_iter()
            .filter(|track| track.status == TrackStatus::Downloaded)
            .collect();
        match choose {
            None => downloaded.first().map(|track| (*track).clone()),
            Some(_) if downloaded.is_empty() => None,
            Some(choose) => {
                Some(downloaded[choose(downloaded.len()).min(downloaded.len() - 1)].clone())
            }
        }
    }
}

/// Translated status text.
#[must_use]
pub fn translated_status(status: TrackStatus) -> String {
    tr("TrackTableModel", status.as_str())
}

fn cell_text(track: &Track, column: Column) -> String {
    match column {
        Column::Artist => track.artist.clone(),
        Column::Title => track.title.clone(),
        Column::LovedAt => track.loved_at.clone().unwrap_or_default(),
        Column::Status => translated_status(track.status),
        Column::File => file_details(track),
    }
}

/// "WEBM, 130 kbps" for downloaded tracks, otherwise empty.
#[must_use]
pub fn file_details(track: &Track) -> String {
    let Some(path) = track
        .local_path
        .as_deref()
        .filter(|_| track.status == TrackStatus::Downloaded)
    else {
        return String::new();
    };
    let mut details = Vec::new();
    let file_type = track.file_type.clone().unwrap_or_else(|| {
        Path::new(path)
            .extension()
            .map(|extension| extension.to_string_lossy().into_owned())
            .unwrap_or_default()
    });
    if !file_type.is_empty() {
        details.push(file_type.to_uppercase());
    }
    if let Some(bitrate) = track.bitrate_kbps {
        details.push(trf(
            "TrackTableModel",
            "{bitrate} kbps",
            &[("bitrate", &bitrate.to_string())],
        ));
    }
    details.join(", ")
}

/// Tooltip explaining a failure, or empty.
#[must_use]
pub fn failure_tooltip(track: &Track) -> String {
    if let Some(error) = &track.error {
        return trf(
            "TrackTableModel",
            "{status}: {error}",
            &[
                ("status", &translated_status(track.status)),
                ("error", error),
            ],
        );
    }
    if track.status == TrackStatus::NotFound {
        return tr("TrackTableModel", "No matching YouTube result was found.");
    }
    String::new()
}

/// The retry action for `track`, or `None` when it needs no retry.
#[must_use]
pub fn retry_action(track: &Track) -> Option<RetryAction> {
    match track.status {
        TrackStatus::NotFound | TrackStatus::LookupFailed => Some(RetryAction {
            label: tr("MainWindow", "Retry YouTube Check"),
            tooltip: tr("MainWindow", "Search YouTube again for the selected track"),
        }),
        TrackStatus::Failed if track.youtube_url.as_deref().is_none_or(str::is_empty) => {
            Some(RetryAction {
                label: tr("MainWindow", "Retry YouTube Check"),
                tooltip: tr("MainWindow", "Search YouTube again for the selected track"),
            })
        }
        TrackStatus::Failed => Some(RetryAction {
            label: tr("MainWindow", "Retry Download"),
            tooltip: tr("MainWindow", "Download the selected YouTube result again"),
        }),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(artist: &str, title: &str, status: TrackStatus) -> Track {
        Track::new(artist, title).unwrap().with_status(status, None)
    }

    fn lock() -> std::sync::MutexGuard<'static, ()> {
        let guard = crate::i18n::LANGUAGE_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        crate::i18n::set_language("en");
        guard
    }

    fn library() -> Library {
        let mut library = Library::default();
        library.set_tracks(vec![
            track("beta", "2", TrackStatus::Fetched),
            track("Alpha", "1", TrackStatus::Downloaded),
            Track {
                error: Some("HTTP 403".into()),
                ..track("gamma", "3", TrackStatus::Failed)
            },
        ]);
        library
    }

    fn artists(library: &Library) -> Vec<String> {
        library
            .visible()
            .iter()
            .map(|track| track.artist.clone())
            .collect()
    }

    #[test]
    fn initial_sort_is_artist_descending_case_insensitive() {
        let _guard = lock();
        let mut library = library();
        assert_eq!(library.sort(), (Column::Artist, false));
        assert_eq!(artists(&library), vec!["gamma", "beta", "Alpha"]);
        library.sort_by(Column::Artist);
        assert_eq!(artists(&library), vec!["Alpha", "beta", "gamma"]);
        library.sort_by(Column::Title);
        assert_eq!(library.sort(), (Column::Title, true));
        assert_eq!(artists(&library), vec!["Alpha", "beta", "gamma"]);
        library.sort_by(Column::Status);
        assert_eq!(artists(&library)[0], "Alpha");
    }

    #[test]
    fn filter_matches_artist_title_status_and_error() {
        let _guard = lock();
        let mut library = library();
        library.set_filter("  ALP ");
        assert!(library.has_filter());
        assert_eq!(library.filter(), "alp");
        assert_eq!(artists(&library), vec!["Alpha"]);
        library.set_filter("403");
        assert_eq!(artists(&library), vec!["gamma"]);
        library.set_filter("fetched");
        assert_eq!(artists(&library), vec!["beta"]);
        library.set_filter("2");
        assert_eq!(artists(&library), vec!["beta"]);
        library.set_filter("");
        assert_eq!(library.visible().len(), 3);
    }

    #[test]
    fn selection_survives_updates_when_track_remains() {
        let mut library = library();
        let key = library.tracks()[0].cache_key();
        library.select(Some(&key));
        assert_eq!(library.selected_key(), Some(key.as_str()));
        assert_eq!(library.selected_track().unwrap().artist, "beta");
        let mut tracks = library.tracks().to_vec();
        tracks.reverse();
        library.set_tracks(tracks);
        assert_eq!(library.selected_key(), Some(key.as_str()));
        library.set_tracks(vec![track("x", "y", TrackStatus::Fetched)]);
        assert_eq!(library.selected_key(), None);
        library.select(Some("missing"));
        assert_eq!(library.selected_key(), None);
        library.select(None);
        assert!(library.selected_track().is_none());
    }

    #[test]
    fn update_and_rows() {
        let _guard = lock();
        let mut library = library();
        let updated = Track {
            local_path: Some("/a/b.webm".into()),
            bitrate_kbps: Some(160),
            ..track("beta", "2", TrackStatus::Downloaded)
        };
        assert!(library.update_track(&updated));
        assert!(!library.update_track(&track("no", "pe", TrackStatus::Fetched)));
        library.set_playing(Some(&updated.cache_key()));
        assert_eq!(library.playing_key(), Some(updated.cache_key().as_str()));
        library.select(Some(&updated.cache_key()));
        let rows = library.rows();
        let row = rows.iter().find(|row| row.cells[0] == "beta").unwrap();
        assert_eq!(row.cells[3], "Downloaded");
        assert_eq!(row.cells[4], "WEBM, 160 kbps");
        assert!(row.playing && row.selected);
        let failed = rows.iter().find(|row| row.cells[0] == "gamma").unwrap();
        assert_eq!(failed.tooltip, "Failed: HTTP 403");
        assert!(!failed.playing);
    }

    #[test]
    fn next_random_and_first_downloaded() {
        let library = library();
        let keys: Vec<String> = library.visible().iter().map(|t| t.cache_key()).collect();
        assert_eq!(
            library.next_track_after(&keys[0]).unwrap().cache_key(),
            keys[1]
        );
        assert_eq!(
            library.next_track_after(&keys[2]).unwrap().cache_key(),
            keys[0]
        );
        assert_eq!(library.next_track_after("missing"), None);
        let mut filtered = library.clone();
        filtered.set_filter("a");
        assert_eq!(
            filtered.next_track_after("missing").unwrap().artist,
            "gamma"
        );
        filtered.set_filter("zzz");
        assert_eq!(filtered.next_track_after("missing"), None);
        assert_eq!(filtered.random_track_excluding("x", &mut |_| 0), None);
        assert_eq!(filtered.first_or_random_downloaded(Some(&mut |_| 0)), None);

        let random = library.random_track_excluding(&keys[0], &mut |len| {
            assert_eq!(len, 2);
            1
        });
        assert_eq!(random.unwrap().cache_key(), keys[2]);
        assert_eq!(
            library
                .random_track_excluding(&keys[0], &mut |_| 99)
                .unwrap()
                .cache_key(),
            keys[2]
        );
        assert_eq!(
            library.first_or_random_downloaded(None).unwrap().artist,
            "Alpha"
        );
        assert_eq!(
            library
                .first_or_random_downloaded(Some(&mut |_| 5))
                .unwrap()
                .artist,
            "Alpha"
        );
        assert_eq!(Library::default().first_or_random_downloaded(None), None);
    }

    #[test]
    fn columns_headers_and_details() {
        let _guard = lock();
        assert_eq!(Column::from_index(0), Some(Column::Artist));
        assert_eq!(Column::from_index(4), Some(Column::File));
        assert_eq!(Column::from_index(5), None);
        let headers: Vec<String> = (0..5)
            .filter_map(Column::from_index)
            .map(Column::header)
            .collect();
        assert_eq!(
            headers,
            vec!["Artist", "Title", "Loved at", "Status", "File"]
        );
        let no_type = Track {
            local_path: Some("/x/file.m4a".into()),
            ..track("a", "b", TrackStatus::Downloaded)
        };
        assert_eq!(file_details(&no_type), "M4A");
        let no_ext = Track {
            local_path: Some("/x/file".into()),
            ..no_type.clone()
        };
        assert_eq!(file_details(&no_ext), "");
        assert_eq!(file_details(&track("a", "b", TrackStatus::Queued)), "");
        assert_eq!(
            failure_tooltip(&track("a", "b", TrackStatus::NotFound)),
            "No matching YouTube result was found."
        );
        assert_eq!(failure_tooltip(&track("a", "b", TrackStatus::Fetched)), "");
        assert_eq!(
            translated_status(TrackStatus::LookupFailed),
            "Lookup failed"
        );
    }

    #[test]
    fn retry_actions_distinguish_lookup_and_download() {
        let _guard = lock();
        assert_eq!(
            retry_action(&track("a", "b", TrackStatus::NotFound))
                .unwrap()
                .label,
            "Retry YouTube Check"
        );
        assert_eq!(
            retry_action(&track("a", "b", TrackStatus::LookupFailed))
                .unwrap()
                .label,
            "Retry YouTube Check"
        );
        assert_eq!(
            retry_action(&track("a", "b", TrackStatus::Failed))
                .unwrap()
                .label,
            "Retry YouTube Check"
        );
        let with_url = Track {
            youtube_url: Some("u".into()),
            ..track("a", "b", TrackStatus::Failed)
        };
        let action = retry_action(&with_url).unwrap();
        assert_eq!(action.label, "Retry Download");
        assert_eq!(action.tooltip, "Download the selected YouTube result again");
        assert_eq!(
            retry_action(&track("a", "b", TrackStatus::Downloaded)),
            None
        );
    }
}
