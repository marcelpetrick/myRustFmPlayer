// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Marcel Petrick <mail@marcelpetrick.it>

//! Last.fm Web API: paginated `user.getLovedTracks` discovery and
//! `artist.getInfo` metadata with an artist preview image.

use crate::app_credentials::lastfm_api_credentials;
use crate::http::{HttpClient, HttpError, HttpResponse};
use crate::i18n::trf;
use crate::model::Track;
use crate::storage::{JsonTrackRepository, StorageError};
use regex::Regex;
use serde_json::Value;
use std::sync::{Arc, Condvar, LazyLock, Mutex};
use std::time::{Duration, Instant};

/// Public Last.fm website.
pub const LASTFM_BASE_URL: &str = "https://www.last.fm";
/// Last.fm Web API endpoint.
pub const LASTFM_API_URL: &str = "https://ws.audioscrobbler.com/2.0/";
/// Attempts per API request.
pub const LASTFM_RETRY_ATTEMPTS: u32 = 8;
/// Delay between attempts.
pub const LASTFM_RETRY_DELAY: Duration = Duration::from_secs(2);
/// Delay between loved-track pages.
pub const LASTFM_PAGE_DELAY: Duration = Duration::from_millis(200);
/// Tracks per API page.
pub const LASTFM_API_PAGE_LIMIT: u32 = 200;
const PLACEHOLDER_IMAGE_MARKERS: [&str; 1] = ["2a96cbd8b46e442fc41c2b86b821562f"];

/// Raised when Last.fm data cannot be fetched or parsed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct LastFmError {
    /// Human-readable cause.
    pub message: String,
    retryable: bool,
}

impl LastFmError {
    fn fatal(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            retryable: false,
        }
    }

    fn retryable(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            retryable: true,
        }
    }
}

impl From<StorageError> for LastFmError {
    fn from(error: StorageError) -> Self {
        Self::fatal(error.0)
    }
}

/// One parsed `user.getLovedTracks` page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LovedTracksApiPage {
    /// Tracks on this page.
    pub tracks: Vec<Track>,
    /// Page number.
    pub page: u32,
    /// Advertised page count.
    pub total_pages: Option<u32>,
    /// Advertised loved-track count.
    pub total_tracks: Option<u32>,
}

impl LovedTracksApiPage {
    /// Next page number when the response advertises one.
    #[must_use]
    pub fn next_page(&self) -> Option<u32> {
        match self.total_pages {
            Some(total) if self.page < total => Some(self.page + 1),
            _ => None,
        }
    }
}

/// Artist page link plus optional preview image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtistImage {
    /// Artist name.
    pub artist: String,
    /// Last.fm artist page.
    pub page_url: String,
    /// Image URL, when one was found.
    pub image_url: Option<String>,
    /// Downloaded image bytes.
    pub image_bytes: Option<Vec<u8>>,
}

/// Progress event emitted while fetching pages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchProgress {
    /// Tracks fetched so far.
    pub fetched_count: usize,
    /// Translated status message.
    pub message: String,
    /// Expected total, when known.
    pub total_count: Option<u32>,
}

/// Pause/stop switch shared between a fetch and the UI.
///
/// [`FetchControl::can_continue`] blocks while paused and returns `false` once
/// stopped, which is how upstream's worker controls the scraper.
#[derive(Debug, Default)]
pub struct FetchControl {
    state: Mutex<(bool, bool)>,
    changed: Condvar,
}

impl FetchControl {
    /// A running control.
    #[must_use]
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, (bool, bool)> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Pause the fetch before the next page.
    pub fn pause(&self) {
        self.lock().0 = true;
        self.changed.notify_all();
    }

    /// Resume a paused fetch.
    pub fn resume(&self) {
        self.lock().0 = false;
        self.changed.notify_all();
    }

    /// Stop the fetch; also wakes a paused fetch.
    pub fn stop(&self) {
        self.lock().1 = true;
        self.changed.notify_all();
    }

    /// Whether a stop was requested.
    #[must_use]
    pub fn is_stopped(&self) -> bool {
        self.lock().1
    }

    /// Whether the fetch is paused.
    #[must_use]
    pub fn is_paused(&self) -> bool {
        self.lock().0
    }

    /// Block while paused; return `false` once stopped.
    #[must_use]
    pub fn can_continue(&self) -> bool {
        let mut state = self.lock();
        while state.0 && !state.1 {
            state = self
                .changed
                .wait(state)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        !state.1
    }

    /// Sleep for `delay` unless stopped; returns whether to continue.
    #[must_use]
    pub fn sleep(&self, delay: Duration) -> bool {
        let deadline = Instant::now() + delay;
        let mut state = self.lock();
        loop {
            if state.1 {
                return false;
            }
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            state = self
                .changed
                .wait_timeout(state, deadline - now)
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .0;
        }
        drop(state);
        self.can_continue()
    }
}

/// Shared retry policy of the API clients.
#[derive(Debug, Clone, Copy)]
pub struct RetryPolicy {
    /// Attempts per request (at least one is made).
    pub attempts: u32,
    /// Delay between attempts.
    pub delay: Duration,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            attempts: LASTFM_RETRY_ATTEMPTS,
            delay: LASTFM_RETRY_DELAY,
        }
    }
}

/// Last.fm Web API client.
pub struct LastFmClient {
    http: Arc<dyn HttpClient>,
    api_key: String,
    api_url: String,
    base_url: String,
    retry: RetryPolicy,
    page_limit: u32,
    page_delay: Duration,
}

impl std::fmt::Debug for LastFmClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LastFmClient")
            .field("api_url", &self.api_url)
            .finish_non_exhaustive()
    }
}

