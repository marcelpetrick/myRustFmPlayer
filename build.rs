// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Marcel Petrick <mail@marcelpetrick.it>

//! Compiles the Slint UI with the gettext catalogs bundled into the binary.

fn main() {
    let config = slint_build::CompilerConfiguration::new().with_bundled_translations(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("translations"),
    );
    slint_build::compile_with_config("ui/main.slint", config).expect("Slint UI compiles");
    println!("cargo:rerun-if-changed=translations");
}
