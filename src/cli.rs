// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Marcel Petrick <mail@marcelpetrick.it>

//! Command-line options.
//!
//! Upstream takes no options and simply opens its window; running the rewrite
//! without arguments does the same. The extra options support packaging checks.

use crate::dependencies::{DependencyCheckResult, check_required_tools};
use crate::version::{PRODUCT_NAME, display_version};
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;

/// Usage text printed by `--help`.
pub const USAGE: &str = "Usage: my-rust-fm-player [OPTION]

Without an option the player window opens.

Options:
  --version            print the version and exit
  --self-check         check yt-dlp, ffmpeg and ffprobe; exit 1 when one is missing
  --screenshot PATH    render the main window off-screen, save it as PNG and exit
  -h, --help           show this help";

/// What the process was asked to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// Open the player window.
    Run,
    /// Print the version.
    Version,
    /// Print help.
    Help,
    /// Check external dependencies.
    SelfCheck,
    /// Render the window into a PNG.
    Screenshot(PathBuf),
}

/// Parse the arguments after the program name.
///
/// # Errors
/// Returns a message for unknown or incomplete options.
pub fn parse(args: &[String]) -> Result<Command, String> {
    match args {
        [] => Ok(Command::Run),
        [flag] if flag == "--version" || flag == "-V" => Ok(Command::Version),
        [flag] if flag == "--help" || flag == "-h" => Ok(Command::Help),
        [flag] if flag == "--self-check" => Ok(Command::SelfCheck),
        [flag, path] if flag == "--screenshot" => Ok(Command::Screenshot(PathBuf::from(path))),
        [flag] if flag == "--screenshot" => Err("--screenshot needs a PATH".to_owned()),
        _ => Err(format!("Unknown arguments: {}", args.join(" "))),
    }
}

/// The startup banner, e.g. `myRustFmPlayer 0.1.0`.
#[must_use]
pub fn banner() -> String {
    format!("{PRODUCT_NAME} {}", display_version())
}

/// The `--self-check` text and exit code for a dependency check `result`.
fn self_check_report(result: &DependencyCheckResult) -> (String, ExitCode) {
    let code = if result.is_ok() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    };
    (format!("{}\n{}", banner(), result.user_message()), code)
}

/// Execute a command that needs no window and return the exit code.
pub fn run_non_ui(command: &Command, out: &mut impl Write) -> ExitCode {
    let (text, code) = match command {
        Command::Version | Command::Run | Command::Screenshot(_) => (banner(), ExitCode::SUCCESS),
        Command::Help => (USAGE.to_owned(), ExitCode::SUCCESS),
        Command::SelfCheck => self_check_report(&check_required_tools()),
    };
    // A closed stdout must not turn a successful check into a panic.
    let _ = writeln!(out, "{text}");
    code
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn parses_all_options() {
        assert_eq!(parse(&args(&[])), Ok(Command::Run));
        assert_eq!(parse(&args(&["--version"])), Ok(Command::Version));
        assert_eq!(parse(&args(&["-V"])), Ok(Command::Version));
        assert_eq!(parse(&args(&["-h"])), Ok(Command::Help));
        assert_eq!(parse(&args(&["--help"])), Ok(Command::Help));
        assert_eq!(parse(&args(&["--self-check"])), Ok(Command::SelfCheck));
        assert_eq!(
            parse(&args(&["--screenshot", "a.png"])),
            Ok(Command::Screenshot("a.png".into()))
        );
        assert!(parse(&args(&["--version", "a.png"])).is_err());
        assert!(
            parse(&args(&["--screenshot"]))
                .unwrap_err()
                .contains("PATH")
        );
        assert!(parse(&args(&["--bogus"])).unwrap_err().contains("--bogus"));
    }

    #[test]
    fn non_ui_commands_print() {
        let _guard = crate::i18n::LANGUAGE_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        crate::i18n::set_language("en");
        let mut out = Vec::new();
        assert_eq!(run_non_ui(&Command::Version, &mut out), ExitCode::SUCCESS);
        assert_eq!(String::from_utf8(out).unwrap().trim(), banner());
        let mut out = Vec::new();
        let _ = run_non_ui(&Command::Help, &mut out);
        assert!(String::from_utf8(out).unwrap().contains("--self-check"));
        let mut out = Vec::new();
        let _ = run_non_ui(&Command::SelfCheck, &mut out);
        assert!(String::from_utf8(out).unwrap().contains("ependencies"));
        assert!(banner().starts_with("myRustFmPlayer "));
    }

    #[test]
    fn self_check_fails_when_a_tool_is_missing() {
        let _guard = crate::i18n::LANGUAGE_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        crate::i18n::set_language("en");
        let found = crate::dependencies::check_external_dependencies(&["yt-dlp"], |name| {
            Some(PathBuf::from(format!("/bin/{name}")))
        });
        let (text, code) = self_check_report(&found);
        assert_eq!(code, ExitCode::SUCCESS);
        assert!(text.starts_with(&banner()));
        let missing = crate::dependencies::check_external_dependencies(&["yt-dlp"], |_| None);
        let (text, code) = self_check_report(&missing);
        assert_eq!(code, ExitCode::FAILURE);
        assert!(text.contains("yt-dlp"), "{text}");
    }
}
