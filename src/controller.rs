// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Marcel Petrick <mail@marcelpetrick.it>

//! `AppController`: the single cross-layer coordinator.
//!
//! It mirrors upstream's `ApplicationController`: it starts fetch, lookup and
//! download workers on background threads, scopes every worker result by
//! username and workflow generation, keeps the three progress stages apart,
//! drives playback, scrobbling and unloving, and turns all of that into
//! [`UiState`]. Worker results arrive over a channel and are applied on the UI
//! thread by [`AppController::tick`].

use crate::app_credentials::{LASTFM_API_KEY_ENV, LASTFM_API_SECRET_ENV, LastFmApiCredentials};
use crate::dependencies::DependencyCheckResult;
use crate::download::{DownloadManager, DownloadRequest, Sleeper};
use crate::http::HttpClient;
use crate::i18n::{tr, trf};
use crate::lastfm::{ArtistImage, FetchControl, LastFmClient};
use crate::library::{Column, retry_action};
use crate::model::{Track, TrackStatus};
use crate::playback::{PlaybackEvent, PlaybackService};
use crate::scrobbling::{SCROBBLE_THRESHOLD, ScrobblingService};
use crate::settings::AppSettings;
use crate::storage::{JsonTrackRepository, merge_track_updates};
use crate::ui_state::{Stage, UiState};
use crate::work::{CancelToken, CommandRunner, WorkLimiter};
use crate::youtube::{LookupRequest, YouTubeResolver};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const CTX: &str = "ApplicationController";
/// Longest wait for background threads when quitting.
pub const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(10);

/// Opens URLs and folders in the desktop environment.
pub trait Desktop {
    /// Open the artist page: a Firefox private window, else the default browser.
    fn open_artist_page(&self, url: &str) -> bool;
    /// Open a URL in the default browser.
    fn open_url(&self, url: &str) -> bool;
    /// Open a folder in the file manager.
    fn open_folder(&self, path: &Path) -> bool;
}

/// Desktop integration through external programs started by `spawn`.
#[derive(Debug, Clone, Copy)]
pub struct ProgramDesktop {
    spawn: fn(&str, &[&str]) -> bool,
}

/// Desktop integration through `firefox` and `xdg-open`.
#[allow(non_upper_case_globals)] // spelled like the unit struct it replaced
pub const SystemDesktop: ProgramDesktop = ProgramDesktop {
    spawn: spawn_detached,
};

fn spawn_detached(program: &str, args: &[&str]) -> bool {
    std::process::Command::new(program)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .is_ok()
}

impl Desktop for ProgramDesktop {
    fn open_artist_page(&self, url: &str) -> bool {
        if (self.spawn)("firefox", &["--private-window", url]) {
            return true;
        }
        log::info!("Firefox is unavailable; opening artist page in the default browser: {url}");
        self.open_url(url)
    }

    fn open_url(&self, url: &str) -> bool {
        (self.spawn)("xdg-open", &[url])
    }

    fn open_folder(&self, path: &Path) -> bool {
        (self.spawn)("xdg-open", &[&path.to_string_lossy()])
    }
}

/// Whether unloving is possible right now, and why not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnloveAvailability {
    /// The action can be used.
    pub enabled: bool,
    /// Why it cannot (translated).
    pub reason: String,
    /// Connected account.
    pub account: String,
}

/// External collaborators of the controller.
pub struct Services {
    /// Persistent library.
    pub repository: Arc<JsonTrackRepository>,
    /// Preferences.
    pub settings: Arc<AppSettings>,
    /// HTTP client for Last.fm.
    pub http: Arc<dyn HttpClient>,
    /// Last.fm Web API client.
    pub lastfm: Arc<LastFmClient>,
    /// External command runner (yt-dlp, ffprobe).
    pub runner: Arc<dyn CommandRunner>,
    /// Audio playback.
    pub playback: PlaybackService,
    /// Browser and file manager.
    pub desktop: Box<dyn Desktop>,
    /// Checks yt-dlp, ffmpeg and ffprobe.
    pub dependency_checker: Box<dyn Fn() -> DependencyCheckResult>,
    /// Last.fm application credentials.
    pub credentials: LastFmApiCredentials,
    /// Backoff sleeper for downloads (tests replace it).
    pub download_sleeper: Option<Sleeper>,
    /// Whether to fetch artist artwork.
    pub artist_images_enabled: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WorkerKind {
    Fetch,
    Lookup,
    Download,
}

impl WorkerKind {
    const fn stage(self) -> Stage {
        match self {
            Self::Fetch => Stage::Discovery,
            Self::Lookup => Stage::Lookup,
            Self::Download => Stage::Download,
        }
    }
}

struct WorkflowWorker {
    kind: WorkerKind,
    username: String,
    generation: u64,
    cancel: CancelToken,
    fetch_control: Option<Arc<FetchControl>>,
}

#[derive(Debug)]
enum WorkflowEvent {
    Progress(u8, String),
    Error(String),
    Partial(Vec<Track>),
    Loaded(Vec<Track>),
    Stopped(Vec<Track>),
    TrackUpdated(Track),
    /// Lookup run finished; the UI reloads the stored library.
    Resolved,
    /// Download run finished; the UI reloads the stored library.
    Downloaded,
}

enum CallKind {
    Preflight {
        username: String,
        generation: u64,
        cached: Vec<Track>,
    },
    Connect,
    FireAndForget,
    Unlove {
        username: String,
        track: Track,
    },
    ArtistImage,
    AuthStart,
    AuthComplete,
}

enum CallOutput {
    Count(Result<Option<u32>, String>),
    Connected(bool),
    Done,
    Unlove(Result<(), String>),
    ArtistImage(Box<Result<ArtistImage, String>>),
    AuthUrl(Option<String>),
    AuthDone(bool),
}

enum Message {
    Workflow(u64, WorkflowEvent),
    WorkflowFinished(u64),
    Call(u64, CallOutput),
}

struct CallEntry {
    kind: CallKind,
    cancelled: bool,
}

/// Random row choice for randomized playback (0 for an empty list).
fn default_choose(len: usize) -> usize {
    crate::random::index(len).unwrap_or(0)
}

/// The application controller.
pub struct AppController {
    /// Everything the window shows.
    pub ui: UiState,
    services: Services,
    scrobbling: Option<Arc<ScrobblingService>>,
    limiter: Arc<WorkLimiter>,
    sender: Sender<Message>,
    receiver: Receiver<Message>,
    next_id: u64,
    workers: HashMap<u64, WorkflowWorker>,
    calls: HashMap<u64, CallEntry>,
    threads: Vec<JoinHandle<()>>,
    workflow_username: Option<String>,
    workflow_generation: u64,
    username_edit_active: bool,
    active_fetch: Option<u64>,
    fetch_paused: bool,
    fetch_preflight: Option<(u64, String)>,
    running_worker_count: usize,
    download_worker_active: bool,
    youtube_stop_requested: bool,
    pending_lookup_users: HashSet<String>,
    pending_play: Option<String>,
    pending_retry: Option<String>,
    unlove_in_flight: Option<String>,
    pending_unlove: Option<String>,
    scrobble_submitted: bool,
    scrobble_seek_start_ms: u64,
    playback_start_time: Option<i64>,
    artist_image_cache: HashMap<String, ArtistImage>,
    choose: Box<dyn FnMut(usize) -> usize>,
}

impl std::fmt::Debug for AppController {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppController")
            .field("workflow_username", &self.workflow_username)
            .field("workflow_generation", &self.workflow_generation)
            .finish_non_exhaustive()
    }
}

impl AppController {
    /// Create the controller; call [`AppController::start`] afterwards.
    #[must_use]
    pub fn new(services: Services, ui: UiState) -> Self {
        let (sender, receiver) = channel();
        let limiter = Arc::new(WorkLimiter::new(usize::from(
            services.settings.download_concurrency(),
        )));
        // Like upstream, the restored username is the committed workflow identity.
        let workflow_username = Some(ui.username.clone()).filter(|name| !name.is_empty());
        Self {
            ui,
            services,
            scrobbling: None,
            limiter,
            sender,
            receiver,
            next_id: 0,
            workers: HashMap::new(),
            calls: HashMap::new(),
            threads: Vec::new(),
            workflow_username,
            workflow_generation: 0,
            username_edit_active: false,
            active_fetch: None,
            fetch_paused: false,
            fetch_preflight: None,
            running_worker_count: 0,
            download_worker_active: false,
            youtube_stop_requested: false,
            pending_lookup_users: HashSet::new(),
            pending_play: None,
            pending_retry: None,
            unlove_in_flight: None,
            pending_unlove: None,
            scrobble_submitted: false,
            scrobble_seek_start_ms: 0,
            playback_start_time: None,
            artist_image_cache: HashMap::new(),
            choose: Box::new(default_choose),
        }
    }

    /// Replace the random choice used for randomized playback (tests).
    pub fn set_chooser(&mut self, choose: Box<dyn FnMut(usize) -> usize>) {
        self.choose = choose;
    }

    /// The scrobbling service, when credentials are configured.
    #[must_use]
    pub fn scrobbling(&self) -> Option<&Arc<ScrobblingService>> {
        self.scrobbling.as_ref()
    }

    /// The shared YouTube work limiter.
    #[must_use]
    pub fn limiter(&self) -> &Arc<WorkLimiter> {
        &self.limiter
    }

    fn report(&mut self, message: &str) {
        self.ui.append_feedback(message);
    }

    fn next_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    // ----------------------------------------------------------------- startup

    /// Initialize scrobbling, check dependencies and recheck stuck tracks.
    pub fn start(&mut self) {
        log::info!("Starting application controller");
        self.init_scrobbling();
        self.check_dependencies();
        self.recheck_stuck_tracks();
    }

