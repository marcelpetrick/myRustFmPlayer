// SPDX-License-Identifier: GPL-3.0-or-later
// Copyright (C) 2026 Marcel Petrick <mail@marcelpetrick.it>

//! Live-switchable translations.
//!
//! English is the source language. Croatian, German, Mandarin and Ukrainian come
//! from gettext catalogs in `translations/<lang>/LC_MESSAGES/` that were converted
//! from the upstream Qt `.ts` files, keyed by the same `(context, source)` pairs.
//! The catalogs are compiled into the binary.

use std::collections::HashMap;
use std::sync::{LazyLock, RwLock};

/// A language offered by the language menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Language {
    /// ISO code, e.g. `de`.
    pub code: &'static str,
    /// Name in the language itself.
    pub native_name: &'static str,
}

/// All supported languages in menu order.
pub const SUPPORTED_LANGUAGES: [Language; 5] = [
    Language {
        code: "en",
        native_name: "English",
    },
    Language {
        code: "hr",
        native_name: "Hrvatski",
    },
    Language {
        code: "de",
        native_name: "Deutsch",
    },
    Language {
        code: "zh",
        native_name: "中文",
    },
    Language {
        code: "uk",
        native_name: "Українська",
    },
];

/// Source language code.
pub const DEFAULT_LANGUAGE_CODE: &str = "en";

const CATALOG_SOURCES: [(&str, &str); 4] = [
    (
        "hr",
        include_str!("../translations/hr/LC_MESSAGES/my_rust_fm_player.po"),
    ),
    (
        "de",
        include_str!("../translations/de/LC_MESSAGES/my_rust_fm_player.po"),
    ),
    (
        "zh",
        include_str!("../translations/zh/LC_MESSAGES/my_rust_fm_player.po"),
    ),
    (
        "uk",
        include_str!("../translations/uk/LC_MESSAGES/my_rust_fm_player.po"),
    ),
];

/// Parsed catalog: `(context, source) -> translation`.
pub type Catalog = HashMap<(String, String), String>;

static CATALOGS: LazyLock<HashMap<&'static str, Catalog>> = LazyLock::new(|| {
    CATALOG_SOURCES
        .iter()
        .map(|(code, text)| (*code, parse_po(text)))
        .collect()
});

static CURRENT_LANGUAGE: RwLock<&'static str> = RwLock::new(DEFAULT_LANGUAGE_CODE);

/// Return the language metadata for `code`.
///
/// # Errors
/// Fails for an unsupported code.
pub fn language_by_code(code: &str) -> Result<Language, String> {
    SUPPORTED_LANGUAGES
        .into_iter()
        .find(|language| language.code == code)
        .ok_or_else(|| format!("Unsupported language code: {code}"))
}

/// Switch the active language; unsupported codes fall back to English.
///
/// Returns the code that is active afterwards.
pub fn set_language(code: &str) -> &'static str {
    let language = language_by_code(code).map_or(DEFAULT_LANGUAGE_CODE, |language| language.code);
    *CURRENT_LANGUAGE
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = language;
    language
}

/// The active language code.
#[must_use]
pub fn current_language() -> &'static str {
    *CURRENT_LANGUAGE
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The catalog for `code`, if it is a translated language.
#[must_use]
pub fn catalog(code: &str) -> Option<&'static Catalog> {
    CATALOGS.get(code)
}

/// Translate `text` in `context` into the active language.
#[must_use]
pub fn tr(context: &str, text: &str) -> String {
    translate_in(current_language(), context, text)
}

/// Translate `text` in `context` into the language `code`.
#[must_use]
pub fn translate_in(code: &str, context: &str, text: &str) -> String {
    catalog(code)
        .and_then(|catalog| catalog.get(&(context.to_owned(), text.to_owned())))
        .cloned()
        .unwrap_or_else(|| text.to_owned())
}

/// Translate and substitute named `{placeholder}` values.
///
/// When a translation does not contain every placeholder of the source, the
/// English source is formatted instead, like upstream's `KeyError` fallback.
#[must_use]
pub fn trf(context: &str, text: &str, values: &[(&str, &str)]) -> String {
    let translated = tr(context, text);
    let all_present = values.iter().all(|(name, _)| {
        !text.contains(&format!("{{{name}}}")) || translated.contains(&format!("{{{name}}}"))
    });
    format_named(if all_present { &translated } else { text }, values)
}

/// Replace `{name}` placeholders in `template` with `values`.
#[must_use]
pub fn format_named(template: &str, values: &[(&str, &str)]) -> String {
    values
        .iter()
        .fold(template.to_owned(), |text, (name, value)| {
            text.replace(&format!("{{{name}}}"), value)
        })
}

