// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Marcel Petrick <mail@marcelpetrick.it>

//! Slint glue: builds the window, wires its callbacks to the
//! [`AppController`] and copies [`UiState`] into the window on every tick.

use crate::app_credentials::lastfm_api_credentials;
use crate::controller::{AppController, Services, SystemDesktop};
use crate::dependencies::check_required_tools;
use crate::http::UreqHttpClient;
use crate::i18n::{SUPPORTED_LANGUAGES, tr, trf};
use crate::lastfm::LastFmClient;
use crate::library::{Column, retry_action};
use crate::playback::PlaybackService;
use crate::settings::{AppSettings, YTDLP_BROWSER_CHOICES};
use crate::storage::JsonTrackRepository;
use crate::themes::{Rgb, ThemeMode};
use crate::ui_state::{UiState, format_playback_time};
use crate::version::{PRODUCT_NAME, display_version};
use crate::work::SystemCommandRunner;
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

#[allow(missing_docs, clippy::all, clippy::pedantic)]
mod generated {
    slint::include_modules!();
}

pub use generated::{FeedbackLine, MainWindow, StageRow, Theme, TrackRow};

/// How often worker results and playback progress are applied.
pub const TICK_INTERVAL: Duration = Duration::from_millis(50);

/// Shared handle used by all callbacks.
pub type SharedController = Rc<RefCell<AppController>>;

/// Build the production services from the real environment.
#[must_use]
pub fn production_services(
    settings: Arc<AppSettings>,
    open_audio: crate::playback::OutputOpener,
) -> Services {
    let http: Arc<dyn crate::http::HttpClient> = Arc::new(UreqHttpClient::default());
    Services {
        repository: Arc::new(JsonTrackRepository::new(None, None)),
        settings,
        lastfm: Arc::new(LastFmClient::new(Arc::clone(&http))),
        http,
        runner: Arc::new(SystemCommandRunner),
        playback: PlaybackService::new(crate::playback::backend_from_environment(open_audio)),
        desktop: Box::new(SystemDesktop),
        dependency_checker: Box::new(check_required_tools),
        credentials: lastfm_api_credentials(),
        download_sleeper: None,
        artist_images_enabled: true,
    }
}

/// Initial UI state from the saved preferences.
#[must_use]
pub fn initial_ui_state(settings: &AppSettings) -> UiState {
    // Labels created by UiState::new (the idle progress stages) must already be
    // in the saved language.
    crate::i18n::set_language(settings.language_code());
    let mut ui = UiState::new();
    ui.username = settings.last_username();
    ui.randomize = settings.randomize_playback();
    ui.volume = settings.volume_percent();
    ui.muted = settings.muted();
    ui
}

fn color(rgb: Rgb) -> slint::Color {
    slint::Color::from_rgb_u8(rgb.0, rgb.1, rgb.2)
}

/// Apply a theme palette to the window.
pub fn apply_theme(window: &MainWindow, mode: ThemeMode) {
    let palette = mode.palette();
    let theme = window.global::<Theme>();
    theme.set_window(color(palette.window));
    theme.set_window_text(color(palette.window_text));
    theme.set_base(color(palette.base));
    theme.set_alternate_base(color(palette.alternate_base));
    theme.set_tooltip_base(color(palette.tooltip_base));
    theme.set_tooltip_text(color(palette.tooltip_text));
    theme.set_text(color(palette.text));
    theme.set_button(color(palette.button));
    theme.set_button_text(color(palette.button_text));
    theme.set_link(color(palette.link));
    theme.set_highlight(color(palette.highlight));
    theme.set_highlighted_text(color(palette.highlighted_text));
    theme.set_disabled_text(color(palette.disabled_text));
    window.set_theme_index(
        i32::try_from(ThemeMode::ALL.iter().position(|m| *m == mode).unwrap_or(0)).unwrap_or(0),
    );
}

/// Select Slint's bundled translation for `code`; an unknown one keeps the current.
fn select_translation(code: &str) {
    if let Err(error) = slint::select_bundled_translation(code) {
        log::warn!("Could not select bundled translation {code}: {error}");
    }
}

/// Run `action` on the window unless it has been dropped already.
fn with_window(weak: &slint::Weak<MainWindow>, action: impl FnOnce(&MainWindow)) {
    if let Some(window) = weak.upgrade() {
        action(&window);
    }
}

