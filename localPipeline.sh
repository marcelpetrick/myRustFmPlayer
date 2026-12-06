#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Marcel Petrick <mail@marcelpetrick.it>
#
# localPipeline.sh - the complete quality gate of myRustFmPlayer.
#
# Every commit must pass this script. GitHub Actions runs the very same script
# (.github/workflows/local-pipeline.yml), so a green local run predicts a green CI run.
# Run ./localPipeline.sh --help for the stage list and options.

set -u
set -o pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cd "${ROOT_DIR}" || exit 1

if [[ -d "${HOME}/.cargo/bin" ]]; then
    PATH="${HOME}/.cargo/bin:${PATH}"
fi

COVERAGE_MIN="${COVERAGE_MIN:-100}"
RUN_APP=true
RUN_DOCKER=auto
REPORT_DIR=""
FAILED=0
declare -a SUMMARY_LINES=()

print_usage() {
    cat <<EOF
Usage: ./localPipeline.sh [--noRun] [--noDocker] [--docker] [--report-dir PATH]

Stages (each one is reported in the final summary):
  1. toolchain      rustc, cargo, rustfmt, clippy and cargo-llvm-cov are available
  2. headers        every source file carries the GPL-3.0-or-later SPDX header
  3. version        Cargo.toml, Cargo.lock and README agree on the version
  4. format         cargo fmt --check
  5. clippy         cargo clippy on all targets, warnings are errors
  5a. audit         cargo audit: no known vulnerability (RustSec) in Cargo.lock;
                    "unmaintained" notices are reported but do not fail
  6. tests          unit + integration + end-to-end tests under cargo-llvm-cov,
                    line coverage must be at least COVERAGE_MIN (default ${COVERAGE_MIN}%)
  7. docs           cargo doc with warnings as errors
  8. release        cargo build --release --locked
  9. smoke          the release binary prints its version and passes --self-check
 10. ui-smoke       the release binary renders its window headless (Xvfb) and
                    saves a screenshot (target/pipeline/ui-smoke.png)
 11. docker         docker build + container --version, --self-check and headless
                    screenshot (tools/docker_check.sh); runs when docker is
                    available, --docker makes it mandatory, --noDocker skips it
 12. launch         start the release binary once (skip with --noRun)

Options:
  --noRun            do not launch the application at the end (CI uses this)
  --noDocker         skip the docker stage
  --docker           fail when docker is unavailable instead of skipping
  --report-dir PATH  keep stage logs and the summary in PATH
  -h, --help         show this help
EOF
}

while [[ $# -gt 0 ]]; do
    case "$1" in
        --noRun) RUN_APP=false ;;
        --noDocker) RUN_DOCKER=false ;;
        --docker) RUN_DOCKER=true ;;
        --report-dir)
            shift
            REPORT_DIR="${1:-}"
            ;;
        -h | --help)
            print_usage
            exit 0
            ;;
        *)
            printf '[ERROR] Unknown option: %s\n' "$1" >&2
            print_usage >&2
            exit 2
            ;;
    esac
    shift
done

LOG_DIR="${REPORT_DIR:-${ROOT_DIR}/target/pipeline}"
mkdir -p "${LOG_DIR}"

log() { printf '\n[INFO] === %s ===\n' "$*"; }

record() {
    local stage="$1" status="$2" details="$3"
    SUMMARY_LINES+=("$(printf '%-10s : %-4s %s' "${stage}" "${status}" "${details}")")
    if [[ "${status}" == "FAIL" ]]; then
        FAILED=1
    fi
}

# run_stage NAME DETAILS COMMAND... - run COMMAND, tee its output to a log, record result.
run_stage() {
    local stage="$1" details="$2"
    shift 2
    log "${stage}"
    if "$@" 2>&1 | tee "${LOG_DIR}/${stage}.log"; then
        record "${stage}" "OK" "${details}"
        return 0
    fi
    record "${stage}" "FAIL" "see ${LOG_DIR}/${stage}.log"
    return 1
}

