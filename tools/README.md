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
| [`docker_check.sh`](docker_check.sh) | Builds the image and checks `--version`, `--self-check` and a headless screenshot inside the container. |
| [`package_release.sh`](package_release.sh) | Builds the release archive, CycloneDX SBOM and SHA256SUMS and verifies the archive in a clean prefix (including the legacy replay). |
| [`legacy_replay.sh`](legacy_replay.sh) | Opens upstream-written data with a given binary, lets it edit and save, then reopens the result with upstream's storage code. |
| [`compare_code_size.sh`](compare_code_size.sh) | Counts production and test lines of rewrite and upstream under identical rules (JSON). |
| [`measure_runtime.sh`](measure_runtime.sh) | Measures idle peak memory of both applications under Xvfb plus the binary size (JSON). |
| [`make_demo_screenshot.sh`](make_demo_screenshot.sh) | Renders the README screenshot offline from a throw-away demo library. |
| [`compare_look_and_feel.sh`](compare_look_and_feel.sh) | Side-by-side screenshots of upstream and rewrite (light/dark English, light German) on the demo library under Xvfb, plus time to first window, idle CPU and idle peak RSS (JSON). |
| [`mutation_test.sh`](mutation_test.sh) | Runs cargo-mutants (optionally one shard `k/n`) and prints caught/missed and the mutation score. CI runs 16 shards in `mutation.yml`. |
| [`install_system_deps.sh`](install_system_deps.sh) | Installs native build/runtime dependencies on Debian/Ubuntu or Arch/Manjaro. |
