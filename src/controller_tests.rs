// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Marcel Petrick <mail@marcelpetrick.it>

//! Workflow tests of [`AppController`] with scripted Last.fm, yt-dlp and audio.

use super::*;
use crate::app_credentials::credentials_from;
use crate::http::{HttpError, HttpResponse};
use crate::lastfm::RetryPolicy;
use crate::playback::tests::FakeBackend;
use crate::work::{CommandError, CommandOutput};
use serde_json::json;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

type Route = Box<dyn Fn(&str, &[(&str, &str)]) -> Result<HttpResponse, HttpError> + Send + Sync>;

struct RouteHttp {
    route: Route,
    log: Mutex<Vec<String>>,
}

impl HttpClient for RouteHttp {
    fn get(&self, url: &str, query: &[(&str, &str)]) -> Result<HttpResponse, HttpError> {
        let method = query
            .iter()
            .find(|(k, _)| *k == "method")
            .map_or(url.to_owned(), |(_, v)| (*v).to_owned());
        self.log.lock().unwrap().push(method);
        (self.route)(url, query)
    }

    fn post_form(&self, url: &str, form: &[(&str, &str)]) -> Result<HttpResponse, HttpError> {
        self.get(url, form)
    }
}

fn json_reply(value: &Value) -> Result<HttpResponse, HttpError> {
    Ok(HttpResponse {
        status: 200,
        body: value.to_string().into_bytes(),
    })
}

fn loved_page(tracks: &[(&str, &str)], page: u32, pages: u32, total: usize) -> Value {
    let items: Vec<Value> = tracks
        .iter()
        .map(|(artist, title)| json!({"name": title, "artist": {"name": artist}, "date": {"uts": "1700000000"}}))
        .collect();
    json!({"lovedtracks": {"track": items, "@attr": {"page": page.to_string(), "totalPages": pages.to_string(), "total": total.to_string()}}})
}

/// Default Last.fm: user "me" loves A-1 and B-2 on two pages.
fn lastfm_route() -> Route {
    Box::new(|url, query| {
        let get = |key: &str| {
            query
                .iter()
                .find(|(k, _)| *k == key)
                .map(|(_, v)| (*v).to_owned())
        };
        match get("method").as_deref() {
            Some("user.getLovedTracks") => match get("page").as_deref() {
                Some("2") => json_reply(&loved_page(&[("B", "2")], 2, 2, 2)),
                _ => json_reply(&loved_page(&[("A", "1")], 1, 2, 2)),
            },
            Some("artist.getInfo") => {
                json_reply(&json!({"artist": {"url": "https://www.last.fm/music/A", "image": []}}))
            }
            Some("user.getInfo") => json_reply(&json!({"user": {"name": "me"}})),
            Some("auth.getToken") => json_reply(&json!({"token": "tok"})),
            Some("auth.getSession") => json_reply(&json!({"session": {"key": "sk", "name": "me"}})),
            Some("track.unlove" | "track.scrobble" | "track.updateNowPlaying") => {
                json_reply(&json!({}))
            }
            _ if url.contains("last.fm/music") => Ok(HttpResponse {
                status: 404,
                body: Vec::new(),
            }),
            _ => Err(HttpError(format!("unexpected request {url}"))),
        }
    })
}

/// yt-dlp/ffprobe fake: searches hit for every query except "missing"; downloads
/// create the output file unless the URL contains "fail".
struct ScriptRunner {
    calls: Mutex<Vec<Vec<String>>>,
    block_downloads: Arc<AtomicBool>,
}

