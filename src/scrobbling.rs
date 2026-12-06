// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Marcel Petrick <mail@marcelpetrick.it>

//! Last.fm desktop authentication, now-playing, scrobbles and love/unlove.
//!
//! Upstream uses `pylast`; the rewrite signs the same Web API calls itself
//! (`api_sig` = MD5 of the sorted parameters plus the shared secret). Session
//! state changes are guarded by an authentication generation so a late answer
//! cannot reconnect a session the user just disconnected.

use crate::http::{HttpClient, HttpResponse};
use md5::{Digest, Md5};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

/// Share of a track that must be played before it is scrobbled.
pub const SCROBBLE_THRESHOLD: f64 = 0.33;
/// Last.fm desktop authorization page.
pub const LASTFM_AUTH_URL: &str = "https://www.last.fm/api/auth/";

/// A write to the user's Last.fm account (love/unlove) failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct LastFmWriteError(pub String);

#[derive(Debug, Default)]
struct AuthState {
    session_key: String,
    username: String,
    authenticated: bool,
    pending_token: Option<String>,
    pending_url: Option<String>,
    generation: u64,
}

/// Last.fm session and scrobbling service.
pub struct ScrobblingService {
    http: Arc<dyn HttpClient>,
    api_url: String,
    auth_url: String,
    api_key: String,
    api_secret: String,
    state: Mutex<AuthState>,
    scrobbling_enabled: Mutex<bool>,
}

impl std::fmt::Debug for ScrobblingService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScrobblingService")
            .field("username", &self.username())
            .field("authenticated", &self.is_authenticated())
            .finish_non_exhaustive()
    }
}

impl ScrobblingService {
    /// A service for the application credentials and an optional stored session.
    #[must_use]
    pub fn new(
        http: Arc<dyn HttpClient>,
        api_key: &str,
        api_secret: &str,
        session_key: &str,
        username: &str,
        scrobbling_enabled: bool,
    ) -> Self {
        Self {
            http,
            api_url: std::env::var("MY_RUST_FM_PLAYER_LASTFM_API_URL")
                .unwrap_or_else(|_| crate::lastfm::LASTFM_API_URL.to_owned()),
            auth_url: LASTFM_AUTH_URL.to_owned(),
            api_key: api_key.to_owned(),
            api_secret: api_secret.to_owned(),
            state: Mutex::new(AuthState {
                session_key: session_key.to_owned(),
                username: username.to_owned(),
                ..AuthState::default()
            }),
            scrobbling_enabled: Mutex::new(scrobbling_enabled),
        }
    }

    /// Override the API endpoint (tests).
    #[must_use]
    pub fn with_api_url(mut self, api_url: &str) -> Self {
        api_url.clone_into(&mut self.api_url);
        self
    }

    fn state(&self) -> std::sync::MutexGuard<'_, AuthState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Whether a verified session is active.
    #[must_use]
    pub fn is_authenticated(&self) -> bool {
        self.state().authenticated
    }

    /// Whether a browser authorization is pending.
    #[must_use]
    pub fn auth_in_progress(&self) -> bool {
        self.state().pending_url.is_some()
    }

    /// The (verified) Last.fm username.
    #[must_use]
    pub fn username(&self) -> String {
        self.state().username.clone()
    }

    /// The session key (never logged).
    #[must_use]
    pub fn session_key(&self) -> String {
        self.state().session_key.clone()
    }

    /// Whether API key and secret are configured.
    #[must_use]
    pub fn has_api_credentials(&self) -> bool {
        !self.api_key.is_empty() && !self.api_secret.is_empty()
    }