/// Parse a gettext `.po` file with `msgctxt`/`msgid`/`msgstr` entries.
///
/// Only single-line strings and the escapes produced by
/// `tools/import_ts_catalogs.py` (`\\`, `\"`, `\n`, `\t`) are supported, plus
/// continuation lines that start with a quote.
#[must_use]
pub fn parse_po(text: &str) -> Catalog {
    #[derive(Clone, Copy, PartialEq)]
    enum Field {
        None,
        Context,
        Id,
        Str,
    }
    let mut catalog = Catalog::new();
    let (mut context, mut id, mut translation) = (String::new(), String::new(), String::new());
    let mut field = Field::None;
    let mut flush = |context: &mut String, id: &mut String, translation: &mut String| {
        if !id.is_empty() && !translation.is_empty() {
            catalog.insert(
                (std::mem::take(context), std::mem::take(id)),
                std::mem::take(translation),
            );
        }
        context.clear();
        id.clear();
        translation.clear();
    };
    for line in text.lines() {
        let line = line.trim();
        let (next_field, rest) = if let Some(rest) = line.strip_prefix("msgctxt ") {
            flush(&mut context, &mut id, &mut translation);
            (Field::Context, rest)
        } else if let Some(rest) = line.strip_prefix("msgid ") {
            if field == Field::Str {
                flush(&mut context, &mut id, &mut translation);
            }
            (Field::Id, rest)
        } else if let Some(rest) = line.strip_prefix("msgstr ") {
            (Field::Str, rest)
        } else if line.starts_with('"') {
            (field, line)
        } else {
            continue;
        };
        field = next_field;
        let value = unescape_po(rest);
        match field {
            Field::Context => context.push_str(&value),
            Field::Id => id.push_str(&value),
            Field::Str => translation.push_str(&value),
            Field::None => {}
        }
    }
    flush(&mut context, &mut id, &mut translation);
    catalog
}

fn unescape_po(quoted: &str) -> String {
    let inner = quoted
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
        .unwrap_or(quoted);
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(character) = chars.next() {
        if character != '\\' {
            out.push(character);
            continue;
        }
        match chars.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some(other) => out.push(other),
            None => out.push('\\'),
        }
    }
    out
}

/// Tests that switch the global language run one at a time.
#[cfg(test)]
pub(crate) static LANGUAGE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn languages_are_listed_and_resolved() {
        assert_eq!(SUPPORTED_LANGUAGES.len(), 5);
        assert_eq!(language_by_code("zh").unwrap().native_name, "中文");
        assert!(language_by_code("fr").unwrap_err().contains("fr"));
    }

    #[test]
    fn every_catalog_is_complete_and_shares_keys() {
        let reference: Vec<_> = {
            let mut keys: Vec<_> = catalog("de").unwrap().keys().cloned().collect();
            keys.sort();
            keys
        };
        assert!(reference.len() > 200);
        for code in ["hr", "zh", "uk"] {
            let mut keys: Vec<_> = catalog(code).unwrap().keys().cloned().collect();
            keys.sort();
            assert_eq!(keys, reference, "{code} catalog differs from de");
        }
        assert!(catalog("en").is_none());
    }

    #[test]
    fn translate_switch_and_fallbacks() {
        let _guard = LANGUAGE_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert_eq!(set_language("de"), "de");
        assert_eq!(current_language(), "de");
        assert_eq!(tr("MainWindow", "Fetch"), "Abrufen");
        assert_eq!(tr("MainWindow", "no such text"), "no such text");
        assert_eq!(
            trf("MainWindow", "Playlist: {count} titles", &[("count", "3")]),
            translate_in("de", "MainWindow", "Playlist: {count} titles").replace("{count}", "3")
        );
        // Values whose placeholder the source lacks must not force the fallback.
        assert_eq!(trf("MainWindow", "Fetch", &[("unused", "1")]), "Abrufen");
        assert_eq!(set_language("xx"), "en");
        assert_eq!(tr("MainWindow", "Fetch"), "Fetch");
        assert_eq!(translate_in("zh", "MainWindow", "Fetch"), "获取");
    }

    #[test]
    fn trf_falls_back_to_source_when_placeholder_missing() {
        let _guard = LANGUAGE_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        set_language("en");
        assert_eq!(
            trf(
                "X",
                "Hello {name} {other}",
                &[("name", "A"), ("other", "B")]
            ),
            "Hello A B"
        );
        assert_eq!(format_named("{a}{a}{b}", &[("a", "1"), ("b", "2")]), "112");
    }

    #[test]
    fn parse_po_handles_escapes_and_continuations() {
        let catalog = parse_po(
            "msgid \"\"\nmsgstr \"\"\n\"Header\\n\"\n\n# comment\nmsgctxt \"C\"\nmsgid \"a\\\"b\\\\c\\n\\td\"\nmsgstr \"x\"\n\"y\"\n\nmsgid \"no ctx\"\nmsgstr \"z\"\nmsgid \"untranslated\"\nmsgstr \"\"\nmsgid \"last\"\nmsgstr \"trail\\\\\"\n",
        );
        assert_eq!(
            catalog.get(&("C".into(), "a\"b\\c\n\td".into())),
            Some(&"xy".to_owned())
        );
        assert_eq!(
            catalog.get(&(String::new(), "no ctx".into())),
            Some(&"z".to_owned())
        );
        assert!(!catalog.contains_key(&(String::new(), "untranslated".into())));
        assert_eq!(
            catalog.get(&(String::new(), "last".into())),
            Some(&"trail\\".to_owned())
        );
        assert_eq!(unescape_po("bare"), "bare");
        // A string line before any keyword belongs to nothing and is skipped.
        let catalog = parse_po("\"stray\"\nmsgid \"a\"\nmsgstr \"b\"\n");
        assert_eq!(catalog.len(), 1);
        assert_eq!(
            catalog.get(&(String::new(), "a".into())),
            Some(&"b".to_owned())
        );
        assert_eq!(unescape_po("\"x\\\""), "x\\");
        assert_eq!(unescape_po("\"x\\"), "\"x\\");
    }
}