/// Switch both the Rust catalogs and Slint's bundled translations.
pub fn apply_language(window: &MainWindow, code: &str) {
    let code = crate::i18n::set_language(code);
    select_translation(code);
    let index = SUPPORTED_LANGUAGES
        .iter()
        .position(|language| language.code == code)
        .unwrap_or(0);
    window.set_language_index(i32::try_from(index).unwrap_or(0));
}

/// Decode an encoded image (JPEG, PNG, WebP, GIF) for the artwork.
#[must_use]
pub fn decode_image(bytes: &[u8]) -> Option<slint::Image> {
    let decoded = image::load_from_memory(bytes).ok()?.into_rgba8();
    let buffer = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(
        decoded.as_raw(),
        decoded.width(),
        decoded.height(),
    );
    Some(slint::Image::from_rgba8(buffer))
}

/// Author line of the About dialog (taken from the package metadata).
const AUTHOR: &str = env!("CARGO_PKG_AUTHORS");

/// About dialog text.
#[must_use]
pub fn about_text() -> String {
    [
        format!("{PRODUCT_NAME} {}", display_version()),
        trf("MainWindow", "Author: {author}", &[("author", AUTHOR)]),
        tr("MainWindow", "License: GNU GPLv3 or later."),
        tr(
            "MainWindow",
            "This application fetches a user's public loved tracks from Last.fm, keeps local metadata, resolves playable sources through yt-dlp, downloads the best available audio, and plays it locally.",
        ),
        tr(
            "MainWindow",
            "It is intended as a practical Linux desktop helper for rebuilding a personal loved-track collection without manually searching every song.",
        ),
        tr(
            "MainWindow",
            "Optional Last.fm scrobbling can connect the local playback workflow back to the user's Last.fm account.",
        ),
        "Rust rewrite of myLastFmPlayer: https://github.com/marcelpetrick/myRustFmPlayer".to_owned(),
    ]
    .join("\n\n")
}

/// Open-source license summary.
#[must_use]
pub fn licenses_text() -> String {
    let components = [
        (
            "Slint",
            "GPLv3 (community edition); declarative Rust UI toolkit.",
        ),
        ("rodio / cpal", "Apache License 2.0 / MIT; audio output."),
        (
            "ureq",
            "Apache License 2.0 / MIT; HTTP client for Last.fm API calls.",
        ),
        (
            "serde / serde_json",
            "Apache License 2.0 / MIT; JSON persistence.",
        ),
        ("image", "Apache License 2.0 / MIT; artwork decoding."),
        (
            "md-5, regex, tempfile, thiserror, log, libc",
            "Apache License 2.0 / MIT.",
        ),
    ];
    let mut lines = vec![tr(
        "MainWindow",
        "myLastFmPlayer is GPLv3-or-later software and uses these open-source libraries and external tools:",
    )];
    lines.extend(
        components
            .iter()
            .map(|(name, license)| format!("{name} — {license}")),
    );
    lines.push(format!(
        "yt-dlp — {}",
        tr("MainWindow", "Unlicense; media lookup and download helper.")
    ));
    lines.push(format!(
        "FFmpeg — {}",
        tr(
            "MainWindow",
            "LGPL/GPL family licenses depending on the installed build; audio conversion backend.",
        )
    ));
    lines.push(tr(
        "MainWindow",
        "This summary is informational; the complete license texts are provided by the installed projects and system packages.",
    ));
    lines.join("\n\n")
}

fn shared(text: &str) -> SharedString {
    SharedString::from(text)
}

#[allow(clippy::cast_precision_loss)] // timeline values are milliseconds of audio
fn as_float(value: u64) -> f32 {
    value as f32
}

/// The [`UiState`] revisions last copied into the
/// window; `None` until the first sync, which copies everything.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct SyncState {
    revision: Option<u64>,
    timeline_revision: Option<u64>,
    artwork_revision: Option<u64>,
}

fn sync_timeline(window: &MainWindow, ui: &crate::ui_state::UiState) {
    window.set_duration_ms(as_float(ui.duration_ms));
    window.set_position_ms(as_float(ui.position_ms));
    window.set_position_text(shared(&format_playback_time(ui.position_ms)));
    window.set_duration_text(shared(&format_playback_time(ui.duration_ms)));
}

