// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Marcel Petrick <mail@marcelpetrick.it>

//! YouTube lookup through `yt-dlp` search with a lookup cache and a query ladder.

use crate::i18n::trf;
use crate::model::{Track, TrackStatus};
use crate::storage::{JsonTrackRepository, StorageError};
use crate::work::{
    CancelToken, CommandError, CommandOutput, CommandRunner, WorkLimiter, run_bounded,
};
use regex::Regex;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

/// `yt-dlp` search prefix returning one result.
pub const YTDLP_SEARCH_PREFIX: &str = "ytsearch1:";
/// Timeout for one search.
pub const LOOKUP_TIMEOUT: Duration = Duration::from_secs(120);
/// Exhausted lookups before `Not found` sticks.
pub const MAX_LOOKUP_ATTEMPTS: u32 = 3;
/// Default number of parallel lookups.
pub const DEFAULT_LOOKUP_CONCURRENCY: usize = 5;
const ARTIST_SUFFIX_SEPARATOR: &str = " - ";
const LOOKUP_WORK_KEY_PREFIX: &str = "lookup:";

static DECORATIVE_CHARS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[^\w\s&'()./-]").expect("valid regex"));

/// A lookup failed unexpectedly (not "no result").
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct LookupError(pub String);

enum SearchError {
    Cancelled,
    Failed(LookupError),
}

/// Progress of a lookup run: percent and translated message.
pub type ProgressCallback<'a> = dyn FnMut(u8, String) + 'a;
/// Per-track update callback.
pub type TrackCallback<'a> = dyn FnMut(&Track) + 'a;

/// Resolves tracks to YouTube URLs with `yt-dlp`.
pub struct YouTubeResolver {
    runner: Arc<dyn CommandRunner>,
    limiter: Arc<WorkLimiter>,
    executable: String,
    cookies_browser: String,
}

impl std::fmt::Debug for YouTubeResolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("YouTubeResolver")
            .field("executable", &self.executable)
            .field("cookies_browser", &self.cookies_browser)
            .finish_non_exhaustive()
    }
}

/// Options for one lookup run.
#[derive(Debug, Clone, Default)]
pub struct LookupRequest {
    /// Track resolved first.
    pub priority_cache_key: Option<String>,
    /// Resolve at most this many tracks.
    pub max_tracks: Option<usize>,
    /// Parallel lookups.
    pub concurrency: usize,
}