    fn init_scrobbling(&mut self) {
        if !self.services.credentials.is_configured() {
            self.report(&trf(
                CTX,
                "Last.fm scrobbling is disabled because {api_key_env}/{api_secret_env} are not configured and no bundled credentials are available.",
                &[("api_key_env", LASTFM_API_KEY_ENV), ("api_secret_env", LASTFM_API_SECRET_ENV)],
            ));
            return;
        }
        let credentials = self.services.repository.load_credentials();
        let stored_enabled = credentials
            .get("scrobbling_enabled")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let enabled = self.services.settings.scrobbling_enabled(stored_enabled);
        let text = |key: &str| {
            credentials
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        let session_key = text("session_key");
        let state = if session_key.is_empty() {
            tr(CTX, "missing")
        } else {
            tr(CTX, "present")
        };
        self.report(&trf(
            CTX,
            "Loaded Last.fm scrobbling settings; stored session key is {state}.",
            &[("state", &state)],
        ));
        let service = Arc::new(ScrobblingService::new(
            Arc::clone(&self.services.http),
            &self.services.credentials.api_key,
            &self.services.credentials.api_secret,
            &session_key,
            &text("username"),
            enabled,
        ));
        self.scrobbling = Some(Arc::clone(&service));
        if !session_key.is_empty() {
            self.spawn_call(CallKind::Connect, move || {
                CallOutput::Connected(service.try_connect())
            });
        }
        self.refresh_auth_view();
    }

    /// Check the external tools and show the result.
    pub fn check_dependencies(&mut self) -> DependencyCheckResult {
        let result = (self.services.dependency_checker)();
        log::info!(
            "Dependency check result: installed={:?} missing={:?}",
            result.installed,
            result.missing
        );
        let message = result.user_message();
        self.ui.set_dependency_status(result.is_ok(), &message);
        self.report(&trf(
            CTX,
            "Dependency check finished: {message}",
            &[("message", &message)],
        ));
        result
    }

    fn recheck_stuck_tracks(&mut self) {
        let username = self.ui.username.clone();
        if username.is_empty() {
            return;
        }
        let Ok(tracks) = self.services.repository.load_tracks(&username) else {
            return;
        };
        let missing = tracks
            .iter()
            .filter(|t| t.status == TrackStatus::NotFound)
            .count();
        let failed = tracks
            .iter()
            .filter(|t| matches!(t.status, TrackStatus::Failed | TrackStatus::LookupFailed))
            .count();
        if missing == 0 && failed == 0 {
            return;
        }
        if missing > 0
            && let Err(error) = self.services.repository.clear_not_found_lookups()
        {
            self.ui.append_error(&error.0);
        }
        let tracks: Vec<Track> = tracks
            .into_iter()
            .map(|track| match track.status {
                TrackStatus::NotFound => Track {
                    status: TrackStatus::Fetched,
                    youtube_url: None,
                    lookup_attempts: 0,
                    error: None,
                    ..track
                },
                TrackStatus::Failed | TrackStatus::LookupFailed => Track {
                    status: if track.youtube_url.is_some() {
                        TrackStatus::Queued
                    } else {
                        TrackStatus::Fetched
                    },
                    error: None,
                    ..track
                },
                _ => track,
            })
            .collect();
        if let Err(error) = self.services.repository.save_tracks(&username, &tracks) {
            self.ui.append_error(&error.0);
            return;
        }
        let needs_lookup = missing > 0
            || tracks
                .iter()
                .any(|t| t.status == TrackStatus::Fetched && t.youtube_url.is_none());
        self.ui.set_tracks(tracks);
        self.report(&trf(
            CTX,
            "Re-checking {missing} not-found and {failed} failed tracks from the last run.",
            &[
                ("missing", &missing.to_string()),
                ("failed", &failed.to_string()),
            ],
        ));
        if needs_lookup {
            self.resolve_youtube_urls(&username, None, None);
        } else {
            self.download_tracks(&username, None, None);
        }
    }

    // ------------------------------------------------------- username identity

    /// The username input changed (typed text, not yet committed).
    pub fn username_edited(&mut self, text: &str) {
        let username = text.trim().to_owned();
        self.ui.username.clone_from(&username);
        let previous = self.workflow_username.clone();
        if !self.username_edit_active && Some(&username) == previous.as_ref() {
            return;
        }
        if !self.username_edit_active {
            self.workflow_generation += 1;
            self.username_edit_active = true;
            self.ui.reset_workflow_progress();
        }
        if let Some(previous) = previous.filter(|name| !name.is_empty()) {
            self.cancel_work_for_username(&previous);
        }
        self.workflow_username = None;
        self.pending_play = None;
        self.pending_retry = None;
        self.ui.set_tracks(Vec::new());
        self.ui.set_fetch_control_state(false, false, true);
        self.ui.set_workflow_enabled(true);
    }

    fn cancel_work_for_username(&mut self, username: &str) {
        let mut cancelled = false;
        if let Some((id, _)) = self
            .fetch_preflight
            .take_if(|(_, name)| name.as_str() == username)
        {
            self.cancel_call(id);
            cancelled = true;
        }
        for worker in self.workers.values() {
            if worker.username != username {
                continue;
            }
            Self::request_stop(worker);
            cancelled = true;
        }
        if let Some(id) = self.active_fetch
            && self
                .workers
                .get(&id)
                .is_none_or(|worker| worker.username == username)
        {
            // The loop above already stopped every worker of `username`.
            self.active_fetch = None;
        }
        self.fetch_paused = false;
        self.pending_lookup_users.remove(username);
        self.download_worker_active = false;
        self.youtube_stop_requested = false;
        self.ui.set_youtube_work_state(false, false, false);
        if cancelled {
            self.report(&trf(
                CTX,
                "Stopping background work for {username}; completed items remain saved.",
                &[("username", username)],
            ));
        }
    }

    fn cancel_call(&mut self, id: u64) {
        self.calls
            .entry(id)
            .and_modify(|call| call.cancelled = true);
    }

    fn request_stop(worker: &WorkflowWorker) {
        worker.cancel.cancel();
        if let Some(control) = &worker.fetch_control {
            control.stop();
        }
    }

    fn has_active_worker_for_username(&self, username: &str) -> bool {
        self.fetch_preflight
            .as_ref()
            .is_some_and(|(_, name)| name == username)
            || self.workers.values().any(|worker| {
                worker.username == username && worker.generation == self.workflow_generation
            })
    }

    fn is_current_username(&self, username: &str) -> bool {
        self.workflow_username.as_deref() == Some(username)
    }

    fn is_current_context(&self, username: &str, generation: u64) -> bool {
        generation == self.workflow_generation && self.is_current_username(username)
    }

    fn commit_workflow_username(&mut self, username: &str) {
        let previous = self.workflow_username.clone();
        if !self.username_edit_active && previous.as_deref() != Some(username) {
            self.workflow_generation += 1;
            self.ui.reset_workflow_progress();
            if let Some(previous) = previous.filter(|name| !name.is_empty()) {
                self.cancel_work_for_username(&previous);
            }
        }
        self.workflow_username = Some(username.to_owned());
        self.username_edit_active = false;
    }

    /// Editing the username finished: load its cached library, if any.
    pub fn load_cached_tracks_for_entered_username(&mut self) -> bool {
        let username = self.ui.username.clone();
        if username.is_empty() {
            return false;
        }
        self.commit_workflow_username(&username);
        if self.active_fetch.is_some() || self.fetch_preflight.is_some() {
            log::info!("Skipped cached-track load because a fresh fetch is active");
            return false;
        }
        let tracks = match self.services.repository.load_tracks(&username) {
            Ok(tracks) if !tracks.is_empty() => tracks,
            Ok(_) => return false,
            Err(error) => {
                self.ui.append_error(&error.0);
                return false;
            }
        };
        match self.apply_caches_and_merge(&username, tracks) {
            Ok(tracks) => {
                let count = tracks.len();
                self.ui.set_tracks(tracks);
                self.report(&trf(
                    CTX,
                    "Loaded {count} cached tracks for {username}; skipped Last.fm fetch.",
                    &[("count", &count.to_string()), ("username", &username)],
                ));
                true
            }
            Err(error) => {
                self.ui.append_error(&error);
                false
            }
        }
    }

    fn apply_caches_and_merge(
        &self,
        username: &str,
        tracks: Vec<Track>,
    ) -> Result<Vec<Track>, String> {
        let repository = &self.services.repository;
        let tracks = repository
            .mark_cached_lookups(tracks)
            .and_then(|tracks| repository.mark_cached_downloads(tracks))
            .and_then(|tracks| repository.merge_tracks(username, &tracks))
            .map_err(|error| error.0)?;
        Ok(tracks)
    }

    // -------------------------------------------------------------------- fetch

    /// Fetch the loved tracks of the entered username.
    pub fn fetch_loved_tracks(&mut self) {
        let username = self.ui.username.clone();
        if username.is_empty() {
            log::warn!("Fetch requested without a Last.fm username");
            self.ui
                .append_feedback(&tr(CTX, "Enter a Last.fm username before fetching tracks."));
            return;
        }
        self.commit_workflow_username(&username);
        if self.has_active_worker_for_username(&username) {
            self.report(&trf(
                CTX,
                "Background work is already running for {username}.",
                &[("username", &username)],
            ));
            return;
        }
        self.ui.reset_workflow_progress();
        self.youtube_stop_requested = false;
        let cached = self
            .services
            .repository
            .load_tracks(&username)
            .unwrap_or_default();
        if !cached.is_empty() {
            self.report(&trf(
                CTX,
                "Found {count} cached tracks for {username}; checking Last.fm before using them.",
                &[
                    ("count", &cached.len().to_string()),
                    ("username", &username),
                ],
            ));
        }
        self.ui.set_workflow_enabled(false);
        self.ui.set_fetch_control_state(true, false, false);
        self.ui
            .set_stage_progress(Stage::Discovery, 0, &tr(CTX, "Starting fetch"));
        let generation = self.workflow_generation;
        let client = Arc::clone(&self.services.lastfm);
        let name = username.clone();
        let id = self.spawn_call(
            CallKind::Preflight {
                username: username.clone(),
                generation,
                cached,
            },
            move || {
                CallOutput::Count(
                    client
                        .fetch_loved_track_count(&name)
                        .map_err(|error| error.message),
                )
            },
        );
        self.fetch_preflight = Some((id, username));
    }

    fn handle_preflight(
        &mut self,
        username: &str,
        generation: u64,
        cached: Vec<Track>,
        result: Result<Option<u32>, String>,
    ) {
        if !self.is_current_context(username, generation) {
            return;
        }
        self.fetch_preflight = None;
        match result {
            Ok(online) => {
                if !cached.is_empty() && self.cached_count_matches(username, cached.len(), online) {
                    self.use_cached_tracks(username, cached);
                    return;
                }
                self.start_fresh_fetch(username, online);
            }
            Err(error) => {
                if !cached.is_empty() {
                    self.report(&trf(
                        CTX,
                        "Could not verify Last.fm loved-track count for {username}; using {count} cached tracks: {error}",
                        &[("username", username), ("count", &cached.len().to_string()), ("error", &error)],
                    ));
                    self.use_cached_tracks(username, cached);
                    return;
                }
                self.ui.set_fetch_control_state(false, false, true);
                self.ui.set_workflow_enabled(true);
                self.report(&trf(
                    CTX,
                    "Could not reach Last.fm for {username}: {error}",
                    &[("username", username), ("error", &error)],
                ));
            }
        }
    }

    fn use_cached_tracks(&mut self, username: &str, cached: Vec<Track>) {
        match self.apply_caches_and_merge(username, cached) {
            Ok(tracks) => {
                let count = tracks.len();
                self.ui.set_tracks(tracks);
                self.report(&trf(
                    CTX,
                    "Loaded {count} cached tracks for {username}; skipped Last.fm fetch.",
                    &[("count", &count.to_string()), ("username", username)],
                ));
            }
            Err(error) => self.ui.append_error(&error),
        }
        self.ui.set_fetch_control_state(false, false, true);
        self.ui
            .set_stage_progress(Stage::Discovery, 100, &tr(CTX, "Loaded cached tracks"));
        self.ui.set_workflow_enabled(true);
        let count = self.ui.library.tracks().len();
        if count > 0 {
            self.start_automatic_lookup(username, count);
        }
    }

    fn cached_count_matches(&mut self, username: &str, cached: usize, online: Option<u32>) -> bool {
        let cached_text = cached.to_string();
        match online {
            None => {
                self.report(&trf(
                    CTX,
                    "Could not read Last.fm loved-track count for {username}; fetching fresh data instead of trusting {count} cached tracks.",
                    &[("username", username), ("count", &cached_text)],
                ));
                false
            }
            Some(online) if usize::try_from(online).ok() == Some(cached) => {
                self.report(&trf(
                    CTX,
                    "Last.fm reports {online_count} loved tracks for {username}; cached track count matches.",
                    &[("username", username), ("online_count", &online.to_string())],
                ));
                true
            }
            Some(online) => {
                self.report(&trf(
                    CTX,
                    "Last.fm reports {online_count} loved tracks for {username}, but the cache has {cached_count}; fetching fresh data.",
                    &[
                        ("username", username),
                        ("online_count", &online.to_string()),
                        ("cached_count", &cached_text),
                    ],
                ));
                false
            }
        }
    }

    fn start_fresh_fetch(&mut self, username: &str, expected: Option<u32>) {
        log::info!("Fresh fetch requested for Last.fm user {username} (expected={expected:?})");
        match expected {
            Some(count) => self.report(&trf(
                CTX,
                "Starting fresh Last.fm fetch for {username}; {count} tracks expected.",
                &[("username", username), ("count", &count.to_string())],
            )),
            None => self.report(&trf(
                CTX,
                "Starting fresh Last.fm fetch for {username}.",
                &[("username", username)],
            )),
        }
        self.ui.set_fetch_control_state(true, false, true);
        self.fetch_paused = false;
        self.ui
            .set_stage_progress(Stage::Discovery, 0, &tr(CTX, "Starting fetch"));
        let control = FetchControl::new();
        let client = Arc::clone(&self.services.lastfm);
        let repository = Arc::clone(&self.services.repository);
        let name = username.to_owned();
        let worker_control = Arc::clone(&control);
        let id = self.run_worker(
            WorkerKind::Fetch,
            username,
            Some(control),
            move |sender, _cancel| {
                run_fetch_worker(
                    &name,
                    &client,
                    &repository,
                    expected,
                    &worker_control,
                    sender,
                );
            },
        );
        self.active_fetch = Some(id);
    }

    /// Pause or resume the active fetch.
    pub fn toggle_fetch_pause(&mut self) {
        let Some(control) = self
            .active_fetch
            .and_then(|id| self.workers.get(&id))
            .and_then(|worker| worker.fetch_control.clone())
        else {
            return;
        };
        if self.fetch_paused {
            control.resume();
            self.fetch_paused = false;
            self.ui.set_fetch_control_state(true, false, true);
            self.report(&tr(CTX, "Fetch resumed."));
        } else {
            control.pause();
            self.fetch_paused = true;
            self.ui.set_fetch_control_state(true, true, true);
            self.report(&tr(CTX, "Fetch paused."));
        }
    }

    /// Stop the preflight or the active fetch.
    pub fn stop_fetch(&mut self) {
        if let Some((id, _)) = self.fetch_preflight.take() {
            self.cancel_call(id);
            self.ui.set_fetch_control_state(false, false, true);
            self.ui.set_workflow_enabled(true);
            self.report(&tr(CTX, "Stopping fetch."));
            return;
        }
        let Some(worker) = self.active_fetch.and_then(|id| self.workers.get(&id)) else {
            return;
        };
        Self::request_stop(worker);
        self.fetch_paused = false;
        self.ui.set_fetch_control_state(false, false, true);
        self.report(&tr(CTX, "Stopping fetch."));
    }

    // ------------------------------------------------------- lookup / download

    fn resolver(&self) -> YouTubeResolver {
        YouTubeResolver::new(
            Arc::clone(&self.services.runner),
            Arc::clone(&self.limiter),
            &self.services.settings.ytdlp_cookies_browser(),
        )
    }

    fn download_manager(&self) -> DownloadManager {
        let manager = DownloadManager::new(
            Arc::clone(&self.services.runner),
            Arc::clone(&self.limiter),
            &self.services.settings.ytdlp_cookies_browser(),
        );
        match &self.services.download_sleeper {
            Some(sleeper) => manager.with_sleeper(Arc::clone(sleeper)),
            None => manager,
        }
    }

    fn resolve_youtube_urls(
        &mut self,
        username: &str,
        priority: Option<String>,
        max_tracks: Option<usize>,
    ) {
        log::info!("YouTube lookup requested for Last.fm user {username}");
        let priority_text = priority.clone().unwrap_or_else(|| tr(CTX, "none"));
        let limit_text = max_tracks.map_or_else(|| tr(CTX, "all"), |max| max.to_string());
        self.report(&trf(
            CTX,
            "Starting YouTube lookup for {username}; priority={priority}, limit={limit}.",
            &[
                ("username", username),
                ("priority", &priority_text),
                ("limit", &limit_text),
            ],
        ));
        self.ui
            .set_stage_progress(Stage::Lookup, 0, &tr(CTX, "Starting YouTube lookup"));
        let concurrency = usize::from(self.services.settings.download_concurrency());
        self.limiter.configure(concurrency);
        let resolver = self.resolver();
        let repository = Arc::clone(&self.services.repository);
        let name = username.to_owned();
        let request = LookupRequest {
            priority_cache_key: priority,
            max_tracks,
            concurrency,
        };
        self.run_worker(WorkerKind::Lookup, username, None, move |sender, cancel| {
            run_lookup_worker(&name, &resolver, &repository, &request, &cancel, sender);
        });
    }

    fn download_tracks(
        &mut self,
        username: &str,
        priority: Option<String>,
        max_downloads: Option<usize>,
    ) {
        let concurrency = usize::from(self.services.settings.download_concurrency());
        log::info!("Download requested for Last.fm user {username} with concurrency {concurrency}");
        let priority_text = priority.clone().unwrap_or_else(|| tr(CTX, "none"));
        let limit_text = max_downloads.map_or_else(|| tr(CTX, "all"), |max| max.to_string());
        self.report(&trf(
            CTX,
            "Starting downloads for {username}; concurrency={concurrency}, priority={priority}, limit={limit}.",
            &[
                ("username", username),
                ("concurrency", &concurrency.to_string()),
                ("priority", &priority_text),
                ("limit", &limit_text),
            ],
        ));
        self.limiter.configure(concurrency);
        self.ui
            .set_stage_progress(Stage::Download, 0, &tr(CTX, "Starting downloads"));
        let is_bulk = priority.is_none();
        let manager = self.download_manager();
        let repository = Arc::clone(&self.services.repository);
        let name = username.to_owned();
        let request = DownloadRequest {
            priority_cache_key: priority,
            max_downloads,
            concurrency,
        };
        self.run_worker(
            WorkerKind::Download,
            username,
            None,
            move |sender, cancel| {
                run_download_worker(&name, &manager, &repository, &request, &cancel, sender);
            },
        );
        if is_bulk {
            self.download_worker_active = true;
        }
    }

    fn start_automatic_lookup(&mut self, username: &str, count: usize) {
        self.report(&trf(
            CTX,
            "Starting automatic YouTube lookup for {count} fetched tracks.",
            &[("count", &count.to_string())],
        ));
        self.resolve_youtube_urls(username, None, None);
    }

    fn ensure_automatic_lookup(&mut self, username: &str, count: usize) {
        if self.youtube_stop_requested {
            return;
        }
        if self.has_active_kind(WorkerKind::Lookup, username) {
            self.pending_lookup_users.insert(username.to_owned());
            return;
        }
        self.pending_lookup_users.remove(username);
        self.start_automatic_lookup(username, count);
    }

    fn start_automatic_download(&mut self, username: &str) {
        self.report(&tr(
            CTX,
            "Starting automatic download queue for resolved tracks.",
        ));
        self.download_tracks(username, None, None);
    }

    fn ensure_automatic_download(&mut self, username: &str) {
        if self.youtube_stop_requested {
            return;
        }
        if self.download_worker_active || self.has_active_kind(WorkerKind::Download, username) {
            return;
        }
        self.start_automatic_download(username);
    }

    fn start_priority_download(&mut self, username: &str, cache_key: &str) {
        self.report(&tr(CTX, "Starting priority download for selected track."));
        self.download_tracks(username, Some(cache_key.to_owned()), Some(1));
    }

    fn has_active_kind(&self, kind: WorkerKind, username: &str) -> bool {
        self.workers.values().any(|worker| {
            worker.kind == kind
                && worker.username == username
                && worker.generation == self.workflow_generation
        })
    }

    /// Stop YouTube checks and downloads; completed items stay saved.
    pub fn stop_youtube_work(&mut self) {
        self.download_worker_active = false;
        self.youtube_stop_requested = true;
        let username = self.ui.username.clone();
        let mut stopped = false;
        for worker in self.workers.values() {
            if worker.username == username && worker.kind != WorkerKind::Fetch {
                worker.cancel.cancel();
                stopped = true;
            }
        }
        self.pending_lookup_users.remove(&username);
        self.pending_play = None;
        self.pending_retry = None;
        self.ui.set_youtube_work_state(stopped, stopped, false);
        self.report(&tr(
            CTX,
            "Stopping YouTube checks and downloads; completed items remain saved.",
        ));
    }

    /// Resume unresolved checks or queued downloads.
    pub fn resume_youtube_work(&mut self) {
        let username = self.ui.username.clone();
        if username.is_empty() {
            return;
        }
        self.youtube_stop_requested = false;
        self.ui.set_youtube_work_state(false, false, false);
        let tracks = self
            .services
            .repository
            .load_tracks(&username)
            .unwrap_or_default();
        self.report(&tr(CTX, "Resuming YouTube work."));
        if has_lookup_candidates(&tracks) {
            self.ensure_automatic_lookup(&username, tracks.len());
        } else if has_download_candidates(&tracks) {
            self.ensure_automatic_download(&username);
        } else {
            self.report(&tr(CTX, "No YouTube work remains to resume."));
        }
    }

    /// The YouTube button: stop when active, resume when stopped.
    pub fn youtube_button(&mut self) {
        if self.ui.youtube_active {
            self.stop_youtube_work();
        } else if self.ui.youtube_stopped {
            self.resume_youtube_work();
        }
    }

    /// Retry the failed stage of one track with priority.
    pub fn retry_track(&mut self, cache_key: &str) {
        let username = self.ui.username.clone();
        if username.is_empty() {
            self.ui.append_feedback(&tr(
                CTX,
                "Enter a Last.fm username before retrying a track.",
            ));
            return;
        }
        let tracks = self
            .services
            .repository
            .load_tracks(&username)
            .unwrap_or_default();
        let Some(track) = tracks
            .iter()
            .find(|track| track.cache_key() == cache_key)
            .cloned()
        else {
            return;
        };
        if !matches!(
            track.status,
            TrackStatus::NotFound | TrackStatus::LookupFailed | TrackStatus::Failed
        ) {
            return;
        }
        self.youtube_stop_requested = false;
        let has_url = track
            .youtube_url
            .as_deref()
            .is_some_and(|url| !url.is_empty());
        let needs_lookup = track.status != TrackStatus::Failed || !has_url;
        if needs_lookup {
            // Without this the cached `Not found` entry (three attempts) would be
            // restored at once and nothing would be searched; upstream has the
            // same defect (logged in BEHAVIOR_RECORD.md, upstream defects).
            if let Err(error) = self.services.repository.forget_not_found_lookup(cache_key) {
                self.ui.append_error(&error.0);
                return;
            }
        }
        let reset = Track {
            status: if needs_lookup {
                TrackStatus::Fetched
            } else {
                TrackStatus::Queued
            },
            youtube_url: if needs_lookup {
                None
            } else {
                track.youtube_url.clone()
            },
            lookup_attempts: if needs_lookup {
                0
            } else {
                track.lookup_attempts
            },
            error: None,
            ..track
        };
        let updated: Vec<Track> = tracks
            .into_iter()
            .map(|existing| {
                if existing.cache_key() == cache_key {
                    reset.clone()
                } else {
                    existing
                }
            })
            .collect();
        if let Err(error) = self.services.repository.save_tracks(&username, &updated) {
            self.ui.append_error(&error.0);
            return;
        }
        self.ui.set_tracks(updated);
        self.pending_retry = Some(cache_key.to_owned());
        let values = [
            ("artist", reset.artist.as_str()),
            ("title", reset.title.as_str()),
        ];
        if needs_lookup {
            self.report(&trf(
                CTX,
                "Retrying YouTube check for {artist} - {title}.",
                &values,
            ));
            self.resolve_youtube_urls(&username, Some(cache_key.to_owned()), Some(1));
        } else {
            self.report(&trf(
                CTX,
                "Retrying download for {artist} - {title}.",
                &values,
            ));
            self.start_priority_download(&username, cache_key);
        }
    }

    /// Retry the selected track (the visible Retry button).
    pub fn retry_selected(&mut self) {
        let Some(track) = self.ui.library.selected_track().cloned() else {
            return;
        };
        if retry_action(&track).is_some() {
            self.retry_track(&track.cache_key());
        }
    }

    // ------------------------------------------------------------------ unlove

    /// Whether the visible tracks may be unloved right now.
    #[must_use]
    pub fn unlove_availability(&self) -> UnloveAvailability {
        let Some(service) = self
            .scrobbling
            .as_ref()
            .filter(|service| service.can_write_loves())
        else {
            return UnloveAvailability {
                enabled: false,
                reason: tr(CTX, "Connect to Last.fm in Preferences to unlove tracks."),
                account: String::new(),
            };
        };
        let account = service.username();
        let username = &self.ui.username;
        let disabled = |reason: String| UnloveAvailability {
            enabled: false,
            reason,
            account: account.clone(),
        };
        if username.is_empty()
            || username.to_lowercase() != account.to_lowercase()
            || self.username_edit_active
            || self.workflow_username.as_deref() != Some(username.as_str())
        {
            return disabled(trf(
                CTX,
                "Only your own loved tracks can be unloved (connected as {account}).",
                &[("account", &account)],
            ));
        }
        if self.unlove_in_flight.is_some() {
            return disabled(tr(CTX, "Another unlove is still being sent to Last.fm."));
        }
        if self.has_any_worker_for_username(username) {
            return disabled(tr(
                CTX,
                "Wait until fetching and YouTube work have finished, or stop them.",
            ));
        }
        UnloveAvailability {
            enabled: true,
            reason: String::new(),
            account,
        }
    }

    fn has_any_worker_for_username(&self, username: &str) -> bool {
        self.fetch_preflight
            .as_ref()
            .is_some_and(|(_, name)| name == username)
            || self.active_fetch.is_some()
            || self
                .workers
                .values()
                .any(|worker| worker.username == username)
    }

    /// Remember the row whose unlove waits for confirmation.
    pub fn set_pending_unlove_key(&mut self, cache_key: Option<String>) {
        self.pending_unlove = cache_key;
    }

    /// The row whose unlove waits for confirmation.
    #[must_use]
    pub fn pending_unlove_key(&self) -> Option<String> {
        self.pending_unlove.clone()
    }

    /// Unlove a confirmed track on Last.fm, then drop it from the library.
    pub fn unlove_track(&mut self, cache_key: &str) {
        let availability = self.unlove_availability();
        // An enabled availability implies a scrobbling service.
        let Some(service) = self.scrobbling.clone().filter(|_| availability.enabled) else {
            self.ui.append_error(&availability.reason);
            return;
        };
        let username = self.ui.username.clone();
        let Some(track) = self
            .services
            .repository
            .load_tracks(&username)
            .unwrap_or_default()
            .into_iter()
            .find(|track| track.cache_key() == cache_key)
        else {
            return;
        };
        self.unlove_in_flight = Some(cache_key.to_owned());
        self.report(&trf(
            CTX,
            "Unloving {artist} - {title} on Last.fm.",
            &[("artist", &track.artist), ("title", &track.title)],
        ));
        let (artist, title) = (track.artist.clone(), track.title.clone());
        self.spawn_call(CallKind::Unlove { username, track }, move || {
            CallOutput::Unlove(
                service
                    .unlove_track(&artist, &title)
                    .map_err(|error| error.0),
            )
        });
    }

    fn handle_unlove(&mut self, username: &str, track: &Track, result: Result<(), String>) {
        self.unlove_in_flight = None;
        let values = [
            ("artist", track.artist.as_str()),
            ("title", track.title.as_str()),
        ];
        match result {
            Ok(()) => {
                let key = track.cache_key();
                let remaining: Vec<Track> = self
                    .services
                    .repository
                    .load_tracks(username)
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|existing| existing.cache_key() != key)
                    .collect();
                if let Err(error) = self.services.repository.save_tracks(username, &remaining) {
                    self.ui.append_error(&error.0);
                }
                if self.workflow_username.as_deref() == Some(username)
                    && self.ui.username == username
                {
                    self.ui.set_tracks(remaining);
                }
                self.report(&trf(CTX, "Unloved {artist} - {title} on Last.fm.", &values));
            }
            Err(error) => {
                log::warn!(
                    "Unlove failed for {} - {}: {error}",
                    track.artist,
                    track.title
                );
                let mut values = values.to_vec();
                values.push(("error", &error));
                self.ui.append_error(&trf(
                    CTX,
                    "Could not unlove {artist} - {title} on Last.fm: {error}",
                    &values,
                ));
            }
        }
    }