    /// Whether scrobbling is switched on.
    #[must_use]
    pub fn scrobbling_enabled(&self) -> bool {
        *self
            .scrobbling_enabled
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Switch scrobbling on or off.
    pub fn set_scrobbling_enabled(&self, enabled: bool) {
        *self
            .scrobbling_enabled
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = enabled;
    }

    /// Serializable session (shared format with upstream).
    #[must_use]
    pub fn credentials(&self) -> Map<String, Value> {
        let state = self.state();
        let mut map = Map::new();
        map.insert("username".into(), Value::from(state.username.clone()));
        map.insert("session_key".into(), Value::from(state.session_key.clone()));
        map.insert(
            "scrobbling_enabled".into(),
            Value::from(self.scrobbling_enabled()),
        );
        map
    }

    /// Compute the `api_sig` for `params`.
    #[must_use]
    pub fn sign(&self, params: &BTreeMap<String, String>) -> String {
        let mut text = String::new();
        for (key, value) in params {
            if key != "format" && key != "callback" {
                text.push_str(key);
                text.push_str(value);
            }
        }
        text.push_str(&self.api_secret);
        Md5::digest(text.as_bytes())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    fn signed_call(
        &self,
        method: &str,
        params: &[(&str, &str)],
        post: bool,
    ) -> Result<Value, String> {
        let mut all: BTreeMap<String, String> = params
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect();
        all.insert("method".into(), method.into());
        all.insert("api_key".into(), self.api_key.clone());
        let signature = self.sign(&all);
        all.insert("api_sig".into(), signature);
        all.insert("format".into(), "json".into());
        let pairs: Vec<(&str, &str)> = all.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        let response = if post {
            self.http.post_form(&self.api_url, &pairs)
        } else {
            self.http.get(&self.api_url, &pairs)
        }
        .map_err(|error| error.to_string())?;
        parse_api_response(&response)
    }

    /// Verify the stored session; returns whether it is valid.
    pub fn try_connect(&self) -> bool {
        let (generation, session_key, username) = {
            let mut state = self.state();
            if state.session_key.is_empty() || !self.has_api_credentials() {
                return false;
            }
            if state.username.is_empty() {
                log::warn!("Stored Last.fm session has no username; please re-authenticate");
                state.authenticated = false;
                return false;
            }
            (
                state.generation,
                state.session_key.clone(),
                state.username.clone(),
            )
        };
        let result = self
            .signed_call(
                "user.getInfo",
                &[("sk", &session_key), ("user", &username)],
                false,
            )
            .and_then(|payload| {
                payload
                    .pointer("/user/name")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .ok_or_else(|| "user.getInfo returned no name".to_owned())
            });
        let mut state = self.state();
        match result {
            Ok(verified) if generation == state.generation => {
                log::info!("Last.fm connected as {verified}");
                state.username = verified;
                state.authenticated = true;
                true
            }
            Ok(_) => false,
            Err(error) => {
                log::warn!("Last.fm connect failed; session key may be expired: {error}");
                if generation == state.generation {
                    state.authenticated = false;
                }
                false
            }
        }
    }

    /// Start desktop authentication; returns the URL to open in a browser.
    pub fn start_web_auth(&self) -> Option<String> {
        if !self.has_api_credentials() {
            return None;
        }
        let generation = {
            let mut state = self.state();
            state.generation += 1;
            state.generation
        };
        let token = self
            .signed_call("auth.getToken", &[], false)
            .and_then(|payload| {
                payload
                    .get("token")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .ok_or_else(|| "auth.getToken returned no token".to_owned())
            });
        let mut state = self.state();
        if generation != state.generation {
            return None;
        }
        match token {
            Ok(token) => {
                let url = format!("{}?api_key={}&token={token}", self.auth_url, self.api_key);
                state.pending_token = Some(token);
                state.pending_url = Some(url.clone());
                Some(url)
            }
            Err(error) => {
                log::warn!("Failed to start Last.fm web auth: {error}");
                state.pending_token = None;
                state.pending_url = None;
                None
            }
        }
    }

    /// Finish desktop authentication after the user authorized in the browser.
    pub fn complete_web_auth(&self) -> bool {
        let (generation, token) = {
            let state = self.state();
            let Some(token) = state.pending_token.clone() else {
                return false;
            };
            (state.generation, token)
        };
        let session = self
            .signed_call("auth.getSession", &[("token", &token)], false)
            .and_then(|payload| {
                let key = payload.pointer("/session/key").and_then(Value::as_str);
                let name = payload.pointer("/session/name").and_then(Value::as_str);
                match (key, name) {
                    (Some(key), Some(name)) => Ok((key.to_owned(), name.to_owned())),
                    _ => Err("auth.getSession returned no session".to_owned()),
                }
            });
        let mut state = self.state();
        match session {
            Ok((key, name)) if generation == state.generation => {
                log::info!("Last.fm authenticated as {name}");
                state.session_key = key;
                state.username = name;
                state.authenticated = true;
                state.pending_token = None;
                state.pending_url = None;
                true
            }
            Ok(_) => false,
            Err(error) => {
                log::warn!("Last.fm web auth completion failed: {error}");
                false
            }
        }
    }

    /// Forget the session.
    pub fn disconnect(&self) {
        let mut state = self.state();
        state.generation += 1;
        state.session_key.clear();
        state.authenticated = false;
        state.pending_token = None;
        state.pending_url = None;
        log::info!("Last.fm disconnected");
    }

    /// Invalidate pending authentication without disconnecting a session.
    pub fn cancel_pending_authentication(&self) {
        let mut state = self.state();
        state.generation += 1;
        state.pending_token = None;
        state.pending_url = None;
    }

    fn can_scrobble(&self) -> Option<String> {
        let state = self.state();
        (state.authenticated && self.scrobbling_enabled()).then(|| state.session_key.clone())
    }

    /// Submit a scrobble; silently skipped when disconnected or disabled.
    pub fn scrobble(&self, artist: &str, title: &str, timestamp: i64, duration_seconds: u64) {
        let Some(session_key) = self.can_scrobble() else {
            return;
        };
        let timestamp = timestamp.to_string();
        let duration = duration_seconds.to_string();
        let mut params = vec![
            ("artist", artist),
            ("track", title),
            ("timestamp", timestamp.as_str()),
            ("sk", session_key.as_str()),
        ];
        if duration_seconds > 0 {
            params.push(("duration", duration.as_str()));
        }
        match self.signed_call("track.scrobble", &params, true) {
            Ok(_) => log::info!("Scrobbled: {artist} - {title}"),
            Err(error) => log::warn!("Scrobble failed for {artist} - {title}: {error}"),
        }
    }

    /// Send now-playing; silently skipped when disconnected or disabled.
    pub fn update_now_playing(&self, artist: &str, title: &str, duration_seconds: u64) {
        let Some(session_key) = self.can_scrobble() else {
            return;
        };
        let duration = duration_seconds.to_string();
        let mut params = vec![
            ("artist", artist),
            ("track", title),
            ("sk", session_key.as_str()),
        ];
        if duration_seconds > 0 {
            params.push(("duration", duration.as_str()));
        }
        match self.signed_call("track.updateNowPlaying", &params, true) {
            Ok(_) => log::info!("Now-playing: {artist} - {title}"),
            Err(error) => log::warn!("Now-playing update failed for {artist} - {title}: {error}"),
        }
    }

    /// Whether love/unlove writes are possible (independent of the scrobble switch).
    #[must_use]
    pub fn can_write_loves(&self) -> bool {
        self.state().authenticated
    }

    fn require_session(&self) -> Result<String, LastFmWriteError> {
        let state = self.state();
        if state.authenticated {
            Ok(state.session_key.clone())
        } else {
            Err(LastFmWriteError("Not connected to Last.fm".into()))
        }
    }

    /// Love a track.
    ///
    /// # Errors
    /// When disconnected or Last.fm rejects the call.
    pub fn love_track(&self, artist: &str, title: &str) -> Result<(), LastFmWriteError> {
        self.write_love(artist, title, true)
    }

    /// Unlove a track.
    ///
    /// # Errors
    /// When disconnected or Last.fm rejects the call.
    pub fn unlove_track(&self, artist: &str, title: &str) -> Result<(), LastFmWriteError> {
        self.write_love(artist, title, false)
    }

    fn write_love(&self, artist: &str, title: &str, love: bool) -> Result<(), LastFmWriteError> {
        let session_key = self.require_session()?;
        let (method, action) = if love {
            ("track.love", "love")
        } else {
            ("track.unlove", "unlove")
        };
        self.signed_call(
            method,
            &[("artist", artist), ("track", title), ("sk", &session_key)],
            true,
        )
        .map_err(|error| {
            log::warn!("Last.fm {action} failed for {artist} - {title}");
            LastFmWriteError(format!(
                "Last.fm {action} failed for {artist} - {title}: {error}"
            ))
        })?;
        log::info!("Last.fm {action}: {artist} - {title}");
        Ok(())
    }

    /// Whether the connected user loves the track.
    ///
    /// # Errors
    /// When disconnected or Last.fm rejects the call.
    pub fn is_track_loved(&self, artist: &str, title: &str) -> Result<bool, LastFmWriteError> {
        self.require_session()?;
        let username = self.username();
        let payload = self
            .signed_call(
                "track.getInfo",
                &[
                    ("artist", artist),
                    ("track", title),
                    ("username", &username),
                ],
                false,
            )
            .map_err(|error| {
                LastFmWriteError(format!(
                    "Could not read the loved state of {artist} - {title}: {error}"
                ))
            })?;
        Ok(matches!(
            payload.pointer("/track/userloved").and_then(Value::as_str),
            Some("1")
        ))
    }
}

fn parse_api_response(response: &HttpResponse) -> Result<Value, String> {
    let payload: Value = serde_json::from_slice(&response.body)
        .map_err(|error| format!("HTTP status {}: invalid JSON: {error}", response.status))?;
    if let Some(code) = payload.get("error") {
        let message = payload
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("unknown Last.fm API error");
        return Err(format!("Last.fm API error {code}: {message}"));
    }
    if response.status >= 400 {
        return Err(format!("HTTP status {}", response.status));
    }
    Ok(payload)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::HttpError;
    use serde_json::json;
    use std::collections::VecDeque;

    /// One recorded request: whether it was a POST, and its parameters.
    type Recorded = (bool, Vec<(String, String)>);

    struct FakeHttp {
        responses: Mutex<VecDeque<Result<HttpResponse, HttpError>>>,
        requests: Mutex<Vec<Recorded>>,
        before_answer: Box<dyn Fn() + Send + Sync>,
    }

    impl HttpClient for FakeHttp {
        fn get(&self, _url: &str, query: &[(&str, &str)]) -> Result<HttpResponse, HttpError> {
            self.record(false, query)
        }

        fn post_form(&self, _url: &str, form: &[(&str, &str)]) -> Result<HttpResponse, HttpError> {
            self.record(true, form)
        }
    }

    impl FakeHttp {
        fn record(&self, post: bool, params: &[(&str, &str)]) -> Result<HttpResponse, HttpError> {
            self.requests.lock().unwrap().push((
                post,
                params
                    .iter()
                    .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                    .collect(),
            ));
            (self.before_answer)();
            self.responses
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| Err(HttpError("offline".into())))
        }
    }

    fn reply(value: &Value) -> Result<HttpResponse, HttpError> {
        Ok(HttpResponse {
            status: 200,
            body: value.to_string().into_bytes(),
        })
    }

    fn make_service(
        responses: Vec<Result<HttpResponse, HttpError>>,
        session: &str,
        user: &str,
    ) -> (Arc<FakeHttp>, ScrobblingService) {
        let http = Arc::new(FakeHttp {
            responses: Mutex::new(responses.into()),
            requests: Mutex::new(Vec::new()),
            before_answer: Box::new(std::thread::yield_now),
        });
        let service = ScrobblingService::new(http.clone(), "key", "secret", session, user, true)
            .with_api_url("https://api.test/");
        (http, service)
    }

    fn param(request: &Recorded, key: &str) -> Option<String> {
        request
            .1
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.clone())
    }