impl YouTubeResolver {
    /// A resolver using `runner` and the shared `limiter`.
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
        }
    }

    /// Change the `--cookies-from-browser` browser (empty disables it).
    pub fn set_cookies_browser(&mut self, browser: &str) {
        browser.clone_into(&mut self.cookies_browser);
    }

    /// Ordered, de-duplicated queries: exact, simplified artist, title alone.
    #[must_use]
    pub fn build_queries(track: &Track) -> Vec<String> {
        let simplified = simplify_artist(&track.artist);
        let candidates = [
            format!("{} {}", track.artist, track.title),
            if simplified.is_empty() {
                String::new()
            } else {
                format!("{simplified} {}", track.title)
            },
            track.title.clone(),
        ];
        let mut queries: Vec<String> = Vec::new();
        for query in candidates {
            if !query.trim().is_empty() && !queries.contains(&query) {
                queries.push(query);
            }
        }
        queries
    }

    /// Resolve one track: `Queued` with a URL, `Not found`, or `Fetched` when cancelled.
    ///
    /// # Errors
    /// The last failing `yt-dlp` command when no query succeeded.
    pub fn resolve_track(&self, track: &Track, cancel: &CancelToken) -> Result<Track, LookupError> {
        let mut last_error = None;
        let key = format!("{LOOKUP_WORK_KEY_PREFIX}{}", track.cache_key());
        for query in Self::build_queries(track) {
            if cancel.is_cancelled() {
                return Ok(track.with_status(TrackStatus::Fetched, None));
            }
            match self.search_first_result(&query, cancel, &key) {
                Err(SearchError::Cancelled) => {
                    return Ok(track.with_status(TrackStatus::Fetched, None));
                }
                Err(SearchError::Failed(error)) => last_error = Some(error),
                Ok(Some(url)) => {
                    return Ok(Track {
                        youtube_url: Some(url),
                        status: TrackStatus::Queued,
                        error: None,
                        ..track.clone()
                    });
                }
                Ok(None) => {}
            }
        }
        if let Some(error) = last_error {
            return Err(error);
        }
        Ok(Track {
            youtube_url: None,
            status: TrackStatus::NotFound,
            lookup_attempts: track.lookup_attempts.saturating_add(1),
            ..track.clone()
        })
    }

    fn search_first_result(
        &self,
        query: &str,
        cancel: &CancelToken,
        key: &str,
    ) -> Result<Option<String>, SearchError> {
        let mut command = vec![
            self.executable.clone(),
            "--dump-single-json".into(),
            "--no-playlist".into(),
            "--flat-playlist".into(),
        ];
        if !self.cookies_browser.is_empty() {
            command.push("--cookies-from-browser".into());
            command.push(self.cookies_browser.clone());
        }
        command.push(format!("{YTDLP_SEARCH_PREFIX}{query}"));
        let output = self.run(&command, cancel, key)?;
        if output.status != 0 {
            if looks_like_no_result(&output.stderr) {
                return Ok(None);
            }
            let message = output.stderr.trim();
            return Err(SearchError::Failed(LookupError(if message.is_empty() {
                "yt-dlp lookup failed".into()
            } else {
                message.to_owned()
            })));
        }
        if output.stdout.trim().is_empty() {
            return Ok(None);
        }
        extract_youtube_url(&output.stdout).map_err(SearchError::Failed)
    }

    fn run(
        &self,
        command: &[String],
        cancel: &CancelToken,
        key: &str,
    ) -> Result<CommandOutput, SearchError> {
        let Some(_slot) = self.limiter.acquire(cancel, Some(key)) else {
            return Err(SearchError::Cancelled);
        };
        self.runner
            .run(command, cancel, LOOKUP_TIMEOUT)
            .map_err(|error| match error {
                CommandError::Cancelled => SearchError::Cancelled,
                CommandError::TimedOut(_) => SearchError::Failed(LookupError(format!(
                    "{} lookup timed out after {}s",
                    self.executable,
                    LOOKUP_TIMEOUT.as_secs()
                ))),
                CommandError::Spawn(message) => SearchError::Failed(LookupError(message)),
            })
    }

    /// Resolve every eligible track concurrently; failures stay per track.
    #[must_use]
    pub fn resolve_tracks(
        &self,
        tracks: &[Track],
        request: &LookupRequest,
        cancel: &CancelToken,
        on_progress: &mut ProgressCallback<'_>,
        on_track: &mut TrackCallback<'_>,
    ) -> Vec<Track> {
        let mut resolved: Vec<Track> = tracks.to_vec();
        let mut indexes: Vec<usize> = tracks
            .iter()
            .enumerate()
            .filter(|(_, track)| track.youtube_url.is_none() && needs_lookup(track))
            .map(|(index, _)| index)
            .collect();
        if let Some(priority) = &request.priority_cache_key {
            indexes.sort_by_key(|index| tracks[*index].cache_key() != *priority);
        }
        if let Some(max) = request.max_tracks {
            indexes.truncate(max);
        }
        let total = indexes.len();
        if total == 0 {
            return resolved;
        }
        let mut completed = 0;
        let mut in_flight = 0;
        let items: Vec<Track> = indexes
            .iter()
            .map(|index| tracks[*index].with_status(TrackStatus::Searching, None))
            .collect();
        let resolved_cell = std::cell::RefCell::new(&mut resolved);
        let callbacks = std::cell::RefCell::new((on_progress, on_track));
        let counters = std::cell::RefCell::new((&mut completed, &mut in_flight));
        run_bounded(
            items,
            request.concurrency.max(1),
            cancel,
            |position| {
                let index = indexes[position];
                let searching = tracks[index].with_status(TrackStatus::Searching, None);
                resolved_cell.borrow_mut()[index] = searching.clone();
                let mut counters = counters.borrow_mut();
                let done = *counters.0 + *counters.1 + 1;
                *counters.1 += 1;
                let mut callbacks = callbacks.borrow_mut();
                (callbacks.1)(&searching);
                report(
                    &mut *callbacks.0,
                    percent(*counters.0, total),
                    trf(
                        "YouTubeResolver",
                        "Searching {done}/{total}: {artist} - {title}",
                        &[
                            ("done", &done.to_string()),
                            ("total", &total.to_string()),
                            ("artist", &searching.artist),
                            ("title", &searching.title),
                        ],
                    ),
                );
            },
            |searching: Track| {
                let result = self.resolve_track(&searching, cancel);
                (searching, result)
            },
            |position, (searching, result)| {
                let index = indexes[position];
                let track = result.unwrap_or_else(|error| Track {
                    youtube_url: None,
                    status: TrackStatus::LookupFailed,
                    lookup_attempts: searching.lookup_attempts.saturating_add(1),
                    error: Some(error.0),
                    ..searching
                });
                resolved_cell.borrow_mut()[index] = track.clone();
                let mut counters = counters.borrow_mut();
                *counters.0 += 1;
                *counters.1 -= 1;
                let mut callbacks = callbacks.borrow_mut();
                (callbacks.1)(&track);
                report(
                    &mut *callbacks.0,
                    percent(*counters.0, total),
                    resolved_message(*counters.0, total, &track),
                );
            },
        );
        resolved
    }

    /// Resolve the stored library of `username`, journaling each result, then
    /// merge, save and update the lookup cache.
    ///
    /// # Errors
    /// Storage errors.
    pub fn resolve_and_store_tracks(
        &self,
        username: &str,
        repository: &JsonTrackRepository,
        request: &LookupRequest,
        cancel: &CancelToken,
        on_progress: &mut ProgressCallback<'_>,
        on_track: &mut TrackCallback<'_>,
    ) -> Result<Vec<Track>, StorageError> {
        let tracks = repository.mark_cached_lookups(repository.load_tracks(username)?)?;
        let mut journal_error = None;
        let resolved = self.resolve_tracks(&tracks, request, cancel, on_progress, &mut |track| {
            if track.status != TrackStatus::Searching
                && let Err(error) = repository.append_track_update(username, track)
            {
                log::error!("Could not journal lookup result: {error}");
                journal_error = Some(error);
            }
            on_track(track);
        });
        if let Some(error) = journal_error {
            return Err(error);
        }
        let current: HashMap<String, Track> = repository
            .load_tracks(username)?
            .into_iter()
            .map(|track| (track.cache_key(), track))
            .collect();
        let resolved: Vec<Track> = resolved
            .into_iter()
            .map(|track| match current.get(&track.cache_key()) {
                Some(existing) => Track::merge_preserving(existing, &track),
                None => track,
            })
            .collect();
        let merged = repository.merge_tracks(username, &resolved)?;
        repository.save_lookup_cache(&merged)?;
        Ok(merged)
    }
}