    // -------------------------------------------------------------- appearance

    /// The preferences store.
    #[must_use]
    pub fn settings(&self) -> &Arc<AppSettings> {
        &self.services.settings
    }

    /// Apply and persist a language; dependency status is re-translated.
    pub fn set_language(&mut self, code: &str) {
        let previous_idle = crate::i18n::tr("MainWindow", "Idle");
        let code = crate::i18n::set_language(code);
        self.ui.retranslate_idle_stages(&previous_idle);
        self.services.settings.set_language_code(code);
        self.check_dependencies();
        self.refresh_auth_view();
    }

    /// Persist a theme.
    pub fn set_theme(&mut self, mode: crate::themes::ThemeMode) {
        self.services.settings.set_theme_mode(mode);
        self.ui.revision += 1;
    }

    // ------------------------------------------------------------------ table

    /// Select a row.
    pub fn select(&mut self, cache_key: Option<&str>) {
        self.ui.library.select(cache_key);
        self.ui.revision += 1;
    }

    /// Sort by a column (same column toggles the direction).
    pub fn sort_by(&mut self, column: Column) {
        self.ui.library.sort_by(column);
        self.ui.revision += 1;
    }

    /// Apply the library filter.
    pub fn set_filter(&mut self, text: &str) {
        self.ui.library.set_filter(text);
        self.ui.revision += 1;
    }

