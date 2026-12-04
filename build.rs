// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Marcel Petrick <mail@marcelpetrick.it>

//! Compiles the Slint UI with the gettext catalogs bundled into the binary.

fn main() {
    // Element debug info lets the UI tests find widgets and click them with real
    // pointer events; release builds stay without it.
    let debug_build = std::env::var("PROFILE").is_ok_and(|profile| profile == "debug");
    let config = slint_build::CompilerConfiguration::new()
        .with_bundled_translations(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("translations"),
        )
        .with_debug_info(debug_build);
    slint_build::compile_with_config("ui/main.slint", config).expect("Slint UI compiles");
    println!("cargo:rerun-if-changed=translations");
}