    #[test]
    fn signature_matches_lastfm_rules() {
        let (_http, service) = make_service(vec![], "", "");
        let mut params = BTreeMap::new();
        params.insert("method".to_owned(), "auth.getToken".to_owned());
        params.insert("api_key".to_owned(), "key".to_owned());
        params.insert("format".to_owned(), "json".to_owned());
        // md5("api_keykeymethodauth.getTokensecret")
        let expected: String = Md5::digest(b"api_keykeymethodauth.getTokensecret")
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        assert_eq!(service.sign(&params), expected);
        assert!(format!("{service:?}").contains("authenticated"));
    }

    #[test]
    fn guards_generations_and_optional_duration() {
        // Both halves of the credentials are required.
        let half = ScrobblingService::new(
            Arc::new(FakeHttp {
                responses: Mutex::new(VecDeque::new()),
                requests: Mutex::new(Vec::new()),
                before_answer: Box::new(std::thread::yield_now),
            }),
            "key",
            "",
            "sk",
            "me",
            true,
        );
        assert!(!half.has_api_credentials());

        // Without a session nothing is sent.
        let (http, service) = make_service(vec![], "", "me");
        assert!(!service.try_connect());
        assert!(http.requests.lock().unwrap().is_empty());

        // A failed verification of the current session marks it unauthenticated.
        let (_http, service) = make_service(vec![], "sk", "me");
        service.state().authenticated = true;
        assert!(!service.try_connect());
        assert!(!service.is_authenticated());

        // Every auth transition starts a new generation, so late answers are ignored.
        let (_http, service) = make_service(vec![reply(&json!({"token": "t"}))], "", "");
        let generation = |service: &ScrobblingService| service.state().generation;
        let start = generation(&service);
        assert!(service.start_web_auth().is_some());
        assert_eq!(generation(&service), start + 1);
        service.cancel_pending_authentication();
        assert_eq!(generation(&service), start + 2);
        service.disconnect();
        assert_eq!(generation(&service), start + 3);

        // The duration parameter is sent only when the length is known.
        let (http, service) = make_service(
            vec![
                reply(&json!({})),
                reply(&json!({})),
                reply(&json!({})),
                reply(&json!({})),
            ],
            "sk",
            "me",
        );
        service.state().authenticated = true;
        service.update_now_playing("A", "t", 0);
        service.update_now_playing("A", "t", 200);
        service.scrobble("A", "t", 1_700_000_000, 0);
        service.scrobble("A", "t", 1_700_000_000, 200);
        let requests = http.requests.lock().unwrap().clone();
        let durations: Vec<Option<String>> = requests
            .iter()
            .map(|request| param(request, "duration"))
            .collect();
        assert_eq!(
            durations,
            vec![None, Some("200".into()), None, Some("200".into())]
        );
    }