    // --------------------------------------------------------------- playback

    /// Play the selection, resume a paused track, or prepare an unavailable one.
    pub fn play_selected_track(&mut self) {
        if self.services.playback.is_paused() {
            self.pause_playback();
            return;
        }
        let selected = match self.ui.library.selected_track().cloned() {
            Some(track) => track,
            None => {
                let randomize = self.ui.randomize;
                let fallback = if randomize {
                    let choose = &mut self.choose;
                    self.ui
                        .library
                        .first_or_random_downloaded(Some(&mut **choose))
                } else {
                    self.ui.library.first_or_random_downloaded(None)
                };
                let Some(track) = fallback else {
                    self.ui
                        .append_feedback(&tr(CTX, "Select a downloaded track before playing."));
                    return;
                };
                self.ui.library.select(Some(&track.cache_key()));
                track
            }
        };
        self.play_track(&selected);
    }

    /// Toggle pause/resume.
    pub fn pause_playback(&mut self) {
        let paused = self.services.playback.is_paused();
        let result = if paused {
            self.services.playback.resume()
        } else {
            self.services.playback.pause()
        };
        if let Err(error) = result {
            self.ui.append_error(&error.0);
            return;
        }
        if paused {
            self.report(&tr(CTX, "Playback resumed."));
            self.ui.set_playback_controls(true, false);
        } else {
            self.report(&tr(CTX, "Playback paused."));
            self.ui.set_playback_controls(true, true);
        }
    }

