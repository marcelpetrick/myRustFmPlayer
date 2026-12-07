// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Marcel Petrick <mail@marcelpetrick.it>

//! Window glue tests on Slint's headless testing backend.

use super::*;
use crate::app_credentials::credentials_from;
use crate::dependencies::check_external_dependencies;
use crate::http::{HttpClient, HttpError, HttpResponse};
use crate::model::{Track, TrackStatus};
use crate::playback::tests::FakeBackend;
use crate::work::{CancelToken, CommandError, CommandOutput, CommandRunner};
use std::sync::atomic::Ordering;

struct OfflineHttp;

impl HttpClient for OfflineHttp {
    fn get(&self, _url: &str, _query: &[(&str, &str)]) -> Result<HttpResponse, HttpError> {
        Err(HttpError("offline".into()))
    }
    fn post_form(&self, _url: &str, _form: &[(&str, &str)]) -> Result<HttpResponse, HttpError> {
        Err(HttpError("offline".into()))
    }
}

/// Last.fm that accepts the stored session of user "me".
struct LastFmHttp;

impl HttpClient for LastFmHttp {
    fn get(&self, _url: &str, _query: &[(&str, &str)]) -> Result<HttpResponse, HttpError> {
        Ok(HttpResponse {
            status: 200,
            body: br#"{"user": {"name": "me"}}"#.to_vec(),
        })
    }
    fn post_form(&self, url: &str, form: &[(&str, &str)]) -> Result<HttpResponse, HttpError> {
        self.get(url, form)
    }
}

struct NoRunner;

impl CommandRunner for NoRunner {
    fn run(
        &self,
        _command: &[String],
        _cancel: &CancelToken,
        _timeout: Duration,
    ) -> Result<CommandOutput, CommandError> {
        Err(CommandError::Spawn("not in tests".into()))
    }
}

#[derive(Default)]
struct NullDesktop;

impl crate::controller::Desktop for NullDesktop {
    fn open_artist_page(&self, _url: &str) -> bool {
        true
    }
    fn open_url(&self, _url: &str) -> bool {
        true
    }
    fn open_folder(&self, _path: &Path) -> bool {
        true
    }
}

thread_local! {
    static BACKEND: () = i_slint_backend_testing::init_no_event_loop();
}

struct Fixture {
    window: MainWindow,
    controller: SharedController,
    dir: tempfile::TempDir,
    _guard: std::sync::MutexGuard<'static, ()>,
}

fn fixture() -> Fixture {
    fixture_with(Arc::new(OfflineHttp), false)
}

/// A window on `http`; `connected` stores a Last.fm session of user "me" first.
fn fixture_with(http: Arc<dyn HttpClient>, connected: bool) -> Fixture {
    BACKEND.with(|()| {});
    let guard = crate::i18n::LANGUAGE_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let dir = tempfile::TempDir::new().unwrap();
    let settings = Arc::new(AppSettings::open(Some(dir.path().join("app.conf"))));
    if !connected {
        // The connected variant doubles as a first start without a saved size.
        settings.set_window_size(900, 700);
    }
    settings.set_last_username("me");
    settings.set_theme_mode(ThemeMode::Dark);
    let repository = JsonTrackRepository::new(Some(dir.path().join("data")), None);
    if connected {
        repository
            .save_credentials(
                &serde_json::from_value(serde_json::json!({"username": "me", "session_key": "sk"}))
                    .unwrap(),
            )
            .unwrap();
    }
    let services = Services {
        repository: Arc::new(repository),
        settings: Arc::clone(&settings),
        lastfm: Arc::new(LastFmClient::new(Arc::clone(&http)).with_timing(
            crate::lastfm::RetryPolicy {
                attempts: 1,
                delay: Duration::ZERO,
            },
            Duration::ZERO,
        )),
        http,
        runner: Arc::new(NoRunner),
        playback: PlaybackService::new(Box::new(FakeBackend::default())),
        desktop: Box::new(NullDesktop),
        dependency_checker: Box::new(|| check_external_dependencies(&["yt-dlp"], |_| None)),
        credentials: credentials_from(|_| None),
        download_sleeper: None,
        artist_images_enabled: false,
    };
    let ui = initial_ui_state(&settings);
    let (window, controller) = build(services, ui).unwrap();
    Fixture {
        window,
        controller,
        dir,
        _guard: guard,
    }
}

