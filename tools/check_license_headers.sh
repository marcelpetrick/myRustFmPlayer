#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Copyright (C) 2026 Marcel Petrick <mail@marcelpetrick.it>
#
# check_license_headers.sh - fail when a tracked source file lacks the SPDX header.
#
# Usage: tools/check_license_headers.sh
#
# Checks Rust sources, Slint UI files, shell scripts, Python helpers and the
# Dockerfile. The header must appear within the first five lines as
#   SPDX-License-Identifier: GPL-3.0-or-later
# Exit code 0 means every file carries the header; 1 lists the offenders.

set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

missing=0
checked=0
while IFS= read -r -d '' file; do
    checked=$((checked + 1))
    if ! head -n 5 "${file}" | grep -q 'SPDX-License-Identifier: GPL-3.0-or-later'; then
        printf 'missing SPDX header: %s\n' "${file}"
        missing=$((missing + 1))
    fi
done < <(git ls-files -z --cached --others --exclude-standard \
    '*.rs' '*.slint' '*.sh' '*.py' 'Dockerfile' 'build.rs')

if [[ "${missing}" -ne 0 ]]; then
    printf '%d of %d files lack the license header\n' "${missing}" "${checked}"
    exit 1
fi
printf 'all %d source files carry the GPL-3.0-or-later header\n' "${checked}"
