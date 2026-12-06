// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Marcel Petrick <mail@marcelpetrick.it>

//! Everything the main window shows, as plain data.
//!
//! The controller only mutates this state; the Slint glue copies it into the
//! window. This keeps every UI decision testable without a display.

use crate::i18n::tr;
use crate::library::Library;
use crate::model::Track;

/// Longest error text in the status-bar indicator.
pub const ERROR_INDICATOR_MAX_LENGTH: usize = 80;
/// Lines kept in the feedback log (upstream's `setMaximumBlockCount(500)`).
pub const FEEDBACK_MAX_LINES: usize = 500;

/// One of the three independent progress displays.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Stage {
    /// Last.fm discovery.
    Discovery,
    /// YouTube checks.
    Lookup,
    /// Downloads.
    Download,
}

impl Stage {
    /// All stages in display order.
    pub const ALL: [Self; 3] = [Self::Discovery, Self::Lookup, Self::Download];

    /// Index into [`UiState::stages`].
    #[must_use]
    pub const fn index(self) -> usize {
        match self {
            Self::Discovery => 0,
            Self::Lookup => 1,
            Self::Download => 2,
        }
    }
}

/// Progress of one stage.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StageView {
    /// Percent 0..=100.
    pub value: u8,
    /// Label shown inside the bar (without the percentage).
    pub label: String,
}

/// One line of the feedback log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeedbackLine {
    /// `HH:MM:SS: message`.
    pub text: String,
    /// Shown in the error color.
    pub error: bool,
}

/// State of the Last.fm section in Preferences.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AuthView {
    /// Status line.
    pub status: String,
    /// "Authenticate with Last.fm" enabled.
    pub can_authenticate: bool,
    /// "I've authorized" visible and enabled.
    pub can_confirm: bool,
    /// "Disconnect" enabled.
    pub can_disconnect: bool,
    /// Scrobbling checkbox enabled.
    pub scrobbling_available: bool,
    /// Scrobbling checkbox checked.
    pub scrobbling_enabled: bool,
}

/// What the main window displays.
#[derive(Debug, Clone, Default)]
pub struct UiState {
    /// Trimmed username input (written by the UI glue).
    pub username: String,
    /// Fetch button and menu action enabled.
    pub fetch_enabled: bool,
    /// Pause/Resume Fetch enabled.
    pub fetch_pause_enabled: bool,
    /// Stop Fetch enabled.
    pub fetch_stop_enabled: bool,
    /// Fetch is paused (button shows Resume).
    pub fetch_paused: bool,
    /// YouTube work is running.
    pub youtube_active: bool,
    /// YouTube work is stopping.
    pub youtube_stopping: bool,
    /// YouTube work was stopped and can resume.
    pub youtube_stopped: bool,
    /// All dependencies present.
    pub dependency_ok: bool,
    /// Dependency status line.
    pub dependency_message: String,
    /// Progress of discovery, lookup and download.
    pub stages: [StageView; 3],
    /// Feedback log lines.
    pub feedback: Vec<FeedbackLine>,
    /// Shortened last error for the status bar.
    pub error_indicator: Option<String>,
    /// Full last error (tooltip of the indicator).
    pub error_tooltip: String,
    /// Status bar text.
    pub status_message: String,
    /// Track loaded in the player.
    pub now_playing: Option<Track>,
    /// Artist artwork (encoded image) with its page.
    pub artist_image: Option<Vec<u8>>,
    /// Artist page opened by the artwork.
    pub artist_page_url: Option<String>,
    /// Artist name shown above the artwork.
    pub artist_name: Option<String>,
    /// A track is loaded.
    pub playback_active: bool,
    /// The loaded track is paused.
    pub playback_paused: bool,
    /// Timeline position.
    pub position_ms: u64,
    /// Timeline duration.
    pub duration_ms: u64,
    /// Randomized continuation.
    pub randomize: bool,
    /// Volume percent.
    pub volume: u8,
    /// Muted.
    pub muted: bool,
    /// The track table.
    pub library: Library,
    /// Preferences: Last.fm section.
    pub auth: AuthView,
    /// Increases on every change except timeline moves, so the glue can skip
    /// identical frames and rebuild the table only when it may have changed.
    pub revision: u64,
    /// Increases when the playback position or duration changes (every tick
    /// while a track plays); kept apart so playback does not rebuild the table.
    pub timeline_revision: u64,
    /// Increases when the artist artwork changes, so it is decoded once.
    pub artwork_revision: u64,
}

impl UiState {
    /// Fresh state with idle progress bars.
    #[must_use]
    pub fn new() -> Self {
        let mut state = Self {
            fetch_enabled: true,
            volume: 100,
            ..Self::default()
        };
        state.reset_workflow_progress();
        state
    }