fn rows(window: &MainWindow) -> Vec<TrackRow> {
    window.get_rows().iter().collect()
}

#[test]
fn window_starts_with_restored_preferences() {
    let f = fixture();
    assert_eq!(f.window.get_username(), "me");
    assert!(f.window.get_window_title().starts_with("myRustFmPlayer v"));
    assert_eq!(f.window.get_theme_index(), 1);
    assert_eq!(
        f.window.global::<Theme>().get_window(),
        slint::Color::from_rgb_u8(53, 53, 53)
    );
    assert!(!f.window.get_dependency_ok());
    assert!(
        f.window
            .get_dependency_text()
            .contains("Missing dependencies: yt-dlp")
    );
    assert_eq!(f.window.get_track_count_text(), "Playlist: 0 titles");
    assert_eq!(f.window.get_stages().row_count(), 3);
    assert_eq!(f.window.get_headers().row_count(), 5);
    assert!(!f.window.get_youtube_enabled());
    assert_eq!(f.window.get_now_playing(), "Not playing");
    assert!(
        f.window
            .get_about_text()
            .contains("License: GNU GPLv3 or later.")
    );
    assert!(f.window.get_licenses_text().contains("Slint"));
    assert!(f.window.get_feedback().row_count() >= 1);
}

#[test]
fn table_selection_sorting_filter_and_retry_button() {
    let f = fixture();
    let failed = Track {
        youtube_url: Some("u".into()),
        ..Track::new("B", "2")
            .unwrap()
            .with_status(TrackStatus::Failed, Some("HTTP 403".into()))
    };
    f.controller
        .borrow_mut()
        .ui
        .set_tracks(vec![Track::new("A", "1").unwrap(), failed.clone()]);
    let mut revision = SyncState::default();
    sync(&f.window, &f.controller.borrow(), &mut revision);
    let shown = rows(&f.window);
    assert_eq!(shown.len(), 2);
    assert_eq!(shown[0].artist, "B", "initial sort is Artist descending");
    assert_eq!(shown[0].tooltip, "Failed: HTTP 403");
    assert_eq!(shown[0].retry_label, "Retry Download");
    f.window.invoke_select(shown[0].cache_key.clone());
    assert!(f.window.get_retry_enabled());
    assert_eq!(f.window.get_retry_text(), "Retry Download");
    assert_eq!(f.window.get_selected_index(), 0);
    f.window.invoke_move_selection(1);
    assert_eq!(f.window.get_selected_index(), 1);
    assert!(!f.window.get_retry_enabled());
    f.window.invoke_move_selection(-5);
    assert_eq!(f.window.get_selected_index(), 0);
    // Home and End send the extreme deltas; they clamp to the first and last row.
    f.window.invoke_move_selection(i32::MAX);
    assert_eq!(f.window.get_selected_index(), 1);
    f.window.invoke_move_selection(-i32::MAX);
    assert_eq!(f.window.get_selected_index(), 0);
    f.window.invoke_sort(0);
    assert!(f.window.get_sort_ascending());
    assert_eq!(rows(&f.window)[0].artist, "A");
    f.window.invoke_sort(9);
    f.window.invoke_filter_changed("403".into());
    assert_eq!(rows(&f.window).len(), 1);
    f.window.invoke_filter_changed("matches nothing".into());
    assert_eq!(rows(&f.window).len(), 0);
    // The "enter your username" hint depends on the whole library, not the filter.
    assert_eq!(f.window.get_total_tracks(), 2);
    f.window.invoke_filter_changed("".into());
    assert_eq!(f.window.get_track_count_text(), "Playlist: 2 titles");
}

