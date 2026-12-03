// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Marcel Petrick <mail@marcelpetrick.it>

//! Every user-visible string in Rust (`tr`/`trf`) and Slint (`@tr`) must be
//! translated in all four catalogs, like upstream's "zero untranslated strings" gate.

use my_rust_fm_player::i18n::catalog;
use regex::Regex;
use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

fn unescape(text: &str) -> String {
    text.replace("\\n", "\n")
        .replace("\\\"", "\"")
        .replace("\\\\", "\\")
}

fn collect(pattern: &Regex, dir: &str, extension: &str, found: &mut BTreeSet<(String, String)>) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join(dir);
    for entry in fs::read_dir(root).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().and_then(|e| e.to_str()) != Some(extension) {
            continue;
        }
        if path.to_string_lossy().ends_with("_tests.rs") {
            continue;
        }
        let full = fs::read_to_string(&path).unwrap();
        // Strings inside unit tests are fixtures, not UI texts.
        let text = full.split("#[cfg(test)]").next().unwrap_or_default();
        for captures in pattern.captures_iter(text) {
            found.insert((captures[1].to_owned(), unescape(&captures[2])));
        }
    }
}

fn used_strings() -> BTreeSet<(String, String)> {
    let mut found = BTreeSet::new();
    let rust_ctx = Regex::new(r#"\btrf?\(\s*"([A-Za-z]+)"\s*,\s*"((?:[^"\\]|\\.)*)""#).unwrap();
    let rust_default = Regex::new(r#"\btrf?\(\s*(CTX)\s*,\s*"((?:[^"\\]|\\.)*)""#).unwrap();
    let slint = Regex::new(r#"@tr\(\s*"([A-Za-z]+)"\s*=>\s*"((?:[^"\\]|\\.)*)""#).unwrap();
    collect(&rust_ctx, "src", "rs", &mut found);
    let mut defaults = BTreeSet::new();
    collect(&rust_default, "src", "rs", &mut defaults);
    found.extend(
        defaults
            .into_iter()
            .map(|(_, text)| ("ApplicationController".to_owned(), text)),
    );
    collect(&slint, "ui", "slint", &mut found);
    found
}

#[test]
fn every_used_string_is_translated_everywhere() {
    let used = used_strings();
    assert!(
        used.len() > 150,
        "scanner found only {} strings",
        used.len()
    );
    let mut missing = Vec::new();
    for code in ["hr", "de", "zh", "uk"] {
        let catalog = catalog(code).unwrap();
        for key in &used {
            if !catalog.contains_key(key) {
                missing.push(format!("{code}: {} => {:?}", key.0, key.1));
            }
        }
    }
    assert!(
        missing.is_empty(),
        "untranslated strings:\n{}",
        missing.join("\n")
    );
}