/// Copy the controller state into the window. Timeline moves during playback
/// only update the timeline; the table and the artwork are rebuilt only when
/// their own state changed.
pub fn sync(window: &MainWindow, controller: &AppController, last: &mut SyncState) {
    let ui = &controller.ui;
    if last.timeline_revision != Some(ui.timeline_revision) {
        last.timeline_revision = Some(ui.timeline_revision);
        sync_timeline(window, ui);
    }
    if last.artwork_revision != Some(ui.artwork_revision) {
        last.artwork_revision = Some(ui.artwork_revision);
        let image = ui.artist_image.as_deref().and_then(decode_image);
        window.set_has_artist_image(image.is_some());
        window.set_artist_image(image.unwrap_or_default());
    }
    if last.revision == Some(ui.revision) {
        return;
    }
    last.revision = Some(ui.revision);
    window.set_window_title(shared(&format!("{PRODUCT_NAME} v{}", display_version())));
    if window.get_username().trim() != ui.username {
        window.set_username(shared(&ui.username));
    }
    window.set_fetch_enabled(ui.fetch_enabled);
    window.set_fetch_pause_enabled(ui.fetch_pause_enabled);
    window.set_fetch_stop_enabled(ui.fetch_stop_enabled);
    window.set_fetch_paused(ui.fetch_paused);
    window.set_youtube_enabled(ui.youtube_button_enabled());
    window.set_youtube_text(shared(&ui.youtube_button_text()));
    window.set_total_tracks(i32::try_from(ui.library.tracks().len()).unwrap_or(i32::MAX));
    window.set_track_count_text(shared(&trf(
        "MainWindow",
        "Playlist: {count} titles",
        &[("count", &ui.library.tracks().len().to_string())],
    )));
    // The coloured status dot replaces the emoji (see main.slint).
    window.set_dependency_text(shared(
        ui.dependency_message
            .trim_start_matches(['🟢', '🔴'])
            .trim_start(),
    ));
    window.set_dependency_ok(ui.dependency_ok);

    let rows = ui.library.rows();
    let selected_index = rows.iter().position(|row| row.selected);
    // One index per rebuild keeps the table O(n) instead of a scan per row.
    let by_key: std::collections::HashMap<String, &crate::model::Track> = ui
        .library
        .tracks()
        .iter()
        .map(|track| (track.cache_key(), track))
        .collect();
    let track_rows: Vec<TrackRow> = rows
        .iter()
        .map(|row| {
            let retry = by_key
                .get(&row.cache_key)
                .and_then(|track| retry_action(track))
                .map(|action| action.label)
                .unwrap_or_default();
            TrackRow {
                cache_key: shared(&row.cache_key),
                artist: shared(&row.cells[0]),
                title: shared(&row.cells[1]),
                loved_at: shared(&row.cells[2]),
                status: shared(&row.cells[3]),
                file: shared(&row.cells[4]),
                tooltip: shared(&row.tooltip),
                playing: row.playing,
                selected: row.selected,
                retry_label: shared(&retry),
            }
        })
        .collect();
    update_rows(window, track_rows);
    window.set_selected_index(
        selected_index
            .and_then(|index| i32::try_from(index).ok())
            .unwrap_or(-1),
    );
    let headers: Vec<SharedString> = (0..5)
        .filter_map(Column::from_index)
        .map(|column| shared(&column.header()))
        .collect();
    window.set_headers(ModelRc::new(VecModel::from(headers)));
    let (column, ascending) = ui.library.sort();
    let column_index = (0..5)
        .find(|index| Column::from_index(*index) == Some(column))
        .unwrap_or(0);
    window.set_sort_column(i32::try_from(column_index).unwrap_or(0));
    window.set_sort_ascending(ascending);
    match ui.library.selected_track().and_then(retry_action) {
        Some(action) => {
            window.set_retry_enabled(true);
            window.set_retry_text(shared(&action.label));
            window.set_retry_tooltip(shared(&action.tooltip));
        }
        None => {
            window.set_retry_enabled(false);
            window.set_retry_text(shared(&tr("MainWindow", "Retry")));
            window.set_retry_tooltip(shared(&tr("MainWindow", "Select a failed track to retry")));
        }
    }
    let availability = controller.unlove_availability();
    window.set_unlove_enabled(availability.enabled);
    window.set_unlove_tooltip(shared(&if availability.enabled {
        tr(
            "MainWindow",
            "Remove this track from your loved tracks on Last.fm",
        )
    } else {
        availability.reason
    }));

    window.set_now_playing(shared(&ui.now_playing_text()));
    window.set_play_enabled(ui.play_enabled());
    window.set_playback_active(ui.playback_active);
    window.set_playback_paused(ui.playback_paused);
    window.set_volume(f32::from(ui.volume));
    window.set_muted(ui.muted);
    window.set_randomize(ui.randomize);
    let artist_label = tr("MainWindow", "Artist");
    window.set_artist_title(shared(&match &ui.artist_name {
        Some(name) => format!("{artist_label}: {name}"),
        None => artist_label,
    }));

    let stages: Vec<StageRow> = ui
        .stages
        .iter()
        .map(|stage| StageRow {
            label: shared(&stage.label),
            value: i32::from(stage.value),
        })
        .collect();
    window.set_stages(ModelRc::new(VecModel::from(stages)));
    let feedback_model = window.get_feedback();
    if feedback_model.row_count() != ui.feedback.len() {
        let lines: Vec<FeedbackLine> = ui
            .feedback
            .iter()
            .map(|line| FeedbackLine {
                text: shared(&line.text),
                error: line.error,
            })
            .collect();
        window.set_feedback(ModelRc::new(VecModel::from(lines)));
    }
    window.set_status_text(shared(&ui.status_message));
    window.set_error_indicator(shared(ui.error_indicator.as_deref().unwrap_or("")));
    window.set_error_tooltip(shared(&ui.error_tooltip));

    window.set_auth_status(shared(&ui.auth.status));
    window.set_can_authenticate(ui.auth.can_authenticate);
    window.set_can_confirm(ui.auth.can_confirm);
    window.set_can_disconnect(ui.auth.can_disconnect);
    window.set_scrobbling_available(ui.auth.scrobbling_available);
    window.set_scrobbling_enabled(ui.auth.scrobbling_enabled);
    window.set_about_text(shared(&about_text()));
    window.set_licenses_text(shared(&licenses_text()));
}

