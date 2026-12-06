// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Marcel Petrick <mail@marcelpetrick.it>

//! Persisted user preferences.
//!
//! Upstream stores its preferences through `QSettings` in
//! `~/.config/Marcel Petrick/myLastFmPlayer.conf` (INI). The rewrite reads and
//! writes that same file with the same keys, so switching between both
//! applications keeps theme, language, volume, username and the other choices.
//! Keys the rewrite does not know (e.g. upstream's binary window geometry) are
//! preserved untouched.

use crate::i18n::{DEFAULT_LANGUAGE_CODE, language_by_code};
use crate::themes::ThemeMode;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// Organization directory used by upstream's `QSettings`.
pub const ORGANIZATION_NAME: &str = "Marcel Petrick";
/// Application name used by upstream's `QSettings`.
pub const APPLICATION_NAME: &str = "myLastFmPlayer";

const THEME_KEY: &str = "appearance/theme";
const LANGUAGE_KEY: &str = "appearance/language";
const SCROBBLING_ENABLED_KEY: &str = "lastfm/scrobblingenabled";
const YTDLP_BROWSER_KEY: &str = "download/cookiesbrowser";
const DOWNLOAD_CONCURRENCY_KEY: &str = "download/concurrency";
const KEEP_DATA_ON_QUIT_KEY: &str = "privacy/keepdataonquit";
const RANDOMIZE_PLAYBACK_KEY: &str = "playback/randomize";
const VOLUME_KEY: &str = "playback/volume";
const MUTED_KEY: &str = "playback/muted";
const LAST_USERNAME_KEY: &str = "lastfm/lastusername";
const WINDOW_WIDTH_KEY: &str = "window/width";
const WINDOW_HEIGHT_KEY: &str = "window/height";

/// Default and maximum playback volume in percent.
pub const DEFAULT_VOLUME_PERCENT: u8 = 100;
/// Browsers yt-dlp may read cookies from; empty disables it.
pub const YTDLP_BROWSER_CHOICES: [&str; 5] = ["", "firefox", "chromium", "chrome", "brave"];
/// Default shared YouTube work limit.
pub const DEFAULT_DOWNLOAD_CONCURRENCY: u8 = 5;
/// Smallest shared YouTube work limit.
pub const MIN_DOWNLOAD_CONCURRENCY: u8 = 1;
/// Largest shared YouTube work limit.
pub const MAX_DOWNLOAD_CONCURRENCY: u8 = 5;

/// Path of the `QSettings` INI file.
#[must_use]
pub fn default_settings_path() -> PathBuf {
    settings_path_from(
        std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from),
        std::env::var_os("HOME").map(PathBuf::from),
    )
}

fn settings_path_from(xdg_config_home: Option<PathBuf>, home: Option<PathBuf>) -> PathBuf {
    let base = xdg_config_home
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| home.unwrap_or_else(|| PathBuf::from(".")).join(".config"));
    base.join(ORGANIZATION_NAME)
        .join(format!("{APPLICATION_NAME}.conf"))
}

/// One `key=value` line: the decoded value and the exact text it was read as.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Entry {
    key: String,
    value: String,
    raw: String,
}

/// Minimal `QSettings`-compatible INI store that keeps section and key order.
///
/// Values the application never changes are written back exactly as read, so
/// encodings this store does not fully understand (Qt's quoted `@ByteArray`
/// geometry, string lists) survive a save untouched for upstream.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IniStore {
    sections: Vec<(String, Vec<Entry>)>,
}

