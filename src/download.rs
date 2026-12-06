// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Marcel Petrick <mail@marcelpetrick.it>

//! Concurrent `yt-dlp` audio downloads with a player-client retry ladder,
//! jittered backoff and `ffprobe` metadata.

use crate::i18n::trf;
use crate::model::{Track, TrackStatus};
use crate::random;
use crate::storage::{JsonTrackRepository, StorageError};
use crate::work::{
    CancelToken, CommandError, CommandOutput, CommandRunner, WorkLimiter, run_bounded,
};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

/// Default parallel downloads.
pub const DEFAULT_CONCURRENCY: usize = 5;
/// YouTube player clients forced per attempt; the empty entry keeps yt-dlp's own
/// rotation. A gated client offers no audio at all, so each retry uses another one.
pub const PLAYER_CLIENT_LADDER: [&str; 3] = [
    "",
    "web_embedded,android_vr",
    "tv_downgraded,android,web_creator",
];
/// Best audio, falling back to a combined stream for audio-less videos.
pub const AUDIO_FORMAT_SELECTOR: &str = "bestaudio/bestaudio*/best";
/// Attempts per track.
pub const MAX_RETRIES: u32 = 3;
/// Backoff between attempts, in seconds.
pub const BACKOFF_RANGE_SECONDS: (f64, f64) = (1.0, 5.0);
/// Timeout for one download.
pub const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(600);
/// Timeout for `ffprobe`.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(30);
const DOWNLOAD_WORK_KEY_PREFIX: &str = "download:";

/// Sleeps between attempts (replaced in tests).
pub type Sleeper = Arc<dyn Fn(Duration) + Send + Sync>;

/// Options for one download run.
#[derive(Debug, Clone, Default)]
pub struct DownloadRequest {
    /// Track downloaded first.
    pub priority_cache_key: Option<String>,
    /// Download at most this many tracks.
    pub max_downloads: Option<usize>,
    /// Parallel downloads.
    pub concurrency: usize,
}

enum AttemptError {
    Cancelled,
    Failed(String),
}

/// Downloads resolved tracks.
pub struct DownloadManager {
    runner: Arc<dyn CommandRunner>,
    limiter: Arc<WorkLimiter>,
    executable: String,
    cookies_browser: String,
    max_retries: u32,
    sleeper: Sleeper,
}

impl std::fmt::Debug for DownloadManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DownloadManager")
            .field("executable", &self.executable)
            .field("cookies_browser", &self.cookies_browser)
            .field("max_retries", &self.max_retries)
            .finish_non_exhaustive()
    }
}

impl DownloadManager {
    /// A manager using `runner` and the shared `limiter`.
    #[must_use]
    pub fn new(
        runner: Arc<dyn CommandRunner>,
        limiter: Arc<WorkLimiter>,
        cookies_browser: &str,
    ) -> Self {
        Self {
            runner,
            limiter,
            executable: "yt-dlp".to_owned(),
            cookies_browser: cookies_browser.to_owned(),
            max_retries: MAX_RETRIES,
            sleeper: Arc::new(std::thread::sleep),
        }
    }

    /// Replace the backoff sleeper.
    #[must_use]
    pub fn with_sleeper(mut self, sleeper: Sleeper) -> Self {
        self.sleeper = sleeper;
        self
    }

    /// Change the `--cookies-from-browser` browser (empty disables it).
    pub fn set_cookies_browser(&mut self, browser: &str) {
        browser.clone_into(&mut self.cookies_browser);
    }

