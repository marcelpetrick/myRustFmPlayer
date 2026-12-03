# Helper scripts

Small, single-purpose scripts used by the pipeline and by contributors. Every
script prints its usage in its header comment and exits non-zero on failure.

| Script | Purpose |
| --- | --- |
| [`../localPipeline.sh`](../localPipeline.sh) | The complete quality gate; `--help` lists the stages. CI runs it unchanged. |
| [`check_license_headers.sh`](check_license_headers.sh) | Fails when a source file lacks the `GPL-3.0-or-later` SPDX header. |
| [`check_version.sh`](check_version.sh) | Verifies that `Cargo.toml`, `Cargo.lock` and the README agree on the version. |
| [`bump_version.sh`](bump_version.sh) | `patch`/`minor`/`major`: raises the version in all those places at once. |
| [`generate_compat_fixtures.py`](generate_compat_fixtures.py) | Regenerates `tests/fixtures/upstream/` with the upstream Python storage layer (needs an upstream checkout). |
| [`green_commit.sh`](green_commit.sh) | Bump version, format, run the full pipeline, then commit and push only when green. |
| [`import_ts_catalogs.py`](import_ts_catalogs.py) | Converts the upstream Qt `.ts` catalogs into `translations/<lang>/LC_MESSAGES/*.po`. |
| [`ui_smoke.sh`](ui_smoke.sh) | Starts the binary headless under Xvfb with throw-away XDG dirs and saves a window screenshot. |
| [`install_system_deps.sh`](install_system_deps.sh) | Installs native build/runtime dependencies on Debian/Ubuntu or Arch/Manjaro. |