impl IniStore {
    /// Parse INI text. Values written with quotes are unquoted.
    #[must_use]
    pub fn parse(text: &str) -> Self {
        let mut store = Self::default();
        let mut section = "General".to_owned();
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with(';') || line.starts_with('#') {
                continue;
            }
            if let Some(name) = line
                .strip_prefix('[')
                .and_then(|rest| rest.strip_suffix(']'))
            {
                name.clone_into(&mut section);
                continue;
            }
            if let Some((key, value)) = line.split_once('=') {
                let raw = value.trim();
                store.set_entry(&section, key.trim(), unquote(raw), raw.to_owned());
            }
        }
        store
    }

    /// Serialize back to INI text.
    #[must_use]
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        for (index, (section, entries)) in self.sections.iter().enumerate() {
            if index > 0 {
                out.push('\n');
            }
            out.push_str(&format!("[{section}]\n"));
            for entry in entries {
                out.push_str(&format!("{}={}\n", entry.key, entry.raw));
            }
        }
        out
    }

    /// Value of `group/key`.
    #[must_use]
    pub fn get(&self, path: &str) -> Option<&str> {
        let (section, key) = split_path(path);
        self.sections
            .iter()
            .find(|(name, _)| name == section)
            .and_then(|(_, entries)| entries.iter().find(|entry| entry.key == key))
            .map(|entry| entry.value.as_str())
    }

    /// Set `group/key`.
    pub fn set(&mut self, path: &str, value: &str) {
        let (section, key) = split_path(path);
        if self.get(path) == Some(value) {
            return; // keep the text exactly as read
        }
        self.set_entry(section, key, value.to_owned(), quote(value));
    }

    fn set_entry(&mut self, section: &str, key: &str, value: String, raw: String) {
        let index = match self.sections.iter().position(|(name, _)| name == section) {
            Some(index) => index,
            None => {
                self.sections.push((section.to_owned(), Vec::new()));
                self.sections.len() - 1
            }
        };
        let entries = &mut self.sections[index].1;
        match entries.iter_mut().find(|entry| entry.key == key) {
            Some(entry) => {
                entry.value = value;
                entry.raw = raw;
            }
            None => entries.push(Entry {
                key: key.to_owned(),
                value,
                raw,
            }),
        }
    }
}

fn split_path(path: &str) -> (&str, &str) {
    path.split_once('/').unwrap_or(("General", path))
}

fn unquote(value: &str) -> String {
    let Some(inner) = value
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
    else {
        return value.to_owned();
    };
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(character) = chars.next() {
        if character == '\\' {
            if let Some(next) = chars.next() {
                out.push(next);
            }
        } else {
            out.push(character);
        }
    }
    out
}

fn quote(value: &str) -> String {
    let needs_quotes = value.starts_with(char::is_whitespace)
        || value.ends_with(char::is_whitespace)
        || value.contains([',', ';', '"', '=', '\\', '#']);
    if !needs_quotes || value.starts_with("@ByteArray(") {
        return value.to_owned();
    }
    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
}

/// Typed accessors for the application preferences; every setter saves at once.
#[derive(Debug)]
pub struct AppSettings {
    path: PathBuf,
    store: Mutex<IniStore>,
}

impl AppSettings {
    /// Open the settings at `path` (default: [`default_settings_path`]).
    #[must_use]
    pub fn open(path: Option<PathBuf>) -> Self {
        let path = path.unwrap_or_else(default_settings_path);
        let store = fs::read_to_string(&path)
            .map(|text| IniStore::parse(&text))
            .unwrap_or_default();
        Self {
            path,
            store: Mutex::new(store),
        }
    }

    /// Location of the settings file.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    fn get(&self, key: &str) -> Option<String> {
        self.lock().get(key).map(str::to_owned)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, IniStore> {
        self.store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn set(&self, key: &str, value: &str) {
        // The write happens under the lock so concurrent setters cannot reorder
        // their files, and atomically (temporary file + rename) like Qt's
        // QSaveFile, because upstream reads the same file.
        let mut store = self.lock();
        store.set(key, value);
        if let Err(error) = write_atomically(&self.path, &store.to_text()) {
            log::warn!(
                "Could not save settings to {}: {error}",
                self.path.display()
            );
        }
    }

    fn get_bool(&self, key: &str, default: bool) -> bool {
        match self.get(key).as_deref() {
            Some("true") => true,
            Some("false") => false,
            _ => default,
        }
    }

    fn set_bool(&self, key: &str, value: bool) {
        self.set(key, if value { "true" } else { "false" });
    }

    /// Persisted theme; light when absent or invalid.
    #[must_use]
    pub fn theme_mode(&self) -> ThemeMode {
        self.get(THEME_KEY)
            .and_then(|value| ThemeMode::parse(&value))
            .unwrap_or_default()
    }

    /// Persist the theme.
    pub fn set_theme_mode(&self, mode: ThemeMode) {
        self.set(THEME_KEY, mode.as_str());
    }

    /// Persisted language code; English when absent or invalid.
    #[must_use]
    pub fn language_code(&self) -> &'static str {
        self.get(LANGUAGE_KEY)
            .and_then(|code| language_by_code(&code).ok())
            .map_or(DEFAULT_LANGUAGE_CODE, |language| language.code)
    }