/// Updates the table model in place. A fresh model would recreate every row
/// element, so the second click of a double-click (the first one selects and
/// re-syncs) would land on a new TouchArea and never count as a double-click.
fn update_rows(window: &MainWindow, rows: Vec<TrackRow>) {
    let current = window.get_rows();
    let Some(model) = current.as_any().downcast_ref::<VecModel<TrackRow>>() else {
        window.set_rows(ModelRc::new(VecModel::from(rows)));
        return;
    };
    let keep = rows.len();
    for (index, row) in rows.into_iter().enumerate() {
        if index >= model.row_count() {
            model.push(row);
        } else if model.row_data(index).as_ref() != Some(&row) {
            model.set_row_data(index, row);
        }
    }
    while model.row_count() > keep {
        model.remove(keep);
    }
}

fn browser_choices() -> ModelRc<SharedString> {
    let choices: Vec<SharedString> = YTDLP_BROWSER_CHOICES
        .iter()
        .map(|choice| {
            if choice.is_empty() {
                shared(&tr("PreferencesDialog", "None (disabled)"))
            } else {
                shared(choice)
            }
        })
        .collect();
    ModelRc::new(VecModel::from(choices))
}

/// Text of the unlove confirmation for `cache_key`.
#[must_use]
pub fn unlove_confirmation(
    controller: &AppController,
    cache_key: &str,
) -> Option<(String, String)> {
    let track = controller.ui.library.track(cache_key)?;
    let account = controller.unlove_availability().account;
    let mut text = trf(
        "MainWindow",
        "This WRITES TO YOUR LAST.FM ACCOUNT ({account}).\n\n\"{artist} – {title}\" will be removed from your loved tracks on last.fm.",
        &[
            ("account", &account),
            ("artist", &track.artist),
            ("title", &track.title),
        ],
    );
    if let Some(loved_at) = &track.loved_at {
        text.push('\n');
        text.push_str(&trf(
            "MainWindow",
            "Loved on: {loved_at}",
            &[("loved_at", loved_at)],
        ));
    }
    let details = tr(
        "MainWindow",
        "The change is sent to last.fm immediately. It cannot be undone in myLastFmPlayer; you would have to love the track again on last.fm.",
    );
    Some((text, details))
}

