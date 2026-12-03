#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Marcel Petrick <mail@marcelpetrick.it>
"""import_ts_catalogs.py - convert upstream Qt .ts catalogs to gettext .po files.

Usage:
    python3 tools/import_ts_catalogs.py UPSTREAM_TRANSLATIONS_DIR

Reads ``my_lastfm_player_<lang>.ts`` (hr, de, zh, uk) from the upstream checkout and
writes ``translations/<lang>/LC_MESSAGES/my_rust_fm_player.po``. Each Qt context
becomes the gettext ``msgctxt``, so a string keeps the exact context/source pair
upstream uses. Vanished and obsolete messages are dropped. Entries in
``translations/extra/<lang>.po`` (strings that exist only in the rewrite) are appended
verbatim. The same .po files feed the Rust runtime (src/i18n.rs) and Slint's bundled
translations (build.rs).
"""

from __future__ import annotations

import sys
import xml.etree.ElementTree as ET
from pathlib import Path

LANGUAGES = ("hr", "de", "zh", "uk")
ROOT = Path(__file__).resolve().parent.parent


def po_escape(text: str) -> str:
    return (
        text.replace("\\", "\\\\")
        .replace('"', '\\"')
        .replace("\n", "\\n")
        .replace("\t", "\\t")
    )


def convert(ts_path: Path, language: str) -> str:
    lines = [
        'msgid ""',
        'msgstr ""',
        '"Content-Type: text/plain; charset=UTF-8\\n"',
        f'"Language: {language}\\n"',
        "",
    ]
    root = ET.parse(ts_path).getroot()
    for context in root.iter("context"):
        name = context.findtext("name") or ""
        for message in context.iter("message"):
            translation = message.find("translation")
            if translation is None or translation.get("type") in {"vanished", "obsolete"}:
                continue
            source = message.findtext("source") or ""
            text = translation.text or ""
            if not text:
                continue
            lines += [
                f'msgctxt "{po_escape(name)}"',
                f'msgid "{po_escape(source)}"',
                f'msgstr "{po_escape(text)}"',
                "",
            ]
    extra = ROOT / "translations" / "extra" / f"{language}.po"
    if extra.exists():
        lines.append(extra.read_text(encoding="utf-8").rstrip("\n"))
        lines.append("")
    return "\n".join(lines)


def main() -> int:
    if len(sys.argv) != 2:
        print(__doc__)
        return 2
    source_dir = Path(sys.argv[1])
    for language in LANGUAGES:
        target = ROOT / "translations" / language / "LC_MESSAGES" / "my_rust_fm_player.po"
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(
            convert(source_dir / f"my_lastfm_player_{language}.ts", language), encoding="utf-8"
        )
        print(f"wrote {target.relative_to(ROOT)}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