    /// Persist the language; unsupported codes are stored as English.
    pub fn set_language_code(&self, code: &str) {
        let code = language_by_code(code).map_or(DEFAULT_LANGUAGE_CODE, |language| language.code);
        self.set(LANGUAGE_KEY, code);
    }

    /// Whether scrobbling is enabled (default: `default_enabled`).
    #[must_use]
    pub fn scrobbling_enabled(&self, default_enabled: bool) -> bool {
        self.get_bool(SCROBBLING_ENABLED_KEY, default_enabled)
    }

    /// Persist the scrobbling switch.
    pub fn set_scrobbling_enabled(&self, enabled: bool) {
        self.set_bool(SCROBBLING_ENABLED_KEY, enabled);
    }

    /// Browser for `yt-dlp --cookies-from-browser`, or empty.
    #[must_use]
    pub fn ytdlp_cookies_browser(&self) -> String {
        self.get(YTDLP_BROWSER_KEY)
            .filter(|value| YTDLP_BROWSER_CHOICES.contains(&value.as_str()))
            .unwrap_or_default()
    }

    /// Persist the cookie browser; unknown names are stored as empty.
    pub fn set_ytdlp_cookies_browser(&self, browser: &str) {
        let safe = if YTDLP_BROWSER_CHOICES.contains(&browser) {
            browser
        } else {
            ""
        };
        self.set(YTDLP_BROWSER_KEY, safe);
    }

    /// Shared YouTube work limit, clamped to 1..=5.
    #[must_use]
    pub fn download_concurrency(&self) -> u8 {
        self.get(DOWNLOAD_CONCURRENCY_KEY)
            .and_then(|value| value.trim().parse::<i64>().ok())
            .map_or(DEFAULT_DOWNLOAD_CONCURRENCY, clamp_download_concurrency)
    }

    /// Persist the shared YouTube work limit (clamped).
    pub fn set_download_concurrency(&self, concurrency: i64) {
        self.set(
            DOWNLOAD_CONCURRENCY_KEY,
            &clamp_download_concurrency(concurrency).to_string(),
        );
    }

    /// Whether metadata survives quitting (default `true`).
    #[must_use]
    pub fn keep_data_on_quit(&self) -> bool {
        self.get_bool(KEEP_DATA_ON_QUIT_KEY, true)
    }

    /// Persist the retention choice.
    pub fn set_keep_data_on_quit(&self, keep: bool) {
        self.set_bool(KEEP_DATA_ON_QUIT_KEY, keep);
    }

    /// Whether playback continues with a random track.
    #[must_use]
    pub fn randomize_playback(&self) -> bool {
        self.get_bool(RANDOMIZE_PLAYBACK_KEY, false)
    }

    /// Persist randomized continuation.
    pub fn set_randomize_playback(&self, enabled: bool) {
        self.set_bool(RANDOMIZE_PLAYBACK_KEY, enabled);
    }

    /// Volume in percent (0..=100).
    #[must_use]
    pub fn volume_percent(&self) -> u8 {
        self.get(VOLUME_KEY)
            .and_then(|value| value.trim().parse::<i64>().ok())
            .map_or(DEFAULT_VOLUME_PERCENT, clamp_volume)
    }

    /// Persist the volume (clamped).
    pub fn set_volume_percent(&self, volume: i64) {
        self.set(VOLUME_KEY, &clamp_volume(volume).to_string());
    }

    /// Whether playback starts muted.
    #[must_use]
    pub fn muted(&self) -> bool {
        self.get_bool(MUTED_KEY, false)
    }

