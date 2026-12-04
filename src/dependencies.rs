// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Marcel Petrick <mail@marcelpetrick.it>

//! Startup check for the required external commands `yt-dlp`, `ffmpeg` and `ffprobe`.

use crate::i18n::trf;
use std::path::{Path, PathBuf};

/// Commands the application needs on `PATH`.
pub const REQUIRED_EXTERNAL_TOOLS: [&str; 3] = ["yt-dlp", "ffmpeg", "ffprobe"];

/// Result of checking the required commands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DependencyCheckResult {
    /// Commands that were found.
    pub installed: Vec<String>,
    /// Commands that are missing.
    pub missing: Vec<String>,
}

impl DependencyCheckResult {
    /// Whether nothing is missing.
    #[must_use]
    pub fn is_ok(&self) -> bool {
        self.missing.is_empty()
    }

    /// Concise, translated status line for the UI.
    #[must_use]
    pub fn user_message(&self) -> String {
        if self.is_ok() {
            format!(
                "🟢 {}",
                trf(
                    "DependencyCheckResult",
                    "Dependencies installed: {tools}",
                    &[("tools", &self.installed.join(", "))]
                )
            )
        } else {
            format!(
                "🔴 {}",
                trf(
                    "DependencyCheckResult",
                    "Missing dependencies: {tools}",
                    &[("tools", &self.missing.join(", "))]
                )
            )
        }
    }
}

/// Check `tools` with `which` and report which are available.
pub fn check_external_dependencies(
    tools: &[&str],
    which: impl Fn(&str) -> Option<PathBuf>,
) -> DependencyCheckResult {
    let (installed, missing): (Vec<&str>, Vec<&str>) =
        tools.iter().partition(|tool| which(tool).is_some());
    DependencyCheckResult {
        installed: installed.into_iter().map(str::to_owned).collect(),
        missing: missing.into_iter().map(str::to_owned).collect(),
    }
}

/// Check the required tools against the process `PATH`.
#[must_use]
pub fn check_required_tools() -> DependencyCheckResult {
    check_external_dependencies(&REQUIRED_EXTERNAL_TOOLS, find_on_path)
}

/// Locate an executable on `PATH` like `shutil.which`.
#[must_use]
pub fn find_on_path(name: &str) -> Option<PathBuf> {
    find_in(name, std::env::var_os("PATH")?.as_os_str())
}

fn find_in(name: &str, path_variable: &std::ffi::OsStr) -> Option<PathBuf> {
    std::env::split_paths(path_variable)
        .map(|dir| dir.join(name))
        .find(|candidate| is_executable(candidate))
}

fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn reports_installed_and_missing_tools() {
        let _guard = crate::i18n::LANGUAGE_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        crate::i18n::set_language("en");
        let ok = check_external_dependencies(&["a", "b"], |_| Some(PathBuf::from("/x")));
        assert!(ok.is_ok());
        assert_eq!(ok.user_message(), "🟢 Dependencies installed: a, b");
        let missing = check_external_dependencies(&["a", "b"], |tool| {
            (tool == "a").then(|| PathBuf::from("/a"))
        });
        assert!(!missing.is_ok());
        assert_eq!(missing.installed, vec!["a"]);
        assert_eq!(missing.user_message(), "🔴 Missing dependencies: b");
    }

    #[test]
    fn finds_only_executable_files() {
        let dir = tempfile::TempDir::new().unwrap();
        let tool = dir.path().join("tool");
        std::fs::write(&tool, "#!/bin/sh\n").unwrap();
        let plain = dir.path().join("plain");
        std::fs::write(&plain, "").unwrap();
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = std::env::join_paths([Path::new("/nonexistent"), dir.path()]).unwrap();
        assert_eq!(find_in("tool", &path), Some(tool));
        assert_eq!(find_in("plain", &path), None);
        assert_eq!(find_in("absent", &path), None);
        assert!(find_on_path("sh").is_some_and(|path| path.ends_with("sh")));
        assert_eq!(find_on_path("no-such-tool-for-my-rust-fm-player"), None);
        let _ = check_required_tools();
    }
}