    fn clear_playback_ui(&mut self) {
        self.ui.set_now_playing(None);
        self.ui.set_artist_image(None, None, None);
        self.ui.set_playback_timeline(0, 0);
        self.ui.set_playback_controls(false, false);
        self.scrobble_submitted = false;
        self.playback_start_time = None;
    }

    /// Stop playback.
    pub fn stop_playback(&mut self) {
        if self.services.playback.stop().is_none() {
            self.ui
                .append_feedback(&tr(CTX, "No track is currently playing."));
            return;
        }
        self.clear_playback_ui();
        self.report(&tr(CTX, "Playback stopped."));
    }

    /// Skip to the next track using the continuation rules.
    pub fn play_next_track(&mut self) {
        let Some(current) = self.services.playback.current_track().cloned() else {
            self.ui
                .append_feedback(&tr(CTX, "No track is currently playing."));
            return;
        };
        self.continue_playback_from(&current.cache_key());
    }

    /// Seek and restart the scrobble threshold from the new position.
    pub fn seek_playback(&mut self, position_ms: u64) {
        if let Err(error) = self.services.playback.seek(position_ms) {
            self.ui.append_error(&error.0);
            return;
        }
        self.scrobble_submitted = false;
        self.scrobble_seek_start_ms = position_ms;
        let (position, duration) = (
            self.services.playback.position_ms(),
            self.services.playback.duration_ms(),
        );
        self.ui.set_playback_timeline(position, duration);
        self.report(&trf(
            CTX,
            "Seeked playback to {seconds} seconds.",
            &[("seconds", &(position_ms / 1000).to_string())],
        ));
    }

    /// Apply and persist the volume.
    pub fn set_volume(&mut self, volume: u8) {
        self.ui.volume = volume.min(100);
        self.services.playback.set_volume(i64::from(volume));
        self.services.settings.set_volume_percent(i64::from(volume));
    }

    /// Apply and persist muting.
    pub fn set_muted(&mut self, muted: bool) {
        self.ui.muted = muted;
        self.services.playback.set_muted(muted);
        self.services.settings.set_muted(muted);
    }

    /// Persist randomized continuation.
    pub fn set_randomize(&mut self, enabled: bool) {
        self.ui.randomize = enabled;
        self.services.settings.set_randomize_playback(enabled);
    }

    fn play_track(&mut self, track: &Track) {
        let available = track.status == TrackStatus::Downloaded
            && track
                .local_path
                .as_deref()
                .is_some_and(|path| Path::new(path).is_file());
        if !available {
            self.prepare_for_playback(track);
            return;
        }
        if let Err(error) = self.services.playback.play(track) {
            self.ui.append_error(&error.0);
            return;
        }
        self.services.playback.set_volume(i64::from(self.ui.volume));
        self.services.playback.set_muted(self.ui.muted);
        self.ui.set_now_playing(Some(track));
        self.ui.set_playback_controls(true, false);
        let (position, duration) = (
            self.services.playback.position_ms(),
            self.services.playback.duration_ms(),
        );
        self.ui.set_playback_timeline(position, duration);
        self.load_artist_image(&track.artist);
        self.scrobble_submitted = false;
        self.scrobble_seek_start_ms = 0;
        self.playback_start_time = Some(unix_now());
        let values = [
            ("artist", track.artist.as_str()),
            ("title", track.title.as_str()),
        ];
        if let Some(service) = self.scrobbling.clone() {
            self.report(&trf(
                CTX,
                "Updating Last.fm now-playing for {artist} - {title}.",
                &values,
            ));
            let (artist, title, seconds) =
                (track.artist.clone(), track.title.clone(), duration / 1000);
            self.spawn_call(CallKind::FireAndForget, move || {
                service.update_now_playing(&artist, &title, seconds);
                CallOutput::Done
            });
        }
        self.report(&trf(CTX, "Playing {artist} - {title}.", &values));
    }

    fn prepare_for_playback(&mut self, track: &Track) {
        let username = self.ui.username.clone();
        if username.is_empty() {
            self.ui.append_feedback(&tr(
                CTX,
                "Enter a Last.fm username before preparing playback.",
            ));
            return;
        }
        self.youtube_stop_requested = false;
        let key = track.cache_key();
        self.pending_play = Some(key.clone());
        if let Err(error) = self
            .services
            .repository
            .merge_tracks(&username, self.ui.library.tracks())
        {
            self.ui.append_error(&error.0);
        }
        self.report(&trf(
            CTX,
            "Preparing {artist} - {title} for playback.",
            &[("artist", &track.artist), ("title", &track.title)],
        ));
        if track.youtube_url.is_some() {
            self.start_priority_download(&username, &key);
        } else {
            self.resolve_youtube_urls(&username, Some(key), Some(1));
        }
    }

    fn play_prepared_track(&mut self, cache_key: &str) {
        let Some(track) = self.ui.library.track(cache_key).cloned() else {
            return;
        };
        if track.status != TrackStatus::Downloaded {
            return;
        }
        self.pending_play = None;
        self.play_track(&track);
    }

    fn load_artist_image(&mut self, artist: &str) {
        if !self.services.artist_images_enabled {
            return;
        }
        if let Some(cached) = self.artist_image_cache.get(artist).cloned() {
            self.show_artist_image(&cached);
            return;
        }
        self.ui
            .set_artist_image(None, None, Some(artist.to_owned()));
        let client = Arc::clone(&self.services.lastfm);
        let name = artist.to_owned();
        self.spawn_call(CallKind::ArtistImage, move || {
            CallOutput::ArtistImage(Box::new(
                client
                    .fetch_artist_image(&name)
                    .map_err(|error| error.message),
            ))
        });
    }

    fn handle_artist_image(&mut self, result: Result<ArtistImage, String>) {
        let image = match result {
            Ok(image) => image,
            Err(error) => {
                log::warn!("Artist image lookup failed: {error}");
                return;
            }
        };
        self.artist_image_cache
            .insert(image.artist.clone(), image.clone());
        let current = self
            .services
            .playback
            .current_track()
            .map(|track| track.artist.clone());
        if current.as_deref() == Some(image.artist.as_str()) {
            self.show_artist_image(&image);
        }
    }

    fn show_artist_image(&mut self, image: &ArtistImage) {
        self.ui.set_artist_image(
            image.image_bytes.clone(),
            Some(image.page_url.clone()),
            Some(image.artist.clone()),
        );
    }

    /// Open the artist page of the artwork.
    pub fn open_artist_page(&mut self) {
        let Some(url) = self.ui.artist_page_url.clone() else {
            return;
        };
        if !self.services.desktop.open_artist_page(&url) {
            self.ui.append_error(&trf(
                CTX,
                "Could not open artist page: {url}",
                &[("url", &url)],
            ));
        }
    }

    /// Open the data folder in the file manager.
    pub fn open_data_folder(&mut self) {
        let path = self.services.repository.data_dir().to_path_buf();
        if let Err(error) = std::fs::create_dir_all(&path) {
            self.ui.append_error(&trf(
                CTX,
                "Could not open data folder: {error}",
                &[("error", &error.to_string())],
            ));
            return;
        }
        let shown = path.display().to_string();
        if self.services.desktop.open_folder(&path) {
            self.report(&trf(CTX, "Opened data folder: {path}", &[("path", &shown)]));
        } else {
            self.ui.append_error(&trf(
                CTX,
                "Could not open data folder: {path}",
                &[("path", &shown)],
            ));
        }
    }

