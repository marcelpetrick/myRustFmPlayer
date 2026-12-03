#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Marcel Petrick <mail@marcelpetrick.it>
#
# compare_code_size.sh - count production and test lines of the rewrite and of
# the upstream checkout under identical rules, as machine-readable JSON.
#
# Usage: tools/compare_code_size.sh [UPSTREAM_CHECKOUT]   (default: ../myLastFmPlayer)
#
# Rules: physical lines without blank lines. Rust production = src/*.rs without the
# #[cfg(test)] tail and without *_tests.rs, plus ui/*.slint and build.rs; Rust tests =
# test tails, *_tests.rs and tests/*.rs. Upstream production = my_lastfm_player/**/*.py;
# upstream tests = tests/*.py. Generated, vendored and translation files are excluded.

set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
upstream="${1:-../myLastFmPlayer}"

nonblank() { grep -cv '^[[:space:]]*$' "$@" 2>/dev/null | awk -F: '{s += $NF} END {print s + 0}'; }

rust_prod=0
rust_test=0
for file in src/*.rs; do
    if [[ "${file}" == *_tests.rs ]]; then
        rust_test=$((rust_test + $(nonblank "${file}")))
        continue
    fi
    total="$(nonblank "${file}")"
    tail_lines="$(awk '/^#\[cfg\(test\)\]/ {found = 1} found && NF {n++} END {print n + 0}' "${file}")"
    rust_prod=$((rust_prod + total - tail_lines))
    rust_test=$((rust_test + tail_lines))
done
rust_prod=$((rust_prod + $(nonblank ui/*.slint build.rs)))
rust_test=$((rust_test + $(nonblank tests/*.rs)))

up_prod="$(find "${upstream}/my_lastfm_player" -name '*.py' -print0 | xargs -0 cat | grep -cv '^[[:space:]]*$')"
up_test="$(find "${upstream}/tests" -name '*.py' -print0 | xargs -0 cat | grep -cv '^[[:space:]]*$')"

percent() { awk -v a="$1" -v b="$2" 'BEGIN { printf "%.1f", (a - b) / b * 100 }'; }

cat <<EOF
{
  "rules": "non-blank physical lines; generated, vendored and translation files excluded",
  "upstream": {"production": ${up_prod}, "tests": ${up_test}},
  "rewrite": {"production": ${rust_prod}, "tests": ${rust_test}},
  "change_percent": {"production": $(percent "${rust_prod}" "${up_prod}"), "tests": $(percent "${rust_test}" "${up_test}")}
}
EOF