    /// Persist the mute state.
    pub fn set_muted(&self, muted: bool) {
        self.set_bool(MUTED_KEY, muted);
    }

    /// Username of the previous session.
    #[must_use]
    pub fn last_username(&self) -> String {
        self.get(LAST_USERNAME_KEY)
            .map(|value| value.trim().to_owned())
            .unwrap_or_default()
    }

    /// Persist the username for the next session.
    pub fn set_last_username(&self, username: &str) {
        self.set(LAST_USERNAME_KEY, username.trim());
    }

    /// Saved window size in logical pixels.
    #[must_use]
    pub fn window_size(&self) -> Option<(u32, u32)> {
        let parse = |key| {
            self.get(key)
                .and_then(|value| value.parse::<u32>().ok())
                .filter(|value| *value >= 200)
        };
        Some((parse(WINDOW_WIDTH_KEY)?, parse(WINDOW_HEIGHT_KEY)?))
    }

    /// Persist the window size.
    pub fn set_window_size(&self, width: u32, height: u32) {
        self.set(WINDOW_WIDTH_KEY, &width.to_string());
        self.set(WINDOW_HEIGHT_KEY, &height.to_string());
    }
}

/// Clamp a volume to 0..=100 percent.
#[must_use]
pub fn clamp_volume(volume: i64) -> u8 {
    u8::try_from(volume.clamp(0, i64::from(DEFAULT_VOLUME_PERCENT)))
        .unwrap_or(DEFAULT_VOLUME_PERCENT)
}

/// Clamp the shared YouTube work limit to 1..=5.
#[must_use]
pub fn clamp_download_concurrency(value: i64) -> u8 {
    u8::try_from(value.clamp(
        i64::from(MIN_DOWNLOAD_CONCURRENCY),
        i64::from(MAX_DOWNLOAD_CONCURRENCY),
    ))
    .unwrap_or(DEFAULT_DOWNLOAD_CONCURRENCY)
}