/// Connect every window callback to the controller.
#[allow(clippy::too_many_lines)] // one flat list of callback bindings reads best
pub fn wire(window: &MainWindow, controller: &SharedController, revision: &Rc<RefCell<SyncState>>) {
    let weak = window.as_weak();
    let refresh = {
        let controller = Rc::clone(controller);
        let revision = Rc::clone(revision);
        move || {
            with_window(&weak, |window| {
                sync(window, &controller.borrow(), &mut revision.borrow_mut());
            });
        }
    };
    let refresh = Rc::new(refresh);
    macro_rules! on {
        ($setter:ident, |$c:ident $(, $arg:ident : $ty:ty)*| $body:expr) => {{
            let controller = Rc::clone(controller);
            let refresh = Rc::clone(&refresh);
            window.$setter(move |$($arg: $ty),*| {
                log::debug!("UI callback {}", stringify!($setter));
                {
                    let mut $c = controller.borrow_mut();
                    $body;
                }
                refresh();
            });
        }};
    }
    on!(on_username_edited, |c, text: SharedString| c
        .username_edited(&text));
    on!(on_username_committed, |c| {
        c.load_cached_tracks_for_entered_username();
    });
    on!(on_fetch, |c| c.fetch_loved_tracks());
    on!(on_toggle_fetch_pause, |c| c.toggle_fetch_pause());
    on!(on_stop_fetch, |c| c.stop_fetch());
    on!(on_youtube_button, |c| c.youtube_button());
    on!(on_filter_changed, |c, text: SharedString| c
        .set_filter(&text));
    on!(on_retry_selected, |c| c.retry_selected());
    on!(on_select, |c, key: SharedString| c.select(Some(&key)));
    on!(on_activate, |c, key: SharedString| {
        c.select(Some(&key));
        c.play_selected_track();
    });
    on!(on_sort, |c, column: i32| {
        if let Some(column) = usize::try_from(column).ok().and_then(Column::from_index) {
            c.sort_by(column);
        }
    });
    on!(on_retry, |c, key: SharedString| c.retry_track(&key));
    on!(on_confirm_unlove, |c| {
        let key = c.pending_unlove_key().unwrap_or_default();
        c.unlove_track(&key);
    });
    on!(on_play, |c| c.play_selected_track());
    on!(on_pause, |c| c.pause_playback());
    on!(on_stop, |c| c.stop_playback());
    on!(on_next, |c| c.play_next_track());
    on!(on_seek, |c, value: f32| {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        c.seek_playback(value.max(0.0) as u64);
    });
    on!(on_volume_changed, |c, value: f32| {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        c.set_volume(value.clamp(0.0, 100.0).round() as u8);
    });
    on!(on_mute_toggled, |c, muted: bool| c.set_muted(muted));
    on!(on_randomize_toggled, |c, enabled: bool| c
        .set_randomize(enabled));
    on!(on_open_artist_page, |c| c.open_artist_page());
    on!(on_clear_log, |c| c.ui.clear_feedback());
    on!(on_open_data_folder, |c| c.open_data_folder());
    on!(on_authenticate, |c| c.authenticate());
    on!(on_confirm_authorization, |c| c.confirm_authorization());
    on!(on_disconnect, |c| c.disconnect_lastfm());
    on!(on_scrobbling_toggled, |c, enabled: bool| c
        .set_scrobbling_enabled(enabled));
    on!(on_concurrency_edited, |c, value: i32| c
        .set_download_concurrency(i64::from(value)));
    on!(on_keep_data_toggled, |c, keep: bool| c
        .set_keep_data_on_quit(keep));
    on!(on_browser_selected, |c, index: i32| {
        let browser = usize::try_from(index)
            .ok()
            .and_then(|index| YTDLP_BROWSER_CHOICES.get(index))
            .copied()
            .unwrap_or("");
        c.set_cookies_browser(browser);
    });
    on!(on_close_preferences, |c| c.close_preferences());

    let weak = window.as_weak();
    on!(on_move_selection, |c, delta: i32| {
        let rows = c.ui.library.rows();
        if !rows.is_empty() {
            let current = rows.iter().position(|row| row.selected);
            let last = i64::try_from(rows.len() - 1).unwrap_or(0);
            let target = current.map_or(0, |index| {
                (i64::try_from(index).unwrap_or(0) + i64::from(delta)).clamp(0, last)
            });
            let target = usize::try_from(target).unwrap_or(0);
            c.select(Some(&rows[target].cache_key));
            if let Some(window) = weak.upgrade() {
                window.invoke_scroll_table_to(i32::try_from(target).unwrap_or(0));
            }
        }
    });

    let weak = window.as_weak();
    on!(on_request_unlove, |c, key: SharedString| {
        c.set_pending_unlove_key(Some(key.to_string()));
        let availability = c.unlove_availability();
        if !availability.enabled {
            c.ui.append_error(&availability.reason);
        } else if let (Some((text, details)), Some(window)) =
            (unlove_confirmation(&c, &key), weak.upgrade())
        {
            window.set_unlove_text(shared(&text));
            window.set_unlove_details(shared(&details));
            window.set_dialog(4);
        }
    });

    let weak = window.as_weak();
    on!(on_open_preferences, |c| {
        c.open_preferences();
        if let Some(window) = weak.upgrade() {
            let settings = c.settings();
            let browser = settings.ytdlp_cookies_browser();
            let index = YTDLP_BROWSER_CHOICES
                .iter()
                .position(|choice| *choice == browser)
                .unwrap_or(0);
            window.set_browser_choices(browser_choices());
            window.set_browser_index(i32::try_from(index).unwrap_or(0));
            window.set_concurrency(i32::from(settings.download_concurrency()));
            window.set_keep_data(settings.keep_data_on_quit());
            window.set_dialog(1);
        }
    });

    let weak = window.as_weak();
    window.on_show_about(move || with_window(&weak, |window| window.set_dialog(2)));
    let weak = window.as_weak();
    window.on_show_licenses(move || with_window(&weak, |window| window.set_dialog(3)));

    let weak = window.as_weak();
    on!(on_theme_selected, |c, index: i32| {
        let mode = usize::try_from(index)
            .ok()
            .and_then(|index| ThemeMode::ALL.get(index))
            .copied()
            .unwrap_or_default();
        c.set_theme(mode);
        if let Some(window) = weak.upgrade() {
            apply_theme(&window, mode);
        }
    });
    let weak = window.as_weak();
    on!(on_language_selected, |c, index: i32| {
        let code = usize::try_from(index)
            .ok()
            .and_then(|index| SUPPORTED_LANGUAGES.get(index))
            .map_or("en", |language| language.code);
        if let Some(window) = weak.upgrade() {
            apply_language(&window, code);
        }
        c.set_language(code);
    });

    let weak = window.as_weak();
    on!(on_quit, |c| {
        if let Some(window) = weak.upgrade() {
            save_window_size(&window, &c);
        }
        c.shutdown();
        let _ = slint::quit_event_loop();
    });
}