check_toolchain() {
    rustc --version && cargo --version && cargo fmt --version && cargo clippy --version &&
        cargo llvm-cov --version && cargo audit --version
}

run_tests_with_coverage() {
    cargo llvm-cov --locked --all-targets --workspace \
        --ignore-filename-regex "${COVERAGE_IGNORE_REGEX}" \
        --fail-under-lines "${COVERAGE_MIN}" \
        --summary-only
}

# main.rs only builds the real services (audio device, network, processes) and runs the
# winit event loop, and Slint's generated code lives in target/;
# both are exercised by the ui-smoke and end-to-end stages instead.
COVERAGE_IGNORE_REGEX='(src/main\.rs|/target/|/out/)'

coverage_details() {
    local total
    total="$(grep -E '^TOTAL' "${LOG_DIR}/tests.log" | awk '{print $10}' | tail -n 1)"
    printf 'line coverage %s (min %s%%)' "${total:-?}" "${COVERAGE_MIN}"
}

run_ui_smoke() {
    "${ROOT_DIR}/tools/ui_smoke.sh" "${ROOT_DIR}/target/release/my-rust-fm-player" \
        "${LOG_DIR}/ui-smoke.png"
}

docker_available() {
    command -v docker >/dev/null 2>&1 && docker info >/dev/null 2>&1
}

run_docs() {
    RUSTDOCFLAGS="-D warnings" cargo doc --locked --no-deps
}

run_smoke() {
    local binary="${ROOT_DIR}/target/release/my-rust-fm-player"
    "${binary}" --version && "${binary}" --self-check
}

# --- stages ------------------------------------------------------------------

run_stage toolchain "$(rustc --version 2>/dev/null)" check_toolchain || {
    printf '[ERROR] Toolchain incomplete; install rustup, clippy, rustfmt, cargo-llvm-cov.\n' >&2
}
run_stage headers "SPDX headers present" tools/check_license_headers.sh
run_stage version "$(tools/check_version.sh --print 2>/dev/null)" tools/check_version.sh
run_stage format "rustfmt clean" cargo fmt --all -- --check
run_stage clippy "0 warnings" cargo clippy --locked --all-targets -- -D warnings
run_stage audit "no known vulnerabilities" cargo audit --deny yanked
if run_stage tests "" run_tests_with_coverage; then
    SUMMARY_LINES[-1]="$(printf '%-10s : %-4s %s' tests OK "$(coverage_details)")"
fi
run_stage docs "rustdoc clean" run_docs
if run_stage release "target/release/my-rust-fm-player" cargo build --locked --release; then
    run_stage smoke "--version and --self-check" run_smoke
    run_stage ui-smoke "screenshot ${LOG_DIR}/ui-smoke.png" run_ui_smoke
else
    record smoke "SKIP" "release build failed"
    record ui-smoke "SKIP" "release build failed"
fi

if [[ "${RUN_DOCKER}" == "false" ]]; then
    record docker "SKIP" "--noDocker"
elif docker_available; then
    run_stage docker "image my-rust-fm-player:pipeline" tools/docker_check.sh \
        my-rust-fm-player:pipeline "${LOG_DIR}/docker-ui.png"
elif [[ "${RUN_DOCKER}" == "true" ]]; then
    record docker "FAIL" "docker requested but unavailable"
else
    record docker "SKIP" "docker unavailable"
fi

if [[ "${RUN_APP}" == "true" && "${FAILED}" -eq 0 ]]; then
    log launch
    "${ROOT_DIR}/target/release/my-rust-fm-player" &&
        record launch "OK" "application exited normally" ||
        record launch "FAIL" "application exited with an error"
else
    record launch "SKIP" "--noRun or earlier failure"
fi

printf '\n===== Pipeline summary =====\n'
printf '%s\n' "${SUMMARY_LINES[@]}" | tee "${LOG_DIR}/summary.txt"
if [[ "${FAILED}" -ne 0 ]]; then
    printf '\nPIPELINE FAILED\n'
    exit 1
fi
printf '\nPIPELINE PASSED\n'
