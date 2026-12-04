// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Marcel Petrick <mail@marcelpetrick.it>

//! Application version information.
//!
//! `Cargo.toml` is the single source of truth for the version. Release builds can
//! append the first six characters of the git commit through the
//! `MY_RUST_FM_PLAYER_BUILD_COMMIT` build-time environment variable, mirroring the
//! `+1a2b3c` suffix of the upstream packages.

/// Semantic version of this build, taken from `Cargo.toml`.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Product name shown in the window title and on the command line.
pub const PRODUCT_NAME: &str = "myRustFmPlayer";

const COMMIT_HASH_LENGTH: usize = 6;

/// Return the build commit embedded at compile time, or an empty string.
#[must_use]
pub fn build_commit() -> &'static str {
    option_env!("MY_RUST_FM_PLAYER_BUILD_COMMIT").unwrap_or("")
}

/// Return the user-visible version: `VERSION` plus an optional `+commit` suffix.
#[must_use]
pub fn display_version_with(version: &str, commit: &str) -> String {
    let commit = commit.trim();
    if commit.is_empty() {
        return version.to_owned();
    }
    let short: String = commit.chars().take(COMMIT_HASH_LENGTH).collect();
    format!("{version}+{short}")
}

/// Return the user-visible version of this build.
#[must_use]
pub fn display_version() -> String {
    display_version_with(VERSION, build_commit())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_matches_cargo_manifest() {
        assert_eq!(VERSION, env!("CARGO_PKG_VERSION"));
    }

    #[test]
    fn display_version_without_commit_is_plain() {
        assert_eq!(display_version_with("1.2.3", ""), "1.2.3");
        assert_eq!(display_version_with("1.2.3", "   "), "1.2.3");
    }

    #[test]
    fn display_version_truncates_commit_to_six_characters() {
        assert_eq!(
            display_version_with("1.2.3", " abcdef123456 "),
            "1.2.3+abcdef"
        );
        assert_eq!(display_version_with("1.2.3", "abc"), "1.2.3+abc");
    }

    #[test]
    fn display_version_uses_build_commit() {
        assert_eq!(
            build_commit(),
            option_env!("MY_RUST_FM_PLAYER_BUILD_COMMIT").unwrap_or("")
        );
        assert_eq!(
            display_version(),
            display_version_with(VERSION, build_commit())
        );
    }
}