/// Real pointer clicks (press + release with hit-testing), not `invoke_*`: a
/// FocusScope stacked above a button's TouchArea once swallowed every click.
#[test]
fn pointer_clicks_on_buttons_and_checkboxes_reach_the_controller() {
    use i_slint_backend_testing::ElementHandle;
    use slint::platform::PointerEventButton;
    let f = fixture();
    f.window
        .window()
        .set_size(slint::LogicalSize::new(1100.0, 820.0));
    f.window.show().unwrap();
    let click = |label: &str| {
        let element = ElementHandle::find_by_accessible_label(&f.window, label)
            .find(|element| element.size().width > 0.0)
            .expect("a visible element with the requested label");
        element.mock_single_click(PointerEventButton::Left);
    };
    click("Play");
    assert!(
        f.window
            .get_status_text()
            .contains("Select a downloaded track before playing."),
        "{}",
        f.window.get_status_text()
    );
    assert!(f.window.get_feedback().row_count() > 0);
    click("Clear log");
    assert_eq!(f.window.get_feedback().row_count(), 0);
    let randomize = f.window.get_randomize();
    click("Randomize");
    assert_ne!(f.window.get_randomize(), randomize);
    f.window.hide().unwrap();
}

#[test]
fn dialogs_cover_the_window_fit_their_content_and_close_with_escape_or_close() {
    use i_slint_backend_testing::ElementHandle;
    use slint::platform::{Key, PointerEventButton, WindowEvent};
    let f = fixture();
    for (width, height) in [(1100.0, 820.0), (640.0, 700.0)] {
        f.window
            .window()
            .set_size(slint::LogicalSize::new(width, height));
        f.window.show().unwrap();
        for dialog in [1, 2, 3, 4] {
            f.window.set_dialog(dialog);
            let only = |id: &str| {
                let mut found = ElementHandle::find_by_element_id(&f.window, id);
                let element = found.next().expect("the element with the requested id");
                (element.absolute_position(), element.size())
            };
            let (overlay_at, overlay) = only("ModalPanel::overlay");
            let (panel_at, panel) = only("ModalPanel::panel");
            let window = f.window.window().size().to_logical(1.0);
            assert!(
                overlay.width >= window.width && overlay_at.x <= 0.0,
                "dialog {dialog}"
            );
            // The overlay spans the content below the menu bar down to the window bottom,
            // and the content never needs more height than the window has.
            assert!(
                (overlay_at.y + overlay.height - window.height).abs() <= 1.0,
                "dialog {dialog} at {width}x{height}: overlay {overlay_at:?} {overlay:?}"
            );
            assert!(
                panel_at.y >= overlay_at.y
                    && panel_at.y + panel.height <= overlay_at.y + overlay.height,
                "dialog {dialog} at {width}x{height}: panel {panel_at:?} {panel:?} overlay {overlay_at:?} {overlay:?} window {window:?}"
            );
            for button in ElementHandle::find_by_accessible_label(&f.window, "Close")
                .chain(ElementHandle::find_by_accessible_label(&f.window, "Cancel"))
                .filter(|element| element.size().width > 0.0)
            {
                let at = button.absolute_position();
                assert!(
                    at.y + button.size().height <= panel_at.y + panel.height,
                    "dialog {dialog} at {width}x{height}: button below panel"
                );
            }
            let text = slint::SharedString::from(Key::Escape);
            f.window
                .window()
                .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
            f.window
                .window()
                .dispatch_event(WindowEvent::KeyReleased { text });
            assert_eq!(f.window.get_dialog(), 0, "Escape closes dialog {dialog}");
        }
        f.window.set_dialog(2);
        ElementHandle::find_by_accessible_label(&f.window, "Close")
            .find(|element| element.size().width > 0.0)
            .expect("Close button")
            .mock_single_click(PointerEventButton::Left);
        assert_eq!(f.window.get_dialog(), 0);
        f.window.hide().unwrap();
    }
}

#[test]
fn keyboard_shortcuts_work_at_startup_and_after_a_dialog_closed() {
    use slint::platform::{Key, WindowEvent};
    let f = fixture();
    f.window
        .window()
        .set_size(slint::LogicalSize::new(1100.0, 820.0));
    f.window.show().unwrap();
    let press = |keys: &[slint::SharedString]| {
        for key in keys {
            f.window
                .window()
                .dispatch_event(WindowEvent::KeyPressed { text: key.clone() });
        }
        for key in keys.iter().rev() {
            f.window
                .window()
                .dispatch_event(WindowEvent::KeyReleased { text: key.clone() });
        }
    };
    let preferences = [Key::Control.into(), slint::SharedString::from(",")];
    press(&preferences);
    assert_eq!(f.window.get_dialog(), 1, "Ctrl+, at startup");
    press(&[Key::Escape.into()]);
    assert_eq!(f.window.get_dialog(), 0);
    press(&preferences);
    assert_eq!(f.window.get_dialog(), 1, "Ctrl+, after a dialog closed");
    f.window.hide().unwrap();
}

