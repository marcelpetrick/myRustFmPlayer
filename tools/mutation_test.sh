#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Marcel Petrick <mail@marcelpetrick.it>
#
# mutation_test.sh - run cargo-mutants over the logic of the crate.
#
# Usage: tools/mutation_test.sh [SHARD] [OUTPUT_DIR]
#   SHARD       k/n to run one slice of the mutants (default: all of them)
#   OUTPUT_DIR  where mutants.out is written (default: target/mutants)
#
# Every mutant rebuilds the crate including the generated Slint UI, so a full
# local run takes hours; CI splits it into shards (.github/workflows/mutation.yml).
# The Slint glue (src/app.rs) and the entry point (src/main.rs) are excluded:
# they are exercised by UI tests but mostly set widget properties.
# Missed mutants are listed in OUTPUT_DIR/mutants.out/missed.txt; the script
# exits 0 even with survivors, because the score is a report, not a gate.

set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
if [[ -d "${HOME}/.cargo/bin" ]]; then
    PATH="${HOME}/.cargo/bin:${PATH}"
fi

shard="${1:-}"
out="${2:-target/mutants}"
args=(--timeout 180 --exclude src/app.rs --exclude src/main.rs -o "${out}")
if [[ -n "${shard}" ]]; then
    args+=(--shard "${shard}")
fi
if [[ -n "${MUTANTS_JOBS:-}" ]]; then
    args+=(-j "${MUTANTS_JOBS}")
fi

status=0
MY_RUST_FM_PLAYER_AUDIO=null cargo mutants "${args[@]}" || status=$?
# cargo-mutants: 0 all caught, 2 missed mutants, 3 timeouts; anything else is a failure.
case "${status}" in
    0 | 2 | 3) ;;
    *) exit "${status}" ;;
esac
results="${out}/mutants.out"
count() {
    local file="${results}/$1.txt"
    if [[ -f "${file}" ]]; then
        grep -c . "${file}" || true
    else
        echo 0
    fi
}
caught="$(count caught)"
missed="$(count missed)"
timeout="$(count timeout)"
unviable="$(count unviable)"
viable=$((caught + missed + timeout))
score="n/a"
if [[ "${viable}" -gt 0 ]]; then
    score="$(awk -v c="$((caught + timeout))" -v v="${viable}" 'BEGIN { printf "%.1f", 100 * c / v }')"
fi
printf 'mutation result%s: caught=%s missed=%s timeout=%s unviable=%s score=%s%%\n' \
    "${shard:+ (shard ${shard})}" "${caught}" "${missed}" "${timeout}" "${unviable}" "${score}"