    #[test]
    fn web_auth_flow() {
        let (http, service) = make_service(
            vec![
                reply(&json!({"token": "tok"})),
                reply(&json!({"session": {"key": "sk1", "name": "Me"}})),
            ],
            "",
            "",
        );
        assert!(!service.complete_web_auth());
        let url = service.start_web_auth().unwrap();
        assert_eq!(url, "https://www.last.fm/api/auth/?api_key=key&token=tok");
        assert!(service.auth_in_progress());
        assert!(service.complete_web_auth());
        assert!(service.is_authenticated());
        assert_eq!(service.username(), "Me");
        assert_eq!(service.session_key(), "sk1");
        assert!(!service.auth_in_progress());
        let requests = http.requests.lock().unwrap().clone();
        assert_eq!(
            param(&requests[1], "method").as_deref(),
            Some("auth.getSession")
        );
        assert_eq!(param(&requests[1], "token").as_deref(), Some("tok"));
        assert!(param(&requests[1], "api_sig").is_some());
        let credentials = service.credentials();
        assert_eq!(credentials["username"], "Me");
        assert_eq!(credentials["scrobbling_enabled"], true);
    }

    #[test]
    fn web_auth_failures() {
        let (_http, service) = make_service(
            vec![reply(&json!({"error": 11, "message": "down"}))],
            "",
            "",
        );
        assert_eq!(service.start_web_auth(), None);
        let (_http, service) = make_service(vec![reply(&json!({"x": 1}))], "", "");
        assert_eq!(service.start_web_auth(), None);
        let (_http, service) = make_service(
            vec![
                reply(&json!({"token": "t"})),
                reply(&json!({"session": {}})),
            ],
            "",
            "",
        );
        assert!(service.start_web_auth().is_some());
        assert!(!service.complete_web_auth());
        assert!(service.auth_in_progress());
        service.cancel_pending_authentication();
        assert!(!service.auth_in_progress());
        let keyless = ScrobblingService::new(
            Arc::new(FakeHttp {
                responses: Mutex::new(VecDeque::new()),
                requests: Mutex::new(Vec::new()),
                before_answer: Box::new(std::thread::yield_now),
            }),
            "",
            "",
            "",
            "",
            true,
        );
        assert_eq!(keyless.start_web_auth(), None);
        assert!(!keyless.has_api_credentials());
        assert!(!keyless.try_connect());
    }