    fn maybe_scrobble(&mut self, position_ms: u64, duration_ms: u64) {
        let Some(service) = self.scrobbling.clone() else {
            return;
        };
        let Some(timestamp) = self.playback_start_time else {
            return;
        };
        let elapsed = position_ms.saturating_sub(self.scrobble_seek_start_ms);
        #[allow(clippy::cast_precision_loss)] // millisecond durations are far below 2^52
        let below_threshold = (elapsed as f64) < SCROBBLE_THRESHOLD * duration_ms as f64;
        if self.scrobble_submitted || duration_ms == 0 || below_threshold {
            return;
        }
        let Some(track) = self.services.playback.current_track().cloned() else {
            return;
        };
        self.scrobble_submitted = true;
        self.report(&trf(
            CTX,
            "Submitting Last.fm scrobble for {artist} - {title}.",
            &[("artist", &track.artist), ("title", &track.title)],
        ));
        let seconds = duration_ms / 1000;
        self.spawn_call(CallKind::FireAndForget, move || {
            service.scrobble(&track.artist, &track.title, timestamp, seconds);
            CallOutput::Done
        });
    }

    fn handle_playback_finished(&mut self) {
        let Some(finished) = self.services.playback.finish_current() else {
            return;
        };
        self.clear_playback_ui();
        self.report(&trf(
            CTX,
            "Finished playback for {artist} - {title}.",
            &[("artist", &finished.artist), ("title", &finished.title)],
        ));
        self.continue_playback_from(&finished.cache_key());
    }

    /// A track that cannot be decoded stops playback instead of continuing, so
    /// several broken files never turn into a skip loop.
    fn handle_playback_failed(&mut self, message: &str) {
        if self.services.playback.stop().is_none() {
            return;
        }
        self.clear_playback_ui();
        self.ui.append_error(message);
    }

    fn continue_playback_from(&mut self, cache_key: &str) {
        let next = if self.ui.randomize {
            let choose = &mut self.choose;
            self.ui
                .library
                .random_track_excluding(cache_key, &mut **choose)
        } else {
            self.ui.library.next_track_after(cache_key)
        };
        let Some(track) = next else {
            self.report(&tr(CTX, "Playback finished."));
            return;
        };
        self.ui.library.select(Some(&track.cache_key()));
        let values = [
            ("artist", track.artist.as_str()),
            ("title", track.title.as_str()),
        ];
        if self.ui.randomize {
            self.report(&trf(
                CTX,
                "Continuing with random track: {artist} - {title}.",
                &values,
            ));
        } else {
            self.report(&trf(
                CTX,
                "Continuing with next track: {artist} - {title}.",
                &values,
            ));
        }
        self.play_track(&track);
    }

    // ------------------------------------------------------------- preferences

    /// Refresh the Last.fm section of Preferences.
    pub fn refresh_auth_view(&mut self) {
        let auth = &mut self.ui.auth;
        let Some(service) = self
            .scrobbling
            .as_ref()
            .filter(|service| service.has_api_credentials())
        else {
            auth.status = tr(
                "PreferencesDialog",
                "⚠ API credentials not configured.\nSet LASTFM_API_KEY and LASTFM_API_SECRET environment variables.",
            );
            auth.can_authenticate = false;
            auth.can_confirm = false;
            auth.can_disconnect = false;
            auth.scrobbling_available = false;
            self.ui.revision += 1;
            return;
        };
        auth.scrobbling_available = true;
        auth.scrobbling_enabled = service.scrobbling_enabled();
        if service.is_authenticated() {
            auth.status = trf(
                "PreferencesDialog",
                "🟢 Connected as {username}",
                &[("username", &service.username())],
            );
            auth.can_authenticate = false;
            auth.can_confirm = false;
            auth.can_disconnect = true;
        } else if service.auth_in_progress() {
            auth.status = tr(
                "PreferencesDialog",
                "🔵 Browser opened — authorize the app, then click «I've authorized».",
            );
            auth.can_authenticate = false;
            auth.can_confirm = true;
            auth.can_disconnect = false;
        } else {
            auth.status = tr("PreferencesDialog", "🔴 Not connected");
            auth.can_authenticate = true;
            auth.can_confirm = false;
            auth.can_disconnect = false;
        }
        self.ui.revision += 1;
    }

    fn set_auth_busy(&mut self, message: &str) {
        message.clone_into(&mut self.ui.auth.status);
        self.ui.auth.can_authenticate = false;
        self.ui.auth.can_confirm = false;
        self.ui.auth.can_disconnect = false;
        self.ui.revision += 1;
    }

    /// Preferences opened.
    pub fn open_preferences(&mut self) {
        self.report(&tr(CTX, "Opening preferences."));
        self.refresh_auth_view();
    }

    /// "Authenticate with Last.fm".
    pub fn authenticate(&mut self) {
        let Some(service) = self.scrobbling.clone() else {
            return;
        };
        self.set_auth_busy(&tr("PreferencesDialog", "Starting Last.fm authentication…"));
        self.spawn_call(CallKind::AuthStart, move || {
            CallOutput::AuthUrl(service.start_web_auth())
        });
    }

    fn handle_auth_started(&mut self, url: Option<String>) {
        self.refresh_auth_view();
        match url {
            None => {
                self.ui.auth.status = tr(
                    "PreferencesDialog",
                    "⚠ Could not start authentication. Check API credentials.",
                );
            }
            Some(url) => {
                if !self.services.desktop.open_url(&url) {
                    self.ui.auth.status = trf(
                        "PreferencesDialog",
                        "⚠ Could not open the browser. Open this authorization link manually: {url}",
                        &[("url", &url)],
                    );
                }
            }
        }
        self.ui.revision += 1;
    }

    /// "I've authorized".
    pub fn confirm_authorization(&mut self) {
        let Some(service) = self.scrobbling.clone() else {
            return;
        };
        self.set_auth_busy(&tr(
            "PreferencesDialog",
            "Confirming Last.fm authorization…",
        ));
        self.spawn_call(CallKind::AuthComplete, move || {
            CallOutput::AuthDone(service.complete_web_auth())
        });
    }

    fn handle_auth_completed(&mut self, done: bool) {
        self.refresh_auth_view();
        if !done {
            self.ui.auth.status = tr(
                "PreferencesDialog",
                "⚠ Authorization not confirmed yet. Authorize in the browser, then try again.",
            );
            self.ui.revision += 1;
        }
    }

    /// "Disconnect".
    pub fn disconnect_lastfm(&mut self) {
        if let Some(service) = &self.scrobbling {
            service.disconnect();
        }
        self.refresh_auth_view();
    }

    /// Scrobbling checkbox.
    pub fn set_scrobbling_enabled(&mut self, enabled: bool) {
        let Some(service) = &self.scrobbling else {
            return;
        };
        service.set_scrobbling_enabled(enabled);
        self.services.settings.set_scrobbling_enabled(enabled);
        self.refresh_auth_view();
    }

    /// Cookie browser selection.
    pub fn set_cookies_browser(&mut self, browser: &str) {
        self.services.settings.set_ytdlp_cookies_browser(browser);
    }

    /// Parallel-work limit.
    pub fn set_download_concurrency(&mut self, value: i64) {
        self.services.settings.set_download_concurrency(value);
    }

    /// Data-retention choice.
    pub fn set_keep_data_on_quit(&mut self, keep: bool) {
        self.services.settings.set_keep_data_on_quit(keep);
    }

    /// Preferences closed: cancel pending auth and save the session.
    pub fn close_preferences(&mut self) {
        let auth_pending = self
            .calls
            .values()
            .any(|call| matches!(call.kind, CallKind::AuthStart | CallKind::AuthComplete));
        for call in self.calls.values_mut() {
            if matches!(call.kind, CallKind::AuthStart | CallKind::AuthComplete) {
                call.cancelled = true;
            }
        }
        if auth_pending && let Some(service) = &self.scrobbling {
            service.cancel_pending_authentication();
        }
        let Some(service) = self.scrobbling.clone() else {
            self.report(&tr(
                CTX,
                "Preferences closed; no Last.fm scrobbling service is active.",
            ));
            return;
        };
        self.services
            .settings
            .set_scrobbling_enabled(service.scrobbling_enabled());
        if let Err(error) = self
            .services
            .repository
            .save_credentials(&service.credentials())
        {
            self.ui.append_error(&error.0);
        }
        let username = service.username();
        let shown = if username.is_empty() {
            tr(CTX, "no user")
        } else {
            username
        };
        self.report(&trf(
            CTX,
            "Saved Last.fm scrobbling preferences for {username}.",
            &[("username", &shown)],
        ));
    }

    // ------------------------------------------------------------------ workers

    fn run_worker<F>(
        &mut self,
        kind: WorkerKind,
        username: &str,
        fetch_control: Option<Arc<FetchControl>>,
        body: F,
    ) -> u64
    where
        F: FnOnce(&dyn Fn(WorkflowEvent), CancelToken) + Send + 'static,
    {
        let (id, cancel) = self.register_worker(kind, username, fetch_control);
        let sender = self.sender.clone();
        let handle = std::thread::Builder::new()
            .name(format!("{kind:?}-worker"))
            .spawn(move || {
                let emit = |event| {
                    // The receiver lives as long as the controller.
                    let _ = sender.send(Message::Workflow(id, event));
                };
                body(&emit, cancel);
                let _ = sender.send(Message::WorkflowFinished(id));
            });
        self.adopt_worker_thread(id, handle);
        id
    }

    /// Book-keeping for a new worker: its id and cancel token.
    fn register_worker(
        &mut self,
        kind: WorkerKind,
        username: &str,
        fetch_control: Option<Arc<FetchControl>>,
    ) -> (u64, CancelToken) {
        log::info!("Preparing {kind:?} worker on background thread");
        self.running_worker_count += 1;
        self.ui.set_workflow_enabled(false);
        let id = self.next_id();
        let cancel = CancelToken::new();
        self.workers.insert(
            id,
            WorkflowWorker {
                kind,
                username: username.to_owned(),
                generation: self.workflow_generation,
                cancel: cancel.clone(),
                fetch_control,
            },
        );
        if kind != WorkerKind::Fetch {
            self.ui.set_youtube_work_state(true, false, false);
        }
        (id, cancel)
    }

    /// Keep the worker thread, or report a failed spawn and finish the worker.
    fn adopt_worker_thread(&mut self, id: u64, spawned: std::io::Result<JoinHandle<()>>) {
        match spawned {
            Ok(handle) => self.threads.push(handle),
            Err(error) => {
                self.ui.append_error(&error.to_string());
                let _ = self.sender.send(Message::WorkflowFinished(id));
            }
        }
    }