impl LastFmClient {
    /// Client with the bundled (or environment) API key and the public endpoints.
    ///
    /// `MY_RUST_FM_PLAYER_LASTFM_API_URL` and `MY_RUST_FM_PLAYER_LASTFM_BASE_URL`
    /// redirect the client, which the end-to-end tests use for a local mock server.
    #[must_use]
    pub fn new(http: Arc<dyn HttpClient>) -> Self {
        Self {
            http,
            api_key: lastfm_api_credentials().api_key,
            api_url: std::env::var("MY_RUST_FM_PLAYER_LASTFM_API_URL")
                .unwrap_or_else(|_| LASTFM_API_URL.to_owned()),
            base_url: std::env::var("MY_RUST_FM_PLAYER_LASTFM_BASE_URL")
                .unwrap_or_else(|_| LASTFM_BASE_URL.to_owned()),
            retry: RetryPolicy::default(),
            page_limit: LASTFM_API_PAGE_LIMIT,
            page_delay: LASTFM_PAGE_DELAY,
        }
    }

    /// Override the API key.
    #[must_use]
    pub fn with_api_key(mut self, api_key: &str) -> Self {
        api_key.trim().clone_into(&mut self.api_key);
        self
    }

    /// Override the endpoints.
    #[must_use]
    pub fn with_urls(mut self, api_url: &str, base_url: &str) -> Self {
        api_url.clone_into(&mut self.api_url);
        base_url
            .trim_end_matches('/')
            .clone_into(&mut self.base_url);
        self
    }

    /// Override retries and the page delay.
    #[must_use]
    pub fn with_timing(mut self, retry: RetryPolicy, page_delay: Duration) -> Self {
        self.retry = retry;
        self.page_delay = page_delay;
        self
    }

    /// Override the page size.
    #[must_use]
    pub fn with_page_limit(mut self, page_limit: u32) -> Self {
        self.page_limit = page_limit;
        self
    }

    /// Public loved-track page of `username`.
    #[must_use]
    pub fn loved_tracks_url(&self, username: &str) -> String {
        format!("{}/user/{}/loved", self.base_url, percent_encode(username))
    }

    /// `subject` is `"loved tracks"` or `"artist information"`; it selects the
    /// upstream error wording for HTTP failures.
    fn api_call(
        &self,
        params: &[(&str, &str)],
        what: &str,
        subject: &str,
    ) -> Result<Value, LastFmError> {
        let attempts = self.retry.attempts.max(1);
        let mut attempt = 1;
        loop {
            log::info!("Fetching Last.fm {what} (attempt {attempt}/{attempts})");
            let result = self
                .http
                .get(&self.api_url, params)
                .map_err(|error| self.transport_error(&error))
                .and_then(|response| self.check_status(&response, subject, &self.api_url))
                .and_then(|response| {
                    serde_json::from_slice::<Value>(&response.body).map_err(|error| {
                        LastFmError::retryable(format!(
                            "Could not fetch Last.fm loved tracks from {}: {error}",
                            self.api_url
                        ))
                    })
                });
            match result {
                Ok(value) => return Ok(value),
                Err(error) => {
                    log::warn!(
                        "Last.fm {what} attempt {attempt}/{attempts} failed: {}",
                        error.message
                    );
                    if attempt < attempts && error.retryable {
                        std::thread::sleep(self.retry.delay);
                        attempt += 1;
                        continue;
                    }
                    return Err(error);
                }
            }
        }
    }

    fn transport_error(&self, error: &HttpError) -> LastFmError {
        LastFmError::retryable(format!(
            "Could not fetch Last.fm loved tracks from {}: {error}",
            self.api_url
        ))
    }

    fn check_status(
        &self,
        response: &HttpResponse,
        what: &str,
        url: &str,
    ) -> Result<HttpResponse, LastFmError> {
        let status = response.status;
        if status < 400 {
            return Ok(response.clone());
        }
        let message = if what == "loved tracks" {
            format!(
                "Could not fetch Last.fm loved tracks from the Web API: \
                 Last.fm returned HTTP status {status}"
            )
        } else {
            format!(
                "Could not fetch Last.fm artist information from {url}: \
                 Last.fm returned HTTP status {status}"
            )
        };
        // Upstream also retries its pseudo status 600 (temporary unavailable).
        if matches!(status, 502..=504 | 600) {
            Err(LastFmError::retryable(message))
        } else {
            Err(LastFmError::fatal(message))
        }
    }

    /// Fetch and parse one loved-track page of `username`.
    ///
    /// # Errors
    /// Network, HTTP, JSON and Last.fm API errors after the retry budget.
    pub fn fetch_page(&self, username: &str, page: u32) -> Result<LovedTracksApiPage, LastFmError> {
        if self.api_key.is_empty() {
            return Err(LastFmError::fatal("Last.fm API key is not configured"));
        }
        if page < 1 {
            return Err(LastFmError::fatal("page must be positive"));
        }
        let limit = self.page_limit.to_string();
        let page_text = page.to_string();
        let params = [
            ("method", "user.getLovedTracks"),
            ("user", username),
            ("api_key", self.api_key.as_str()),
            ("format", "json"),
            ("limit", limit.as_str()),
            ("page", page_text.as_str()),
        ];
        let payload = self.api_call(
            &params,
            &format!("loved tracks of {username} page {page}"),
            "loved tracks",
        )?;
        let parsed = parse_loved_tracks_payload(&payload, page)?;
        log::info!(
            "Fetched Last.fm API page {page} for {username}: tracks={} total={:?} pages={:?}",
            parsed.tracks.len(),
            parsed.total_tracks,
            parsed.total_pages
        );
        Ok(parsed)
    }