/// Persist the window size; every way of closing the window does this, as upstream.
fn save_window_size(window: &MainWindow, controller: &AppController) {
    let size = window
        .window()
        .size()
        .to_logical(window.window().scale_factor());
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    controller
        .settings()
        .set_window_size(size.width as u32, size.height as u32);
}

/// What closing the window with its title-bar button does: the same as Main → Quit.
fn close_requested(window: &MainWindow, controller: &SharedController) {
    let mut controller = controller.borrow_mut();
    save_window_size(window, &controller);
    controller.shutdown();
}

/// Create the window and the controller from `services`.
///
/// # Errors
/// When the window cannot be created.
pub fn build(
    services: Services,
    ui: UiState,
) -> Result<(MainWindow, SharedController), slint::PlatformError> {
    let settings = Arc::clone(&services.settings);
    let window = MainWindow::new()?;
    apply_theme(&window, settings.theme_mode());
    apply_language(&window, settings.language_code());
    if let Some((width, height)) = settings.window_size() {
        #[allow(clippy::cast_precision_loss)]
        window
            .window()
            .set_size(slint::LogicalSize::new(width as f32, height as f32));
    }
    let controller = Rc::new(RefCell::new(AppController::new(services, ui)));
    let revision = Rc::new(RefCell::new(SyncState::default()));
    wire(&window, &controller, &revision);
    controller.borrow_mut().start();
    sync(&window, &controller.borrow(), &mut revision.borrow_mut());
    Ok((window, controller))
}