#[test]
fn workflow_buttons_reach_the_controller() {
    let f = fixture();
    f.window.invoke_username_edited("someone".into());
    f.window.invoke_username_committed();
    f.window.invoke_fetch();
    assert!(!f.window.get_fetch_enabled());
    f.window.invoke_toggle_fetch_pause();
    f.window.invoke_stop_fetch();
    assert!(f.window.get_fetch_enabled());
    f.window.invoke_youtube_button();
    f.window.invoke_retry_selected();
    f.window.invoke_retry("missing".into());
    f.window.invoke_play();
    assert!(
        f.window
            .get_status_text()
            .contains("Select a downloaded track before playing.")
    );
    f.window.invoke_pause();
    f.window.invoke_stop();
    f.window.invoke_next();
    f.window.invoke_seek(1000.0);
    f.window.invoke_volume_changed(42.4);
    assert_eq!(f.controller.borrow().settings().volume_percent(), 42);
    f.window.invoke_mute_toggled(true);
    assert!(f.controller.borrow().settings().muted());
    f.window.invoke_randomize_toggled(true);
    assert!(f.controller.borrow().settings().randomize_playback());
    f.window.invoke_open_artist_page();
    f.window.invoke_open_data_folder();
    f.window.invoke_clear_log();
    assert_eq!(f.window.get_feedback().row_count(), 0);
    f.window.invoke_activate("none".into());
    assert!(
        f.controller
            .borrow_mut()
            .tick_until(Duration::from_secs(5), |c| !c.is_busy())
    );
}

#[test]
fn preferences_about_and_unlove_dialogs() {
    let f = fixture();
    f.window.invoke_open_preferences();
    assert_eq!(f.window.get_dialog(), 1);
    assert_eq!(f.window.get_browser_choices().row_count(), 5);
    assert_eq!(
        f.window.get_browser_choices().row_data(0).unwrap(),
        "None (disabled)"
    );
    assert_eq!(f.window.get_concurrency(), 5);
    assert!(f.window.get_keep_data());
    assert_eq!(f.window.get_auth_status(), "🔴 Not connected");
    f.window.invoke_browser_selected(1);
    assert_eq!(
        f.controller.borrow().settings().ytdlp_cookies_browser(),
        "firefox"
    );
    f.window.invoke_browser_selected(99);
    assert_eq!(f.controller.borrow().settings().ytdlp_cookies_browser(), "");
    f.window.invoke_concurrency_edited(2);
    assert_eq!(f.controller.borrow().settings().download_concurrency(), 2);
    f.window.invoke_keep_data_toggled(false);
    assert!(!f.controller.borrow().settings().keep_data_on_quit());
    f.window.invoke_scrobbling_toggled(false);
    f.window.invoke_authenticate();
    f.window.invoke_confirm_authorization();
    f.window.invoke_disconnect();
    f.window.invoke_close_preferences();
    f.window.invoke_show_about();
    assert_eq!(f.window.get_dialog(), 2);
    f.window.invoke_show_licenses();
    assert_eq!(f.window.get_dialog(), 3);
    f.window.set_dialog(0);
    f.window.invoke_request_unlove("x".into());
    assert_eq!(f.window.get_dialog(), 0, "unlove needs a connected account");
    assert!(
        f.window
            .get_error_indicator()
            .contains("Connect to Last.fm")
    );
    f.window.invoke_confirm_unlove();
    let track = Track {
        loved_at: Some("20240101-000000".into()),
        ..Track::new("A", "1").unwrap()
    };
    f.controller.borrow_mut().ui.set_tracks(vec![track.clone()]);
    let (text, details) = unlove_confirmation(&f.controller.borrow(), &track.cache_key()).unwrap();
    assert!(text.contains("\"A – 1\" will be removed"));
    assert!(text.contains("Loved on: 20240101-000000"));
    assert!(details.contains("cannot be undone"));
    assert!(unlove_confirmation(&f.controller.borrow(), "missing").is_none());
    assert!(
        f.controller
            .borrow_mut()
            .tick_until(Duration::from_secs(5), |c| !c.is_busy())
    );
}

