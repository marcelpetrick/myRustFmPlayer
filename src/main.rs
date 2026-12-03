// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Marcel Petrick <mail@marcelpetrick.it>

//! Command-line entry point of `my-rust-fm-player`.

use my_rust_fm_player::cli::{self, Command};
use std::process::ExitCode;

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
    match my_rust_fm_player::app::run(screenshot.as_deref()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("myRustFmPlayer could not start its window: {error}");
            ExitCode::FAILURE
        }
    }
}