    fn spawn_call<F>(&mut self, kind: CallKind, operation: F) -> u64
    where
        F: FnOnce() -> CallOutput + Send + 'static,
    {
        let id = self.next_id();
        self.calls.insert(
            id,
            CallEntry {
                kind,
                cancelled: false,
            },
        );
        let sender = self.sender.clone();
        let spawned = std::thread::Builder::new()
            .name("service-call".into())
            .spawn(move || {
                let _ = sender.send(Message::Call(id, operation()));
            });
        self.adopt_call_thread(id, spawned);
        id
    }

    /// Keep the call thread, or report a failed spawn and forget the call.
    fn adopt_call_thread(&mut self, id: u64, spawned: std::io::Result<JoinHandle<()>>) {
        match spawned {
            Ok(handle) => self.threads.push(handle),
            Err(error) => {
                self.calls.remove(&id);
                self.ui.append_error(&error.to_string());
            }
        }
    }

    /// Apply worker results and playback events; call regularly on the UI thread.
    pub fn tick(&mut self) {
        while let Ok(message) = self.receiver.try_recv() {
            self.handle_message(message);
        }
        self.threads.retain(|handle| !handle.is_finished());
        for event in self.services.playback.poll_events() {
            match event {
                PlaybackEvent::Finished => self.handle_playback_finished(),
                PlaybackEvent::Failed(message) => self.handle_playback_failed(&message),
            }
        }
        if self.services.playback.current_track().is_some() {
            let (position, duration) = (
                self.services.playback.position_ms(),
                self.services.playback.duration_ms(),
            );
            if (position, duration) != (self.ui.position_ms, self.ui.duration_ms) {
                self.ui.set_playback_timeline(position, duration);
            }
            self.maybe_scrobble(position, duration);
        }
    }

    /// Process messages until `done` holds or `timeout` elapses (tests and e2e).
    pub fn tick_until(&mut self, timeout: Duration, mut done: impl FnMut(&Self) -> bool) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            self.tick();
            let finished = done(self);
            if finished || deadline_passed_after_pause(deadline) {
                return finished;
            }
        }
    }
    /// Whether any worker or service call is still running.
    #[must_use]
    pub fn is_busy(&self) -> bool {
        !self.workers.is_empty() || !self.calls.is_empty()
    }

    fn handle_message(&mut self, message: Message) {
        match message {
            Message::Workflow(id, event) => self.handle_workflow_event(id, event),
            Message::WorkflowFinished(id) => {
                self.complete_worker_run();
                self.forget_worker(id);
            }
            Message::Call(id, output) => {
                let Some(entry) = self.calls.remove(&id) else {
                    return;
                };
                if self
                    .fetch_preflight
                    .as_ref()
                    .is_some_and(|(pre, _)| *pre == id)
                {
                    self.fetch_preflight = None;
                }
                if entry.cancelled {
                    return;
                }
                self.handle_call(entry.kind, output);
            }
        }
    }

    fn handle_call(&mut self, kind: CallKind, output: CallOutput) {
        match (kind, output) {
            (
                CallKind::Preflight {
                    username,
                    generation,
                    cached,
                },
                CallOutput::Count(result),
            ) => {
                self.handle_preflight(&username, generation, cached, result);
            }
            (CallKind::Connect, CallOutput::Connected(connected)) => {
                match (connected, self.scrobbling.as_ref()) {
                    (true, Some(service)) => {
                        let username = service.username();
                        self.report(&trf(
                            CTX,
                            "Connected Last.fm scrobbling as {username}.",
                            &[("username", &username)],
                        ));
                    }
                    _ => self.report(&tr(
                        CTX,
                        "Stored Last.fm session key could not be verified; scrobbling remains disconnected.",
                    )),
                }
                self.refresh_auth_view();
            }
            (CallKind::Unlove { username, track }, CallOutput::Unlove(result)) => {
                self.handle_unlove(&username, &track, result);
            }
            (CallKind::ArtistImage, CallOutput::ArtistImage(result)) => {
                self.handle_artist_image(*result)
            }
            (CallKind::AuthStart, CallOutput::AuthUrl(url)) => self.handle_auth_started(url),
            (CallKind::AuthComplete, CallOutput::AuthDone(done)) => {
                self.handle_auth_completed(done)
            }
            _ => {}
        }
    }

    fn handle_workflow_event(&mut self, id: u64, event: WorkflowEvent) {
        let Some(worker) = self.workers.get(&id) else {
            return;
        };
        let (username, generation, stage) = (
            worker.username.clone(),
            worker.generation,
            worker.kind.stage(),
        );
        if !self.is_current_context(&username, generation) {
            return;
        }
        match event {
            WorkflowEvent::Progress(value, label) => {
                self.ui.set_stage_progress(stage, value, &label)
            }
            WorkflowEvent::Error(message) => {
                log::error!("Worker error: {message}");
                self.ui.append_error(&message);
                self.ui.set_stage_progress(stage, 0, &tr(CTX, "Failed"));
            }
            WorkflowEvent::Partial(tracks) => self.handle_tracks_updated(&username, &tracks),
            WorkflowEvent::Loaded(tracks) => self.handle_tracks_loaded(&username, tracks),
            WorkflowEvent::Stopped(tracks) => self.handle_fetch_stopped(&username, tracks),
            WorkflowEvent::TrackUpdated(track) => self.handle_track_updated(&username, &track),
            WorkflowEvent::Resolved => self.handle_tracks_resolved(&username),
            WorkflowEvent::Downloaded => self.handle_tracks_downloaded(&username),
        }
    }

    fn handle_tracks_updated(&mut self, username: &str, tracks: &[Track]) {
        let merged = merge_track_updates(self.ui.library.tracks(), tracks);
        let total = merged.len();
        self.ui.set_tracks(merged);
        log::info!(
            "Loaded {} partial fetched tracks into UI for {username}",
            tracks.len()
        );
        let count = tracks.len().to_string();
        self.report(&trf(
            CTX,
            "Fetch progress for {username}: {count} tracks are visible now.",
            &[("username", username), ("count", &count)],
        ));
        self.ui.show_status(&trf(
            CTX,
            "Fetched {count} tracks for {username}",
            &[("count", &count), ("username", username)],
        ));
        if has_lookup_candidates(self.ui.library.tracks()) {
            self.ensure_automatic_lookup(username, total);
        }
    }

    fn handle_tracks_loaded(&mut self, username: &str, tracks: Vec<Track>) {
        let count = tracks.len();
        let needs_lookup = has_lookup_candidates(&tracks);
        self.ui.set_tracks(tracks);
        self.report(&trf(
            CTX,
            "Fetched and stored {count} tracks for {username}.",
            &[("count", &count.to_string()), ("username", username)],
        ));
        self.active_fetch = None;
        self.fetch_paused = false;
        self.ui.set_fetch_control_state(false, false, true);
        if needs_lookup {
            self.ensure_automatic_lookup(username, count);
        }
    }

    fn handle_fetch_stopped(&mut self, username: &str, tracks: Vec<Track>) {
        self.active_fetch = None;
        self.fetch_paused = false;
        self.ui.set_fetch_control_state(false, false, true);
        let count = tracks.len();
        self.ui.set_tracks(tracks);
        self.report(&trf(
            CTX,
            "Stopped fetch for {username} after {count} tracks.",
            &[("username", username), ("count", &count.to_string())],
        ));
    }

    fn handle_track_updated(&mut self, username: &str, track: &Track) {
        self.ui.update_track(track);
        let status = track.status.as_str();
        self.report(&trf(
            CTX,
            "Track update from {username}: {artist} - {title} is now {status}.",
            &[
                ("username", username),
                ("artist", &track.artist),
                ("title", &track.title),
                ("status", status),
            ],
        ));
        if track.status == TrackStatus::Queued && track.youtube_url.is_some() {
            let key = track.cache_key();
            if self.pending_play.as_deref() == Some(key.as_str())
                || self.pending_retry.as_deref() == Some(key.as_str())
            {
                self.start_priority_download(username, &key);
            } else if !self.youtube_stop_requested {
                self.ensure_automatic_download(username);
            }
        }
    }

    fn handle_tracks_resolved(&mut self, username: &str) {
        let current = self
            .services
            .repository
            .load_tracks(username)
            .unwrap_or_default();
        let resolved = current.iter().filter(|t| t.youtube_url.is_some()).count();
        let not_found = current
            .iter()
            .filter(|t| t.status == TrackStatus::NotFound)
            .count();
        let count = current.len();
        self.ui.set_tracks(current.clone());
        if self.youtube_stop_requested {
            self.report(&tr(
                CTX,
                "YouTube work stopped; completed items remain saved.",
            ));
            return;
        }
        self.report(&trf(
            CTX,
            "Resolved YouTube URLs for {resolved_count}/{count} tracks; {not_found_count} were not found.",
            &[
                ("count", &count.to_string()),
                ("resolved_count", &resolved.to_string()),
                ("not_found_count", &not_found.to_string()),
            ],
        ));
        let has_url = |key: &Option<String>| {
            key.as_ref().is_some_and(|key| {
                current
                    .iter()
                    .any(|t| &t.cache_key() == key && t.youtube_url.is_some())
            })
        };
        if has_url(&self.pending_play) {
            let key = self.pending_play.clone().unwrap_or_default();
            self.start_priority_download(username, &key);
        } else if has_url(&self.pending_retry) {
            let key = self.pending_retry.clone().unwrap_or_default();
            self.start_priority_download(username, &key);
        } else if has_download_candidates(&current) {
            self.ensure_automatic_download(username);
        } else {
            self.report(&tr(CTX, "No queued tracks are ready for download."));
        }
    }

    fn handle_tracks_downloaded(&mut self, username: &str) {
        let was_bulk = self.download_worker_active;
        let stop_requested = self.youtube_stop_requested;
        self.download_worker_active = false;
        let current = self
            .services
            .repository
            .load_tracks(username)
            .unwrap_or_default();
        let downloaded = current
            .iter()
            .filter(|t| t.status == TrackStatus::Downloaded)
            .count();
        let failed = current
            .iter()
            .filter(|t| t.status == TrackStatus::Failed)
            .count();
        let count = current.len();
        self.ui.set_tracks(current.clone());
        if stop_requested {
            self.report(&tr(
                CTX,
                "YouTube work stopped; completed items remain saved.",
            ));
        } else {
            self.report(&trf(
                CTX,
                "Download run for {username} finished: {downloaded_count}/{count} tracks downloaded, {failed_count} failed.",
                &[
                    ("count", &count.to_string()),
                    ("username", username),
                    ("downloaded_count", &downloaded.to_string()),
                    ("failed_count", &failed.to_string()),
                ],
            ));
        }
        if let Some(key) = self.pending_play.clone() {
            self.play_prepared_track(&key);
            return;
        }
        if self.pending_retry.take().is_some() {
            return;
        }
        if was_bulk && !stop_requested && has_download_candidates(&current) {
            self.ensure_automatic_download(username);
        }
    }

    fn complete_worker_run(&mut self) {
        self.running_worker_count = self.running_worker_count.saturating_sub(1);
        if self.running_worker_count == 0 {
            self.ui.set_workflow_enabled(true);
            self.ui.set_fetch_control_state(false, false, true);
            self.report(&tr(
                CTX,
                "All background work is finished; controls are enabled again.",
            ));
        }
    }

    fn forget_worker(&mut self, id: u64) {
        let Some(worker) = self.workers.remove(&id) else {
            return;
        };
        if self.active_fetch == Some(id) {
            self.active_fetch = None;
            self.fetch_paused = false;
        }
        let current = self.is_current_context(&worker.username, worker.generation);
        let username = worker.username;
        if current && worker.kind == WorkerKind::Lookup && !self.youtube_stop_requested {
            let tracks = self
                .services
                .repository
                .load_tracks(&username)
                .unwrap_or_default();
            if self.pending_lookup_users.remove(&username) && has_lookup_candidates(&tracks) {
                self.ensure_automatic_lookup(&username, tracks.len());
            }
            if has_download_candidates(&tracks) {
                self.ensure_automatic_download(&username);
            }
        }
        if worker.kind == WorkerKind::Download
            && !self
                .workers
                .values()
                .any(|other| other.kind == WorkerKind::Download)
        {
            // A bulk download that ended with an error never reaches
            // handle_tracks_downloaded; without this the flag would block
            // automatic downloads until the username changes.
            self.download_worker_active = false;
        }
        if current && worker.kind == WorkerKind::Download {
            let tracks = self
                .services
                .repository
                .load_tracks(&username)
                .unwrap_or_default();
            if has_download_candidates(&tracks) && !self.youtube_stop_requested {
                self.ensure_automatic_download(&username);
            }
        }
        if current && worker.kind != WorkerKind::Fetch {
            self.update_youtube_work_state(&username);
        }
        log::info!("Worker released; active_workers={}", self.workers.len());
    }

    fn update_youtube_work_state(&mut self, username: &str) {
        if self.has_active_kind(WorkerKind::Lookup, username)
            || self.has_active_kind(WorkerKind::Download, username)
        {
            let stopping = self.youtube_stop_requested;
            self.ui.set_youtube_work_state(true, stopping, false);
            return;
        }
        let tracks = self
            .services
            .repository
            .load_tracks(username)
            .unwrap_or_default();
        let resumable = has_lookup_candidates(&tracks) || has_download_candidates(&tracks);
        let stopped = self.youtube_stop_requested && resumable;
        self.ui.set_youtube_work_state(false, false, stopped);
    }

    // ------------------------------------------------------------------- quit

    /// Cancel all work, join the threads (bounded) and apply data retention.
    pub fn shutdown(&mut self) {
        log::info!(
            "Shutting down; stopping {} workers and {} calls",
            self.workers.len(),
            self.calls.len()
        );
        for worker in self.workers.values() {
            Self::request_stop(worker);
        }
        for call in self.calls.values_mut() {
            call.cancelled = true;
        }
        join_until(
            std::mem::take(&mut self.threads),
            Instant::now() + SHUTDOWN_TIMEOUT,
        );
        let _ = self.services.playback.stop();
        self.services.settings.set_last_username(&self.ui.username);
        if !self.services.settings.keep_data_on_quit() {
            self.services.repository.wipe();
        }
    }
}

