#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Marcel Petrick <mail@marcelpetrick.it>
#
# green_commit.sh - bump the version, prove the tree is green, commit and push.
#
# Usage: tools/green_commit.sh patch|minor "type(scope): subject" ["body"]
#
# 1. raises the version (tools/bump_version.sh) and appends " (vX.Y.Z)" to the subject
# 2. formats the code (cargo fmt)
# 3. runs ./localPipeline.sh --noRun; stops without committing when it fails
# 4. commits all changes with the Conventional Commit message and pushes
#
# A failed pipeline leaves the bumped version in the working tree; a rerun reuses it.

set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
if [[ -d "${HOME}/.cargo/bin" ]]; then
    PATH="${HOME}/.cargo/bin:${PATH}"
fi

if [[ $# -lt 2 ]]; then
    sed -n '5,13p' "$0"
    exit 2
fi
part="$1"
subject="$2"
body="${3:-}"

current="$(tools/check_version.sh --print | awk '{print $2}')"
head_version="$(git show HEAD:Cargo.toml | sed -n 's/^version = "\(.*\)"$/\1/p' | head -n 1)"
if [[ "${current}" == "${head_version}" ]]; then
    version="$(tools/bump_version.sh "${part}")"
else
    version="${current}" # already bumped by an earlier, failed attempt
fi
cargo fmt --all
if ! ./localPipeline.sh --noRun >target/green_commit.log 2>&1; then
    tail -n 20 target/green_commit.log
    printf '\n[ERROR] pipeline failed; nothing committed (version left at %s)\n' "${version}" >&2
    exit 1
fi
tail -n 14 target/green_commit.log
git add -A
if [[ -n "${body}" ]]; then
    git commit -q -m "${subject} (v${version})" -m "${body}"
else
    git commit -q -m "${subject} (v${version})"
fi
git push -q
git log --oneline -n 1