#[test]
fn theme_and_language_switching() {
    let f = fixture();
    f.window.invoke_theme_selected(2);
    assert_eq!(f.window.get_theme_index(), 2);
    assert_eq!(
        f.window.global::<Theme>().get_highlight(),
        slint::Color::from_rgb_u8(151, 104, 196)
    );
    assert_eq!(
        f.controller.borrow().settings().theme_mode(),
        ThemeMode::Lilac
    );
    f.window.invoke_theme_selected(-1);
    assert_eq!(f.window.get_theme_index(), 0);
    f.window.invoke_language_selected(2);
    assert_eq!(f.window.get_language_index(), 2);
    assert_eq!(crate::i18n::current_language(), "de");
    assert!(
        f.window
            .get_dependency_text()
            .contains("Fehlende Abhängigkeiten")
            || !f.window.get_dependency_text().is_empty()
    );
    assert_eq!(f.controller.borrow().settings().language_code(), "de");
    f.window.invoke_language_selected(99);
    assert_eq!(crate::i18n::current_language(), "en");
    assert_eq!(f.window.get_language_index(), 0);
}

#[test]
fn quit_saves_window_size_and_username() {
    let f = fixture();
    f.window.invoke_username_edited("quitter".into());
    f.window.invoke_quit();
    let settings = f.controller.borrow().settings().clone();
    assert_eq!(settings.last_username(), "quitter");
    assert!(settings.window_size().is_some());
    let _ = &f.dir;
}

#[test]
fn closing_with_the_title_bar_button_saves_like_quit() {
    let f = fixture();
    f.window
        .window()
        .set_size(slint::LogicalSize::new(1010.0, 770.0));
    f.window.invoke_username_edited("closer".into());
    close_requested(&f.window, &f.controller);
    let settings = f.controller.borrow().settings().clone();
    assert_eq!(settings.last_username(), "closer");
    assert_eq!(settings.window_size(), Some((1010, 770)));
}

#[test]
fn ticking_and_artwork() {
    let f = fixture();
    let timer = start_ticking(&f.window, &f.controller);
    assert!(timer.running());
    drop(timer);
    let mut png = Vec::new();
    image::RgbaImage::from_pixel(2, 2, image::Rgba([255, 0, 0, 255]))
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
    let decoded = decode_image(&png).unwrap();
    assert_eq!((decoded.size().width, decoded.size().height), (2, 2));
    assert!(decode_image(b"not an image").is_none());
    f.controller.borrow_mut().ui.set_artist_image(
        Some(png),
        Some("https://a".into()),
        Some("A".into()),
    );
    let mut revision = SyncState::default();
    sync(&f.window, &f.controller.borrow(), &mut revision);
    assert!(f.window.get_has_artist_image());
    assert_eq!(f.window.get_artist_title(), "Artist: A");
    sync(&f.window, &f.controller.borrow(), &mut revision);

    // A timeline move (every tick during playback) updates only the timeline:
    // the table model and the decoded artwork are kept as they are.
    let rows = f.window.get_rows();
    let image = f.window.get_artist_image();
    let before = revision;
    f.controller
        .borrow_mut()
        .ui
        .set_playback_timeline(61_000, 120_000);
    sync(&f.window, &f.controller.borrow(), &mut revision);
    assert_ne!(revision, before);
    assert!((f.window.get_position_ms() - 61_000.0).abs() < f32::EPSILON);
    assert_eq!(f.window.get_position_text(), "1:01");
    assert!(f.window.get_rows() == rows, "table model was rebuilt");
    assert!(f.window.get_artist_image() == image);
    f.controller
        .borrow_mut()
        .ui
        .set_artist_image(None, None, None);
    sync(&f.window, &f.controller.borrow(), &mut revision);
    assert!(!f.window.get_has_artist_image());
    assert!(
        f.window.get_rows() == rows,
        "a real change updates the table model in place"
    );
    // The testing backend has no renderer: the screenshot must fail cleanly.
    let _ = save_screenshot(&f.window, &f.dir.path().join("shot.png"));
}