    fn touch(&mut self) {
        self.revision = self.revision.wrapping_add(1);
    }

    /// Enable fetch controls (the username input always stays editable).
    pub fn set_workflow_enabled(&mut self, enabled: bool) {
        self.fetch_enabled = enabled;
        self.touch();
    }

    /// Pause/stop fetch controls.
    pub fn set_fetch_control_state(&mut self, active: bool, paused: bool, can_pause: bool) {
        self.fetch_pause_enabled = active && can_pause;
        self.fetch_stop_enabled = active;
        self.fetch_paused = paused;
        self.touch();
    }

    /// Stop/Resume YouTube button state.
    pub fn set_youtube_work_state(&mut self, active: bool, stopping: bool, stopped: bool) {
        self.youtube_active = active;
        self.youtube_stopping = stopping;
        self.youtube_stopped = stopped;
        self.touch();
    }

    /// Whether the YouTube button is enabled.
    #[must_use]
    pub fn youtube_button_enabled(&self) -> bool {
        (self.youtube_active || self.youtube_stopped) && !self.youtube_stopping
    }

    /// Text of the YouTube button.
    #[must_use]
    pub fn youtube_button_text(&self) -> String {
        if self.youtube_stopping {
            tr("MainWindow", "Stopping YouTube…")
        } else if self.youtube_stopped {
            tr("MainWindow", "Resume YouTube")
        } else {
            tr("MainWindow", "Stop YouTube")
        }
    }

    /// Dependency status line.
    pub fn set_dependency_status(&mut self, ok: bool, message: &str) {
        self.dependency_ok = ok;
        message.clone_into(&mut self.dependency_message);
        self.touch();
    }

    /// Update one stage and the status bar.
    pub fn set_stage_progress(&mut self, stage: Stage, value: u8, label: &str) {
        self.stages[stage.index()] = StageView {
            value: value.min(100),
            label: label.to_owned(),
        };
        self.show_status(label);
    }

    /// Reset all stages to Idle.
    pub fn reset_workflow_progress(&mut self) {
        let idle = tr("MainWindow", "Idle");
        for stage in &mut self.stages {
            *stage = StageView {
                value: 0,
                label: idle.clone(),
            };
        }
        self.touch();
    }

    fn push_feedback(&mut self, line: FeedbackLine) {
        if self.feedback.len() >= FEEDBACK_MAX_LINES {
            let excess = self.feedback.len() + 1 - FEEDBACK_MAX_LINES;
            self.feedback.drain(..excess);
        }
        self.feedback.push(line);
    }

    /// Re-translate the stage labels that still show the idle text.
    pub fn retranslate_idle_stages(&mut self, previous_idle: &str) {
        let idle = tr("MainWindow", "Idle");
        for stage in &mut self.stages {
            if stage.label == previous_idle {
                stage.label.clone_from(&idle);
            }
        }
        self.touch();
    }

    /// Append a feedback line and show it in the status bar.
    pub fn append_feedback(&mut self, message: &str) {
        log::info!("User action: {message}");
        self.push_feedback(FeedbackLine {
            text: format_feedback_message(message, &local_clock()),
            error: false,
        });
        self.show_status(message);
    }

    /// Append an error line, set the error indicator and the status bar.
    pub fn append_error(&mut self, message: &str) {
        log::error!("UI error: {message}");
        self.push_feedback(FeedbackLine {
            text: format_feedback_message(message, &local_clock()),
            error: true,
        });
        self.error_indicator = Some(format!(
            "⚠ {}",
            shorten_error(message, ERROR_INDICATOR_MAX_LENGTH)
        ));
        message.clone_into(&mut self.error_tooltip);
        self.show_status(message);
    }

    /// Clear the feedback log and the error indicator.
    pub fn clear_feedback(&mut self) {
        self.feedback.clear();
        self.error_indicator = None;
        self.error_tooltip.clear();
        self.touch();
    }

    /// Status bar text.
    pub fn show_status(&mut self, message: &str) {
        message.clone_into(&mut self.status_message);
        self.touch();
    }

    /// Mark the playing row and the now-playing text.
    pub fn set_now_playing(&mut self, track: Option<&Track>) {
        self.now_playing = track.cloned();
        self.library
            .set_playing(track.map(Track::cache_key).as_deref());
        self.touch();
    }

    /// The now-playing line.
    #[must_use]
    pub fn now_playing_text(&self) -> String {
        self.now_playing.as_ref().map_or_else(
            || tr("MainWindow", "Not playing"),
            |track| format!("{} — {}", track.artist, track.title),
        )
    }