    #[test]
    fn stale_auth_answers_are_ignored() {
        let http = Arc::new(FakeHttp {
            responses: Mutex::new(vec![reply(&json!({"token": "t"}))].into()),
            requests: Mutex::new(Vec::new()),
            before_answer: Box::new(std::thread::yield_now),
        });
        let service = Arc::new(ScrobblingService::new(
            http.clone(),
            "key",
            "secret",
            "",
            "",
            true,
        ));
        // Disconnect while the token request is "in flight" by bumping the generation
        // from the hook of a second service sharing nothing: emulate with direct state.
        service.state().generation = 10;
        assert!(service.start_web_auth().is_some());
        // A connect whose generation changed mid-call does not authenticate.
        let racing = Arc::new(Mutex::new(None::<Arc<ScrobblingService>>));
        let slot = Arc::clone(&racing);
        let http = Arc::new(FakeHttp {
            responses: Mutex::new(
                vec![
                    reply(&json!({"user": {"name": "Me"}})),
                    reply(&json!({"token": "x"})),
                    reply(&json!({"session": {"key": "k", "name": "n"}})),
                    reply(&json!({"error": 9, "message": "Invalid session key"})),
                ]
                .into(),
            ),
            requests: Mutex::new(Vec::new()),
            before_answer: Box::new(move || {
                let racing = slot.lock().unwrap();
                racing.as_ref().unwrap().state().generation += 1;
            }),
        });
        let service = Arc::new(ScrobblingService::new(
            http, "key", "secret", "sk", "me", true,
        ));
        *racing.lock().unwrap() = Some(Arc::clone(&service));
        assert!(!service.try_connect());
        assert!(!service.is_authenticated());
        assert_eq!(service.start_web_auth(), None);
        service.state().pending_token = Some("x".into());
        assert!(!service.complete_web_auth());
        // A stale failure does not log out a connection made meanwhile.
        service.state().authenticated = true;
        assert!(!service.try_connect());
        assert!(service.is_authenticated());
    }

