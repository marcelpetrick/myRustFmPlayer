#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Marcel Petrick <mail@marcelpetrick.it>
#
# package_release.sh - build the locked release archive with SBOM and checksums.
#
# Usage: tools/package_release.sh [OUTPUT_DIR]   (default: dist)
#
# Produces in OUTPUT_DIR:
#   my-rust-fm-player-<version>-x86_64-linux.tar.gz   binary, LICENSE, README
#   my-rust-fm-player-<version>.cdx.json              CycloneDX SBOM of all crates
#   SHA256SUMS                                        checksums of both files
# Then installs the archive into a clean temporary prefix and runs --version,
# --self-check and tools/legacy_replay.sh from there, so a broken package never
# gets published. Set UPSTREAM_CHECKOUT to an upstream checkout to also reopen the
# replayed library with upstream's storage code.

set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."
if [[ -d "${HOME}/.cargo/bin" ]]; then
    PATH="${HOME}/.cargo/bin:${PATH}"
fi

out="${1:-dist}"
version="$(tools/check_version.sh --print | awk '{print $2}')"
name="my-rust-fm-player-${version}-x86_64-linux"
commit="$(git rev-parse --short=6 HEAD 2>/dev/null || true)"

rm -rf "${out}"
mkdir -p "${out}/${name}"
MY_RUST_FM_PLAYER_BUILD_COMMIT="${commit}" cargo build --release --locked
cp target/release/my-rust-fm-player LICENSE README.md "${out}/${name}/"
tar -C "${out}" -czf "${out}/${name}.tar.gz" "${name}"
rm -rf "${out:?}/${name}"

if ! cargo cyclonedx --version >/dev/null 2>&1; then
    cargo install cargo-cyclonedx --locked
fi
cargo cyclonedx --format json --override-filename "my-rust-fm-player-${version}.cdx"
mv "my-rust-fm-player-${version}.cdx.json" "${out}/"

(cd "${out}" && sha256sum ./*.tar.gz ./*.cdx.json >SHA256SUMS)

prefix="$(mktemp -d)"
trap 'rm -rf "${prefix}"' EXIT
tar -C "${prefix}" -xzf "${out}/${name}.tar.gz"
"${prefix}/${name}/my-rust-fm-player" --version
"${prefix}/${name}/my-rust-fm-player" --self-check
# Existing-user workflow on legacy data with the installed binary; with
# UPSTREAM_CHECKOUT set, the edited library is reopened by upstream's own code.
tools/legacy_replay.sh "${prefix}/${name}/my-rust-fm-player" "${UPSTREAM_CHECKOUT:-}"
printf 'release package ready in %s\n' "${out}"
ls -l "${out}"