    /// Show (or clear) the artist artwork.
    pub fn set_artist_image(
        &mut self,
        image: Option<Vec<u8>>,
        page_url: Option<String>,
        artist: Option<String>,
    ) {
        self.artist_image = image.filter(|bytes| !bytes.is_empty());
        self.artist_page_url = page_url;
        self.artist_name = artist;
        self.artwork_revision = self.artwork_revision.wrapping_add(1);
        self.touch();
    }

    /// Transport buttons.
    pub fn set_playback_controls(&mut self, active: bool, paused: bool) {
        self.playback_active = active;
        self.playback_paused = active && paused;
        self.touch();
    }

    /// Whether Play is enabled.
    #[must_use]
    pub fn play_enabled(&self) -> bool {
        !self.playback_active || self.playback_paused
    }

    /// Timeline, clamped to the duration.
    pub fn set_playback_timeline(&mut self, position_ms: u64, duration_ms: u64) {
        self.duration_ms = duration_ms;
        self.position_ms = position_ms.min(duration_ms);
        self.timeline_revision = self.timeline_revision.wrapping_add(1);
    }

    /// Replace the library tracks.
    pub fn set_tracks(&mut self, tracks: Vec<Track>) {
        let count = tracks.len();
        self.library.set_tracks(tracks);
        self.show_status(&crate::i18n::trf(
            "MainWindow",
            "Loaded {count} tracks",
            &[("count", &count.to_string())],
        ));
    }

    /// Replace one library track.
    pub fn update_track(&mut self, track: &Track) {
        if self.library.update_track(track) {
            self.show_status(&crate::i18n::trf(
                "MainWindow",
                "Updated {artist} - {title}: {status}",
                &[
                    ("artist", &track.artist),
                    ("title", &track.title),
                    ("status", &crate::library::translated_status(track.status)),
                ],
            ));
        }
    }
}

/// `HH:MM:SS: message`.
#[must_use]
pub fn format_feedback_message(message: &str, clock: &str) -> String {
    format!("{clock}: {message}")
}

/// `label — N%`, the progress-bar text.
#[must_use]
pub fn format_progress_text(label: &str, value: u8) -> String {
    format!("{label} — {value}%")
}

/// Collapse `message` to one line and truncate it to `max_length` characters.
#[must_use]
pub fn shorten_error(message: &str, max_length: usize) -> String {
    let collapsed = message.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= max_length {
        return collapsed;
    }
    let head: String = collapsed
        .chars()
        .take(max_length.saturating_sub(1))
        .collect();
    format!("{}…", head.trim_end())
}

