// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Marcel Petrick <mail@marcelpetrick.it>

//! Command-line entry point of `my-rust-fm-player`.

use my_rust_fm_player::version::{PRODUCT_NAME, display_version};

fn main() {
    println!("{PRODUCT_NAME} {}", display_version());
}