/// Whether `track` should be searched (again).
#[must_use]
pub fn needs_lookup(track: &Track) -> bool {
    match track.status {
        TrackStatus::Failed | TrackStatus::LookupFailed => false,
        TrackStatus::NotFound => track.lookup_attempts < MAX_LOOKUP_ATTEMPTS,
        _ => true,
    }
}

/// `artist` without store suffixes (`" - EU Store"`) and decorative symbols.
#[must_use]
pub fn simplify_artist(artist: &str) -> String {
    let head = artist
        .split(ARTIST_SUFFIX_SEPARATOR)
        .next()
        .unwrap_or(artist);
    let cleaned = DECORATIVE_CHARS.replace_all(head, " ");
    cleaned.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn looks_like_no_result(stderr: &str) -> bool {
    let lowered = stderr.to_lowercase();
    lowered.contains("no video results") || lowered.contains("no results")
}

fn extract_youtube_url(stdout: &str) -> Result<Option<String>, LookupError> {
    let payload: Value = serde_json::from_str(stdout)
        .map_err(|error| LookupError(format!("yt-dlp returned invalid JSON: {error}")))?;
    let Value::Object(object) = &payload else {
        return Err(LookupError(
            "yt-dlp returned an unexpected JSON shape".into(),
        ));
    };
    if let Some(Value::Array(entries)) = object.get("entries") {
        return Ok(entries
            .iter()
            .find(|entry| entry.is_object())
            .and_then(url_from_payload));
    }
    Ok(url_from_payload(&payload))
}

fn url_from_payload(payload: &Value) -> Option<String> {
    for key in ["webpage_url", "original_url", "url"] {
        if let Some(url) = payload
            .get(key)
            .and_then(Value::as_str)
            .filter(|url| !url.is_empty())
        {
            return Some(url.to_owned());
        }
    }
    payload
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .map(|id| format!("https://www.youtube.com/watch?v={id}"))
}

fn percent(done: usize, total: usize) -> u8 {
    if total == 0 {
        return 100;
    }
    u8::try_from((done * 100 / total).min(99)).unwrap_or(99)
}

fn resolved_message(done: usize, total: usize, track: &Track) -> String {
    let values = [
        ("done", done.to_string()),
        ("total", total.to_string()),
        ("artist", track.artist.clone()),
        ("title", track.title.clone()),
    ];
    let values: Vec<(&str, &str)> = values.iter().map(|(k, v)| (*k, v.as_str())).collect();
    if track.youtube_url.is_some() {
        trf(
            "YouTubeResolver",
            "Resolved {done}/{total}: {artist} - {title}",
            &values,
        )
    } else {
        trf(
            "YouTubeResolver",
            "No YouTube result {done}/{total}: {artist} - {title}",
            &values,
        )
    }
}

fn report(on_progress: &mut ProgressCallback<'_>, value: u8, message: String) {
    log::info!("YouTube lookup progress {value}%: {message}");
    on_progress(value, message);
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::Mutex;

    /// Hook a fake runner calls for every command (e.g. to create files).
    pub(crate) type CallHook = Box<dyn Fn(&[String]) + Send + Sync>;
    /// Scripted outcomes keyed by the last command argument.
    pub(crate) type Outcomes = HashMap<String, Vec<Result<CommandOutput, CommandError>>>;

    /// Scripted runner: maps the last argument (query or URL) to an outcome.
    pub(crate) struct FakeRunner {
        pub outcomes: Mutex<Outcomes>,
        pub calls: Mutex<Vec<Vec<String>>>,
        pub on_call: CallHook,
    }

    impl FakeRunner {
        pub fn new(outcomes: Vec<(&str, Result<CommandOutput, CommandError>)>) -> Arc<Self> {
            let mut map: Outcomes = HashMap::new();
            for (key, outcome) in outcomes {
                map.entry(key.to_owned()).or_default().push(outcome);
            }
            Arc::new(Self {
                outcomes: Mutex::new(map),
                calls: Mutex::new(Vec::new()),
                on_call: Box::new(|_| {}),
            })
        }
    }

    pub(crate) fn out(
        status: i32,
        stdout: &str,
        stderr: &str,
    ) -> Result<CommandOutput, CommandError> {
        Ok(CommandOutput {
            status,
            stdout: stdout.into(),
            stderr: stderr.into(),
        })
    }

    impl CommandRunner for FakeRunner {
        fn run(
            &self,
            command: &[String],
            _cancel: &CancelToken,
            _timeout: Duration,
        ) -> Result<CommandOutput, CommandError> {
            self.calls.lock().unwrap().push(command.to_vec());
            (self.on_call)(command);
            let key = command.last().cloned().unwrap_or_default();
            let mut outcomes = self.outcomes.lock().unwrap();
            match outcomes.get_mut(&key) {
                Some(list) if list.len() > 1 => list.remove(0),
                Some(list) => list[0].clone(),
                None => out(1, "", "ERROR: [youtube:search] no results"),
            }
        }
    }

    fn resolver(runner: Arc<FakeRunner>) -> YouTubeResolver {
        YouTubeResolver::new(runner, Arc::new(WorkLimiter::default()), "")
    }

    fn track(artist: &str, title: &str) -> Track {
        Track::new(artist, title).unwrap()
    }

    fn hit(url: &str) -> Result<CommandOutput, CommandError> {
        out(0, &format!("{{\"entries\": [{{\"url\": \"{url}\"}}]}}"), "")
    }

    fn lock() -> std::sync::MutexGuard<'static, ()> {
        let guard = crate::i18n::LANGUAGE_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        crate::i18n::set_language("en");
        guard
    }

    #[test]
    fn query_ladder_and_simplification() {
        assert_eq!(
            YouTubeResolver::build_queries(&track("Name - EU Store", "Song")),
            vec!["Name - EU Store Song", "Name Song", "Song"]
        );
        assert_eq!(
            YouTubeResolver::build_queries(&track("A", "B")),
            vec!["A B", "B"]
        );
        assert_eq!(
            YouTubeResolver::build_queries(&track("★", "B")),
            vec!["★ B", "B"]
        );
        assert_eq!(
            simplify_artist("ETHER ✦ ensemble -*-"),
            "ETHER ensemble - -"
        );
        assert_eq!(
            simplify_artist("AC/DC & Friends (live)."),
            "AC/DC & Friends (live)."
        );
    }

    #[test]
    fn resolve_track_outcomes() {
        let runner = FakeRunner::new(vec![
            ("ytsearch1:A B", out(1, "", "ERROR: no video results")),
            ("ytsearch1:B", hit("https://y/b")),
        ]);
        let resolved = resolver(runner.clone())
            .resolve_track(&track("A", "B"), &CancelToken::new())
            .unwrap();
        assert_eq!(resolved.status, TrackStatus::Queued);
        assert_eq!(resolved.youtube_url.as_deref(), Some("https://y/b"));
        let calls = runner.calls.lock().unwrap().clone();
        assert_eq!(
            calls[0],
            vec![
                "yt-dlp",
                "--dump-single-json",
                "--no-playlist",
                "--flat-playlist",
                "ytsearch1:A B"
            ]
        );

        let not_found = resolver(FakeRunner::new(vec![]))
            .resolve_track(&track("A", "B"), &CancelToken::new())
            .unwrap();
        assert_eq!(not_found.status, TrackStatus::NotFound);
        assert_eq!(not_found.lookup_attempts, 1);

        let stale = Track {
            youtube_url: Some("https://stale".into()),
            error: Some("old".into()),
            ..track("A", "B")
        };
        let missed = resolver(FakeRunner::new(vec![]))
            .resolve_track(&stale, &CancelToken::new())
            .unwrap();
        assert_eq!(missed.youtube_url, None);
        let found = resolver(FakeRunner::new(vec![("ytsearch1:A B", hit("https://y/a"))]))
            .resolve_track(&stale, &CancelToken::new())
            .unwrap();
        assert_eq!(found.youtube_url.as_deref(), Some("https://y/a"));
        assert_eq!(found.error, None);

        let failing = FakeRunner::new(vec![
            ("ytsearch1:A B", out(1, "", "HTTP 429")),
            ("ytsearch1:B", out(1, "", "")),
        ]);
        let error = resolver(failing)
            .resolve_track(&track("A", "B"), &CancelToken::new())
            .unwrap_err();
        assert_eq!(error.0, "yt-dlp lookup failed");

        let cancelled = CancelToken::new();
        cancelled.cancel();
        let back = resolver(FakeRunner::new(vec![]))
            .resolve_track(&track("A", "B"), &cancelled)
            .unwrap();
        assert_eq!(back.status, TrackStatus::Fetched);
    }

    #[test]
    fn runner_errors_map_to_lookup_results() {
        let runner = FakeRunner::new(vec![
            ("ytsearch1:A B", Err(CommandError::TimedOut(120))),
            (
                "ytsearch1:B",
                Err(CommandError::Spawn("Could not run yt-dlp: missing".into())),
            ),
        ]);
        let error = resolver(runner)
            .resolve_track(&track("A", "B"), &CancelToken::new())
            .unwrap_err();
        assert_eq!(error.0, "Could not run yt-dlp: missing");
        let runner = FakeRunner::new(vec![("ytsearch1:A B", Err(CommandError::TimedOut(120)))]);
        let error = resolver(runner)
            .resolve_track(&track("A", "A B"), &CancelToken::new())
            .unwrap_err();
        assert_eq!(error.0, "yt-dlp lookup timed out after 120s");
        let runner = FakeRunner::new(vec![("ytsearch1:A B", Err(CommandError::Cancelled))]);
        let back = resolver(runner)
            .resolve_track(&track("A", "B"), &CancelToken::new())
            .unwrap();
        assert_eq!(back.status, TrackStatus::Fetched);
    }

    #[test]
    fn cookies_browser_is_passed() {
        let runner = FakeRunner::new(vec![("ytsearch1:A B", hit("u"))]);
        let mut resolver = resolver(runner.clone());
        resolver.set_cookies_browser("firefox");
        assert!(format!("{resolver:?}").contains("firefox"));
        let _ = resolver.resolve_track(&track("A", "B"), &CancelToken::new());
        assert!(runner.calls.lock().unwrap()[0].contains(&"--cookies-from-browser".to_owned()));
    }

    #[test]
    fn extracts_urls_from_payload_shapes() {
        assert_eq!(extract_youtube_url("{\"entries\": []}").unwrap(), None);
        assert_eq!(
            extract_youtube_url("{\"entries\": [1, {\"id\": \"abc\"}]}").unwrap(),
            Some("https://www.youtube.com/watch?v=abc".into())
        );
        assert_eq!(
            extract_youtube_url("{\"webpage_url\": \"w\", \"url\": \"u\"}").unwrap(),
            Some("w".into())
        );
        assert_eq!(
            extract_youtube_url("{\"original_url\": \"o\"}").unwrap(),
            Some("o".into())
        );
        assert_eq!(extract_youtube_url("{\"id\": \"\"}").unwrap(), None);
        assert!(
            extract_youtube_url("[]")
                .unwrap_err()
                .0
                .contains("unexpected JSON shape")
        );
        assert!(
            extract_youtube_url("{")
                .unwrap_err()
                .0
                .contains("invalid JSON")
        );
        let runner = FakeRunner::new(vec![("ytsearch1:A B", out(0, "  ", ""))]);
        let back = resolver(runner)
            .resolve_track(&track("A", "A B"), &CancelToken::new())
            .unwrap();
        assert_eq!(back.status, TrackStatus::NotFound);
    }

    #[test]
    fn eligibility_rules() {
        assert!(needs_lookup(&track("a", "b")));
        assert!(!needs_lookup(
            &track("a", "b").with_status(TrackStatus::Failed, None)
        ));
        assert!(!needs_lookup(
            &track("a", "b").with_status(TrackStatus::LookupFailed, None)
        ));
        let mut not_found = track("a", "b").with_status(TrackStatus::NotFound, None);
        assert!(needs_lookup(&not_found));
        not_found.lookup_attempts = 3;
        assert!(!needs_lookup(&not_found));
        assert_eq!(percent(0, 0), 100);
        assert_eq!(percent(2, 2), 99);
        assert_eq!(percent(1, 4), 25);
    }

    #[test]
    fn resolve_tracks_reports_progress_and_isolates_failures() {
        let _guard = lock();
        let runner = FakeRunner::new(vec![
            ("ytsearch1:A 1", hit("https://y/1")),
            ("ytsearch1:B 2", out(1, "", "boom")),
            ("ytsearch1:2", out(1, "", "boom")),
        ]);
        let tracks = vec![
            track("A", "1"),
            track("B", "2"),
            Track {
                youtube_url: Some("done".into()),
                ..track("C", "3")
            },
            track("D", "4").with_status(TrackStatus::Failed, None),
        ];
        let mut progress = Vec::new();
        let mut updates = Vec::new();
        let request = LookupRequest {
            priority_cache_key: Some(track("B", "2").cache_key()),
            max_tracks: None,
            concurrency: 1,
        };
        let resolved = resolver(runner).resolve_tracks(
            &tracks,
            &request,
            &CancelToken::new(),
            &mut |value, message| progress.push((value, message)),
            &mut |track| updates.push((track.artist.clone(), track.status)),
        );
        assert_eq!(resolved[0].status, TrackStatus::Queued);
        assert_eq!(resolved[1].status, TrackStatus::LookupFailed);
        assert_eq!(resolved[1].error.as_deref(), Some("boom"));
        assert_eq!(resolved[1].lookup_attempts, 1);
        assert_eq!(resolved[2], tracks[2]);
        assert_eq!(updates[0], ("B".into(), TrackStatus::Searching));
        assert_eq!(
            progress,
            vec![
                (0, "Searching 1/2: B - 2".into()),
                (50, "No YouTube result 1/2: B - 2".into()),
                (50, "Searching 2/2: A - 1".into()),
                (99, "Resolved 2/2: A - 1".into()),
            ]
        );
    }

    #[test]
    fn resolve_tracks_limits_and_skips() {
        let runner = FakeRunner::new(vec![("ytsearch1:A 1", hit("u"))]);
        let tracks = vec![track("A", "1"), track("B", "2")];
        let request = LookupRequest {
            max_tracks: Some(1),
            concurrency: 3,
            ..LookupRequest::default()
        };
        let mut progress = |_: u8, _: String| {};
        let mut on_track = |_: &Track| {};
        let resolved = resolver(runner).resolve_tracks(
            &tracks,
            &request,
            &CancelToken::new(),
            &mut progress,
            &mut on_track,
        );
        assert_eq!(resolved[0].status, TrackStatus::Queued);
        assert_eq!(resolved[1].status, TrackStatus::Fetched);
        let none = resolver(FakeRunner::new(vec![])).resolve_tracks(
            &[],
            &request,
            &CancelToken::new(),
            &mut progress,
            &mut on_track,
        );
        assert!(none.is_empty());
    }

    #[test]
    fn resolve_and_store_persists_results_and_cache() {
        let dir = tempfile::TempDir::new().unwrap();
        let repository = JsonTrackRepository::new(Some(dir.path().into()), None);
        repository
            .save_tracks("u", &[track("A", "1"), track("B", "2")])
            .unwrap();
        let runner = FakeRunner::new(vec![("ytsearch1:A 1", hit("https://y/1"))]);
        let mut journaled = Vec::new();
        let merged = resolver(runner)
            .resolve_and_store_tracks(
                "u",
                &repository,
                &LookupRequest {
                    concurrency: 2,
                    ..LookupRequest::default()
                },
                &CancelToken::new(),
                &mut |_, _| {},
                &mut |update| {
                    if update.artist == "A" {
                        journaled.push(repository.load_tracks("u").unwrap()[0].status);
                    }
                },
            )
            .unwrap();
        // Only final results are journaled, never the transient `Searching`.
        assert_eq!(journaled, vec![TrackStatus::Fetched, TrackStatus::Queued]);
        assert_eq!(merged[0].status, TrackStatus::Queued);
        assert_eq!(merged[1].status, TrackStatus::NotFound);
        assert_eq!(repository.load_lookup_cache().unwrap().len(), 2);
        assert_eq!(repository.load_tracks("u").unwrap(), merged);
    }

    #[test]
    fn resolve_and_store_reports_storage_errors() {
        let dir = tempfile::TempDir::new().unwrap();
        let repository = JsonTrackRepository::new(Some(dir.path().into()), None);
        repository.save_tracks("u", &[track("A", "1")]).unwrap();
        let journal = repository.user_updates_path("u").unwrap();
        std::fs::create_dir_all(&journal).unwrap();
        let mut progress = |_: u8, _: String| {};
        let mut reported = Vec::new();
        let mut on_track = |track: &Track| reported.push(track.status);
        let result = resolver(FakeRunner::new(vec![("ytsearch1:A 1", hit("u"))]))
            .resolve_and_store_tracks(
                "u",
                &repository,
                &LookupRequest::default(),
                &CancelToken::new(),
                &mut progress,
                &mut on_track,
            );
        assert!(result.is_err());

        // The library loads, but journaling a result fails mid-run.
        std::fs::remove_dir(&journal).unwrap();
        let mut runner = Arc::try_unwrap(FakeRunner::new(vec![("ytsearch1:A 1", hit("u"))]))
            .ok()
            .unwrap();
        let blocked = journal.clone();
        runner.on_call = Box::new(move |_| std::fs::create_dir_all(&blocked).unwrap());
        log::set_max_level(log::LevelFilter::Trace);
        let error = resolver(Arc::new(runner))
            .resolve_and_store_tracks(
                "u",
                &repository,
                &LookupRequest::default(),
                &CancelToken::new(),
                &mut progress,
                &mut on_track,
            )
            .unwrap_err();
        assert!(error.to_string().starts_with("Could not write"), "{error}");
        // The result still reaches the caller although it was not journaled.
        assert_eq!(reported.last(), Some(&TrackStatus::Queued));
    }

    #[test]
    fn library_deleted_during_lookup_is_restored_from_results() {
        let dir = tempfile::TempDir::new().unwrap();
        let repository = JsonTrackRepository::new(Some(dir.path().into()), None);
        repository.save_tracks("u", &[track("A", "1")]).unwrap();
        let merged = resolver(FakeRunner::new(vec![("ytsearch1:A 1", hit("https://y/1"))]))
            .resolve_and_store_tracks(
                "u",
                &repository,
                &LookupRequest::default(),
                &CancelToken::new(),
                &mut |_, _| {},
                &mut |track| {
                    if track.status == TrackStatus::Queued {
                        repository.delete_tracks("u").unwrap();
                    }
                },
            )
            .unwrap();
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].youtube_url.as_deref(), Some("https://y/1"));
        assert_eq!(repository.load_tracks("u").unwrap(), merged);
    }

    #[test]
    fn cancelled_search_does_not_run_yt_dlp() {
        let runner = FakeRunner::new(vec![]);
        let cancel = CancelToken::new();
        cancel.cancel();
        let result = resolver(runner.clone()).search_first_result("A 1", &cancel, "key");
        assert!(matches!(result, Err(SearchError::Cancelled)));
        assert!(runner.calls.lock().unwrap().is_empty());
    }
}