    /// Fetch every loved-track page, reporting progress and partial lists.
    ///
    /// `control` pauses between pages and stops the fetch; a stopped fetch
    /// returns the tracks fetched so far.
    ///
    /// # Errors
    /// Fails for an empty username or when a page cannot be fetched.
    pub fn fetch_loved_tracks(
        &self,
        username: &str,
        max_pages: Option<u32>,
        on_progress: &mut dyn FnMut(FetchProgress),
        on_tracks: &mut dyn FnMut(Vec<Track>),
        control: &FetchControl,
    ) -> Result<Vec<Track>, LastFmError> {
        if username.is_empty() {
            return Err(LastFmError::fatal("Last.fm username must not be empty"));
        }
        if max_pages == Some(0) {
            return Err(LastFmError::fatal(
                "max_pages must be positive when provided",
            ));
        }
        let mut tracks: Vec<Track> = Vec::new();
        let mut next_page = Some(1);
        let mut page_count = 0;
        let mut total_count = None;
        while let Some(page_number) = next_page {
            if !control.can_continue() {
                log::info!("Stopping Last.fm loved-track fetch for user {username} by request");
                break;
            }
            if max_pages.is_some_and(|max| page_count >= max) {
                break;
            }
            page_count += 1;
            let page = self.fetch_page(username, page_number)?;
            if page_count == 1 {
                emit_progress(
                    on_progress,
                    FetchProgress {
                        fetched_count: 0,
                        message: trf(
                            "LastFmLovedTracksScraper",
                            "Found Last.fm user {username}",
                            &[("username", username)],
                        ),
                        total_count: None,
                    },
                );
            }
            if page.total_tracks.is_some() {
                total_count = page.total_tracks;
            }
            next_page = page.next_page();
            tracks.extend(page.tracks);
            emit_progress(
                on_progress,
                FetchProgress {
                    fetched_count: tracks.len(),
                    message: progress_message(tracks.len(), total_count),
                    total_count,
                },
            );
            on_tracks(tracks.clone());
            if next_page.is_some() && !self.page_delay.is_zero() && !control.sleep(self.page_delay)
            {
                log::info!(
                    "Stopping Last.fm loved-track fetch for user {username} during page delay"
                );
                break;
            }
        }
        log::info!(
            "Finished Last.fm loved-track fetch for user {username} with {} tracks across {page_count} page(s)",
            tracks.len()
        );
        Ok(tracks)
    }

    /// Fetch, apply the shared caches and merge into the stored library.
    ///
    /// # Errors
    /// Fetch or storage errors.
    pub fn fetch_and_store_loved_tracks(
        &self,
        username: &str,
        repository: &JsonTrackRepository,
        on_progress: &mut dyn FnMut(FetchProgress),
        on_tracks: &mut dyn FnMut(Vec<Track>),
        control: &FetchControl,
    ) -> Result<Vec<Track>, LastFmError> {
        let tracks = self.fetch_loved_tracks(username, None, on_progress, on_tracks, control)?;
        let tracks = repository.mark_cached_downloads(repository.mark_cached_lookups(tracks)?)?;
        Ok(repository.merge_tracks(username, &tracks)?)
    }

    /// Return Last.fm's loved-track count for `username` (first page only).
    ///
    /// # Errors
    /// Fetch errors.
    pub fn fetch_loved_track_count(&self, username: &str) -> Result<Option<u32>, LastFmError> {
        if username.is_empty() {
            return Err(LastFmError::fatal("Last.fm username must not be empty"));
        }
        Ok(self.fetch_page(username, 1)?.total_tracks)
    }

    /// Fetch the artist page link and a representative image.
    ///
    /// The artist page's `og:image` (or `twitter:image`, or the header background)
    /// is preferred because the API's own images are mostly placeholders.
    ///
    /// # Errors
    /// Fails for an empty artist or when `artist.getInfo` fails.
    pub fn fetch_artist_image(&self, artist: &str) -> Result<ArtistImage, LastFmError> {
        let artist_name = artist.trim();
        if artist_name.is_empty() {
            return Err(LastFmError::fatal("Last.fm artist must not be empty"));
        }
        if self.api_key.is_empty() {
            return Err(LastFmError::fatal("Last.fm API key is not configured"));
        }
        let params = [
            ("method", "artist.getInfo"),
            ("artist", artist_name),
            ("api_key", self.api_key.as_str()),
            ("format", "json"),
        ];
        let payload = self.api_call(
            &params,
            &format!("artist info for {artist_name}"),
            "artist information",
        )?;
        let info = parse_artist_payload(&payload, artist_name, &self.base_url)?;
        let image_url = self.fetch_page_image_url(&info.page_url).or_else(|| {
            info.image_url
                .clone()
                .filter(|url| !is_placeholder_image_url(url))
        });
        let Some(image_url) = image_url else {
            return Ok(ArtistImage {
                image_url: None,
                ..info
            });
        };
        let image_bytes = self.fetch_bytes(&image_url);
        Ok(ArtistImage {
            image_url: Some(image_url),
            image_bytes,
            ..info
        })
    }

    fn fetch_ok(&self, url: &str) -> Option<HttpResponse> {
        match self.http.get(url, &[]) {
            Ok(response) if response.status < 400 => Some(response),
            Ok(response) => {
                log::warn!("Could not fetch {url}: HTTP status {}", response.status);
                None
            }
            Err(error) => {
                log::warn!("Could not fetch {url}: {error}");
                None
            }
        }
    }

    fn fetch_page_image_url(&self, page_url: &str) -> Option<String> {
        let html = self.fetch_ok(page_url)?.text();
        select_artist_page_image_url(&html, page_url)
    }

    fn fetch_bytes(&self, url: &str) -> Option<Vec<u8>> {
        self.fetch_ok(url)
            .map(|response| response.body)
            .filter(|body| !body.is_empty())
    }
}

fn emit_progress(on_progress: &mut dyn FnMut(FetchProgress), progress: FetchProgress) {
    log::info!("Fetch progress: {}", progress.message);
    on_progress(progress);
}

fn progress_message(fetched: usize, total: Option<u32>) -> String {
    match total {
        None => trf(
            "LastFmLovedTracksScraper",
            "Fetched {count} tracks",
            &[("count", &fetched.to_string())],
        ),
        Some(total) => trf(
            "LastFmLovedTracksScraper",
            "Fetched {done}/{total} tracks",
            &[
                ("done", &fetched.to_string()),
                ("total", &total.to_string()),
            ],
        ),
    }
}

fn api_error(payload: &serde_json::Map<String, Value>) -> Option<LastFmError> {
    payload.contains_key("error").then(|| {
        let message = payload
            .get("message")
            .and_then(Value::as_str)
            .filter(|message| !message.is_empty())
            .unwrap_or("unknown Last.fm API error");
        LastFmError::fatal(format!("Last.fm API error: {message}"))
    })
}

