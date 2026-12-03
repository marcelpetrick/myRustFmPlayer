#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Marcel Petrick <mail@marcelpetrick.it>
#
# check_version.sh - verify that every place naming the version agrees.
#
# Usage: tools/check_version.sh [--print]
#
#   --print   only print the version from Cargo.toml and exit
#
# Cargo.toml is the single source of truth. Cargo.lock must contain the same
# package version and README.md must state it as "Current version: `X.Y.Z`".

set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

version="$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -n 1)"
if [[ "${1:-}" == "--print" ]]; then
    printf 'version %s\n' "${version}"
    exit 0
fi

status=0
lock_version="$(awk '/^name = "my_rust_fm_player"$/ { getline; print }' Cargo.lock |
    sed -n 's/^version = "\(.*\)"$/\1/p')"
if [[ "${lock_version}" != "${version}" ]]; then
    printf 'Cargo.lock has %s, Cargo.toml has %s (run cargo check)\n' "${lock_version}" "${version}"
    status=1
fi
if ! grep -q "Current version: \`${version}\`" README.md; then
    printf 'README.md does not state "Current version: `%s`"\n' "${version}"
    status=1
fi
if [[ "${status}" -eq 0 ]]; then
    printf 'version %s is consistent\n' "${version}"
fi
exit "${status}"