/// The folder that holds `path`; `.` for a bare file name.
fn folder_of(path: &Path) -> &Path {
    path.parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

/// Replace `path` with `text` via a synced temporary file in the same folder,
/// keeping the permissions of an existing file.
fn write_atomically(path: &Path, text: &str) -> std::io::Result<()> {
    use std::io::Write as _;
    let parent = folder_of(path);
    fs::create_dir_all(parent)?;
    let mut temp = tempfile::Builder::new()
        .prefix(".settings.")
        .suffix(".tmp")
        .tempfile_in(parent)?;
    temp.write_all(text.as_bytes())?;
    if let Ok(metadata) = fs::metadata(path) {
        temp.as_file().set_permissions(metadata.permissions())?;
    }
    temp.as_file().sync_all()?;
    temp.persist(path).map_err(|error| error.error)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn settings() -> (TempDir, AppSettings) {
        let dir = TempDir::new().unwrap();
        let settings = AppSettings::open(Some(dir.path().join("cfg/app.conf")));
        (dir, settings)
    }

    #[test]
    fn comments_blank_lines_and_section_order_round_trip() {
        let store = IniStore::parse("; c\n# c\n\n[b]\nx=1\n[a]\ny=2\n");
        assert_eq!(store.get("b/x"), Some("1"));
        assert_eq!(store.get("a/y"), Some("2"));
        assert_eq!(store.to_text(), "[b]\nx=1\n\n[a]\ny=2\n");
        // A comment line containing '=' is still a comment.
        assert_eq!(IniStore::parse("#k=v\n;k=v\n").to_text(), "");
    }

    #[test]
    fn writes_are_atomic_and_keep_permissions() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("cfg").join("player.conf");
        let settings = AppSettings::open(Some(path.clone()));
        settings.set_muted(true);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
        settings.set_volume_percent(30);
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o640
        );
        let names: Vec<String> = fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            names,
            vec!["player.conf".to_owned()],
            "no temporary file left"
        );
        let reopened = AppSettings::open(Some(path));
        assert!(reopened.muted());
        assert_eq!(reopened.volume_percent(), 30);
    }

    #[test]
    fn settings_path_matches_qsettings() {
        assert_eq!(
            settings_path_from(Some("/c".into()), None),
            PathBuf::from("/c/Marcel Petrick/myLastFmPlayer.conf")
        );
        assert_eq!(
            settings_path_from(Some(PathBuf::new()), Some("/h".into())),
            PathBuf::from("/h/.config/Marcel Petrick/myLastFmPlayer.conf")
        );
        assert_eq!(
            settings_path_from(None, None),
            PathBuf::from("./.config/Marcel Petrick/myLastFmPlayer.conf")
        );
        assert!(default_settings_path().ends_with("myLastFmPlayer.conf"));
    }

    #[test]
    fn defaults_when_file_is_missing() {
        let (_dir, settings) = settings();
        assert_eq!(settings.theme_mode(), ThemeMode::Light);
        assert_eq!(settings.language_code(), "en");
        assert!(settings.scrobbling_enabled(true));
        assert!(!settings.scrobbling_enabled(false));
        assert_eq!(settings.ytdlp_cookies_browser(), "");
        assert_eq!(settings.download_concurrency(), 5);
        assert!(settings.keep_data_on_quit());
        assert!(!settings.randomize_playback());
        assert_eq!(settings.volume_percent(), 100);
        assert!(!settings.muted());
        assert_eq!(settings.last_username(), "");
        assert_eq!(settings.window_size(), None);
    }

    #[test]
    fn values_round_trip_through_the_file() {
        let (_dir, settings) = settings();
        settings.set_theme_mode(ThemeMode::Mint);
        settings.set_language_code("uk");
        settings.set_scrobbling_enabled(false);
        settings.set_ytdlp_cookies_browser("firefox");
        settings.set_download_concurrency(9);
        settings.set_keep_data_on_quit(false);
        settings.set_randomize_playback(true);
        settings.set_volume_percent(-4);
        settings.set_muted(true);
        settings.set_last_username("  me  ");
        settings.set_window_size(900, 700);
        let reopened = AppSettings::open(Some(settings.path().to_path_buf()));
        assert_eq!(reopened.theme_mode(), ThemeMode::Mint);
        assert_eq!(reopened.language_code(), "uk");
        assert!(!reopened.scrobbling_enabled(true));
        assert_eq!(reopened.ytdlp_cookies_browser(), "firefox");
        assert_eq!(reopened.download_concurrency(), 5);
        assert!(!reopened.keep_data_on_quit());
        assert!(reopened.randomize_playback());
        assert_eq!(reopened.volume_percent(), 0);
        assert!(reopened.muted());
        assert_eq!(reopened.last_username(), "me");
        assert_eq!(reopened.window_size(), Some((900, 700)));
        settings.set_download_concurrency(0);
        assert_eq!(settings.download_concurrency(), 1);
        settings.set_volume_percent(500);
        assert_eq!(settings.volume_percent(), 100);
    }

    #[test]
    fn invalid_values_fall_back() {
        let (_dir, settings) = settings();
        settings.set_language_code("klingon");
        assert_eq!(settings.language_code(), "en");
        settings.set_ytdlp_cookies_browser("netscape");
        assert_eq!(settings.ytdlp_cookies_browser(), "");
        settings.set(THEME_KEY, "neon");
        assert_eq!(settings.theme_mode(), ThemeMode::Light);
        settings.set(DOWNLOAD_CONCURRENCY_KEY, "many");
        assert_eq!(settings.download_concurrency(), 5);
        settings.set(VOLUME_KEY, "loud");
        assert_eq!(settings.volume_percent(), 100);
        settings.set(MUTED_KEY, "maybe");
        assert!(!settings.muted());
        settings.set(WINDOW_WIDTH_KEY, "10");
        settings.set(WINDOW_HEIGHT_KEY, "700");
        assert_eq!(settings.window_size(), None);
        settings.set(YTDLP_BROWSER_KEY, "opera");
        assert_eq!(settings.ytdlp_cookies_browser(), "");
    }

    #[test]
    fn upstream_file_is_read_and_unknown_keys_survive() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("myLastFmPlayer.conf");
        let upstream = "[appearance]\nlanguage=de\ntheme=lilac\n\n[download]\nconcurrency=9\n\
                        cookiesbrowser=firefox\n\n[lastfm]\nlastusername=\"a, b\"\n\
                        scrobblingenabled=true\n\n[window]\ngeometry=@ByteArray(\\x1\\0)\n";
        fs::write(&path, upstream).unwrap();
        let settings = AppSettings::open(Some(path.clone()));
        assert_eq!(settings.language_code(), "de");
        assert_eq!(settings.theme_mode(), ThemeMode::Lilac);
        assert_eq!(settings.download_concurrency(), 5);
        assert_eq!(settings.last_username(), "a, b");
        settings.set_muted(true);
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("geometry=@ByteArray(\\x1\\0)\n"));
        assert!(text.contains("lastusername=\"a, b\"\n"));
        assert!(text.ends_with("[playback]\nmuted=true\n"));
    }

    #[test]
    fn quoted_qt_values_are_written_back_byte_for_byte() {
        // Qt quotes a @ByteArray whose bytes contain ',' ';' or '='; the store must not
        // decode-and-re-encode it, or upstream reads a corrupted window geometry.
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("myLastFmPlayer.conf");
        let original = "[window]\ngeometry=\"@ByteArray(\\x1\\xd9,\\0;=\\\"x)\"\n\
                        list=a, b\n\n[playback]\nvolume=40\n";
        fs::write(&path, original).unwrap();
        let settings = AppSettings::open(Some(path.clone()));
        settings.set_volume_percent(40); // unchanged value keeps its text
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
        settings.set_muted(true);
        let text = fs::read_to_string(&path).unwrap();
        assert!(
            text.starts_with(
                "[window]\ngeometry=\"@ByteArray(\\x1\\xd9,\\0;=\\\"x)\"\nlist=a, b\n"
            ),
            "{text}"
        );
        assert!(
            text.ends_with("[playback]\nvolume=40\nmuted=true\n"),
            "{text}"
        );
    }

    #[test]
    fn ini_store_parsing_and_quoting() {
        let store =
            IniStore::parse("; c\n# c\nloose=1\n[s]\nk = \"q\\\"x\\\\\"\nbad line\n[s]\nk2=v\n");
        assert_eq!(store.get("loose"), Some("1"));
        assert_eq!(store.get("General/loose"), Some("1"));
        assert_eq!(store.get("s/k"), Some("q\"x\\"));
        assert_eq!(store.get("s/k2"), Some("v"));
        assert_eq!(store.get("s/none"), None);
        assert_eq!(store.get("nosection/k"), None);
        assert_eq!(quote(" lead"), "\" lead\"");
        assert_eq!(quote("plain"), "plain");
        assert_eq!(unquote("\"a\\\""), "a");
        let mut store = IniStore::default();
        store.set("a/b", "1");
        store.set("a/b", "2");
        assert_eq!(store.to_text(), "[a]\nb=2\n");
    }

    #[test]
    fn unwritable_settings_are_logged_not_fatal() {
        let dir = TempDir::new().unwrap();
        let blocker = dir.path().join("file");
        fs::write(&blocker, "x").unwrap();
        let settings = AppSettings::open(Some(blocker.join("sub/app.conf")));
        // Let the warning be formatted even though tests install no logger.
        log::set_max_level(log::LevelFilter::Warn);
        settings.set_muted(true);
        assert!(settings.muted());
        assert!(!blocker.join("sub/app.conf").exists());
    }

    #[test]
    fn bare_file_names_live_in_the_current_folder() {
        assert_eq!(folder_of(Path::new("app.conf")), Path::new("."));
        assert_eq!(folder_of(Path::new("/")), Path::new("."));
        assert_eq!(folder_of(Path::new("/a/app.conf")), Path::new("/a"));
    }

    #[test]
    fn clamps() {
        assert_eq!(clamp_volume(101), 100);
        assert_eq!(clamp_volume(-1), 0);
        assert_eq!(clamp_download_concurrency(3), 3);
    }
}