/// Parse a `user.getLovedTracks` JSON payload.
///
/// # Errors
/// Fails for API errors and payloads without loved tracks.
pub fn parse_loved_tracks_payload(
    payload: &Value,
    page: u32,
) -> Result<LovedTracksApiPage, LastFmError> {
    let Value::Object(object) = payload else {
        return Err(LastFmError::fatal(
            "Last.fm API returned an invalid response",
        ));
    };
    if let Some(error) = api_error(object) {
        return Err(error);
    }
    let Some(Value::Object(loved)) = object.get("lovedtracks") else {
        return Err(LastFmError::fatal(
            "Last.fm API response did not contain loved tracks",
        ));
    };
    let attrs = loved.get("@attr").and_then(Value::as_object);
    let attr = |key: &str| attrs.and_then(|attrs| attrs.get(key));
    let items: Vec<&Value> = match loved.get("track") {
        Some(Value::Array(items)) => items.iter().collect(),
        Some(item) => vec![item],
        None => Vec::new(),
    };
    Ok(LovedTracksApiPage {
        tracks: items
            .into_iter()
            .filter_map(parse_loved_track_item)
            .collect(),
        page: attr("page").and_then(parse_positive_int).unwrap_or(page),
        total_pages: attr("totalPages").and_then(parse_positive_int),
        total_tracks: attr("total").and_then(parse_count),
    })
}

fn parse_loved_track_item(item: &Value) -> Option<Track> {
    let item = item.as_object()?;
    let title = clean_text(&value_to_text(item.get("name")));
    let artist = match item.get("artist") {
        Some(Value::Object(artist)) => {
            let name = artist
                .get("name")
                .filter(|value| truthy(value))
                .or_else(|| artist.get("#text").filter(|value| truthy(value)));
            clean_text(&value_to_text(name))
        }
        Some(Value::String(name)) => clean_text(name),
        _ => String::new(),
    };
    if title.is_empty() || artist.is_empty() {
        return None;
    }
    let mut track = Track::new(artist, title).ok()?;
    track.lastfm_url = item
        .get("url")
        .and_then(Value::as_str)
        .filter(|url| !url.is_empty())
        .map(str::to_owned);
    track.loved_at = item
        .get("date")
        .and_then(|date| date.get("uts"))
        .and_then(Value::as_str)
        .and_then(|uts| uts.parse::<i64>().ok())
        .map(format_utc_timestamp);
    Some(track)
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::String(text) => !text.is_empty(),
        Value::Number(number) => number.as_f64().is_some_and(|value| value != 0.0),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

/// Python `str(value)` for JSON scalars (`None` for a missing value becomes empty).
fn value_to_text(value: Option<&Value>) -> String {
    match value {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(text)) => text.clone(),
        Some(other) => other.to_string(),
    }
}

fn parse_positive_int(value: &Value) -> Option<u32> {
    let parsed = match value {
        Value::Number(number) => number.as_u64().and_then(|value| u32::try_from(value).ok()),
        Value::String(text) => text.trim().parse::<u32>().ok(),
        _ => None,
    }?;
    (parsed > 0).then_some(parsed)
}

fn parse_count(value: &Value) -> Option<u32> {
    match value {
        Value::Number(number) => number.as_u64().and_then(|value| u32::try_from(value).ok()),
        Value::String(text) => text.replace(',', "").trim().parse::<u32>().ok(),
        _ => None,
    }
}

fn clean_text(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Format a Unix timestamp as `YYYYMMDD-HHMMSS` in UTC.
#[must_use]
pub fn format_utc_timestamp(timestamp: i64) -> String {
    let days = timestamp.div_euclid(86_400);
    let seconds = timestamp.rem_euclid(86_400);
    // Howard Hinnant's civil_from_days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}{month:02}{day:02}-{:02}{:02}{:02}",
        seconds / 3600,
        seconds % 3600 / 60,
        seconds % 60
    )
}

fn parse_artist_payload(
    payload: &Value,
    requested: &str,
    base_url: &str,
) -> Result<ArtistImage, LastFmError> {
    let Value::Object(object) = payload else {
        return Err(LastFmError::fatal(
            "Last.fm API returned an invalid artist response",
        ));
    };
    if let Some(error) = api_error(object) {
        return Err(error);
    }
    let Some(Value::Object(artist)) = object.get("artist") else {
        return Err(LastFmError::fatal(
            "Last.fm API response did not contain artist information",
        ));
    };
    let name = clean_text(requested);
    let page_url = artist
        .get("url")
        .and_then(Value::as_str)
        .filter(|url| !url.is_empty())
        .map_or_else(
            || format!("{base_url}/music/{}", percent_encode(&name)),
            str::to_owned,
        );
    Ok(ArtistImage {
        artist: name,
        page_url,
        image_url: select_artist_image_url(artist.get("image")),
        image_bytes: None,
    })
}

fn select_artist_image_url(images: Option<&Value>) -> Option<String> {
    let images = images?.as_array()?;
    let mut candidates: Vec<(String, String)> = Vec::new();
    for item in images {
        let (Some(url), Some(size)) = (
            item.get("#text").and_then(Value::as_str),
            item.get("size").and_then(Value::as_str),
        ) else {
            continue;
        };
        if url.is_empty() {
            continue;
        }
        let size = size.to_lowercase();
        match candidates.iter_mut().find(|(known, _)| *known == size) {
            Some(entry) => url.clone_into(&mut entry.1),
            None => candidates.push((size, url.to_owned())),
        }
    }
    ["mega", "extralarge", "large", "medium", "small"]
        .iter()
        .find_map(|size| {
            candidates
                .iter()
                .find(|(known, _)| known == size)
                .map(|(_, url)| url.clone())
        })
        .or_else(|| candidates.first().map(|(_, url)| url.clone()))
}

static TAG_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?s)<([a-zA-Z][a-zA-Z0-9:-]*)((?:[^>\x22']|\x22[^\x22]*\x22|'[^']*')*)>")
        .expect("valid tag regex")
});
static ATTRIBUTE_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"([^\s=/>"']+)(?:\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+)))?"#)
        .expect("valid attribute regex")
});
static CSS_URL_PATTERN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"background-image\s*:\s*url\((['"]?)(.+?)['"]?\)"#).expect("valid css regex")
});

