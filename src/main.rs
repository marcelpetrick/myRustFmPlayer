// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Marcel Petrick <mail@marcelpetrick.it>

//! Command-line entry point of `my-rust-fm-player`.

use my_rust_fm_player::cli::{self, Command};
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match cli::parse(&args) {
        Ok(Command::Run) => {
            println!("{}", cli::banner());
            ExitCode::SUCCESS
        }
        Ok(command) => cli::run_non_ui(&command, &mut std::io::stdout()),
        Err(message) => {
            eprintln!("{message}\n\n{}", cli::USAGE);
            ExitCode::from(2)
        }
    }
}