    #[test]
    fn try_connect_verifies_session() {
        let (_http, service) = make_service(
            vec![reply(&json!({"user": {"name": "Proper"}}))],
            "sk",
            "proper",
        );
        assert!(service.try_connect());
        assert_eq!(service.username(), "Proper");
        let (_http, service) = make_service(
            vec![reply(
                &json!({"error": 9, "message": "Invalid session key"}),
            )],
            "sk",
            "me",
        );
        assert!(!service.try_connect());
        let (_http, service) = make_service(vec![reply(&json!({"user": {}}))], "sk", "me");
        assert!(!service.try_connect());
        let (_http, service) = make_service(vec![], "sk", "");
        assert!(!service.try_connect());
        let (_http, service) = make_service(vec![], "", "me");
        assert!(!service.try_connect());
    }

    #[test]
    fn scrobble_and_now_playing() {
        let (http, service) = make_service(
            vec![
                reply(&json!({"user": {"name": "me"}})),
                reply(&json!({"scrobbles": {}})),
                reply(&json!({"nowplaying": {}})),
                reply(&json!({"error": 16, "message": "temp"})),
                Err(HttpError("offline".into())),
            ],
            "sk",
            "me",
        );
        service.scrobble("A", "T", 1, 0);
        service.update_now_playing("A", "T", 5);
        assert!(service.try_connect());
        service.scrobble("A", "T", 100, 200);
        service.update_now_playing("A", "T", 0);
        service.update_now_playing("A", "T", 5);
        service.scrobble("A", "T", 100, 0);
        service.set_scrobbling_enabled(false);
        assert!(!service.scrobbling_enabled());
        service.scrobble("A", "T", 100, 0);
        let requests = http.requests.lock().unwrap().clone();
        assert_eq!(requests.len(), 5);
        assert!(requests[1].0);
        assert_eq!(
            param(&requests[1], "method").as_deref(),
            Some("track.scrobble")
        );
        assert_eq!(param(&requests[1], "duration").as_deref(), Some("200"));
        assert_eq!(param(&requests[1], "timestamp").as_deref(), Some("100"));
        assert_eq!(param(&requests[2], "duration"), None);
        assert_eq!(
            param(&requests[2], "method").as_deref(),
            Some("track.updateNowPlaying")
        );
    }