/// Pick the artist image from an artist page: `og:image`, then `twitter:image`,
/// then the header background; placeholders are skipped and relative URLs joined.
#[must_use]
pub fn select_artist_page_image_url(html: &str, page_url: &str) -> Option<String> {
    let (mut og, mut twitter, mut header) = (None, None, None);
    for tag in TAG_PATTERN.captures_iter(html) {
        let name = tag[1].to_lowercase();
        let attributes: Vec<(String, String)> = ATTRIBUTE_PATTERN
            .captures_iter(&tag[2])
            .map(|attribute| {
                let value = attribute
                    .get(2)
                    .or_else(|| attribute.get(3))
                    .or_else(|| attribute.get(4))
                    .map_or("", |value| value.as_str());
                (attribute[1].to_lowercase(), unescape_html(value))
            })
            .collect();
        let get = |key: &str| {
            attributes
                .iter()
                .find(|(name, _)| name == key)
                .map(|(_, value)| value.clone())
        };
        if name == "meta" {
            if og.is_none()
                && get("property").is_some_and(|value| value.to_lowercase() == "og:image")
            {
                og = Some(get("content").unwrap_or_default());
            } else if twitter.is_none()
                && get("name").is_some_and(|value| value.to_lowercase() == "twitter:image")
            {
                twitter = Some(get("content").unwrap_or_default());
            }
        } else if header.is_none()
            && get("class").is_some_and(|class| class.contains("header-new-background-image"))
        {
            header = get("style").and_then(|style| {
                CSS_URL_PATTERN
                    .captures(&style)
                    .map(|captures| captures[2].to_owned())
            });
        }
    }
    [og, twitter, header]
        .into_iter()
        .flatten()
        .find(|url| !url.is_empty() && !is_placeholder_image_url(url))
        .map(|url| join_url(page_url, &url))
}