impl CommandRunner for ScriptRunner {
    fn run(
        &self,
        command: &[String],
        cancel: &CancelToken,
        _timeout: Duration,
    ) -> Result<CommandOutput, CommandError> {
        self.calls.lock().unwrap().push(command.to_vec());
        let last = command.last().cloned().unwrap_or_default();
        if command[0] == "ffprobe" {
            return Ok(CommandOutput {
                status: 0,
                stdout: "{\"format\": {\"format_name\": \"webm\", \"bit_rate\": \"128000\"}}"
                    .into(),
                stderr: String::new(),
            });
        }
        if let Some(query) = last.strip_prefix("ytsearch1:") {
            if query.contains("missing") {
                return Ok(CommandOutput {
                    status: 1,
                    stdout: String::new(),
                    stderr: "ERROR: no results".into(),
                });
            }
            let id = query.replace(' ', "_");
            return Ok(CommandOutput {
                status: 0,
                stdout: format!("{{\"entries\": [{{\"id\": \"{id}\"}}]}}"),
                stderr: String::new(),
            });
        }
        while self.block_downloads.load(Ordering::SeqCst) {
            if cancel.is_cancelled() {
                return Err(CommandError::Cancelled);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        if last.contains("fail") {
            return Ok(CommandOutput {
                status: 1,
                stdout: String::new(),
                stderr: "ERROR: HTTP 403".into(),
            });
        }
        let position = command
            .iter()
            .position(|part| part == "--output")
            .expect("download has --output");
        std::fs::write(command[position + 1].replace("%(ext)s", "webm"), b"audio").unwrap();
        Ok(CommandOutput::default())
    }
}

#[derive(Default)]
struct FakeDesktop {
    opened: Arc<Mutex<Vec<String>>>,
    fail: bool,
}

impl Desktop for FakeDesktop {
    fn open_artist_page(&self, url: &str) -> bool {
        self.opened.lock().unwrap().push(format!("artist {url}"));
        !self.fail
    }
    fn open_url(&self, url: &str) -> bool {
        self.opened.lock().unwrap().push(format!("url {url}"));
        !self.fail
    }
    fn open_folder(&self, path: &Path) -> bool {
        self.opened
            .lock()
            .unwrap()
            .push(format!("folder {}", path.display()));
        !self.fail
    }
}

struct Harness {
    controller: AppController,
    dir: tempfile::TempDir,
    http: Arc<RouteHttp>,
    runner: Arc<ScriptRunner>,
    playback_log: Arc<Mutex<Vec<String>>>,
    playback_events: Arc<Mutex<Vec<PlaybackEvent>>>,
    position: Arc<AtomicU64>,
    opened: Arc<Mutex<Vec<String>>>,
    _guard: LanguageGuard,
}

thread_local! {
    static HOLDS_LANGUAGE_LOCK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Holds the global language lock once per thread, so one test can build
/// several harnesses without deadlocking on the non-reentrant mutex.
struct LanguageGuard(Option<std::sync::MutexGuard<'static, ()>>);

impl LanguageGuard {
    fn acquire() -> Self {
        if HOLDS_LANGUAGE_LOCK.with(std::cell::Cell::get) {
            return Self(None);
        }
        let guard = crate::i18n::LANGUAGE_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        HOLDS_LANGUAGE_LOCK.with(|held| held.set(true));
        crate::i18n::set_language("en");
        Self(Some(guard))
    }
}

impl Drop for LanguageGuard {
    fn drop(&mut self) {
        if self.0.is_some() {
            HOLDS_LANGUAGE_LOCK.with(|held| held.set(false));
        }
    }
}

/// Seeds the repository and settings before the controller starts.
type Prepare = Box<dyn Fn(&JsonTrackRepository, &AppSettings)>;

struct Options {
    route: Route,
    credentials: LastFmApiCredentials,
    desktop_fails: bool,
    username: &'static str,
    prepare: Prepare,
    fail_play: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            route: lastfm_route(),
            credentials: credentials_from(|_| None),
            desktop_fails: false,
            username: "",
            prepare: Box::new(|_, _| {}),
            fail_play: false,
        }
    }
}

fn harness(options: Options) -> Harness {
    let guard = LanguageGuard::acquire();
    // No logger is installed; this only makes the log macros evaluate their
    // arguments, so a malformed log statement fails the tests.
    log::set_max_level(log::LevelFilter::Trace);
    let dir = tempfile::TempDir::new().unwrap();
    let repository = Arc::new(JsonTrackRepository::new(
        Some(dir.path().join("data")),
        None,
    ));
    let settings = Arc::new(AppSettings::open(Some(dir.path().join("settings.conf"))));
    (options.prepare)(&repository, &settings);
    let http = Arc::new(RouteHttp {
        route: options.route,
        log: Mutex::new(Vec::new()),
    });
    let lastfm = Arc::new(
        LastFmClient::new(http.clone())
            .with_urls("https://api.test/", "https://www.last.fm")
            .with_timing(
                RetryPolicy {
                    attempts: 1,
                    delay: Duration::ZERO,
                },
                Duration::ZERO,
            ),
    );
    let runner = Arc::new(ScriptRunner {
        calls: Mutex::new(Vec::new()),
        block_downloads: Arc::new(AtomicBool::new(false)),
    });
    let backend = FakeBackend {
        duration: 30_000,
        fail_play: options.fail_play,
        ..FakeBackend::default()
    };
    let (playback_log, playback_events, position) = (
        Arc::clone(&backend.log),
        Arc::clone(&backend.events),
        Arc::clone(&backend.position),
    );
    let desktop = FakeDesktop {
        fail: options.desktop_fails,
        ..FakeDesktop::default()
    };
    let opened = Arc::clone(&desktop.opened);
    let services = Services {
        repository,
        settings,
        http: http.clone(),
        lastfm,
        runner: runner.clone(),
        playback: PlaybackService::new(Box::new(backend)),
        desktop: Box::new(desktop),
        dependency_checker: Box::new(|| {
            crate::dependencies::check_external_dependencies(&["yt-dlp"], |_| Some("/x".into()))
        }),
        credentials: options.credentials,
        download_sleeper: Some(Arc::new(|_| {})),
        artist_images_enabled: true,
    };
    let mut ui = UiState::new();
    options.username.clone_into(&mut ui.username);
    let mut controller = AppController::new(services, ui);
    controller.set_chooser(Box::new(|len| len - 1));
    Harness {
        controller,
        dir,
        http,
        runner,
        playback_log,
        playback_events,
        position,
        opened,
        _guard: guard,
    }
}

impl Harness {
    fn settle(&mut self) {
        assert!(
            self.controller
                .tick_until(Duration::from_secs(10), |c| !c.is_busy()),
            "controller did not settle: {:?}",
            self.feedback()
        );
        self.controller.tick();
    }

    fn feedback(&self) -> Vec<String> {
        self.controller
            .ui
            .feedback
            .iter()
            .map(|line| line.text[10..].to_owned())
            .collect()
    }

    fn has_feedback(&self, text: &str) -> bool {
        self.feedback().iter().any(|line| line.contains(text))
    }

    fn statuses(&self) -> Vec<(String, TrackStatus)> {
        let mut all: Vec<(String, TrackStatus)> = self
            .controller
            .ui
            .library
            .tracks()
            .iter()
            .map(|t| (t.artist.clone(), t.status))
            .collect();
        all.sort_by(|left, right| left.0.cmp(&right.0));
        all
    }

    fn repo(&self) -> &JsonTrackRepository {
        &self.controller.services.repository
    }

    fn enter(&mut self, username: &str) {
        self.controller.username_edited(username);
        self.controller.load_cached_tracks_for_entered_username();
    }

    fn connect(&mut self) {
        self.controller
            .services
            .repository
            .save_credentials(
                &serde_json::from_value(json!({"username": "me", "session_key": "sk"})).unwrap(),
            )
            .unwrap();
        self.controller.init_scrobbling();
        self.settle();
    }
}

fn downloaded_track(dir: &Path, artist: &str) -> Track {
    let path = dir.join(format!("{artist}.webm"));
    std::fs::write(&path, b"x").unwrap();
    Track {
        local_path: Some(path.to_string_lossy().into_owned()),
        youtube_url: Some("https://y".into()),
        status: TrackStatus::Downloaded,
        ..Track::new(artist, "t").unwrap()
    }
}

#[test]
fn fetch_runs_the_whole_pipeline() {
    let mut h = harness(Options::default());
    h.controller.start();
    assert!(h.controller.ui.dependency_ok);
    h.enter("me");
    h.controller.fetch_loved_tracks();
    assert!(!h.controller.ui.fetch_enabled);
    h.settle();
    assert_eq!(
        h.statuses(),
        vec![
            ("A".into(), TrackStatus::Downloaded),
            ("B".into(), TrackStatus::Downloaded)
        ]
    );
    assert!(h.has_feedback("Starting fresh Last.fm fetch for me; 2 tracks expected."));
    assert!(h.has_feedback("Fetch progress for me: 1 tracks are visible now."));
    assert!(h.has_feedback("Starting automatic YouTube lookup"));
    assert!(h.has_feedback("Fetched and stored 2 tracks for me."));
    assert!(h.has_feedback("Resolved YouTube URLs for 2/2 tracks; 0 were not found."));
    assert!(h.has_feedback("Download run for me finished: 2/2 tracks downloaded, 0 failed."));
    assert!(h.has_feedback("All background work is finished; controls are enabled again."));
    assert!(h.controller.ui.fetch_enabled);
    assert_eq!(h.controller.ui.stages[0].value, 100);
    assert_eq!(h.repo().load_tracks("me").unwrap().len(), 2);
    assert_eq!(h.repo().load_download_cache().unwrap().len(), 2);
    assert!(!h.controller.ui.youtube_active);
    let track = &h.controller.ui.library.tracks()[0];
    assert_eq!(track.loved_at.as_deref(), Some("20231114-221320"));
    assert_eq!(track.bitrate_kbps, Some(128));
}

#[test]
fn matching_cache_skips_pagination_and_offline_uses_cache() {
    let mut h = harness(Options {
        prepare: Box::new(|repository, _| {
            repository
                .save_tracks(
                    "me",
                    &[Track::new("A", "1").unwrap(), Track::new("B", "2").unwrap()],
                )
                .unwrap()
        }),
        ..Options::default()
    });
    h.enter("me");
    assert!(h.has_feedback("Loaded 2 cached tracks for me; skipped Last.fm fetch."));
    h.controller.fetch_loved_tracks();
    h.settle();
    assert!(h.has_feedback("cached track count matches"));
    let pages = h
        .http
        .log
        .lock()
        .unwrap()
        .iter()
        .filter(|m| *m == "user.getLovedTracks")
        .count();
    assert_eq!(pages, 1);

    let mut offline = harness(Options {
        route: Box::new(|_, _| Err(HttpError("offline".into()))),
        prepare: Box::new(|repository, _| {
            repository
                .save_tracks("me", &[Track::new("A", "1").unwrap()])
                .unwrap()
        }),
        ..Options::default()
    });
    offline.controller.username_edited("me");
    offline.controller.fetch_loved_tracks();
    offline.settle();
    assert!(
        offline.has_feedback(
            "Could not verify Last.fm loved-track count for me; using 1 cached tracks"
        )
    );
    assert_eq!(offline.controller.ui.library.tracks().len(), 1);

    let mut nothing = harness(Options {
        route: Box::new(|_, _| Err(HttpError("offline".into()))),
        ..Options::default()
    });
    nothing.controller.username_edited("me");
    nothing.controller.fetch_loved_tracks();
    nothing.settle();
    assert!(nothing.has_feedback("Could not reach Last.fm for me"));
    assert!(nothing.controller.ui.fetch_enabled);
}

#[test]
fn count_mismatch_or_unknown_count_fetches_fresh() {
    let mut h = harness(Options {
        prepare: Box::new(|repository, _| {
            repository
                .save_tracks("me", &[Track::new("A", "1").unwrap()])
                .unwrap()
        }),
        ..Options::default()
    });
    h.controller.username_edited("me");
    h.controller.fetch_loved_tracks();
    h.settle();
    assert!(h.has_feedback("but the cache has 1; fetching fresh data."));
    assert_eq!(h.controller.ui.library.tracks().len(), 2);

    let mut unknown = harness(Options {
        route: Box::new(|_, _| {
            json_reply(&json!({"lovedtracks": {"track": [{"name": "1", "artist": "A"}]}}))
        }),
        prepare: Box::new(|repository, _| {
            repository
                .save_tracks("me", &[Track::new("A", "1").unwrap()])
                .unwrap()
        }),
        ..Options::default()
    });
    unknown.controller.username_edited("me");
    unknown.controller.fetch_loved_tracks();
    unknown.settle();
    assert!(unknown.has_feedback("Could not read Last.fm loved-track count for me"));
    assert!(unknown.has_feedback("Starting fresh Last.fm fetch for me."));
}

#[test]
fn fetch_requires_username_and_rejects_duplicates() {
    let mut h = harness(Options::default());
    h.controller.fetch_loved_tracks();
    assert!(h.has_feedback("Enter a Last.fm username before fetching tracks."));
    h.controller.username_edited("me");
    h.controller.fetch_loved_tracks();
    h.controller.fetch_loved_tracks();
    assert!(h.has_feedback("Background work is already running for me."));
    h.controller.stop_fetch();
    assert!(h.has_feedback("Stopping fetch."));
    h.settle();
    assert!(h.controller.ui.library.tracks().is_empty());
}

#[test]
fn fetch_errors_mark_only_discovery() {
    let mut h = harness(Options {
        route: Box::new(|_, query| {
            if query.iter().any(|(k, v)| *k == "page" && *v == "1")
                && query.iter().any(|(k, _)| *k == "limit")
            {
                static FIRST: AtomicBool = AtomicBool::new(true);
                if FIRST.swap(false, Ordering::SeqCst) {
                    return json_reply(&loved_page(&[], 1, 3, 9));
                }
            }
            json_reply(&json!({"error": 6, "message": "User not found"}))
        }),
        ..Options::default()
    });
    h.controller.username_edited("ghost");
    h.controller.fetch_loved_tracks();
    h.settle();
    assert!(
        h.feedback()
            .iter()
            .any(|line| line.contains("Last.fm API error: User not found"))
    );
    assert_eq!(h.controller.ui.stages[0].label, "Failed");
    assert!(h.controller.ui.error_indicator.is_some());
}

#[test]
fn pause_resume_and_stop_fetch() {
    let mut h = harness(Options::default());
    h.controller.toggle_fetch_pause();
    h.controller.stop_fetch();
    h.controller.username_edited("me");
    h.controller.fetch_loved_tracks();
    assert!(
        h.controller
            .tick_until(Duration::from_secs(5), |c| c.active_fetch.is_some())
    );
    h.controller.toggle_fetch_pause();
    assert!(h.controller.ui.fetch_paused);
    h.controller.toggle_fetch_pause();
    assert!(h.has_feedback("Fetch paused.") && h.has_feedback("Fetch resumed."));
    h.controller.toggle_fetch_pause();
    h.controller.stop_fetch();
    h.settle();
    assert!(
        h.feedback()
            .iter()
            .any(|l| l.contains("Stopped fetch for me after") || l.contains("Fetched and stored"))
    );
}

#[test]
fn username_change_cancels_and_isolates_old_work() {
    let mut h = harness(Options::default());
    h.runner.block_downloads.store(true, Ordering::SeqCst);
    h.controller.username_edited("me");
    h.controller.fetch_loved_tracks();
    assert!(h.controller.tick_until(Duration::from_secs(10), |c| {
        c.has_active_kind(WorkerKind::Download, "me")
    }));
    h.controller.username_edited("other");
    assert!(h.has_feedback("Stopping background work for me; completed items remain saved."));
    assert!(h.controller.ui.library.tracks().is_empty());
    assert_eq!(h.controller.ui.stages[1].label, "Idle");
    h.runner.block_downloads.store(false, Ordering::SeqCst);
    h.settle();
    assert!(
        h.controller.ui.library.tracks().is_empty(),
        "late results must not reach the new user"
    );
    h.controller.username_edited("other");
    h.controller.username_edited("");
    assert!(!h.controller.load_cached_tracks_for_entered_username());
}

#[test]
fn stop_and_resume_youtube_work() {
    let mut h = harness(Options::default());
    h.runner.block_downloads.store(true, Ordering::SeqCst);
    h.controller.username_edited("me");
    h.controller.fetch_loved_tracks();
    assert!(h.controller.tick_until(Duration::from_secs(10), |c| {
        c.has_active_kind(WorkerKind::Download, "me")
    }));
    assert!(h.controller.ui.youtube_active);
    h.controller.youtube_button();
    assert!(h.controller.ui.youtube_stopping);
    h.settle();
    assert!(h.has_feedback("YouTube work stopped; completed items remain saved."));
    assert!(h.controller.ui.youtube_stopped);
    assert_eq!(h.controller.ui.youtube_button_text(), "Resume YouTube");
    h.runner.block_downloads.store(false, Ordering::SeqCst);
    h.controller.youtube_button();
    assert!(h.has_feedback("Resuming YouTube work."));
    h.settle();
    assert!(
        h.statuses()
            .iter()
            .all(|(_, status)| *status == TrackStatus::Downloaded)
    );
    h.controller.stop_youtube_work();
    h.settle();
    h.controller.resume_youtube_work();
    assert!(h.has_feedback("No YouTube work remains to resume."));
    h.controller.youtube_button();
}

#[test]
fn not_found_failed_and_retry_paths() {
    let mut h = harness(Options {
        route: Box::new(|url, query| {
            if query
                .iter()
                .any(|(k, v)| *k == "method" && *v == "user.getLovedTracks")
            {
                return json_reply(&loved_page(
                    &[("missing", "missing"), ("C", "fail")],
                    1,
                    1,
                    2,
                ));
            }
            lastfm_route()(url, query)
        }),
        ..Options::default()
    });
    h.controller.username_edited("me");
    h.controller.fetch_loved_tracks();
    h.settle();
    let tracks = h.repo().load_tracks("me").unwrap();
    let missing = tracks
        .iter()
        .find(|t| t.artist == "missing")
        .unwrap()
        .clone();
    assert_eq!(missing.status, TrackStatus::NotFound);
    let failed = tracks.iter().find(|t| t.artist == "C").unwrap().clone();
    assert_eq!(failed.status, TrackStatus::Failed);
    assert_eq!(failed.download_attempts, 3);
    assert!(h.has_feedback("Resolved YouTube URLs for 1/2 tracks; 1 were not found."));
    h.controller.select(Some(&failed.cache_key()));
    h.controller.retry_selected();
    assert!(h.has_feedback("Retrying download for C - fail."));
    h.settle();
    let searches = |h: &Harness| {
        h.runner
            .calls
            .lock()
            .unwrap()
            .iter()
            .filter(|call| {
                call.iter()
                    .any(|arg| arg.contains("ytsearch") && arg.contains("missing"))
            })
            .count()
    };
    // Exhaust the lookup budget, as after three runs without a hit.
    let exhausted = Track {
        lookup_attempts: 3,
        ..missing.clone()
    };
    h.repo()
        .save_lookup_cache(std::slice::from_ref(&exhausted))
        .unwrap();
    let mut saved = h.repo().load_tracks("me").unwrap();
    for track in &mut saved {
        if track.cache_key() == exhausted.cache_key() {
            *track = exhausted.clone();
        }
    }
    h.repo().save_tracks("me", &saved).unwrap();
    let before = searches(&h);
    h.controller.retry_track(&missing.cache_key());
    assert!(h.has_feedback("Retrying YouTube check for missing - missing."));
    h.settle();
    assert!(
        searches(&h) > before,
        "a manual retry of an exhausted Not found track must search again"
    );
    assert!(h.has_feedback("No queued tracks are ready for download."));
    assert_eq!(
        h.repo()
            .load_tracks("me")
            .unwrap()
            .iter()
            .find(|t| t.artist == "missing")
            .unwrap()
            .status,
        TrackStatus::NotFound
    );
    h.controller.retry_track("nope");
    h.controller.select(None);
    h.controller.retry_selected();
    h.controller.username_edited("");
    h.controller.retry_track("x");
    assert!(h.has_feedback("Enter a Last.fm username before retrying a track."));
}

#[test]
fn startup_rechecks_stuck_tracks() {
    let mut h = harness(Options {
        username: "me",
        prepare: Box::new(|repository, _| {
            let missing = Track::new("A", "1")
                .unwrap()
                .with_status(TrackStatus::NotFound, None);
            let failed = Track {
                youtube_url: Some("https://y/b".into()),
                ..Track::new("B", "2")
                    .unwrap()
                    .with_status(TrackStatus::Failed, Some("x".into()))
            };
            repository
                .save_lookup_cache(std::slice::from_ref(&missing))
                .unwrap();
            repository.save_tracks("me", &[missing, failed]).unwrap();
        }),
        ..Options::default()
    });
    h.controller.start();
    assert!(h.has_feedback("Re-checking 1 not-found and 1 failed tracks from the last run."));
    h.controller.commit_workflow_username("me");
    h.settle();
    assert!(
        h.repo()
            .load_lookup_cache()
            .unwrap()
            .values()
            .all(|t| t.status != TrackStatus::NotFound)
    );

    let mut downloads_only = harness(Options {
        username: "me",
        prepare: Box::new(|repository, _| {
            let failed = Track {
                youtube_url: Some("https://y/b".into()),
                ..Track::new("B", "2")
                    .unwrap()
                    .with_status(TrackStatus::Failed, None)
            };
            repository.save_tracks("me", &[failed]).unwrap();
        }),
        ..Options::default()
    });
    downloads_only.controller.start();
    assert!(downloads_only.has_feedback("Starting downloads for me"));
    downloads_only.settle();
}

#[test]
fn playback_controls_and_continuation() {
    let mut h = harness(Options::default());
    let dir = h.dir.path().to_path_buf();
    h.controller.username_edited("me");
    h.controller.commit_workflow_username("me");
    h.controller.ui.set_tracks(vec![
        downloaded_track(&dir, "A"),
        downloaded_track(&dir, "B"),
        Track::new("C", "t").unwrap(),
    ]);
    h.controller.stop_playback();
    h.controller.play_next_track();
    assert!(h.has_feedback("No track is currently playing."));
    h.controller.pause_playback();
    h.controller.seek_playback(5);
    h.controller.play_selected_track();
    assert!(
        h.has_feedback("Playing B - t."),
        "first downloaded in display order (Artist descending)"
    );
    assert!(h.controller.ui.playback_active);
    h.controller.pause_playback();
    assert!(h.controller.ui.playback_paused);
    h.controller.play_selected_track();
    assert!(h.has_feedback("Playback resumed."));
    h.controller.seek_playback(12_000);
    assert!(h.has_feedback("Seeked playback to 12 seconds."));
    h.controller.set_volume(40);
    h.controller.set_muted(true);
    h.controller.set_randomize(false);
    h.controller.play_next_track();
    assert!(h.has_feedback("Continuing with next track: A - t."));
    h.playback_events
        .lock()
        .unwrap()
        .push(PlaybackEvent::Finished);
    h.controller.tick();
    assert!(h.has_feedback("Finished playback for A - t."));
    // Display order wraps from A to C, which is not downloaded yet: it is prepared.
    assert!(h.has_feedback("Preparing C - t for playback."));
    h.controller.set_randomize(true);
    h.controller.play_selected_track();
    h.settle();
    h.controller.stop_playback();
    assert!(h.has_feedback("Playback stopped."));
    assert_eq!(h.controller.ui.now_playing, None);
    let log = h.playback_log.lock().unwrap().clone();
    assert!(log.contains(&"volume 40".to_owned()) && log.contains(&"muted true".to_owned()));
    h.settle();
}

#[test]
fn failed_bulk_download_does_not_block_later_downloads() {
    let mut h = harness(Options::default());
    h.controller.username_edited("me");
    h.controller.commit_workflow_username("me");
    h.settle();
    let path = h.repo().user_tracks_path("me").unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, b"{ not json").unwrap();
    h.controller.download_tracks("me", None, None);
    assert!(h.controller.download_worker_active);
    h.settle();
    assert!(
        !h.controller.download_worker_active,
        "the failed worker must release the bulk-download flag"
    );
    h.settle();
}

#[test]
fn undecodable_track_stops_instead_of_continuing() {
    let mut h = harness(Options::default());
    let dir = h.dir.path().to_path_buf();
    h.controller.username_edited("me");
    h.controller.commit_workflow_username("me");
    h.controller.ui.set_tracks(vec![
        downloaded_track(&dir, "A"),
        downloaded_track(&dir, "B"),
    ]);
    h.controller.set_randomize(false);
    h.controller.play_selected_track();
    assert!(h.controller.ui.playback_active);
    h.playback_events
        .lock()
        .unwrap()
        .push(PlaybackEvent::Failed(
            "Could not decode audio file: x".into(),
        ));
    h.controller.tick();
    assert!(h.has_feedback("Could not decode audio file: x"));
    assert!(!h.has_feedback("Continuing with"));
    assert_eq!(h.controller.ui.now_playing, None);
    assert!(!h.controller.ui.playback_active);
    // A stale failure after stopping changes nothing.
    h.playback_events
        .lock()
        .unwrap()
        .push(PlaybackEvent::Failed("late".into()));
    h.controller.tick();
    assert!(!h.has_feedback("late"));
    h.settle();
}

#[test]
fn playing_an_unavailable_track_prepares_it_first() {
    let mut h = harness(Options::default());
    h.controller.username_edited("me");
    h.controller.commit_workflow_username("me");
    let fresh = Track::new("Z", "song").unwrap();
    h.repo()
        .save_tracks("me", std::slice::from_ref(&fresh))
        .unwrap();
    h.controller.ui.set_tracks(vec![fresh.clone()]);
    h.controller.select(Some(&fresh.cache_key()));
    h.controller.play_selected_track();
    assert!(h.has_feedback("Preparing Z - song for playback."));
    h.settle();
    assert!(h.has_feedback("Playing Z - song."));
    assert_eq!(
        h.controller
            .ui
            .now_playing
            .as_ref()
            .map(|t| t.artist.as_str()),
        Some("Z")
    );

    let mut nobody = harness(Options::default());
    nobody.controller.ui.set_tracks(vec![fresh.clone()]);
    nobody.controller.select(Some(&fresh.cache_key()));
    nobody.controller.play_selected_track();
    assert!(nobody.has_feedback("Enter a Last.fm username before preparing playback."));
    let mut empty = harness(Options::default());
    empty.controller.play_selected_track();
    assert!(empty.has_feedback("Select a downloaded track before playing."));
    empty.controller.set_randomize(true);
    empty.controller.play_selected_track();
}

#[test]
fn queued_track_with_url_prepares_by_download() {
    let mut h = harness(Options::default());
    h.controller.username_edited("me");
    h.controller.commit_workflow_username("me");
    let queued = Track {
        youtube_url: Some("https://y/q".into()),
        ..Track::new("Q", "q")
            .unwrap()
            .with_status(TrackStatus::Queued, None)
    };
    h.repo()
        .save_tracks("me", std::slice::from_ref(&queued))
        .unwrap();
    h.controller.ui.set_tracks(vec![queued.clone()]);
    h.controller.select(Some(&queued.cache_key()));
    h.controller.play_selected_track();
    assert!(h.has_feedback("Starting priority download for selected track."));
    h.settle();
    assert!(h.has_feedback("Playing Q - q."));
}

#[test]
fn scrobbling_now_playing_threshold_and_artist_image() {
    let mut h = harness(Options::default());
    h.connect();
    assert!(h.has_feedback("Connected Last.fm scrobbling as me."));
    let dir = h.dir.path().to_path_buf();
    h.controller
        .ui
        .set_tracks(vec![downloaded_track(&dir, "A")]);
    h.controller.play_selected_track();
    assert!(h.has_feedback("Updating Last.fm now-playing for A - t."));
    h.position.store(5_000, Ordering::SeqCst);
    h.controller.tick();
    assert!(!h.has_feedback("Submitting Last.fm scrobble"));
    h.position.store(10_000, Ordering::SeqCst);
    h.controller.tick();
    assert!(h.has_feedback("Submitting Last.fm scrobble for A - t."));
    h.settle();
    assert_eq!(
        h.controller.ui.artist_page_url.as_deref(),
        Some("https://www.last.fm/music/A")
    );
    h.controller.open_artist_page();
    h.controller.stop_playback();
    h.controller.play_selected_track();
    h.settle();
    let log = h.http.log.lock().unwrap().clone();
    assert!(
        log.contains(&"track.scrobble".to_owned())
            && log.contains(&"track.updateNowPlaying".to_owned())
    );
    assert_eq!(
        log.iter().filter(|m| *m == "artist.getInfo").count(),
        1,
        "artist images are cached"
    );
    assert!(
        h.opened
            .lock()
            .unwrap()
            .iter()
            .any(|o| o == "artist https://www.last.fm/music/A")
    );
}

#[test]
fn unlove_rules_and_flow() {
    let mut h = harness(Options::default());
    assert!(!h.controller.unlove_availability().enabled);
    h.controller.unlove_track("x");
    assert!(h.controller.ui.error_indicator.is_some());
    h.connect();
    h.controller.username_edited("someone");
    h.controller.commit_workflow_username("someone");
    assert!(
        h.controller
            .unlove_availability()
            .reason
            .contains("Only your own loved tracks")
    );
    h.controller.username_edited("me");
    h.controller.commit_workflow_username("me");
    let track = Track::new("A", "1").unwrap();
    h.repo()
        .save_tracks("me", &[track.clone(), Track::new("B", "2").unwrap()])
        .unwrap();
    h.controller
        .ui
        .set_tracks(h.repo().load_tracks("me").unwrap());
    assert!(h.controller.unlove_availability().enabled);
    h.controller.unlove_track(&track.cache_key());
    assert!(
        h.controller
            .unlove_availability()
            .reason
            .contains("Another unlove")
    );
    h.settle();
    assert!(h.has_feedback("Unloved A - 1 on Last.fm."));
    assert_eq!(h.controller.ui.library.tracks().len(), 1);
    assert_eq!(h.repo().load_tracks("me").unwrap().len(), 1);
    h.controller.unlove_track("missing");
    h.controller.fetch_loved_tracks();
    assert!(
        h.controller
            .unlove_availability()
            .reason
            .contains("Wait until fetching")
    );
    h.settle();

    let mut failing = harness(Options {
        route: Box::new(|url, query| {
            if query.iter().any(|(_, v)| *v == "track.unlove") {
                return json_reply(&json!({"error": 6, "message": "nope"}));
            }
            lastfm_route()(url, query)
        }),
        ..Options::default()
    });
    failing.connect();
    failing.controller.username_edited("me");
    failing.controller.commit_workflow_username("me");
    failing
        .repo()
        .save_tracks("me", std::slice::from_ref(&track))
        .unwrap();
    failing.controller.unlove_track(&track.cache_key());
    failing.settle();
    assert!(failing.has_feedback("Could not unlove A - 1 on Last.fm"));
    assert_eq!(failing.repo().load_tracks("me").unwrap().len(), 1);
}

#[test]
fn preferences_authentication_flow() {
    let mut h = harness(Options::default());
    h.controller.start();
    h.controller.open_preferences();
    assert_eq!(h.controller.ui.auth.status, "🔴 Not connected");
    assert!(h.controller.ui.auth.can_authenticate);
    h.controller.authenticate();
    assert_eq!(
        h.controller.ui.auth.status,
        "Starting Last.fm authentication…"
    );
    h.settle();
    assert!(h.controller.ui.auth.can_confirm);
    assert!(
        h.opened
            .lock()
            .unwrap()
            .iter()
            .any(|o| o.starts_with("url https://www.last.fm/api/auth/"))
    );
    h.controller.confirm_authorization();
    h.settle();
    assert_eq!(h.controller.ui.auth.status, "🟢 Connected as me");
    h.controller.set_scrobbling_enabled(false);
    assert!(!h.controller.ui.auth.scrobbling_enabled);
    h.controller.set_cookies_browser("firefox");
    h.controller.set_download_concurrency(3);
    h.controller.set_keep_data_on_quit(true);
    h.controller.close_preferences();
    assert!(h.has_feedback("Saved Last.fm scrobbling preferences for me."));
    assert_eq!(h.repo().load_credentials()["session_key"], "sk");
    assert_eq!(h.controller.services.settings.download_concurrency(), 3);
    h.controller.disconnect_lastfm();
    assert_eq!(h.controller.ui.auth.status, "🔴 Not connected");
    h.controller.confirm_authorization();
    h.settle();
    assert!(
        h.controller
            .ui
            .auth
            .status
            .contains("Authorization not confirmed yet")
    );
    h.controller.authenticate();
    h.controller.close_preferences();
    h.settle();
}

#[test]
fn preferences_without_credentials_or_browser() {
    let mut h = harness(Options {
        credentials: credentials_from(|_| Some(String::new())),
        ..Options::default()
    });
    h.controller.start();
    assert!(
        h.has_feedback("Last.fm scrobbling is disabled because LASTFM_API_KEY/LASTFM_API_SECRET")
    );
    h.controller.open_preferences();
    assert!(
        h.controller
            .ui
            .auth
            .status
            .contains("API credentials not configured")
    );
    h.controller.authenticate();
    h.controller.confirm_authorization();
    h.controller.set_scrobbling_enabled(true);
    h.controller.close_preferences();
    assert!(h.has_feedback("Preferences closed; no Last.fm scrobbling service is active."));

    let mut no_browser = harness(Options {
        desktop_fails: true,
        ..Options::default()
    });
    no_browser.controller.start();
    no_browser.controller.authenticate();
    no_browser.settle();
    assert!(
        no_browser
            .controller
            .ui
            .auth
            .status
            .contains("Open this authorization link manually")
    );
    no_browser.controller.open_data_folder();
    assert!(
        no_browser
            .controller
            .ui
            .error_tooltip
            .starts_with("Could not open data folder")
    );
    no_browser.controller.ui.artist_page_url = Some("https://a".into());
    no_browser.controller.open_artist_page();
    assert!(
        no_browser
            .controller
            .ui
            .error_tooltip
            .contains("Could not open artist page")
    );

    let mut broken = harness(Options {
        route: Box::new(|_, _| json_reply(&json!({"error": 8, "message": "down"}))),
        ..Options::default()
    });
    broken.connect();
    assert!(broken.has_feedback("could not be verified"));
    broken.controller.authenticate();
    broken.settle();
    assert!(
        broken
            .controller
            .ui
            .auth
            .status
            .contains("Could not start authentication")
    );
}

#[test]
fn data_folder_table_and_shutdown() {
    let mut h = harness(Options::default());
    h.controller.open_data_folder();
    assert!(h.has_feedback("Opened data folder:"));
    h.controller.ui.set_tracks(vec![
        Track::new("a", "1").unwrap(),
        Track::new("b", "2").unwrap(),
    ]);
    h.controller.sort_by(Column::Title);
    h.controller.set_filter("b");
    assert_eq!(h.controller.ui.library.visible().len(), 1);
    assert!(format!("{:?}", h.controller).contains("AppController"));
    assert!(h.controller.scrobbling().is_none());
    assert_eq!(h.controller.limiter().limit(), 5);
    h.repo()
        .save_tracks("me", &[Track::new("a", "1").unwrap()])
        .unwrap();
    h.controller.services.settings.set_keep_data_on_quit(false);
    h.controller.ui.username = "me".into();
    h.controller.shutdown();
    assert!(h.repo().load_tracks("me").unwrap().is_empty());
    assert_eq!(h.controller.services.settings.last_username(), "me");
    assert!(h.runner.calls.lock().unwrap().is_empty());
}

#[test]
fn shutdown_cancels_running_work() {
    let mut h = harness(Options::default());
    h.runner.block_downloads.store(true, Ordering::SeqCst);
    h.controller.username_edited("me");
    h.controller.fetch_loved_tracks();
    assert!(h.controller.tick_until(Duration::from_secs(10), |c| {
        c.has_active_kind(WorkerKind::Download, "me")
    }));
    let started = Instant::now();
    h.controller.shutdown();
    assert!(started.elapsed() < SHUTDOWN_TIMEOUT);
    assert!(h.controller.threads.is_empty());
    assert_eq!(
        h.repo().load_tracks("me").unwrap().len(),
        2,
        "completed work stays saved"
    );
}

#[test]
fn candidate_helpers() {
    let fetched = Track::new("a", "b").unwrap();
    assert!(has_lookup_candidates(std::slice::from_ref(&fetched)));
    assert!(!has_download_candidates(std::slice::from_ref(&fetched)));
    let queued = Track {
        youtube_url: Some("u".into()),
        ..fetched.with_status(TrackStatus::Queued, None)
    };
    assert!(has_download_candidates(std::slice::from_ref(&queued)));
    assert!(!has_download_candidates(&[
        queued.with_status(TrackStatus::Failed, None)
    ]));
    assert!(!has_lookup_candidates(&[
        fetched.with_status(TrackStatus::Downloaded, None)
    ]));
    // Only the failure path is exercised: a real launch would open windows.
    assert!(!spawn_detached("/nonexistent/program", &[]));
}

#[test]
fn restored_username_is_the_committed_identity() {
    let mut h = harness(Options {
        username: "me",
        prepare: Box::new(|repository, _| {
            let missing = Track::new("A", "1")
                .unwrap()
                .with_status(TrackStatus::NotFound, None);
            repository.save_tracks("me", &[missing]).unwrap();
        }),
        ..Options::default()
    });
    assert_eq!(h.controller.workflow_username.as_deref(), Some("me"));
    h.controller.start();
    // Committing the same name keeps the generation, so the startup re-check stays visible.
    h.controller.load_cached_tracks_for_entered_username();
    h.settle();
    assert!(h.has_feedback("Track update from me: A - 1 is now Searching."));
}

fn ui_track(h: &Harness, artist: &str) -> Track {
    h.controller
        .ui
        .library
        .tracks()
        .iter()
        .find(|t| t.artist == artist)
        .cloned()
        .expect("a track by the requested artist")
}

fn not_found_elsewhere() -> Track {
    Track::new("Z", "9")
        .unwrap()
        .with_status(TrackStatus::NotFound, None)
}

fn lookup_cache_has(h: &Harness, track: &Track) -> bool {
    h.repo()
        .load_lookup_cache()
        .unwrap()
        .contains_key(&track.cache_key())
}

#[test]
fn recheck_resets_every_stuck_field_and_clears_not_found_cache() {
    let mut h = harness(Options {
        username: "me",
        prepare: Box::new(|repository, _| {
            let missing = Track {
                youtube_url: Some("https://y/a".into()),
                lookup_attempts: 3,
                ..Track::new("A", "1")
                    .unwrap()
                    .with_status(TrackStatus::NotFound, Some("gone".into()))
            };
            let failed = Track {
                youtube_url: Some("https://y/b".into()),
                lookup_attempts: 1,
                ..Track::new("B", "2")
                    .unwrap()
                    .with_status(TrackStatus::Failed, Some("403".into()))
            };
            let lookup_failed = Track::new("C", "3")
                .unwrap()
                .with_status(TrackStatus::LookupFailed, Some("boom".into()));
            repository
                .save_lookup_cache(&[not_found_elsewhere()])
                .unwrap();
            repository
                .save_tracks("me", &[missing, failed, lookup_failed])
                .unwrap();
        }),
        ..Options::default()
    });
    h.controller.start();
    // The UI shows the reset library before any worker result is applied.
    let a = ui_track(&h, "A");
    assert_eq!(
        (a.status, a.youtube_url, a.lookup_attempts, a.error),
        (TrackStatus::Fetched, None, 0, None)
    );
    let b = ui_track(&h, "B");
    assert_eq!(
        (
            b.status,
            b.youtube_url.as_deref(),
            b.lookup_attempts,
            b.error
        ),
        (TrackStatus::Queued, Some("https://y/b"), 1, None)
    );
    let c = ui_track(&h, "C");
    assert_eq!((c.status, c.error), (TrackStatus::Fetched, None));
    assert!(h.has_feedback("Re-checking 1 not-found and 2 failed tracks from the last run."));
    assert!(h.has_feedback("Starting YouTube lookup for me"));
    h.settle();
    assert!(
        !lookup_cache_has(&h, &not_found_elsewhere()),
        "not-found tracks in the library clear every cached Not found lookup"
    );
}

#[test]
fn recheck_of_failed_lookups_searches_without_clearing_not_found_cache() {
    let mut h = harness(Options {
        username: "me",
        prepare: Box::new(|repository, _| {
            repository
                .save_lookup_cache(&[not_found_elsewhere()])
                .unwrap();
            let lookup_failed = Track::new("C", "3")
                .unwrap()
                .with_status(TrackStatus::LookupFailed, None);
            repository.save_tracks("me", &[lookup_failed]).unwrap();
        }),
        ..Options::default()
    });
    h.controller.start();
    assert!(h.has_feedback("Re-checking 0 not-found and 1 failed tracks from the last run."));
    assert!(h.has_feedback("Starting YouTube lookup for me"));
    assert!(!h.has_feedback("Starting downloads for me"));
    h.settle();
    assert!(
        lookup_cache_has(&h, &not_found_elsewhere()),
        "without not-found tracks the cached Not found lookups stay"
    );
}

#[test]
fn recheck_of_failed_downloads_only_downloads() {
    let audio = tempfile::TempDir::new().unwrap();
    let audio_dir = audio.path().to_path_buf();
    let mut h = harness(Options {
        username: "me",
        prepare: Box::new(move |repository, _| {
            let failed = Track {
                youtube_url: Some("https://y/b".into()),
                ..Track::new("B", "2")
                    .unwrap()
                    .with_status(TrackStatus::Failed, None)
            };
            // A finished track without a URL is no lookup candidate.
            let done = Track {
                youtube_url: None,
                ..downloaded_track(&audio_dir, "D")
            };
            repository.save_tracks("me", &[failed, done]).unwrap();
        }),
        ..Options::default()
    });
    h.controller.start();
    assert!(h.has_feedback("Starting downloads for me"));
    assert!(!h.has_feedback("Starting YouTube lookup"));
    h.settle();
}

#[test]
fn retry_resets_the_track_for_its_failed_stage() {
    let mut h = harness(Options::default());
    h.controller.username_edited("me");
    h.controller.commit_workflow_username("me");
    let lookup_failed = Track {
        youtube_url: Some("https://y/l".into()),
        lookup_attempts: 2,
        ..Track::new("L", "x")
            .unwrap()
            .with_status(TrackStatus::LookupFailed, Some("e".into()))
    };
    let failed = Track {
        youtube_url: Some("https://y/fail".into()),
        lookup_attempts: 1,
        ..Track::new("F", "f")
            .unwrap()
            .with_status(TrackStatus::Failed, Some("403".into()))
    };
    h.repo()
        .save_tracks("me", &[lookup_failed.clone(), failed.clone()])
        .unwrap();
    h.controller.retry_track(&lookup_failed.cache_key());
    assert!(h.has_feedback("Retrying YouTube check for L - x."));
    assert!(h.controller.ui.youtube_active);
    let l = ui_track(&h, "L");
    assert_eq!(
        (l.status, l.youtube_url, l.lookup_attempts, l.error),
        (TrackStatus::Fetched, None, 0, None)
    );
    h.settle();
    h.controller.retry_track(&failed.cache_key());
    assert!(h.has_feedback("Retrying download for F - f."));
    let f = ui_track(&h, "F");
    assert_eq!(
        (
            f.status,
            f.youtube_url.as_deref(),
            f.lookup_attempts,
            f.error
        ),
        (TrackStatus::Queued, Some("https://y/fail"), 1, None)
    );
    h.settle();
}

#[test]
fn committing_another_name_without_editing_cancels_the_old_work() {
    let mut h = harness(Options {
        username: "me",
        prepare: Box::new(|repository, _| {
            let missing = Track::new("A", "1")
                .unwrap()
                .with_status(TrackStatus::NotFound, None);
            repository.save_tracks("me", &[missing]).unwrap();
        }),
        ..Options::default()
    });
    h.controller.start();
    h.controller.commit_workflow_username("other");
    assert!(h.has_feedback("Stopping background work for me; completed items remain saved."));
    h.controller.commit_workflow_username("me");
    // The cancelled startup worker belongs to an older generation.
    h.controller.fetch_loved_tracks();
    assert!(!h.has_feedback("Background work is already running for me."));
    h.settle();
}

#[test]
fn running_downloads_block_duplicate_fetch_and_unlove_but_not_a_new_generation() {
    let mut h = harness(Options::default());
    h.connect();
    h.runner.block_downloads.store(true, Ordering::SeqCst);
    h.controller.username_edited("me");
    h.controller.fetch_loved_tracks();
    assert!(h.controller.tick_until(Duration::from_secs(10), |c| {
        c.has_active_kind(WorkerKind::Download, "me")
    }));
    assert!(h.controller.tick_until(Duration::from_secs(10), |c| {
        c.workers.len() == 1 && c.has_active_kind(WorkerKind::Download, "me")
    }));
    assert!(
        !h.controller.ui.fetch_enabled,
        "controls stay disabled while a worker runs"
    );
    assert!(!h.has_feedback("All background work is finished"));
    h.controller.fetch_loved_tracks();
    assert!(h.has_feedback("Background work is already running for me."));
    assert!(
        h.controller
            .unlove_availability()
            .reason
            .contains("Wait until fetching")
    );
    // Leaving and re-entering the name starts a new generation.
    h.controller.username_edited("mex");
    h.controller.username_edited("me");
    assert!(h.controller.load_cached_tracks_for_entered_username());
    h.runner.block_downloads.store(false, Ordering::SeqCst);
    h.settle();
    assert!(
        !h.has_feedback("Download run for me finished"),
        "results of the cancelled generation must be ignored"
    );
}

#[test]
fn preflight_blocks_cached_load_and_is_cancelled_by_a_name_change() {
    let mut h = harness(Options {
        prepare: Box::new(|repository, _| {
            repository
                .save_tracks(
                    "me",
                    &[Track::new("A", "1").unwrap(), Track::new("B", "2").unwrap()],
                )
                .unwrap();
        }),
        ..Options::default()
    });
    h.controller.username_edited("me");
    h.controller.fetch_loved_tracks();
    assert!(h.has_feedback("Found 2 cached tracks for me; checking Last.fm before using them."));
    assert!(!h.controller.load_cached_tracks_for_entered_username());
    assert!(h.controller.ui.library.tracks().is_empty());
    h.controller.username_edited("other");
    assert!(h.has_feedback("Stopping background work for me; completed items remain saved."));
    h.settle();

    let mut empty = harness(Options {
        prepare: Box::new(|repository, _| repository.save_tracks("me", &[]).unwrap()),
        ..Options::default()
    });
    empty.controller.username_edited("me");
    assert!(!empty.controller.load_cached_tracks_for_entered_username());
    assert!(!empty.has_feedback("cached tracks for me"));
    empty.controller.fetch_loved_tracks();
    assert!(!empty.has_feedback("Found 0 cached tracks"));
    empty.settle();
}

#[test]
fn matching_cache_starts_lookup_only_for_loaded_tracks() {
    let seed: Prepare = Box::new(|repository, _| {
        repository
            .save_tracks(
                "me",
                &[Track::new("A", "1").unwrap(), Track::new("B", "2").unwrap()],
            )
            .unwrap();
    });
    let mut h = harness(Options {
        prepare: seed,
        ..Options::default()
    });
    h.controller.username_edited("me");
    h.controller.fetch_loved_tracks();
    h.settle();
    assert!(h.has_feedback("cached track count matches"));
    assert!(h.has_feedback("Starting automatic YouTube lookup for 2 fetched tracks."));

    let mut broken = harness(Options {
        prepare: Box::new(|repository, _| {
            repository
                .save_tracks(
                    "me",
                    &[Track::new("A", "1").unwrap(), Track::new("B", "2").unwrap()],
                )
                .unwrap();
        }),
        ..Options::default()
    });
    broken.controller.username_edited("me");
    broken.controller.fetch_loved_tracks();
    std::fs::write(broken.repo().lookup_cache_path(), b"{ not json").unwrap();
    broken.settle();
    assert!(broken.has_feedback("cached track count matches"));
    assert!(broken.controller.ui.error_indicator.is_some());
    assert!(broken.controller.ui.library.tracks().is_empty());
    assert!(!broken.has_feedback("Starting automatic YouTube lookup"));
}

#[test]
fn name_change_during_fetch_releases_the_fetch() {
    let mut h = harness(Options {
        prepare: Box::new(|repository, _| {
            repository
                .save_tracks("other", &[Track::new("O", "1").unwrap()])
                .unwrap();
        }),
        ..Options::default()
    });
    h.controller.username_edited("me");
    h.controller.fetch_loved_tracks();
    assert!(
        h.controller
            .tick_until(Duration::from_secs(5), |c| c.active_fetch.is_some())
    );
    h.controller.username_edited("other");
    assert!(h.controller.load_cached_tracks_for_entered_username());
    assert_eq!(h.controller.ui.library.tracks().len(), 1);
    h.settle();
}

#[test]
fn stopping_youtube_work_leaves_the_fetch_running() {
    let mut h = harness(Options::default());
    h.controller.username_edited("me");
    h.controller.fetch_loved_tracks();
    assert!(
        h.controller
            .tick_until(Duration::from_secs(5), |c| c.active_fetch.is_some())
    );
    h.controller.stop_youtube_work();
    assert!(!h.controller.ui.youtube_stopping);
    h.settle();
    assert!(!h.has_feedback("Stopped fetch for me"));
    assert_eq!(h.repo().load_tracks("me").unwrap().len(), 2);
}

#[test]
fn unlove_removes_only_that_track_and_waits_for_a_committed_name() {
    let mut h = harness(Options::default());
    h.connect();
    h.controller.username_edited("me");
    h.controller.commit_workflow_username("me");
    let (a, b) = (Track::new("A", "1").unwrap(), Track::new("B", "2").unwrap());
    h.repo()
        .save_tracks("me", &[a.clone(), b.clone(), Track::new("C", "3").unwrap()])
        .unwrap();
    h.controller.unlove_track(&a.cache_key());
    h.settle();
    let names = |tracks: &[Track]| tracks.iter().map(|t| t.artist.clone()).collect::<Vec<_>>();
    assert_eq!(names(h.controller.ui.library.tracks()), vec!["B", "C"]);
    assert_eq!(names(&h.repo().load_tracks("me").unwrap()), vec!["B", "C"]);

    h.controller.unlove_track(&b.cache_key());
    // Edited back to the same text, but not committed yet.
    h.controller.username_edited("mex");
    h.controller.username_edited("me");
    h.settle();
    assert!(h.has_feedback("Unloved B - 2 on Last.fm."));
    assert!(h.controller.ui.library.tracks().is_empty());
    assert_eq!(names(&h.repo().load_tracks("me").unwrap()), vec!["C"]);
}

#[test]
fn theme_and_sort_changes_bump_the_ui_revision() {
    let mut h = harness(Options::default());
    let before = h.controller.ui.revision;
    h.controller.set_theme(crate::themes::ThemeMode::Dark);
    let after_theme = h.controller.ui.revision;
    assert!(after_theme > before);
    h.controller.sort_by(Column::Title);
    let after_sort = h.controller.ui.revision;
    assert!(after_sort > after_theme);
    h.controller.set_filter("x");
    assert!(h.controller.ui.revision > after_sort);
}

#[test]
fn authentication_steps_bump_the_ui_revision() {
    let mut h = harness(Options::default());
    h.controller.start();
    let mut last = h.controller.ui.revision;
    let mut bumped = |h: &Harness, step: &str| {
        let now = h.controller.ui.revision;
        assert!(now > last, "{step} must bump the UI revision");
        last = now;
    };
    h.controller.open_preferences();
    bumped(&h, "open_preferences");
    h.controller.authenticate();
    bumped(&h, "authenticate");
    h.settle();
    bumped(&h, "auth started");
    h.controller.confirm_authorization();
    bumped(&h, "confirm");
    h.settle();
    bumped(&h, "auth completed");

    let mut unconfigured = harness(Options {
        credentials: credentials_from(|_| Some(String::new())),
        ..Options::default()
    });
    unconfigured.controller.start();
    let before = unconfigured.controller.ui.revision;
    unconfigured.controller.open_preferences();
    assert!(unconfigured.controller.ui.revision > before);
}

type Params = Arc<Mutex<Vec<(String, Option<String>, Option<String>)>>>;

#[test]
fn scrobble_parameters_threshold_and_timeline() {
    let params: Params = Arc::default();
    let recorded = Arc::clone(&params);
    let mut h = harness(Options {
        route: Box::new(move |url, query| {
            let get = |key: &str| {
                query
                    .iter()
                    .find(|(k, _)| *k == key)
                    .map(|(_, v)| (*v).to_owned())
            };
            if let Some(method @ ("track.scrobble" | "track.updateNowPlaying")) =
                get("method").as_deref()
            {
                recorded.lock().unwrap().push((
                    method.to_owned(),
                    get("timestamp").or(get("timestamp[0]")),
                    get("duration").or(get("duration[0]")),
                ));
            }
            lastfm_route()(url, query)
        }),
        ..Options::default()
    });
    h.connect();
    h.controller.username_edited("me");
    h.controller.commit_workflow_username("me");
    let dir = h.dir.path().to_path_buf();
    let gone = Track {
        local_path: Some(dir.join("gone.webm").to_string_lossy().into_owned()),
        youtube_url: Some("https://y/g".into()),
        status: TrackStatus::Downloaded,
        ..Track::new("G", "g").unwrap()
    };
    h.controller.ui.set_tracks(vec![gone.clone()]);
    h.controller.select(Some(&gone.cache_key()));
    h.controller.play_selected_track();
    assert!(
        h.has_feedback("Preparing G - g for playback."),
        "a downloaded track whose file vanished is prepared, not played"
    );
    h.settle();
    h.controller.stop_playback();

    h.controller
        .ui
        .set_tracks(vec![downloaded_track(&dir, "A")]);
    h.controller.select(None);
    h.controller.play_selected_track();
    h.position.store(5_000, Ordering::SeqCst);
    h.controller.tick();
    assert_eq!(h.controller.ui.position_ms, 5_000);
    // Exactly the threshold (0.33 of 30 s) is enough.
    h.position.store(9_900, Ordering::SeqCst);
    h.controller.tick();
    assert!(h.has_feedback("Submitting Last.fm scrobble for A - t."));
    h.settle();
    let params = params.lock().unwrap().clone();
    let now_playing = params
        .iter()
        .rfind(|(method, _, _)| method == "track.updateNowPlaying")
        .expect("now playing sent");
    assert_eq!(now_playing.2.as_deref(), Some("30"));
    let scrobble = params
        .iter()
        .find(|(method, _, _)| method == "track.scrobble")
        .expect("scrobble sent");
    assert_eq!(scrobble.2.as_deref(), Some("30"));
    let timestamp: i64 = scrobble.1.as_deref().unwrap().parse().unwrap();
    assert!(
        timestamp > 1_600_000_000,
        "timestamp is the real start time"
    );
}

#[test]
fn reentering_the_committed_name_keeps_the_library() {
    let mut h = harness(Options {
        prepare: Box::new(|repository, _| {
            repository
                .save_tracks("me", &[Track::new("A", "1").unwrap()])
                .unwrap();
        }),
        ..Options::default()
    });
    h.enter("me");
    assert_eq!(h.controller.ui.library.tracks().len(), 1);
    h.controller.username_edited(" me ");
    assert_eq!(h.controller.ui.library.tracks().len(), 1);
    assert!(h.controller.ui.fetch_enabled);
}

// ------------------------------------------------- error and guard branches

fn set_read_only(path: &Path, read_only: bool) {
    use std::os::unix::fs::PermissionsExt;
    let mode = if read_only { 0o555 } else { 0o755 };
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

fn tracks_dir(h: &Harness) -> std::path::PathBuf {
    let path = h.repo().user_tracks_path("me").unwrap();
    path.parent().unwrap().to_path_buf()
}

fn corrupt_tracks(repository: &JsonTrackRepository, username: &str) {
    let path = repository.user_tracks_path(username).unwrap();
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, b"{ not json").unwrap();
}

fn corrupt_lookup_cache(repository: &JsonTrackRepository) {
    std::fs::create_dir_all(repository.data_dir()).unwrap();
    std::fs::write(repository.lookup_cache_path(), b"{ not json").unwrap();
}

fn queued(artist: &str) -> Track {
    Track {
        youtube_url: Some(format!("https://y/{artist}")),
        ..Track::new(artist, "t")
            .unwrap()
            .with_status(TrackStatus::Queued, None)
    }
}

fn committed(options: Options) -> Harness {
    let mut h = harness(options);
    h.controller.username_edited("me");
    h.controller.commit_workflow_username("me");
    h
}

/// Spawned commands per test thread (tests run in parallel).
static SPAWNED: Mutex<Vec<(std::thread::ThreadId, String)>> = Mutex::new(Vec::new());

fn record_spawn(program: &str, args: &[&str]) -> bool {
    let line = format!("{program} {}", args.join(" "));
    SPAWNED
        .lock()
        .unwrap()
        .push((std::thread::current().id(), line));
    true
}

fn record_spawn_without_firefox(program: &str, args: &[&str]) -> bool {
    record_spawn(program, args) && program != "firefox"
}

fn take_spawned() -> Vec<String> {
    let me = std::thread::current().id();
    let mut spawned = SPAWNED.lock().unwrap();
    let (mine, others): (Vec<_>, Vec<_>) = spawned.drain(..).partition(|(id, _)| *id == me);
    *spawned = others;
    mine.into_iter().map(|(_, line)| line).collect()
}

#[test]
fn program_desktop_prefers_a_private_firefox_window() {
    let desktop = ProgramDesktop {
        spawn: record_spawn,
    };
    assert!(desktop.open_artist_page("https://a"));
    assert!(desktop.open_url("https://u"));
    assert!(desktop.open_folder(Path::new("/data dir")));
    assert_eq!(
        take_spawned(),
        vec![
            "firefox --private-window https://a",
            "xdg-open https://u",
            "xdg-open /data dir"
        ]
    );
    let fallback = ProgramDesktop {
        spawn: record_spawn_without_firefox,
    };
    assert!(fallback.open_artist_page("https://a"));
    assert_eq!(
        take_spawned(),
        vec!["firefox --private-window https://a", "xdg-open https://a"]
    );
    assert!(format!("{SystemDesktop:?}").contains("ProgramDesktop"));
}

#[test]
fn recheck_reports_storage_failures() {
    let mut unreadable = harness(Options {
        username: "me",
        prepare: Box::new(|repository, _| corrupt_tracks(repository, "me")),
        ..Options::default()
    });
    unreadable.controller.start();
    assert!(!unreadable.has_feedback("Re-checking"));
    assert!(!unreadable.controller.is_busy());

    let mut bad_cache = harness(Options {
        username: "me",
        prepare: Box::new(|repository, _| {
            let missing = Track::new("A", "1")
                .unwrap()
                .with_status(TrackStatus::NotFound, None);
            repository.save_tracks("me", &[missing]).unwrap();
            corrupt_lookup_cache(repository);
        }),
        ..Options::default()
    });
    bad_cache.controller.start();
    assert!(bad_cache.has_feedback("contains invalid JSON"));
    assert!(bad_cache.has_feedback("Re-checking 1 not-found and 0 failed tracks"));
    bad_cache.settle();

    let mut read_only = harness(Options {
        username: "me",
        prepare: Box::new(|repository, _| {
            repository
                .save_tracks("me", &[queued("A").with_status(TrackStatus::Failed, None)])
                .unwrap();
        }),
        ..Options::default()
    });
    let dir = tracks_dir(&read_only);
    set_read_only(&dir, true);
    read_only.controller.start();
    set_read_only(&dir, false);
    assert!(read_only.has_feedback("Could not write"));
    assert!(!read_only.has_feedback("Re-checking"));
    assert!(!read_only.controller.is_busy());
}

#[test]
fn cached_load_reports_storage_failures() {
    let mut unreadable = harness(Options {
        prepare: Box::new(|repository, _| corrupt_tracks(repository, "me")),
        ..Options::default()
    });
    unreadable.enter("me");
    assert!(unreadable.has_feedback("contains invalid JSON"));
    assert!(unreadable.controller.ui.library.tracks().is_empty());

    let mut bad_cache = harness(Options {
        prepare: Box::new(|repository, _| {
            repository
                .save_tracks("me", &[Track::new("A", "1").unwrap()])
                .unwrap();
            corrupt_lookup_cache(repository);
        }),
        ..Options::default()
    });
    bad_cache.controller.username_edited("me");
    assert!(
        !bad_cache
            .controller
            .load_cached_tracks_for_entered_username()
    );
    assert!(bad_cache.has_feedback("contains invalid JSON"));
}

#[test]
fn committing_a_first_name_without_editing_starts_a_generation() {
    let mut h = harness(Options::default());
    h.controller.ui.username = "me".into();
    assert!(!h.controller.load_cached_tracks_for_entered_username());
    assert_eq!(h.controller.workflow_username.as_deref(), Some("me"));
    assert_eq!(h.controller.workflow_generation, 1);
    assert!(!h.has_feedback("Stopping background work"));
}

#[test]
fn stale_results_and_unknown_messages_are_ignored() {
    let mut h = committed(Options::default());
    h.controller
        .handle_preflight("me", 99, vec![Track::new("A", "1").unwrap()], Ok(Some(1)));
    assert!(!h.has_feedback("cached track count"));
    assert!(h.controller.ui.library.tracks().is_empty());
    h.controller
        .sender
        .send(Message::Call(42, CallOutput::Done))
        .unwrap();
    h.controller
        .sender
        .send(Message::Workflow(43, WorkflowEvent::Resolved))
        .unwrap();
    h.controller.tick();
    assert!(!h.has_feedback("Resolved YouTube URLs"));
    assert!(!h.controller.tick_until(Duration::ZERO, |_| false));
}

#[test]
fn failed_thread_spawns_are_reported_and_released() {
    let mut h = committed(Options::default());
    h.controller.running_worker_count = 1;
    h.controller
        .adopt_worker_thread(7, Err(std::io::Error::other("no worker threads")));
    assert!(h.has_feedback("no worker threads"));
    h.controller.tick();
    assert!(h.has_feedback("All background work is finished"));
    h.controller.calls.insert(
        9,
        CallEntry {
            kind: CallKind::FireAndForget,
            cancelled: false,
        },
    );
    h.controller
        .adopt_call_thread(9, Err(std::io::Error::other("no call threads")));
    assert!(h.has_feedback("no call threads"));
    assert!(!h.controller.is_busy());
}

#[test]
fn join_until_leaves_unfinished_threads_behind() {
    let (release, wait) = channel::<()>();
    let blocked = std::thread::spawn(move || {
        let _ = wait.recv();
    });
    let finished = std::thread::spawn(|| {});
    while !finished.is_finished() {
        std::thread::yield_now();
    }
    let started = Instant::now();
    join_until(vec![finished, blocked], Instant::now());
    assert!(started.elapsed() < Duration::from_secs(1));
    release.send(()).unwrap();
}

#[test]
fn youtube_resume_and_retry_guards() {
    let mut h = harness(Options::default());
    h.controller.youtube_stop_requested = true;
    h.controller.resume_youtube_work();
    assert!(
        h.controller.youtube_stop_requested,
        "no username, no resume"
    );
    h.controller.ensure_automatic_download("me");
    assert!(!h.controller.is_busy());

    let mut h = committed(Options::default());
    h.repo()
        .save_tracks("me", &[Track::new("A", "1").unwrap()])
        .unwrap();
    h.controller.youtube_stop_requested = true;
    h.controller.resume_youtube_work();
    assert!(h.has_feedback("Starting automatic YouTube lookup for 1 fetched tracks."));
    h.settle();

    let downloaded = downloaded_track(h.dir.path(), "D");
    h.repo()
        .save_tracks("me", std::slice::from_ref(&downloaded))
        .unwrap();
    h.controller.retry_track(&downloaded.cache_key());
    assert!(!h.has_feedback("Retrying"));
    h.controller.ui.set_tracks(vec![downloaded.clone()]);
    h.controller.select(Some(&downloaded.cache_key()));
    h.controller.retry_selected();
    assert!(!h.has_feedback("Retrying"));
    assert!(!h.controller.is_busy());
}

#[test]
fn retry_reports_storage_failures() {
    let missing = Track::new("A", "1")
        .unwrap()
        .with_status(TrackStatus::NotFound, None);
    let mut h = committed(Options::default());
    h.repo()
        .save_tracks("me", std::slice::from_ref(&missing))
        .unwrap();
    corrupt_lookup_cache(h.repo());
    h.controller.retry_track(&missing.cache_key());
    assert!(h.has_feedback("contains invalid JSON"));
    assert!(!h.has_feedback("Retrying"));

    let failed = queued("B").with_status(TrackStatus::Failed, None);
    let mut h = committed(Options::default());
    h.repo()
        .save_tracks("me", std::slice::from_ref(&failed))
        .unwrap();
    let dir = tracks_dir(&h);
    set_read_only(&dir, true);
    h.controller.retry_track(&failed.cache_key());
    set_read_only(&dir, false);
    assert!(h.has_feedback("Could not write"));
    assert!(!h.has_feedback("Retrying"));
    assert!(!h.controller.is_busy());
}

#[test]
fn unlove_reports_a_failed_save_but_still_succeeds() {
    let mut h = harness(Options::default());
    h.connect();
    h.controller.username_edited("me");
    h.controller.commit_workflow_username("me");
    let track = Track::new("A", "1").unwrap();
    h.repo()
        .save_tracks("me", std::slice::from_ref(&track))
        .unwrap();
    h.controller.unlove_track(&track.cache_key());
    let dir = tracks_dir(&h);
    set_read_only(&dir, true);
    h.settle();
    set_read_only(&dir, false);
    assert!(h.has_feedback("Could not write"));
    assert!(h.has_feedback("Unloved A - 1 on Last.fm."));
    assert_eq!(h.repo().load_tracks("me").unwrap().len(), 1);
}

#[test]
fn playback_backend_failure_is_reported() {
    let mut h = harness(Options {
        fail_play: true,
        ..Options::default()
    });
    let dir = h.dir.path().to_path_buf();
    h.controller
        .ui
        .set_tracks(vec![downloaded_track(&dir, "A")]);
    h.controller.play_selected_track();
    assert!(h.has_feedback("device busy"));
    assert!(!h.controller.ui.playback_active);
}

#[test]
fn preparing_playback_with_an_unreadable_library_reports_errors() {
    let mut h = committed(Options::default());
    corrupt_tracks(h.repo(), "me");
    let fetched = Track::new("A", "1").unwrap();
    h.controller.ui.set_tracks(vec![fetched.clone()]);
    h.controller.select(Some(&fetched.cache_key()));
    h.controller.play_selected_track();
    assert!(h.has_feedback("contains invalid JSON"));
    assert!(h.has_feedback("Preparing A - 1 for playback."));
    h.settle();
    assert_eq!(h.controller.ui.stages[1].label, "Failed");
}

#[test]
fn prepared_track_plays_only_when_downloaded() {
    let mut h = committed(Options::default());
    h.controller.play_prepared_track("unknown");
    let fetched = Track::new("A", "1").unwrap();
    h.controller.ui.set_tracks(vec![fetched.clone()]);
    h.controller.pending_play = Some(fetched.cache_key());
    h.controller.play_prepared_track(&fetched.cache_key());
    assert_eq!(h.controller.pending_play, Some(fetched.cache_key()));
    assert!(!h.has_feedback("Playing"));
}

#[test]
fn artist_images_can_be_disabled_or_fail() {
    let mut h = harness(Options::default());
    h.controller.services.artist_images_enabled = false;
    let dir = h.dir.path().to_path_buf();
    h.controller
        .ui
        .set_tracks(vec![downloaded_track(&dir, "A")]);
    h.controller.play_selected_track();
    h.settle();
    assert!(
        !h.http
            .log
            .lock()
            .unwrap()
            .contains(&"artist.getInfo".to_owned())
    );
    assert_eq!(h.controller.ui.artist_name, None);

    let mut failing = harness(Options {
        route: Box::new(|url, query| {
            if query.iter().any(|(_, v)| *v == "artist.getInfo") {
                return Err(HttpError("offline".into()));
            }
            lastfm_route()(url, query)
        }),
        ..Options::default()
    });
    let dir = failing.dir.path().to_path_buf();
    failing
        .controller
        .ui
        .set_tracks(vec![downloaded_track(&dir, "A")]);
    failing.controller.play_selected_track();
    failing.settle();
    assert!(
        failing
            .http
            .log
            .lock()
            .unwrap()
            .contains(&"artist.getInfo".to_owned())
    );
    assert_eq!(failing.controller.ui.artist_page_url, None);
    assert!(failing.controller.artist_image_cache.is_empty());
}

#[test]
fn data_folder_that_cannot_be_created_is_reported() {
    let mut h = harness(Options::default());
    std::fs::write(h.repo().data_dir(), b"a file").unwrap();
    h.controller.open_data_folder();
    assert!(h.has_feedback("Could not open data folder:"));
    assert!(h.opened.lock().unwrap().is_empty());
}

#[test]
fn scrobbling_needs_a_start_time_and_a_track() {
    let mut h = harness(Options::default());
    h.connect();
    h.controller.maybe_scrobble(30_000, 30_000);
    h.controller.playback_start_time = Some(1);
    h.controller.maybe_scrobble(30_000, 30_000);
    assert!(!h.has_feedback("Submitting Last.fm scrobble"));
    assert!(!h.controller.scrobble_submitted);
}

#[test]
fn continuation_ends_or_picks_a_random_track() {
    let mut h = harness(Options::default());
    let dir = h.dir.path().to_path_buf();
    h.playback_events
        .lock()
        .unwrap()
        .push(PlaybackEvent::Finished);
    h.controller.tick();
    assert!(!h.has_feedback("Finished playback"));

    h.controller
        .ui
        .set_tracks(vec![downloaded_track(&dir, "A")]);
    h.controller.set_randomize(true);
    h.controller.play_selected_track();
    h.playback_events
        .lock()
        .unwrap()
        .push(PlaybackEvent::Finished);
    h.controller.tick();
    assert!(h.has_feedback("Finished playback for A - t."));
    assert!(h.has_feedback("Playback finished."));

    let first = downloaded_track(&dir, "A");
    h.controller
        .ui
        .set_tracks(vec![first.clone(), downloaded_track(&dir, "B")]);
    h.controller.select(Some(&first.cache_key()));
    h.controller.play_selected_track();
    h.controller.play_next_track();
    assert!(h.has_feedback("Continuing with random track: B - t."));
    h.settle();
}

#[test]
fn preferences_edge_cases() {
    let mut h = harness(Options {
        credentials: credentials_from(|_| Some(String::new())),
        ..Options::default()
    });
    h.controller.disconnect_lastfm();
    assert!(!h.controller.ui.auth.scrobbling_available);

    let mut h = harness(Options::default());
    h.connect();
    h.controller.username_edited("me");
    h.controller.fetch_loved_tracks();
    std::fs::remove_file(h.repo().credentials_path()).unwrap();
    std::fs::create_dir_all(h.repo().credentials_path().join("blocker")).unwrap();
    h.controller.close_preferences();
    assert!(h.has_feedback("Could not write"));
    assert!(h.has_feedback("Saved Last.fm scrobbling preferences for me."));
    assert!(
        h.controller.calls.values().all(|call| !call.cancelled),
        "only authentication calls are cancelled"
    );
    h.settle();
}

#[test]
fn shutdown_cancels_pending_calls() {
    let mut h = committed(Options::default());
    h.controller.fetch_loved_tracks();
    assert!(!h.controller.calls.is_empty());
    h.controller.shutdown();
    assert!(h.controller.calls.values().all(|call| call.cancelled));
}

#[test]
fn worker_results_without_new_work() {
    let mut h = committed(Options::default());
    h.controller.handle_tracks_updated("me", &[queued("A")]);
    h.controller.handle_tracks_loaded("me", vec![queued("A")]);
    assert!(!h.has_feedback("Starting automatic YouTube lookup"));
    h.controller.youtube_stop_requested = true;
    h.controller.handle_track_updated("me", &queued("A"));
    assert!(!h.has_feedback("Starting automatic download queue"));
    h.controller.handle_tracks_resolved("me");
    assert!(h.has_feedback("YouTube work stopped; completed items remain saved."));
    assert!(!h.has_feedback("Resolved YouTube URLs"));
    assert!(!h.controller.is_busy());
}

fn idle_worker(h: &Harness, kind: WorkerKind) -> WorkflowWorker {
    WorkflowWorker {
        kind,
        username: "me".into(),
        generation: h.controller.workflow_generation,
        cancel: CancelToken::new(),
        fetch_control: None,
    }
}

#[test]
fn finished_workers_start_the_follow_up_work() {
    let mut h = committed(Options::default());
    h.repo().save_tracks("me", &[queued("A")]).unwrap();
    h.controller.download_worker_active = true;
    h.controller.handle_tracks_downloaded("me");
    assert!(h.has_feedback("Starting automatic download queue for resolved tracks."));
    h.settle();

    let mut h = committed(Options::default());
    h.repo()
        .save_tracks("me", &[Track::new("B", "2").unwrap()])
        .unwrap();
    let lookup = idle_worker(&h, WorkerKind::Lookup);
    h.controller.workers.insert(100, lookup);
    h.controller.pending_lookup_users.insert("me".into());
    h.controller.forget_worker(100);
    assert!(h.has_feedback("Starting automatic YouTube lookup for 1 fetched tracks."));
    h.settle();

    let mut h = committed(Options::default());
    h.repo().save_tracks("me", &[queued("C")]).unwrap();
    let download = idle_worker(&h, WorkerKind::Download);
    h.controller.workers.insert(101, download);
    h.controller.forget_worker(101);
    assert!(h.has_feedback("Starting automatic download queue for resolved tracks."));
    h.settle();
}

#[test]
fn fetch_survives_an_unwritable_journal() {
    let mut h = harness(Options::default());
    std::fs::create_dir_all(h.repo().user_updates_path("me").unwrap().join("blocker")).unwrap();
    h.enter("me");
    h.controller.fetch_loved_tracks();
    h.settle();
    assert!(h.has_feedback("Fetch progress for me"));
}

#[test]
fn default_random_choice_stays_inside_the_list() {
    assert_eq!(default_choose(0), 0);
    assert_eq!(default_choose(1), 0);
    assert!((0..50).all(|_| default_choose(3) < 3));
}

#[test]
fn production_download_manager_uses_the_configured_browser_cookies() {
    let mut h = harness(Options::default());
    h.controller
        .services
        .settings
        .set_ytdlp_cookies_browser("firefox");
    // Production has no test sleeper: the manager keeps its real retry back-off.
    h.controller.services.download_sleeper = None;
    let manager = format!("{:?}", h.controller.download_manager());
    assert!(
        manager.contains("cookies_browser: \"firefox\""),
        "{manager}"
    );
}