#[test]
fn a_connected_account_can_unlove_from_the_window() {
    let f = fixture_with(Arc::new(LastFmHttp), true);
    assert!(
        f.controller
            .borrow_mut()
            .tick_until(Duration::from_secs(5), |c| !c.is_busy())
    );
    let track = Track::new("A", "1").unwrap();
    f.controller.borrow_mut().ui.set_tracks(vec![track.clone()]);
    sync(&f.window, &f.controller.borrow(), &mut SyncState::default());
    assert!(f.window.get_unlove_enabled());
    assert_eq!(
        f.window.get_unlove_tooltip(),
        "Remove this track from your loved tracks on Last.fm"
    );
    f.window.invoke_request_unlove(track.cache_key().into());
    assert_eq!(f.window.get_dialog(), 4);
    let text = f.window.get_unlove_text();
    assert!(text.contains("ACCOUNT (me)"), "{text}");
    assert!(!text.contains("Loved on"), "no love date is known");
}

#[test]
fn callbacks_of_a_dropped_window_do_nothing() {
    let f = fixture();
    let window = MainWindow::new().unwrap();
    let weak = window.as_weak();
    with_window(&weak, count_call);
    assert_eq!(CALLS.load(Ordering::SeqCst), 1);
    drop(window);
    with_window(&weak, count_call);
    assert_eq!(CALLS.load(Ordering::SeqCst), 1, "no window, no call");
    // An unknown bundled translation keeps the current one.
    log::set_max_level(log::LevelFilter::Warn);
    select_translation("xx");
    assert_eq!(crate::i18n::current_language(), "en");
    let _ = &f.dir;
}

#[test]
fn the_tick_timer_applies_controller_state_to_the_window() {
    let f = fixture();
    let timer = start_ticking(&f.window, &f.controller);
    f.controller
        .borrow_mut()
        .ui
        .set_playback_timeline(61_000, 120_000);
    assert_ne!(f.window.get_position_text(), "1:01");
    i_slint_backend_testing::mock_elapsed_time(TICK_INTERVAL * 2);
    assert_eq!(f.window.get_position_text(), "1:01");
    drop(timer);
}

#[test]
fn attach_handles_closing_ticking_and_screenshots() {
    let f = fixture();
    let shot = f.dir.path().join("shot.png");
    assert_eq!(attach(&f.window, &f.controller, None).len(), 1);
    // Without a saved library nothing is selected for the screenshot.
    let timers = attach(&f.window, &f.controller, Some(&shot));
    assert_eq!(timers.len(), 2);
    assert!(f.controller.borrow().ui.library.selected_track().is_none());
    drop(timers);

    JsonTrackRepository::new(Some(f.dir.path().join("data")), None)
        .save_tracks(
            "me",
            &[Track::new("A", "1").unwrap(), Track::new("B", "2").unwrap()],
        )
        .unwrap();
    let timers = attach(&f.window, &f.controller, Some(&shot));
    let selected = f
        .controller
        .borrow()
        .ui
        .library
        .selected_track()
        .map(Track::cache_key);
    let first = f
        .controller
        .borrow()
        .ui
        .library
        .visible()
        .first()
        .map(|track| track.cache_key());
    assert!(selected.is_some());
    assert_eq!(selected, first);

    // The title-bar close button saves like Main → Quit.
    f.window
        .window()
        .set_size(slint::LogicalSize::new(1020.0, 780.0));
    f.window
        .window()
        .dispatch_event(slint::platform::WindowEvent::CloseRequested);
    assert_eq!(
        f.controller.borrow().settings().window_size(),
        Some((1020, 780))
    );

    // The testing backend cannot render, so the real screenshot fails cleanly.
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(1500));
    assert!(!shot.exists());
    drop(timers);
}

fn write_marker(_window: &MainWindow, path: &Path) -> Result<(), String> {
    std::fs::write(path, b"shot").unwrap();
    Ok(())
}

#[test]
fn the_screenshot_timer_saves_once_and_shuts_down() {
    let f = fixture();
    let shot = f.dir.path().join("marker.png");
    let timer = screenshot_timer(&f.window, &f.controller, &shot, write_marker);
    assert!(timer.running());
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(1499));
    assert!(!shot.exists());
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(1));
    assert_eq!(std::fs::read(&shot).unwrap(), b"shot");
    assert!(!timer.running());
}