    #[test]
    fn love_unlove_and_loved_state() {
        let (http, service) = make_service(
            vec![
                reply(&json!({"user": {"name": "me"}})),
                reply(&json!({})),
                reply(&json!({})),
                reply(&json!({"error": 6, "message": "Track not found"})),
                reply(&json!({"track": {"userloved": "1"}})),
                reply(&json!({"track": {"userloved": "0"}})),
                Err(HttpError("down".into())),
            ],
            "sk",
            "me",
        );
        assert_eq!(
            service.unlove_track("A", "T").unwrap_err().0,
            "Not connected to Last.fm"
        );
        assert!(service.is_track_loved("A", "T").is_err());
        assert!(!service.can_write_loves());
        assert!(service.try_connect());
        assert!(service.can_write_loves());
        service.love_track("A", "T").unwrap();
        service.unlove_track("A", "T").unwrap();
        let error = service.unlove_track("A", "T").unwrap_err();
        assert!(
            error
                .0
                .starts_with("Last.fm unlove failed for A - T: Last.fm API error 6")
        );
        assert!(service.is_track_loved("A", "T").unwrap());
        assert!(!service.is_track_loved("A", "T").unwrap());
        assert!(
            service
                .is_track_loved("A", "T")
                .unwrap_err()
                .0
                .contains("Could not read")
        );
        let requests = http.requests.lock().unwrap().clone();
        assert_eq!(param(&requests[1], "method").as_deref(), Some("track.love"));
        assert_eq!(
            param(&requests[2], "method").as_deref(),
            Some("track.unlove")
        );
        service.disconnect();
        assert!(!service.is_authenticated());
        assert_eq!(service.session_key(), "");
    }

    #[test]
    fn api_response_parsing() {
        let bad = HttpResponse {
            status: 500,
            body: b"oops".to_vec(),
        };
        assert!(
            parse_api_response(&bad)
                .unwrap_err()
                .contains("invalid JSON")
        );
        let status = HttpResponse {
            status: 503,
            body: b"{}".to_vec(),
        };
        assert_eq!(parse_api_response(&status).unwrap_err(), "HTTP status 503");
        let error = HttpResponse {
            status: 200,
            body: b"{\"error\": 4}".to_vec(),
        };
        assert_eq!(
            parse_api_response(&error).unwrap_err(),
            "Last.fm API error 4: unknown Last.fm API error"
        );
    }
}