/// True once `deadline` has passed; otherwise waits a moment and returns false.
fn deadline_passed_after_pause(deadline: Instant) -> bool {
    if Instant::now() >= deadline {
        return true;
    }
    std::thread::sleep(Duration::from_millis(10));
    false
}

/// Join the threads that finish before `deadline`; leave the others detached.
fn join_until(threads: Vec<JoinHandle<()>>, deadline: Instant) {
    for handle in threads {
        while !handle.is_finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        if handle.is_finished() {
            let _ = handle.join();
        }
    }
}

/// Seconds since the Unix epoch.
fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX)
        })
}

/// Tracks still waiting for a YouTube check.
#[must_use]
pub fn has_lookup_candidates(tracks: &[Track]) -> bool {
    tracks
        .iter()
        .any(|track| track.youtube_url.is_none() && track.status == TrackStatus::Fetched)
}

/// Tracks with a URL that still need a download.
#[must_use]
pub fn has_download_candidates(tracks: &[Track]) -> bool {
    tracks.iter().any(|track| {
        track.youtube_url.is_some()
            && !matches!(
                track.status,
                TrackStatus::Downloaded
                    | TrackStatus::NotFound
                    | TrackStatus::LookupFailed
                    | TrackStatus::Failed
            )
    })
}

fn run_fetch_worker(
    username: &str,
    client: &LastFmClient,
    repository: &JsonTrackRepository,
    expected: Option<u32>,
    control: &FetchControl,
    emit: &dyn Fn(WorkflowEvent),
) {
    log::info!("Worker started fetching loved tracks for {username}");
    emit(WorkflowEvent::Progress(
        0,
        trf(
            "FetchLovedTracksWorker",
            "Looking up Last.fm user {username}",
            &[("username", username)],
        ),
    ));
    let reported = Mutex::new(HashSet::new());
    let result = client.fetch_and_store_loved_tracks(
        username,
        repository,
        &mut |progress| {
            let total = progress.total_count.or(expected).map_or(0, u64::from);
            let fetched = u64::try_from(progress.fetched_count).unwrap_or(u64::MAX);
            let percent = fetched
                .saturating_mul(100)
                .checked_div(total)
                .map_or(0, |value| u8::try_from(value.min(99)).unwrap_or(99));
            emit(WorkflowEvent::Progress(percent, progress.message));
        },
        &mut |tracks| {
            let mut reported = reported
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let new: Vec<Track> = tracks
                .iter()
                .filter(|track| !reported.contains(&track.cache_key()))
                .cloned()
                .collect();
            if let Err(error) = repository.append_track_updates(username, &new) {
                log::error!("Could not journal fetched tracks: {error}");
            }
            reported.extend(new.iter().map(Track::cache_key));
            emit(WorkflowEvent::Partial(tracks));
        },
        control,
    );
    match result {
        Ok(tracks) if control.is_stopped() => {
            emit(WorkflowEvent::Progress(
                0,
                trf(
                    "FetchLovedTracksWorker",
                    "Stopped fetch after {count} tracks",
                    &[("count", &tracks.len().to_string())],
                ),
            ));
            emit(WorkflowEvent::Stopped(tracks));
        }
        Ok(tracks) => {
            emit(WorkflowEvent::Progress(
                100,
                trf(
                    "FetchLovedTracksWorker",
                    "Fetched {count} tracks",
                    &[("count", &tracks.len().to_string())],
                ),
            ));
            emit(WorkflowEvent::Loaded(tracks));
        }
        Err(error) => {
            log::error!("Loved-track fetch failed for {username}: {error}");
            emit(WorkflowEvent::Error(error.message));
        }
    }
}

fn run_lookup_worker(
    username: &str,
    resolver: &YouTubeResolver,
    repository: &JsonTrackRepository,
    request: &LookupRequest,
    cancel: &CancelToken,
    emit: &dyn Fn(WorkflowEvent),
) {
    emit(WorkflowEvent::Progress(
        0,
        trf(
            "LookupTracksWorker",
            "Resolving YouTube URLs for {username}",
            &[("username", username)],
        ),
    ));
    let result = resolver.resolve_and_store_tracks(
        username,
        repository,
        request,
        cancel,
        &mut |value, message| emit(WorkflowEvent::Progress(value, message)),
        &mut |track| emit(WorkflowEvent::TrackUpdated(track.clone())),
    );
    match result {
        Ok(tracks) => {
            if cancel.is_cancelled() {
                emit(WorkflowEvent::Progress(
                    0,
                    tr("LookupTracksWorker", "YouTube lookup stopped"),
                ));
            } else {
                emit(WorkflowEvent::Progress(
                    100,
                    trf(
                        "LookupTracksWorker",
                        "Resolved {count} tracks",
                        &[("count", &tracks.len().to_string())],
                    ),
                ));
            }
            emit(WorkflowEvent::Resolved);
        }
        Err(error) => emit(WorkflowEvent::Error(error.0)),
    }
}

fn run_download_worker(
    username: &str,
    manager: &DownloadManager,
    repository: &JsonTrackRepository,
    request: &DownloadRequest,
    cancel: &CancelToken,
    emit: &dyn Fn(WorkflowEvent),
) {
    let result = manager.download_and_store_tracks(
        username,
        repository,
        request,
        cancel,
        &mut |value, message| emit(WorkflowEvent::Progress(value, message)),
        &mut |track| emit(WorkflowEvent::TrackUpdated(track.clone())),
    );
    match result {
        Ok(_) => emit(WorkflowEvent::Downloaded),
        Err(error) => emit(WorkflowEvent::Error(error.0)),
    }
}

#[cfg(test)]
#[path = "controller_tests.rs"]
mod tests;