/// Start the periodic tick that applies worker results to the window.
#[must_use]
pub fn start_ticking(window: &MainWindow, controller: &SharedController) -> slint::Timer {
    let timer = slint::Timer::default();
    let weak = window.as_weak();
    let controller = Rc::clone(controller);
    let mut revision = SyncState::default();
    timer.start(slint::TimerMode::Repeated, TICK_INTERVAL, move || {
        let mut controller = controller.borrow_mut();
        controller.tick();
        with_window(&weak, |window| sync(window, &controller, &mut revision));
    });
    timer
}

/// Save the window contents as a PNG file.
///
/// # Errors
/// Snapshot or encoding failures.
pub fn save_screenshot(window: &MainWindow, path: &Path) -> Result<(), String> {
    save_snapshot(window.window().take_snapshot(), path)
}

/// Save a window `snapshot` as an image file at `path`.
fn save_snapshot(
    snapshot: Result<slint::SharedPixelBuffer<slint::Rgba8Pixel>, slint::PlatformError>,
    path: &Path,
) -> Result<(), String> {
    let buffer = snapshot.map_err(|error| error.to_string())?;
    save_rgba(
        buffer.width(),
        buffer.height(),
        buffer.as_bytes().to_vec(),
        path,
    )
}

/// Encode `width`×`height` RGBA `pixels` as an image file at `path`.
fn save_rgba(width: u32, height: u32, pixels: Vec<u8>, path: &Path) -> Result<(), String> {
    let image = image::RgbaImage::from_raw(width, height, pixels)
        .ok_or_else(|| "snapshot has an unexpected size".to_owned())?;
    image.save(path).map_err(|error| error.to_string())
}

/// What saves a screenshot of the window; [`save_screenshot`] in production.
pub type ScreenshotSaver = fn(&MainWindow, &Path) -> Result<(), String>;

/// A timer that saves a screenshot to `path` with `save` once the window has
/// settled, then shuts the controller down and leaves the event loop.
#[must_use]
pub fn screenshot_timer(
    window: &MainWindow,
    controller: &SharedController,
    path: &Path,
    save: ScreenshotSaver,
) -> slint::Timer {
    let path = path.to_path_buf();
    let weak = window.as_weak();
    let controller = Rc::clone(controller);
    let timer = slint::Timer::default();
    timer.start(
        slint::TimerMode::SingleShot,
        Duration::from_millis(1500),
        move || {
            with_window(&weak, |window| match save(window, &path) {
                Ok(()) => println!("screenshot saved to {}", path.display()),
                Err(error) => eprintln!("screenshot failed: {error}"),
            });
            controller.borrow_mut().shutdown();
            let _ = slint::quit_event_loop();
        },
    );
    timer
}

/// Prepare a built window for the event loop: closing it saves like Main → Quit,
/// the tick applies worker results, and with `screenshot` the remembered user's
/// saved library is shown and saved to that file. Keep the returned timers alive
/// while the event loop runs.
#[must_use]
pub fn attach(
    window: &MainWindow,
    controller: &SharedController,
    screenshot: Option<&Path>,
) -> Vec<slint::Timer> {
    let close_controller = Rc::clone(controller);
    let close_window = window.as_weak();
    window.window().on_close_requested(move || {
        with_window(&close_window, |window| {
            close_requested(window, &close_controller);
        });
        let _ = slint::quit_event_loop();
        slint::CloseRequestResponse::HideWindow
    });
    let mut timers = vec![start_ticking(window, controller)];
    if let Some(path) = screenshot {
        // Screenshots show the remembered user's saved library, as after pressing Enter.
        let mut shared = controller.borrow_mut();
        if shared.load_cached_tracks_for_entered_username() {
            let first = shared
                .ui
                .library
                .visible()
                .first()
                .map(|track| track.cache_key());
            shared.select(first.as_deref());
        }
        drop(shared);
        timers.push(screenshot_timer(window, controller, path, save_screenshot));
    }
    timers
}

#[cfg(test)]
#[path = "app_tests.rs"]
mod tests;