/// `m:ss` or `h:mm:ss`.
#[must_use]
pub fn format_playback_time(milliseconds: u64) -> String {
    let total = milliseconds / 1000;
    let (hours, minutes, seconds) = (total / 3600, total % 3600 / 60, total % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

/// Local wall-clock time as `HH:MM:SS`.
#[must_use]
pub fn local_clock() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    local_clock_at(now)
}

/// Local wall-clock time of `now` (seconds since the epoch) as `HH:MM:SS`;
/// `00:00:00` when the system cannot represent it.
fn local_clock_at(now: u64) -> String {
    let Ok(seconds) = libc::time_t::try_from(now) else {
        return "00:00:00".to_owned();
    };
    // SAFETY: `localtime_r` writes only into the provided, properly aligned `tm`
    // and reads the provided `time_t`; both live on this stack frame.
    let local = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&raw const seconds, &raw mut tm).is_null() {
            return "00:00:00".to_owned();
        }
        tm
    };
    format!(
        "{:02}:{:02}:{:02}",
        local.tm_hour, local.tm_min, local.tm_sec
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unrepresentable_times_show_midnight() {
        // Beyond `time_t`, and beyond the years `localtime_r` can represent.
        assert_eq!(local_clock_at(u64::MAX), "00:00:00");
        assert_eq!(local_clock_at(i64::MAX.unsigned_abs()), "00:00:00");
        let clock = local_clock_at(3_600);
        assert_eq!(clock.len(), 8);
        assert!(clock.ends_with(":00:00"), "{clock}");
    }

    fn lock() -> std::sync::MutexGuard<'static, ()> {
        let guard = crate::i18n::LANGUAGE_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        crate::i18n::set_language("en");
        guard
    }

    #[test]
    fn formatting_helpers() {
        assert_eq!(format_feedback_message("hi", "12:00:01"), "12:00:01: hi");
        assert_eq!(format_progress_text("Idle", 0), "Idle — 0%");
        assert_eq!(shorten_error(" a \n b ", 80), "a b");
        assert_eq!(shorten_error("abcdef", 4), "abc…");
        assert_eq!(shorten_error("ab  cdef", 4), "ab…");
        assert_eq!(format_playback_time(0), "0:00");
        assert_eq!(format_playback_time(61_999), "1:01");
        assert_eq!(format_playback_time(3_723_000), "1:02:03");
        let clock = local_clock();
        assert_eq!(clock.len(), 8);
        assert_eq!(&clock[2..3], ":");
        assert_eq!(Stage::ALL.map(Stage::index), [0, 1, 2]);
    }

    #[test]
    fn feedback_keeps_the_last_500_lines() {
        let _guard = lock();
        let mut state = UiState::new();
        for index in 0..FEEDBACK_MAX_LINES + 7 {
            if index % 2 == 0 {
                state.append_feedback(&format!("line {index}"));
            } else {
                state.append_error(&format!("line {index}"));
            }
        }
        assert_eq!(state.feedback.len(), FEEDBACK_MAX_LINES);
        assert!(state.feedback[0].text.ends_with(": line 7"));
        assert!(
            state.feedback[FEEDBACK_MAX_LINES - 1]
                .text
                .ends_with(": line 506")
        );
    }

    #[test]
    fn idle_stage_labels_follow_the_language_but_progress_labels_stay() {
        let _guard = lock();
        let mut state = UiState::new();
        state.set_stage_progress(Stage::Lookup, 40, "Checking 4/10");
        let english_idle = tr("MainWindow", "Idle");
        crate::i18n::set_language("de");
        state.retranslate_idle_stages(&english_idle);
        let german_idle = tr("MainWindow", "Idle");
        assert_ne!(german_idle, english_idle);
        assert_eq!(state.stages[0].label, german_idle);
        assert_eq!(state.stages[1].label, "Checking 4/10");
        assert_eq!(state.stages[2].label, german_idle);
        crate::i18n::set_language("en");
    }

    #[test]
    fn state_transitions() {
        let _guard = lock();
        let mut state = UiState::new();
        let start = state.revision;
        assert!(state.fetch_enabled);
        assert_eq!(state.stages[0].label, "Idle");
        state.set_fetch_control_state(true, false, false);
        assert!(!state.fetch_pause_enabled && state.fetch_stop_enabled);
        state.set_youtube_work_state(true, false, false);
        assert!(state.youtube_button_enabled());
        assert_eq!(state.youtube_button_text(), "Stop YouTube");
        state.set_youtube_work_state(true, true, false);
        assert!(!state.youtube_button_enabled());
        assert_eq!(state.youtube_button_text(), "Stopping YouTube…");
        state.set_youtube_work_state(false, false, true);
        assert!(state.youtube_button_enabled());
        assert_eq!(state.youtube_button_text(), "Resume YouTube");
        state.set_stage_progress(Stage::Lookup, 150, "Searching");
        assert_eq!(
            state.stages[1],
            StageView {
                value: 100,
                label: "Searching".into()
            }
        );
        assert_eq!(state.status_message, "Searching");
        state.append_error(&"x".repeat(100));
        assert!(state.feedback[0].error);
        assert_eq!(state.error_indicator.as_ref().unwrap().chars().count(), 82);
        state.append_feedback("ok");
        assert!(!state.feedback[1].error);
        assert!(state.feedback[1].text.ends_with(": ok"));
        state.clear_feedback();
        assert!(state.feedback.is_empty() && state.error_indicator.is_none());
        state.set_dependency_status(true, "🟢");
        assert!(state.dependency_ok);
        state.set_playback_controls(false, true);
        assert!(!state.playback_paused && state.play_enabled());
        state.set_playback_controls(true, true);
        assert!(state.play_enabled());
        state.set_playback_controls(true, false);
        assert!(!state.play_enabled());
        state.set_playback_timeline(9000, 5000);
        assert_eq!((state.position_ms, state.duration_ms), (5000, 5000));
        assert_eq!(state.now_playing_text(), "Not playing");
        let track = Track::new("A", "B").unwrap();
        state.set_tracks(vec![track.clone()]);
        assert_eq!(state.status_message, "Loaded 1 tracks");
        state.set_now_playing(Some(&track));
        assert_eq!(state.now_playing_text(), "A — B");
        assert_eq!(
            state.library.playing_key(),
            Some(track.cache_key().as_str())
        );
        state.update_track(&track.with_status(crate::model::TrackStatus::Queued, None));
        assert_eq!(state.status_message, "Updated A - B: Queued");
        state.update_track(&Track::new("x", "y").unwrap());
        state.set_artist_image(Some(Vec::new()), Some("u".into()), Some("A".into()));
        assert!(state.artist_image.is_none());
        state.set_workflow_enabled(false);
        assert!(!state.fetch_enabled);
        assert!(state.revision > start);
    }
}