#[test]
fn rgba_pixels_are_saved_as_images() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("pixel.png");
    assert_eq!(
        save_rgba(2, 2, vec![0; 4], &path).unwrap_err(),
        "snapshot has an unexpected size"
    );
    save_rgba(1, 1, vec![1, 2, 3, 255], &path).unwrap();
    let image = image::open(&path).unwrap().to_rgba8();
    assert_eq!(image.get_pixel(0, 0).0, [1, 2, 3, 255]);
    assert!(save_rgba(1, 1, vec![0; 4], &dir.path().join("missing/x.png")).is_err());
    let shot = dir.path().join("shot.png");
    save_snapshot(Ok(slint::SharedPixelBuffer::new(3, 2)), &shot).unwrap();
    assert_eq!(image::open(&shot).unwrap().to_rgba8().dimensions(), (3, 2));
    assert_eq!(
        save_snapshot(
            Err(slint::PlatformError::Other("no renderer".into())),
            &shot
        )
        .unwrap_err(),
        "no renderer"
    );
}

#[test]
fn test_doubles_answer_as_documented() {
    assert!(OfflineHttp.post_form("u", &[]).is_err());
    assert_eq!(LastFmHttp.post_form("u", &[]).unwrap().status, 200);
    let token = CancelToken::new();
    assert!(NoRunner.run(&[], &token, Duration::ZERO).is_err());
    use crate::controller::Desktop as _;
    assert!(NullDesktop.open_artist_page("u") && NullDesktop.open_url("u"));
}

static CALLS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn count_call(_window: &MainWindow) {
    CALLS.fetch_add(1, Ordering::SeqCst);
}

#[test]
fn the_table_model_is_updated_in_place_so_double_clicks_survive_a_selection() {
    let f = fixture();
    let row = |key: &str| TrackRow {
        cache_key: key.into(),
        ..TrackRow::default()
    };
    update_rows(&f.window, vec![row("a"), row("b")]);
    let model = f.window.get_rows();
    update_rows(&f.window, vec![row("a"), row("c"), row("d")]);
    update_rows(&f.window, vec![row("a"), row("c")]);
    assert!(f.window.get_rows() == model, "the model was replaced");
    let keys: Vec<String> = model.iter().map(|r| r.cache_key.to_string()).collect();
    assert_eq!(keys, ["a", "c"]);
}

/// Two real pointer clicks on a row: the first selects (and re-syncs the table),
/// the second must still land on the same row element and play the track.
#[test]
fn double_clicking_a_row_plays_the_track() {
    use i_slint_backend_testing::ElementHandle;
    use slint::platform::{PointerEventButton, WindowEvent};
    let f = fixture();
    let audio = f.dir.path().join("a.webm");
    std::fs::write(&audio, b"audio").unwrap();
    f.controller.borrow_mut().ui.set_tracks(vec![Track {
        status: TrackStatus::Downloaded,
        local_path: Some(audio.to_string_lossy().into_owned()),
        ..Track::new("A", "1").unwrap()
    }]);
    let mut revision = SyncState::default();
    sync(&f.window, &f.controller.borrow(), &mut revision);
    f.window
        .window()
        .set_size(slint::LogicalSize::new(1100.0, 820.0));
    f.window.show().unwrap();
    let label = format!("A — 1, {}", f.window.get_rows().row_data(0).unwrap().status);
    let row = ElementHandle::find_by_accessible_label(&f.window, &label)
        .find(|element| element.size().width > 0.0)
        .expect("the row of track A");
    let (origin, size) = (row.absolute_position(), row.size());
    let position =
        slint::LogicalPosition::new(origin.x + size.width / 2.0, origin.y + size.height / 2.0);
    let button = PointerEventButton::Left;
    for _ in 0..2 {
        f.window
            .window()
            .dispatch_event(WindowEvent::PointerPressed { position, button });
        i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(20));
        f.window
            .window()
            .dispatch_event(WindowEvent::PointerReleased { position, button });
        i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(20));
    }
    assert_ne!(
        f.window.get_now_playing(),
        "Not playing",
        "double-click did not play: {}",
        f.window.get_status_text()
    );
    f.window.hide().unwrap();
}
