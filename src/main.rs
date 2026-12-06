// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Marcel Petrick <mail@marcelpetrick.it>

//! Command-line entry point of `my-rust-fm-player`.

use my_rust_fm_player::app;
use my_rust_fm_player::cli::{self, Command};
use my_rust_fm_player::playback::{AudioOutput, PlaybackError, device_error};
use my_rust_fm_player::settings::AppSettings;
use slint::ComponentHandle;
use std::path::Path;
use std::process::ExitCode;
use std::sync::Arc;

fn main() -> ExitCode {
    env_logger::Builder::from_env(
        env_logger::Env::default().default_filter_or("warn,my_rust_fm_player=info"),
    )
    .init();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let command = match cli::parse(&args) {
        Ok(command) => command,
        Err(message) => {
            eprintln!("{message}\n\n{}", cli::USAGE);
            return ExitCode::from(2);
        }
    };
    let screenshot = match &command {
        Command::Run => None,
        Command::Screenshot(path) => Some(path.clone()),
        other => return cli::run_non_ui(other, &mut std::io::stdout()),
    };
    println!("{}", cli::banner());
    match run(screenshot.as_deref()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("myRustFmPlayer could not start its window: {error}");
            ExitCode::FAILURE
        }
    }
}

/// Run the application with the user's settings, the real services (audio
/// device, network, desktop) and the winit event loop until the window closes.
fn run(screenshot: Option<&Path>) -> Result<(), String> {
    let settings = Arc::new(AppSettings::open(None));
    let ui = app::initial_ui_state(&settings);
    let (window, controller) =
        app::build(app::production_services(settings, open_default_audio), ui)
            .map_err(|error| error.to_string())?;
    let _timers = app::attach(&window, &controller, screenshot);
    window.show().map_err(|error| error.to_string())?;
    slint::run_event_loop().map_err(|error| error.to_string())
}

/// The system's default audio device; keeping it opens the device for playback.
struct DefaultAudioDevice(rodio::MixerDeviceSink);

impl AudioOutput for DefaultAudioDevice {
    fn mixer(&self) -> &rodio::mixer::Mixer {
        self.0.mixer()
    }
}

/// Open the system's default audio device (machine-dependent, hence not in the library).
fn open_default_audio() -> Result<Box<dyn AudioOutput>, PlaybackError> {
    let mut sink = rodio::DeviceSinkBuilder::open_default_sink().map_err(device_error)?;
    sink.log_on_drop(false);
    Ok(Box::new(DefaultAudioDevice(sink)))
}
