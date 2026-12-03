#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Marcel Petrick <mail@marcelpetrick.it>
#
# bump_version.sh - raise the version everywhere it is recorded.
#
# Usage: tools/bump_version.sh patch|minor|major
#
# Every commit bumps PATCH; a major feature bumps MINOR (PATCH resets to 0).
# Updates Cargo.toml, refreshes Cargo.lock and rewrites the README
# "Current version" line, then prints the new version.

set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
if [[ -d "${HOME}/.cargo/bin" ]]; then
    PATH="${HOME}/.cargo/bin:${PATH}"
fi

part="${1:-}"
current="$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -n 1)"
IFS=. read -r major minor patch <<<"${current}"
case "${part}" in
    patch) patch=$((patch + 1)) ;;
    minor)
        minor=$((minor + 1))
        patch=0
        ;;
    major)
        major=$((major + 1))
        minor=0
        patch=0
        ;;
    *)
        printf 'Usage: %s patch|minor|major\n' "$0" >&2
        exit 2
        ;;
esac
next="${major}.${minor}.${patch}"

sed -i "0,/^version = \"${current}\"$/s//version = \"${next}\"/" Cargo.toml
sed -i "s/Current version: \`${current}\`/Current version: \`${next}\`/" README.md
cargo update --workspace --offline >/dev/null 2>&1 || cargo update --workspace >/dev/null
printf '%s\n' "${next}"
