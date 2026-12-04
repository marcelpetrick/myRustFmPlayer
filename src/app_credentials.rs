// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Marcel Petrick <mail@marcelpetrick.it>

//! Bundled Last.fm desktop application credentials with environment overrides.
//!
//! These identify the public desktop application (shared with upstream), not a user.
//! `LASTFM_API_KEY` and `LASTFM_API_SECRET` override them without patching source.

/// Environment variable overriding the API key.
pub const LASTFM_API_KEY_ENV: &str = "LASTFM_API_KEY";
/// Environment variable overriding the shared secret.
pub const LASTFM_API_SECRET_ENV: &str = "LASTFM_API_SECRET";
/// Bundled API key.
pub const DEFAULT_LASTFM_API_KEY: &str = "d36dce7154716e08a1d2907b7badadf7";
/// Bundled shared secret.
pub const DEFAULT_LASTFM_API_SECRET: &str = "ed22747b03cabe49ab93f7215afc06fc";

/// Last.fm application credentials used to sign authenticated calls.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LastFmApiCredentials {
    /// API key.
    pub api_key: String,
    /// Shared secret.
    pub api_secret: String,
}

impl LastFmApiCredentials {
    /// Whether both values are non-empty.
    #[must_use]
    pub fn is_configured(&self) -> bool {
        !self.api_key.is_empty() && !self.api_secret.is_empty()
    }
}

/// Credentials from the process environment, falling back to the bundled ones.
#[must_use]
pub fn lastfm_api_credentials() -> LastFmApiCredentials {
    credentials_from(|name| std::env::var(name).ok())
}

/// Credentials from `lookup`, falling back to the bundled ones; values are trimmed.
pub fn credentials_from(lookup: impl Fn(&str) -> Option<String>) -> LastFmApiCredentials {
    LastFmApiCredentials {
        api_key: lookup(LASTFM_API_KEY_ENV)
            .unwrap_or_else(|| DEFAULT_LASTFM_API_KEY.to_owned())
            .trim()
            .to_owned(),
        api_secret: lookup(LASTFM_API_SECRET_ENV)
            .unwrap_or_else(|| DEFAULT_LASTFM_API_SECRET.to_owned())
            .trim()
            .to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_defaults_and_overrides() {
        let bundled = credentials_from(|_| None);
        assert_eq!(bundled.api_key, DEFAULT_LASTFM_API_KEY);
        assert_eq!(bundled.api_secret, DEFAULT_LASTFM_API_SECRET);
        assert!(bundled.is_configured());
        let custom = credentials_from(|name| Some(format!(" {name} ")));
        assert_eq!(custom.api_key, LASTFM_API_KEY_ENV);
        assert_eq!(custom.api_secret, LASTFM_API_SECRET_ENV);
        let empty = credentials_from(|_| Some(String::new()));
        assert!(!empty.is_configured());
        for (key, secret) in [("k", ""), ("", "s")] {
            let half = LastFmApiCredentials {
                api_key: key.into(),
                api_secret: secret.into(),
            };
            assert!(!half.is_configured(), "{key:?}/{secret:?}");
        }
        assert!(!lastfm_api_credentials().api_key.is_empty());
    }
}