    /// Download the eligible tracks of `username`, journal each result, then merge,
    /// save and update the download cache.
    ///
    /// # Errors
    /// Storage errors.
    pub fn download_and_store_tracks(
        &self,
        username: &str,
        repository: &JsonTrackRepository,
        request: &DownloadRequest,
        cancel: &CancelToken,
        on_progress: &mut dyn FnMut(u8, String),
        on_track: &mut dyn FnMut(&Track),
    ) -> Result<Vec<Track>, StorageError> {
        let tracks = repository.mark_cached_downloads(repository.load_tracks(username)?)?;
        let mut journal_error = None;
        let downloaded = self.download_tracks(
            &tracks,
            repository.downloads_dir(),
            request,
            cancel,
            on_progress,
            &mut |track| {
                if track.status != TrackStatus::Downloading
                    && let Err(error) = repository.append_track_update(username, track)
                {
                    log::error!("Could not journal download result: {error}");
                    journal_error = Some(error);
                }
                on_track(track);
            },
        );
        if let Some(error) = journal_error {
            return Err(error);
        }
        let merged = repository.merge_tracks(username, &downloaded)?;
        repository.merge_download_cache(&merged)?;
        Ok(merged)
    }

    /// Download eligible tracks into `downloads_dir` and return the updated list.
    pub fn download_tracks(
        &self,
        tracks: &[Track],
        downloads_dir: &Path,
        request: &DownloadRequest,
        cancel: &CancelToken,
        on_progress: &mut dyn FnMut(u8, String),
        on_track: &mut dyn FnMut(&Track),
    ) -> Vec<Track> {
        if let Err(error) = std::fs::create_dir_all(downloads_dir) {
            log::warn!("Could not create {}: {error}", downloads_dir.display());
        }
        let mut results = tracks.to_vec();
        let mut indexes: Vec<usize> = tracks
            .iter()
            .enumerate()
            .filter(|(_, track)| should_download(track))
            .map(|(index, _)| index)
            .collect();
        if let Some(priority) = &request.priority_cache_key {
            indexes.sort_by_key(|index| tracks[*index].cache_key() != *priority);
        }
        if let Some(max) = request.max_downloads {
            indexes.truncate(max);
        }
        let total = indexes.len();
        report(
            on_progress,
            0,
            trf(
                "DownloadManager",
                "Queued {count} downloads",
                &[("count", &total.to_string())],
            ),
        );
        if total == 0 {
            return results;
        }
        let items: Vec<Track> = indexes
            .iter()
            .map(|index| tracks[*index].with_status(TrackStatus::Downloading, None))
            .collect();
        let results_cell = std::cell::RefCell::new(&mut results);
        let callbacks = std::cell::RefCell::new((on_progress, on_track));
        let mut completed = 0;
        run_bounded(
            items,
            request.concurrency.max(1),
            cancel,
            |position| {
                let index = indexes[position];
                let downloading = tracks[index].with_status(TrackStatus::Downloading, None);
                results_cell.borrow_mut()[index] = downloading.clone();
                (callbacks.borrow_mut().1)(&downloading);
            },
            |downloading: Track| self.download_with_retries(&downloading, downloads_dir, cancel),
            |position, result| {
                let index = indexes[position];
                results_cell.borrow_mut()[index] = result.clone();
                completed += 1;
                let mut callbacks = callbacks.borrow_mut();
                (callbacks.1)(&result);
                report(
                    &mut *callbacks.0,
                    u8::try_from(completed * 100 / total).unwrap_or(100),
                    trf(
                        "DownloadManager",
                        "Downloaded {done}/{total} tracks",
                        &[
                            ("done", &completed.to_string()),
                            ("total", &total.to_string()),
                        ],
                    ),
                );
            },
        );
        results
    }