fn unescape_html(value: &str) -> String {
    value
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&#x27;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

fn is_placeholder_image_url(url: &str) -> bool {
    let lowered = url.to_lowercase();
    PLACEHOLDER_IMAGE_MARKERS
        .iter()
        .any(|marker| lowered.contains(marker))
}

/// Resolve `reference` against `base` like `urllib.parse.urljoin` for the forms
/// artist pages use: absolute, protocol-relative, root-relative and relative.
#[must_use]
pub fn join_url(base: &str, reference: &str) -> String {
    if reference.contains("://") {
        return reference.to_owned();
    }
    let (scheme, rest) = base.split_once("://").unwrap_or(("https", base));
    if let Some(stripped) = reference.strip_prefix("//") {
        return format!("{scheme}://{stripped}");
    }
    let host = rest.split('/').next().unwrap_or(rest);
    if reference.starts_with('/') {
        return format!("{scheme}://{host}{reference}");
    }
    let directory = base.rsplit_once('/').map_or(base, |(dir, _)| dir);
    let directory = if directory.ends_with("://") || directory.len() <= scheme.len() + 3 {
        format!("{scheme}://{host}")
    } else {
        directory.to_owned()
    };
    format!("{directory}/{reference}")
}

/// Percent-encode everything except unreserved characters (`quote(value, safe="")`).
#[must_use]
pub fn percent_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::VecDeque;

    /// Scripted HTTP client: pops one canned response per request.
    pub(crate) struct FakeHttp {
        pub responses: Mutex<VecDeque<Result<HttpResponse, HttpError>>>,
        pub requests: Mutex<Vec<String>>,
    }

    impl FakeHttp {
        pub fn new(responses: Vec<Result<HttpResponse, HttpError>>) -> Arc<Self> {
            Arc::new(Self {
                responses: Mutex::new(responses.into()),
                requests: Mutex::new(Vec::new()),
            })
        }
    }

    pub(crate) fn ok(status: u16, body: &str) -> Result<HttpResponse, HttpError> {
        Ok(HttpResponse {
            status,
            body: body.as_bytes().to_vec(),
        })
    }

    impl HttpClient for FakeHttp {
        fn get(&self, url: &str, query: &[(&str, &str)]) -> Result<HttpResponse, HttpError> {
            let rendered: Vec<String> = query.iter().map(|(k, v)| format!("{k}={v}")).collect();
            self.requests
                .lock()
                .unwrap()
                .push(format!("GET {url}?{}", rendered.join("&")));
            self.responses
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| Err(HttpError("no response scripted".into())))
        }

        fn post_form(&self, url: &str, form: &[(&str, &str)]) -> Result<HttpResponse, HttpError> {
            self.get(url, form)
        }
    }

    fn client(http: Arc<FakeHttp>) -> LastFmClient {
        // Evaluate the progress logs' arguments too (no logger is installed).
        log::set_max_level(log::LevelFilter::Trace);
        LastFmClient::new(http)
            .with_api_key("key")
            .with_urls("https://api.test/", "https://web.test/")
            .with_timing(
                RetryPolicy {
                    attempts: 3,
                    delay: Duration::ZERO,
                },
                Duration::ZERO,
            )
    }

    fn page(tracks: &[(&str, &str)], page: u32, pages: u32, total: &str) -> String {
        let items: Vec<Value> = tracks
            .iter()
            .map(|(artist, title)| {
                json!({"name": title, "artist": {"name": artist}, "url": "https://t", "date": {"uts": "0"}})
            })
            .collect();
        json!({"lovedtracks": {"track": items, "@attr": {"page": page.to_string(), "totalPages": pages.to_string(), "total": total}}})
            .to_string()
    }

    fn lock() -> std::sync::MutexGuard<'static, ()> {
        let guard = crate::i18n::LANGUAGE_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        crate::i18n::set_language("en");
        guard
    }

    #[test]
    fn fetches_all_pages_with_progress() {
        let _guard = lock();
        let http = FakeHttp::new(vec![
            ok(200, &page(&[("A", "1"), ("B", "2")], 1, 2, "3")),
            ok(200, &page(&[("C", "3")], 2, 2, "3")),
        ]);
        let client = client(http.clone());
        let mut progress = Vec::new();
        let mut partial = Vec::new();
        let control = FetchControl::new();
        let tracks = client
            .fetch_loved_tracks(
                "me",
                None,
                &mut |p| progress.push(p.message),
                &mut |t| partial.push(t.len()),
                &control,
            )
            .unwrap();
        assert_eq!(tracks.len(), 3);
        assert_eq!(tracks[0].loved_at.as_deref(), Some("19700101-000000"));
        assert_eq!(
            progress,
            vec![
                "Found Last.fm user me",
                "Fetched 2/3 tracks",
                "Fetched 3/3 tracks"
            ]
        );
        assert_eq!(partial, vec![2, 3]);
        let requests = http.requests.lock().unwrap().clone();
        assert_eq!(
            requests[0],
            "GET https://api.test/?method=user.getLovedTracks&user=me&api_key=key&format=json&limit=200&page=1"
        );
    }

    #[test]
    fn progress_without_total_and_page_limit() {
        let _guard = lock();
        let body = json!({"lovedtracks": {"track": {"name": "t", "artist": "a"}, "@attr": {"totalPages": "5"}}}).to_string();
        let http = FakeHttp::new(vec![ok(200, &body)]);
        let mut messages = Vec::new();
        let tracks = client(http)
            .fetch_loved_tracks(
                "u",
                Some(1),
                &mut |p| messages.push(p.message),
                &mut |_| {},
                &FetchControl::new(),
            )
            .unwrap();
        assert_eq!(tracks.len(), 1);
        assert_eq!(messages.last().unwrap(), "Fetched 1 tracks");
    }

    #[test]
    fn stop_and_argument_validation() {
        let client = client(FakeHttp::new(vec![]));
        let control = FetchControl::new();
        control.stop();
        assert!(control.is_stopped());
        assert!(
            client
                .fetch_loved_tracks("u", None, &mut |_| {}, &mut |_| {}, &control)
                .unwrap()
                .is_empty()
        );
        assert!(
            client
                .fetch_loved_tracks("", None, &mut |_| {}, &mut |_| {}, &control)
                .is_err()
        );
        assert!(
            client
                .fetch_loved_tracks("u", Some(0), &mut |_| {}, &mut |_| {}, &control)
                .is_err()
        );
        assert!(
            client
                .fetch_page("u", 0)
                .unwrap_err()
                .message
                .contains("positive")
        );
        assert!(client.fetch_loved_track_count("").is_err());
        let keyless = LastFmClient::new(FakeHttp::new(vec![])).with_api_key(" ");
        assert!(
            keyless
                .fetch_page("u", 1)
                .unwrap_err()
                .message
                .contains("API key")
        );
        assert!(
            keyless
                .fetch_artist_image("a")
                .unwrap_err()
                .message
                .contains("API key")
        );
        assert!(client.fetch_artist_image("  ").is_err());
    }

    #[test]
    fn stop_during_page_delay_keeps_partial_tracks() {
        let _guard = lock();
        let http = FakeHttp::new(vec![ok(200, &page(&[("A", "1")], 1, 3, "3"))]);
        let client = client(http).with_timing(RetryPolicy::default(), Duration::from_secs(30));
        let control = FetchControl::new();
        let stopper = Arc::clone(&control);
        let tracks = client
            .fetch_loved_tracks("u", None, &mut |_| {}, &mut |_| stopper.stop(), &control)
            .unwrap();
        assert_eq!(tracks.len(), 1);
    }

    #[test]
    fn pause_blocks_until_resume() {
        let control = FetchControl::new();
        control.pause();
        assert!(control.is_paused());
        let waiter = Arc::clone(&control);
        let handle = std::thread::spawn(move || waiter.can_continue());
        std::thread::sleep(Duration::from_millis(30));
        control.resume();
        assert!(handle.join().unwrap());
        assert!(control.sleep(Duration::from_millis(1)));
        control.pause();
        let waiter = Arc::clone(&control);
        let handle = std::thread::spawn(move || waiter.can_continue());
        std::thread::sleep(Duration::from_millis(30));
        control.stop();
        assert!(!handle.join().unwrap());
    }

    #[test]
    fn retries_transient_failures_only() {
        let http = FakeHttp::new(vec![
            Err(HttpError("reset".into())),
            ok(503, "busy"),
            ok(200, &page(&[], 1, 1, "7")),
        ]);
        assert_eq!(client(http).fetch_loved_track_count("u").unwrap(), Some(7));

        let http = FakeHttp::new(vec![ok(404, "missing")]);
        let error = client(http).fetch_page("u", 1).unwrap_err();
        assert!(error.message.contains("HTTP status 404"));

        // Upstream's pseudo status 600 is transient as well.
        let http = FakeHttp::new(vec![ok(600, "later"), ok(200, &page(&[], 1, 1, "3"))]);
        assert_eq!(client(http).fetch_loved_track_count("u").unwrap(), Some(3));

        // Artist lookups report their own subject, as upstream does.
        let http = FakeHttp::new(vec![ok(500, "boom")]);
        let error = client(http).fetch_artist_image("A").unwrap_err();
        assert!(
            error
                .message
                .starts_with("Could not fetch Last.fm artist information from "),
            "{}",
            error.message
        );
        assert!(error.message.contains("HTTP status 500"));

        let http = FakeHttp::new(vec![ok(200, "not json"), ok(200, "{]"), ok(200, "x")]);
        assert!(
            client(http)
                .fetch_page("u", 1)
                .unwrap_err()
                .message
                .contains("Could not fetch")
        );

        let http = FakeHttp::new(vec![ok(
            200,
            &json!({"error": 6, "message": "User not found"}).to_string(),
        )]);
        assert_eq!(
            client(http).fetch_page("u", 1).unwrap_err().message,
            "Last.fm API error: User not found"
        );
    }

    #[test]
    fn parse_payload_variants() {
        assert!(parse_loved_tracks_payload(&json!([]), 1).is_err());
        assert_eq!(
            parse_loved_tracks_payload(&json!({"error": 1}), 1)
                .unwrap_err()
                .message,
            "Last.fm API error: unknown Last.fm API error"
        );
        assert!(parse_loved_tracks_payload(&json!({"x": 1}), 1).is_err());
        let parsed = parse_loved_tracks_payload(
            &json!({"lovedtracks": {"@attr": "bad", "track": [
                1,
                {"name": " a  b ", "artist": {"#text": "X", "name": ""}, "url": "", "date": {"uts": "x"}},
                {"name": "t", "artist": 5},
                {"name": "", "artist": "y"},
                {"name": 12, "artist": "num", "date": "nope"}
            ]}}),
            4,
        )
        .unwrap();
        assert_eq!(parsed.page, 4);
        assert_eq!(parsed.total_pages, None);
        assert_eq!(parsed.next_page(), None);
        assert_eq!(parsed.tracks.len(), 2);
        assert_eq!(parsed.tracks[0].title, "a b");
        assert_eq!(parsed.tracks[0].artist, "X");
        assert_eq!(parsed.tracks[0].lastfm_url, None);
        assert_eq!(parsed.tracks[0].loved_at, None);
        assert_eq!(parsed.tracks[1].title, "12");
        let parsed = parse_loved_tracks_payload(
            &json!({"lovedtracks": {"@attr": {"page": 2, "totalPages": "0", "total": "1,234"}}}),
            1,
        )
        .unwrap();
        assert_eq!(
            (parsed.page, parsed.total_pages, parsed.total_tracks),
            (2, None, Some(1234))
        );
        let parsed = parse_loved_tracks_payload(
            &json!({"lovedtracks": {"@attr": {"page": -3, "total": 5}}}),
            9,
        )
        .unwrap();
        assert_eq!((parsed.page, parsed.total_tracks), (9, Some(5)));
        let parsed = parse_loved_tracks_payload(
            &json!({"lovedtracks": {"@attr": {"page": [1], "total": null}}}),
            1,
        )
        .unwrap();
        assert_eq!(parsed.total_tracks, None);
        assert!(
            !truthy(&json!(false))
                && truthy(&json!(true))
                && truthy(&json!(1))
                && !truthy(&json!(0))
        );
        assert!(truthy(&json!([1])) && !truthy(&json!({})) && truthy(&json!({"a": 1})));
        assert!(!truthy(&Value::Null) && truthy(&json!("x")) && !truthy(&json!("")));
    }

    #[test]
    fn exhausted_script_is_a_network_error() {
        let http = FakeHttp::new(vec![ok(200, "{}")]);
        let posted = http.post_form("https://api.test/", &[("a", "1")]).unwrap();
        assert_eq!(posted.body, b"{}");
        let error = client(Arc::clone(&http)).fetch_page("u", 1).unwrap_err();
        assert!(error.retryable);
        assert!(
            error.message.ends_with("no response scripted"),
            "{}",
            error.message
        );
        assert_eq!(
            http.requests.lock().unwrap()[0],
            "GET https://api.test/?a=1"
        );
        assert_eq!(
            http.requests.lock().unwrap().len(),
            4,
            "1 post + 3 attempts"
        );
    }

    #[test]
    fn timestamps_format_in_utc() {
        assert_eq!(format_utc_timestamp(0), "19700101-000000");
        assert_eq!(format_utc_timestamp(1_700_000_000), "20231114-221320");
        assert_eq!(format_utc_timestamp(951_782_400), "20000229-000000");
        assert_eq!(format_utc_timestamp(-1), "19691231-235959");
        // Century and leap-year boundaries exercise every term of civil_from_days.
        for (timestamp, expected) in [
            (4_107_585_600, "21000301-120000"),
            (-2_203_891_200, "19000301-000000"),
            (13_574_586_600, "24000229-063000"),
            (1_735_689_599, "20241231-235959"),
            (4_102_358_401, "20991231-000001"),
            (-11_644_473_600, "16010101-000000"),
        ] {
            assert_eq!(format_utc_timestamp(timestamp), expected, "{timestamp}");
        }
    }

    #[test]
    fn artist_image_prefers_page_image() {
        let info = json!({"artist": {"url": "https://web.test/music/A", "image": [
            {"#text": "https://img/small.png", "size": "small"},
            {"#text": "https://img/mega.png", "size": "Mega"}
        ]}})
        .to_string();
        let html = r#"<html><meta property="og:image" content="/img/og.jpg?a=1&amp;b=2"></html>"#;
        let http = FakeHttp::new(vec![ok(200, &info), ok(200, html), ok(200, "PNGDATA")]);
        let image = client(http.clone()).fetch_artist_image(" A ").unwrap();
        assert_eq!(image.artist, "A");
        assert_eq!(image.page_url, "https://web.test/music/A");
        assert_eq!(
            image.image_url.as_deref(),
            Some("https://web.test/img/og.jpg?a=1&b=2")
        );
        assert_eq!(image.image_bytes.as_deref(), Some(b"PNGDATA".as_slice()));
    }

    #[test]
    fn artist_image_falls_back_to_api_image_or_none() {
        let info = json!({"artist": {"image": [
            {"#text": "https://img/large.png", "size": "large"},
            {"#text": "", "size": "mega"},
            "junk",
            {"#text": "https://img/small.png"}
        ]}})
        .to_string();
        let http = FakeHttp::new(vec![
            ok(200, &info),
            ok(500, "down"),
            Err(HttpError("x".into())),
        ]);
        let image = client(http).fetch_artist_image("A B").unwrap();
        assert_eq!(image.page_url, "https://web.test/music/A%20B");
        assert_eq!(image.image_url.as_deref(), Some("https://img/large.png"));
        assert_eq!(image.image_bytes, None);

        let placeholder = json!({"artist": {"image": [{"#text": "https://x/2a96cbd8b46e442fc41c2b86b821562f.png", "size": "mega"}]}}).to_string();
        let http = FakeHttp::new(vec![
            ok(200, &placeholder),
            Err(HttpError("offline".into())),
        ]);
        let image = client(http).fetch_artist_image("A").unwrap();
        assert_eq!(image.image_url, None);

        let http = FakeHttp::new(vec![
            ok(200, &json!({"artist": {}}).to_string()),
            ok(200, "<p>none</p>"),
        ]);
        assert_eq!(
            client(http).fetch_artist_image("A").unwrap().image_url,
            None
        );

        let http = FakeHttp::new(vec![ok(200, &info), ok(200, ""), ok(200, "")]);
        assert_eq!(
            client(http).fetch_artist_image("A").unwrap().image_bytes,
            None
        );
    }

    #[test]
    fn artist_payload_errors() {
        assert!(parse_artist_payload(&json!(1), "a", "b").is_err());
        assert!(parse_artist_payload(&json!({"error": 6, "message": "x"}), "a", "b").is_err());
        assert!(parse_artist_payload(&json!({"artist": 1}), "a", "b").is_err());
        assert_eq!(select_artist_image_url(None), None);
        assert_eq!(
            select_artist_image_url(Some(
                &json!([{"#text": "u1", "size": "odd"}, {"#text": "u2", "size": "odd"}])
            )),
            Some("u2".into())
        );
        assert_eq!(select_artist_image_url(Some(&json!("x"))), None);
    }

    #[test]
    fn first_candidate_of_each_kind_and_best_size_win() {
        let html = r#"<meta property="og:image" content="https://x/first.jpg">
            <meta property="og:image" content="https://x/second.jpg">"#;
        assert_eq!(
            select_artist_page_image_url(html, "https://p"),
            Some("https://x/first.jpg".into())
        );
        let html = r#"<meta name="twitter:image" content="https://t/first.jpg">
            <meta name="twitter:image" content="https://t/second.jpg">"#;
        assert_eq!(
            select_artist_page_image_url(html, "https://p"),
            Some("https://t/first.jpg".into())
        );
        assert_eq!(
            select_artist_image_url(Some(&json!([
                {"#text": "https://s", "size": "small"},
                {"#text": "https://m", "size": "mega"}
            ]))),
            Some("https://m".into())
        );
        // An empty artist URL falls back to the constructed page URL.
        let info = parse_artist_payload(
            &json!({"artist": {"name": "A B", "url": ""}}),
            "A B",
            "https://www.last.fm",
        )
        .unwrap();
        assert_eq!(info.page_url, "https://www.last.fm/music/A%20B");
        // Items need both an artist and a title.
        assert!(parse_loved_track_item(&json!({"name": "t", "artist": {"name": ""}})).is_none());
        assert!(parse_loved_track_item(&json!({"name": "", "artist": {"name": "a"}})).is_none());
    }

    #[test]
    fn page_image_candidates_in_priority_order() {
        let html = r#"<div class="header-new-background-image" style="background-image: url('https://h/bg.jpg');"></div>
            <meta name="twitter:image" content="https://t/tw.jpg">
            <META PROPERTY="og:image" CONTENT="https://x/2a96cbd8b46e442fc41c2b86b821562f.jpg">"#;
        assert_eq!(
            select_artist_page_image_url(html, "https://p/a"),
            Some("https://t/tw.jpg".into())
        );
        let only_header = r#"<div class='x header-new-background-image' style=background-image:url(https://h/b.jpg)>"#;
        assert_eq!(
            select_artist_page_image_url(only_header, "https://p/a"),
            Some("https://h/b.jpg".into())
        );
        assert_eq!(
            select_artist_page_image_url("<meta property=og:image>", "https://p"),
            None
        );
        assert_eq!(
            select_artist_page_image_url(
                r#"<div class="header-new-background-image">"#,
                "https://p"
            ),
            None
        );
        assert_eq!(unescape_html("&lt;&gt;&quot;&#39;&#x27;&amp;"), "<>\"''&");
    }

    #[test]
    fn url_helpers() {
        assert_eq!(join_url("https://a/b/c", "https://x/y"), "https://x/y");
        assert_eq!(
            join_url("https://a/b/c", "//cdn/i.png"),
            "https://cdn/i.png"
        );
        assert_eq!(join_url("https://a/b/c", "/i.png"), "https://a/i.png");
        assert_eq!(join_url("https://a/b/c", "i.png"), "https://a/b/i.png");
        assert_eq!(join_url("https://a", "i.png"), "https://a/i.png");
        assert_eq!(join_url("host/x", "i.png"), "https://host/i.png");
        assert_eq!(percent_encode("a b/ü~"), "a%20b%2F%C3%BC~");
        let client = client(FakeHttp::new(vec![]));
        assert_eq!(
            client.loved_tracks_url("a b"),
            "https://web.test/user/a%20b/loved"
        );
        assert!(format!("{client:?}").contains("api.test"));
        assert_eq!(client.with_page_limit(5).page_limit, 5);
    }

    #[test]
    fn fetch_and_store_merges_with_caches() {
        let _guard = lock();
        let dir = tempfile::TempDir::new().unwrap();
        let repository = JsonTrackRepository::new(Some(dir.path().into()), None);
        let cached = Track {
            youtube_url: Some("https://y".into()),
            status: crate::model::TrackStatus::Queued,
            ..Track::new("A", "1").unwrap()
        };
        repository.save_lookup_cache(&[cached]).unwrap();
        let http = FakeHttp::new(vec![ok(200, &page(&[("A", "1")], 1, 1, "1"))]);
        let tracks = client(http)
            .fetch_and_store_loved_tracks(
                "u",
                &repository,
                &mut |_| {},
                &mut |_| {},
                &FetchControl::new(),
            )
            .unwrap();
        assert_eq!(tracks[0].status, crate::model::TrackStatus::Queued);
        assert_eq!(repository.load_tracks("u").unwrap().len(), 1);
        std::fs::write(repository.lookup_cache_path(), "1").unwrap();
        let http = FakeHttp::new(vec![ok(200, &page(&[("A", "1")], 1, 1, "1"))]);
        assert!(
            client(http)
                .fetch_and_store_loved_tracks(
                    "u",
                    &repository,
                    &mut |_| {},
                    &mut |_| {},
                    &FetchControl::new()
                )
                .is_err()
        );
    }

    #[test]
    fn environment_overrides_endpoints() {
        let client = LastFmClient::new(FakeHttp::new(vec![]));
        assert!(!client.api_url.is_empty());
        assert!(!client.base_url.is_empty());
    }
}