    fn download_with_retries(
        &self,
        track: &Track,
        downloads_dir: &Path,
        cancel: &CancelToken,
    ) -> Track {
        let mut current = track.with_status(TrackStatus::Downloading, None);
        let mut last_error = None;
        for attempt in 1..=self.max_retries {
            if cancel.is_cancelled() {
                return track.with_status(TrackStatus::Queued, None);
            }
            match self.download_once(&current, downloads_dir, attempt, cancel) {
                Ok(path) => {
                    let (file_type, bitrate_kbps) = self.probe_audio_file(&path, cancel);
                    return Track {
                        local_path: Some(path.to_string_lossy().into_owned()),
                        status: TrackStatus::Downloaded,
                        error: None,
                        file_type,
                        bitrate_kbps,
                        ..current
                    };
                }
                Err(AttemptError::Cancelled) => {
                    return track.with_status(TrackStatus::Queued, None);
                }
                Err(AttemptError::Failed(message)) => {
                    log::warn!(
                        "Download attempt {attempt}/{} failed for {} - {}: {message}",
                        self.max_retries,
                        track.artist,
                        track.title
                    );
                    current = current.increment_download_attempt(Some(message.clone()));
                    last_error = Some(message);
                    if attempt < self.max_retries {
                        (self.sleeper)(Duration::from_secs_f64(random::uniform(
                            BACKOFF_RANGE_SECONDS.0,
                            BACKOFF_RANGE_SECONDS.1,
                        )));
                    }
                }
            }
        }
        Track {
            status: TrackStatus::Failed,
            error: last_error,
            ..current
        }
    }

    fn download_once(
        &self,
        track: &Track,
        downloads_dir: &Path,
        attempt: u32,
        cancel: &CancelToken,
    ) -> Result<PathBuf, AttemptError> {
        let Some(url) = track.youtube_url.as_deref().filter(|url| !url.is_empty()) else {
            return Err(AttemptError::Failed("Track has no YouTube URL".into()));
        };
        let base_name = track.audio_base_name();
        let template = downloads_dir.join(format!("{base_name}.%(ext)s"));
        let mut command = vec![
            self.executable.clone(),
            "-f".into(),
            AUDIO_FORMAT_SELECTOR.into(),
            "--no-playlist".into(),
        ];
        let client = player_client_for_attempt(attempt);
        if !client.is_empty() {
            command.push("--extractor-args".into());
            command.push(format!("youtube:player_client={client}"));
        }
        if !self.cookies_browser.is_empty() {
            command.push("--cookies-from-browser".into());
            command.push(self.cookies_browser.clone());
        }
        command.push("--output".into());
        command.push(template.to_string_lossy().into_owned());
        command.push(url.to_owned());
        let key = format!("{DOWNLOAD_WORK_KEY_PREFIX}{base_name}");
        let output = {
            let Some(_slot) = self.limiter.acquire(cancel, Some(&key)) else {
                return Err(AttemptError::Cancelled);
            };
            self.runner.run(&command, cancel, DOWNLOAD_TIMEOUT)
        };
        let output = output.map_err(|error| match error {
            CommandError::Cancelled => AttemptError::Cancelled,
            CommandError::TimedOut(seconds) => AttemptError::Failed(format!(
                "{} download timed out after {seconds}s",
                self.executable
            )),
            CommandError::Spawn(message) => AttemptError::Failed(message),
        })?;
        if output.status != 0 {
            let message = output.stderr.trim();
            return Err(AttemptError::Failed(if message.is_empty() {
                "yt-dlp download failed".into()
            } else {
                message.to_owned()
            }));
        }
        newest_file_with_stem(downloads_dir, &base_name).ok_or_else(|| {
            AttemptError::Failed("Downloaded file not found after yt-dlp succeeded".into())
        })
    }

    fn probe_audio_file(&self, path: &Path, cancel: &CancelToken) -> (Option<String>, Option<u32>) {
        let file_type = file_type_from_path(path);
        let command = [
            "ffprobe",
            "-v",
            "error",
            "-show_entries",
            "format=format_name,bit_rate",
            "-of",
            "json",
        ]
        .iter()
        .map(|part| (*part).to_owned())
        .chain(std::iter::once(path.to_string_lossy().into_owned()))
        .collect::<Vec<String>>();
        match self.runner.run(&command, cancel, PROBE_TIMEOUT) {
            Ok(output) => parse_probe_output(&output, file_type),
            Err(_) => (file_type, None),
        }
    }
}

fn parse_probe_output(
    output: &CommandOutput,
    file_type: Option<String>,
) -> (Option<String>, Option<u32>) {
    if output.status != 0 {
        return (file_type, None);
    }
    let text = if output.stdout.is_empty() {
        "{}"
    } else {
        output.stdout.as_str()
    };
    let Ok(data) = serde_json::from_str::<Value>(text) else {
        return (file_type, None);
    };
    let Some(format) = data.get("format").filter(|format| format.is_object()) else {
        return (file_type, None);
    };
    let probed = format_name_to_file_type(format.get("format_name")).or(file_type);
    (probed, bit_rate_to_kbps(format.get("bit_rate")))
}

fn newest_file_with_stem(dir: &Path, stem: &str) -> Option<PathBuf> {
    let entries = std::fs::read_dir(dir).ok()?;
    entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_stem()
                .is_some_and(|name| name.to_string_lossy() == stem)
        })
        .max_by_key(|path| {
            path.metadata()
                .and_then(|meta| meta.modified())
                .unwrap_or(SystemTime::UNIX_EPOCH)
        })
}

/// Player client forced on the one-based `attempt`.
#[must_use]
pub fn player_client_for_attempt(attempt: u32) -> &'static str {
    let index =
        usize::try_from(attempt.saturating_sub(1)).unwrap_or(0) % PLAYER_CLIENT_LADDER.len();
    PLAYER_CLIENT_LADDER[index]
}

/// Whether `track` should be downloaded.
#[must_use]
pub fn should_download(track: &Track) -> bool {
    track
        .youtube_url
        .as_deref()
        .is_some_and(|url| !url.is_empty())
        && !matches!(
            track.status,
            TrackStatus::Downloaded | TrackStatus::NotFound
        )
}

fn file_type_from_path(path: &Path) -> Option<String> {
    path.extension()
        .map(|extension| extension.to_string_lossy().to_uppercase())
        .filter(|extension| !extension.is_empty())
}

fn format_name_to_file_type(value: Option<&Value>) -> Option<String> {
    let value = value?.as_str()?;
    let formats: Vec<String> = value
        .split(',')
        .map(|item| item.trim().to_lowercase())
        .filter(|item| !item.is_empty())
        .collect();
    for preferred in ["mp3", "m4a", "webm", "opus", "ogg", "flac", "wav"] {
        if formats.iter().any(|format| format == preferred) {
            return Some(preferred.to_uppercase());
        }
    }
    formats.first().map(|format| format.to_uppercase())
}

fn bit_rate_to_kbps(value: Option<&Value>) -> Option<u32> {
    let bits: i64 = match value? {
        Value::String(text) => text.trim().parse().ok()?,
        Value::Number(number) => number.as_i64()?,
        _ => return None,
    };
    if bits <= 0 {
        return None;
    }
    // Round half to even like Python's round() on the exact quotient.
    let kbps = (bits + 500) / 1000;
    let kbps = if bits % 1000 == 500 && kbps % 2 == 1 {
        kbps - 1
    } else {
        kbps
    };
    u32::try_from(kbps).ok()
}

fn report(on_progress: &mut dyn FnMut(u8, String), value: u8, message: String) {
    log::info!("Download progress {value}%: {message}");
    on_progress(value, message);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::youtube::tests::{FakeRunner, out};
    use std::sync::Mutex;

    fn track(artist: &str, title: &str) -> Track {
        Track {
            youtube_url: Some(format!("https://y/{artist}")),
            status: TrackStatus::Queued,
            ..Track::new(artist, title).unwrap()
        }
    }

    fn manager(runner: Arc<FakeRunner>) -> DownloadManager {
        DownloadManager::new(runner, Arc::new(WorkLimiter::default()), "")
            .with_sleeper(Arc::new(|_| {}))
    }

    /// A runner that "downloads" by creating the output file from the template.
    fn writing_runner(
        dir: &Path,
        outcomes: Vec<(&str, Result<CommandOutput, CommandError>)>,
    ) -> Arc<FakeRunner> {
        let runner = FakeRunner::new(outcomes);
        let dir = dir.to_path_buf();
        let mut runner = Arc::try_unwrap(runner).ok().unwrap();
        runner.on_call = Box::new(move |command| {
            if let Some(position) = command.iter().position(|part| part == "--output") {
                let template = &command[position + 1];
                let url = command.last().unwrap();
                if !url.contains("fail") && !url.contains("ghost") {
                    let path = template.replace("%(ext)s", "webm");
                    std::fs::write(path, b"audio").unwrap();
                }
            }
            let _ = &dir;
        });
        Arc::new(runner)
    }

    fn probe_ok() -> Result<CommandOutput, CommandError> {
        out(
            0,
            "{\"format\": {\"format_name\": \"matroska,webm\", \"bit_rate\": \"130500\"}}",
            "",
        )
    }

    fn lock() -> std::sync::MutexGuard<'static, ()> {
        let guard = crate::i18n::LANGUAGE_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        crate::i18n::set_language("en");
        guard
    }

    #[test]
    fn downloads_and_probes() {
        let _guard = lock();
        let dir = tempfile::TempDir::new().unwrap();
        let downloads = dir.path().join("dl");
        let file = downloads.join("A - 1.webm");
        let runner = writing_runner(
            dir.path(),
            vec![
                ("https://y/A", out(0, "", "")),
                (file.to_str().unwrap(), probe_ok()),
            ],
        );
        let mut progress = Vec::new();
        let mut updates = Vec::new();
        let tracks = vec![track("A", "1"), Track::new("B", "2").unwrap()];
        let result = manager(runner.clone()).download_tracks(
            &tracks,
            &downloads,
            &DownloadRequest {
                concurrency: 2,
                ..DownloadRequest::default()
            },
            &CancelToken::new(),
            &mut |value, message| progress.push((value, message)),
            &mut |track| updates.push(track.status),
        );
        assert_eq!(result[0].status, TrackStatus::Downloaded);
        assert_eq!(
            result[0].local_path.as_deref(),
            Some(file.to_str().unwrap())
        );
        assert_eq!(result[0].file_type.as_deref(), Some("WEBM"));
        assert_eq!(result[0].bitrate_kbps, Some(130));
        assert_eq!(result[1], tracks[1]);
        assert_eq!(
            updates,
            vec![TrackStatus::Downloading, TrackStatus::Downloaded]
        );
        assert_eq!(progress[0], (0, "Queued 1 downloads".into()));
        assert_eq!(progress[1], (100, "Downloaded 1/1 tracks".into()));
        let calls = runner.calls.lock().unwrap().clone();
        assert_eq!(
            calls[0][..4],
            ["yt-dlp", "-f", "bestaudio/bestaudio*/best", "--no-playlist"]
        );
        assert!(!calls[0].contains(&"--extractor-args".to_owned()));
        assert_eq!(calls[1][0], "ffprobe");
    }

    #[test]
    fn retry_success_clears_error_and_progress_is_proportional() {
        let _guard = lock();
        let dir = tempfile::TempDir::new().unwrap();
        let runner = writing_runner(
            dir.path(),
            vec![
                ("https://y/A", out(1, "", "ERROR: flaky")),
                ("https://y/A", out(0, "", "")),
                ("https://y/B", out(0, "", "")),
            ],
        );
        let mut progress = Vec::new();
        let result = manager(runner).download_tracks(
            &[track("A", "1"), track("B", "2")],
            dir.path(),
            &DownloadRequest {
                concurrency: 1,
                ..DownloadRequest::default()
            },
            &CancelToken::new(),
            &mut |value, _| progress.push(value),
            &mut |_| {},
        );
        assert_eq!(result[0].status, TrackStatus::Downloaded);
        assert_eq!(result[0].download_attempts, 1);
        assert_eq!(result[0].error, None);
        assert_eq!(progress, vec![0, 50, 100]);
    }

    #[test]
    fn retries_with_player_clients_then_fails() {
        let dir = tempfile::TempDir::new().unwrap();
        let sleeps = Arc::new(Mutex::new(0));
        let counter = Arc::clone(&sleeps);
        let runner = FakeRunner::new(vec![("https://y/fail", out(1, "", "ERROR: 403"))]);
        let mut manager = manager(runner.clone()).with_sleeper(Arc::new(move |delay| {
            assert!(delay >= Duration::from_secs(1) && delay < Duration::from_secs(5));
            *counter.lock().unwrap() += 1;
        }));
        manager.set_cookies_browser("brave");
        assert!(format!("{manager:?}").contains("brave"));
        // Evaluate the retry warnings' arguments too (no logger is installed).
        log::set_max_level(log::LevelFilter::Trace);
        let failing = Track {
            youtube_url: Some("https://y/fail".into()),
            ..track("F", "1")
        };
        let result = manager.download_tracks(
            &[failing],
            dir.path(),
            &DownloadRequest::default(),
            &CancelToken::new(),
            &mut |_, _| {},
            &mut |_| {},
        );
        assert_eq!(result[0].status, TrackStatus::Failed);
        assert_eq!(result[0].download_attempts, 3);
        assert_eq!(result[0].error.as_deref(), Some("ERROR: 403"));
        assert_eq!(*sleeps.lock().unwrap(), 2);
        let calls = runner.calls.lock().unwrap().clone();
        assert!(calls[1].contains(&"youtube:player_client=web_embedded,android_vr".to_owned()));
        assert!(
            calls[2]
                .contains(&"youtube:player_client=tv_downgraded,android,web_creator".to_owned())
        );
        assert!(calls[0].contains(&"--cookies-from-browser".to_owned()));
    }

    #[test]
    fn failure_modes_are_reported() {
        let dir = tempfile::TempDir::new().unwrap();
        let cases = vec![
            (
                "https://y/ghost",
                out(0, "", ""),
                "Downloaded file not found after yt-dlp succeeded",
            ),
            (
                "https://y/fail1",
                out(2, "", "  "),
                "yt-dlp download failed",
            ),
            (
                "https://y/fail2",
                Err(CommandError::TimedOut(600)),
                "yt-dlp download timed out after 600s",
            ),
            (
                "https://y/fail3",
                Err(CommandError::Spawn("Could not run yt-dlp".into())),
                "Could not run yt-dlp",
            ),
        ];
        for (url, outcome, message) in cases {
            let runner = writing_runner(dir.path(), vec![(url, outcome)]);
            let input = Track {
                youtube_url: Some(url.into()),
                ..track("G", url)
            };
            let result = manager(runner).download_tracks(
                &[input],
                dir.path(),
                &DownloadRequest::default(),
                &CancelToken::new(),
                &mut |_, _| {},
                &mut |_| {},
            );
            assert_eq!(result[0].status, TrackStatus::Failed, "{url}");
            assert_eq!(result[0].error.as_deref(), Some(message));
        }
        let no_url = Track {
            youtube_url: Some(String::new()),
            status: TrackStatus::Queued,
            ..Track::new("N", "1").unwrap()
        };
        assert!(!should_download(&no_url));
        let manager = manager(FakeRunner::new(vec![]));
        let result = manager.download_with_retries(&no_url, dir.path(), &CancelToken::new());
        assert_eq!(result.error.as_deref(), Some("Track has no YouTube URL"));
    }

    #[test]
    fn uncreatable_downloads_dir_still_attempts_and_fails_the_track() {
        let dir = tempfile::TempDir::new().unwrap();
        let blocker = dir.path().join("blocker");
        std::fs::write(&blocker, b"file").unwrap();
        let runner = FakeRunner::new(vec![("https://y/A", out(1, "", "ERROR: no dir"))]);
        let result = manager(runner.clone()).download_tracks(
            &[track("A", "1")],
            &blocker.join("dl"),
            &DownloadRequest::default(),
            &CancelToken::new(),
            &mut |_, _| {},
            &mut |_| {},
        );
        assert_eq!(result[0].status, TrackStatus::Failed);
        assert_eq!(result[0].error.as_deref(), Some("ERROR: no dir"));
        assert!(!runner.calls.lock().unwrap().is_empty());
    }

    #[test]
    fn cancellation_requeues() {
        let dir = tempfile::TempDir::new().unwrap();
        let cancelled = CancelToken::new();
        cancelled.cancel();
        let manager = manager(FakeRunner::new(vec![(
            "https://y/A",
            Err(CommandError::Cancelled),
        )]));
        assert_eq!(
            manager
                .download_with_retries(&track("A", "1"), dir.path(), &cancelled)
                .status,
            TrackStatus::Queued
        );
        assert_eq!(
            manager
                .download_with_retries(&track("A", "1"), dir.path(), &CancelToken::new())
                .status,
            TrackStatus::Queued
        );
    }

    #[test]
    fn limiter_cancel_during_wait_requeues() {
        let dir = tempfile::TempDir::new().unwrap();
        let limiter = Arc::new(WorkLimiter::new(1));
        let holder = CancelToken::new();
        let slot = limiter.acquire(&holder, None).unwrap();
        let manager = DownloadManager::new(FakeRunner::new(vec![]), Arc::clone(&limiter), "");
        let stop = CancelToken::new();
        let stopper = stop.clone();
        let handle = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(80));
            stopper.cancel();
        });
        let result = manager.download_once(&track("A", "1"), dir.path(), 1, &stop);
        assert!(matches!(result, Err(AttemptError::Cancelled)));
        handle.join().unwrap();
        drop(slot);
    }

    #[test]
    fn probe_parsing() {
        let path = Path::new("/x/song.m4a");
        assert_eq!(file_type_from_path(path), Some("M4A".into()));
        assert_eq!(file_type_from_path(Path::new("/x/noext")), None);
        let ty = Some("M4A".to_owned());
        assert_eq!(
            parse_probe_output(&out(1, "", "").unwrap(), ty.clone()),
            (ty.clone(), None)
        );
        assert_eq!(
            parse_probe_output(&out(0, "", "").unwrap(), ty.clone()),
            (ty.clone(), None)
        );
        assert_eq!(
            parse_probe_output(&out(0, "{", "").unwrap(), ty.clone()),
            (ty.clone(), None)
        );
        assert_eq!(
            parse_probe_output(&out(0, "{\"format\": 1}", "").unwrap(), ty.clone()),
            (ty.clone(), None)
        );
        assert_eq!(
            parse_probe_output(
                &out(
                    0,
                    "{\"format\": {\"format_name\": \"aac\", \"bit_rate\": 128000}}",
                    ""
                )
                .unwrap(),
                ty.clone()
            ),
            (Some("AAC".into()), Some(128))
        );
        assert_eq!(format_name_to_file_type(Some(&Value::from(" , "))), None);
        assert_eq!(format_name_to_file_type(Some(&Value::from(1))), None);
        assert_eq!(
            format_name_to_file_type(Some(&Value::from("mov,mp4,m4a"))),
            Some("M4A".into())
        );
        assert_eq!(bit_rate_to_kbps(Some(&Value::from("0"))), None);
        assert_eq!(bit_rate_to_kbps(Some(&Value::from("x"))), None);
        assert_eq!(bit_rate_to_kbps(Some(&Value::from(true))), None);
        assert_eq!(bit_rate_to_kbps(Some(&Value::from(2500))), Some(2));
        assert_eq!(bit_rate_to_kbps(Some(&Value::from(3500))), Some(4));
        assert_eq!(bit_rate_to_kbps(Some(&Value::from(3499))), Some(3));
        let manager = manager(FakeRunner::new(vec![(
            "/x/song.m4a",
            Err(CommandError::Cancelled),
        )]));
        assert_eq!(
            manager.probe_audio_file(path, &CancelToken::new()),
            (ty, None)
        );
    }

    #[test]
    fn ladder_and_eligibility() {
        assert_eq!(player_client_for_attempt(1), "");
        assert_eq!(player_client_for_attempt(2), "web_embedded,android_vr");
        assert_eq!(player_client_for_attempt(4), "");
        assert!(should_download(&track("A", "1")));
        assert!(!should_download(
            &track("A", "1").with_status(TrackStatus::Downloaded, None)
        ));
        assert!(!should_download(
            &track("A", "1").with_status(TrackStatus::NotFound, None)
        ));
        assert!(should_download(
            &track("A", "1").with_status(TrackStatus::Failed, None)
        ));
        assert_eq!(newest_file_with_stem(Path::new("/nonexistent"), "x"), None);
    }

    #[test]
    fn priority_and_limit() {
        let dir = tempfile::TempDir::new().unwrap();
        let runner = writing_runner(
            dir.path(),
            vec![
                ("https://y/A", out(0, "", "")),
                ("https://y/B", out(0, "", "")),
            ],
        );
        let tracks = vec![track("A", "1"), track("B", "2")];
        let request = DownloadRequest {
            priority_cache_key: Some(tracks[1].cache_key()),
            max_downloads: Some(1),
            concurrency: 1,
        };
        let result = manager(runner).download_tracks(
            &tracks,
            dir.path(),
            &request,
            &CancelToken::new(),
            &mut |_, _| {},
            &mut |_| {},
        );
        assert_eq!(result[0].status, TrackStatus::Queued);
        assert_eq!(result[1].status, TrackStatus::Downloaded);
    }

    #[test]
    fn download_and_store_updates_library_and_cache() {
        let dir = tempfile::TempDir::new().unwrap();
        let repository = JsonTrackRepository::new(Some(dir.path().into()), None);
        repository.save_tracks("u", &[track("A", "1")]).unwrap();
        let runner = writing_runner(dir.path(), vec![("https://y/A", out(0, "", ""))]);
        let mut progress = |_: u8, _: String| {};
        let mut on_track = |_: &Track| {};
        let merged = manager(runner)
            .download_and_store_tracks(
                "u",
                &repository,
                &DownloadRequest::default(),
                &CancelToken::new(),
                &mut progress,
                &mut on_track,
            )
            .unwrap();
        assert_eq!(merged[0].status, TrackStatus::Downloaded);
        assert_eq!(repository.load_download_cache().unwrap().len(), 1);

        std::fs::remove_file(repository.user_tracks_path("u").unwrap()).unwrap();
        repository.save_tracks("v", &[track("B", "2")]).unwrap();
        std::fs::create_dir_all(repository.user_updates_path("v").unwrap()).unwrap();
        assert!(
            manager(writing_runner(dir.path(), vec![]))
                .download_and_store_tracks(
                    "v",
                    &repository,
                    &DownloadRequest::default(),
                    &CancelToken::new(),
                    &mut progress,
                    &mut on_track
                )
                .is_err()
        );
    }

    #[test]
    fn journal_failure_is_reported() {
        let dir = tempfile::TempDir::new().unwrap();
        let repository =
            JsonTrackRepository::new(Some(dir.path().into()), Some(dir.path().join("dl")));
        repository.save_tracks("u", &[track("A", "1")]).unwrap();
        let tracks_dir = dir.path().join("tracks");
        let runner = FakeRunner::new(vec![]);
        let mut runner = Arc::try_unwrap(runner).ok().unwrap();
        let journal = repository.user_updates_path("u").unwrap();
        runner.on_call = Box::new(move |_| {
            let _ = std::fs::create_dir_all(&journal);
            let _ = &tracks_dir;
        });
        let result = manager(Arc::new(runner)).download_and_store_tracks(
            "u",
            &repository,
            &DownloadRequest::default(),
            &CancelToken::new(),
            &mut |_, _| {},
            &mut |_| {},
        );
        assert!(result.is_err());
    }
}
