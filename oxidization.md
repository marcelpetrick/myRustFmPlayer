# Oxidization

**Single agent command**

> Execute oxidization.md for <upstream URL and revision> in <dedicated rewrite repository>. Deliver an idiomatic Rust drop-in replacement. Follow the repository’s agent instructions and work in tested, atomic increments until all required targets are verified.

## Preflight — establish what the original does

Use the upstream reference supplied for each run. Pin its commit and release, where available, in the rewrite README. Record how to build, install and run the reference. Run its existing tests and CI checks. Record baseline failures. If the build is unavailable, exercise a matching release binary.

Inventory workflows and targets. Cover public APIs, binary interfaces used by existing clients, CLI arguments and exit codes, protocols, configuration, file formats, UI, errors and recovery. Start with Linux and embedded Linux. Include every upstream-supported platform. Assess Windows 10, Windows 11 and macOS explicitly. Record minimum OS, architecture, board or device, package and available test environment. Identify additional ports separately.

**Readiness decision.** For each workflow, can another agent reproduce its starting state, perform the action and tell whether the result matches the original?

| Evidence found | Action before implementation |
|---|---|
| Specification and repeatable checks agree with the pinned original | Link and reuse them. Mark the workflow ready. |
| Evidence is missing, partial or contradictory | Run the original and characterize the gap. Write the observed behavior in the template below. Mark ready once the check reproduces it. |
| The outcome remains unknown | Record what is missing and ask one focused question if needed. Continue with ready workflows. |

## Behavior record — reverse specification

Use one row per observable case. Existing requirements and tests can be linked directly. Include failure cases and platform-specific differences where relevant.

| Workflow and target | Given | When | Then, as observed upstream | Evidence and replay | Rust result |
|---|---|---|---|---|---|
| Example only — edit a legacy file | Copy a file from a named older release | Open it, edit its title, save and reopen | Record the resulting title, untouched fields and any visible change | Link fixture, reference revision, commands and captured output | Pending |

For UI workflows, capture reference screenshots and replayable interaction tests. Fix display settings, theme, fonts, locale and input method for comparisons. For each supported editable format, open a legacy fixture in Rust, edit and save it, then reopen it in the original. Verify the edit and all untouched data. Check byte identity wherever a consumer requires it. Preserve reproducible quirks. Log conflicts with specifications, suspected defects and security implications for separate review. A change to observable behavior requires an explicit decision.

## Implementation — one verified workflow per iteration

1. Run the reference check, show it fails against the incomplete rewrite, implement the workflow, replay the check, then refactor. Use atomic commits with Conventional Commit messages.
2. Use Cargo, idiomatic ownership, explicit errors and safe Rust where feasible. Document the invariants of necessary unsafe code. Select the latest compatible stable dependencies, commit the application lockfile and test upgrades. Record reasons for pins.
3. Evaluate established alternatives before building a component. Prefer an existing, maintained Rust dependency that passes the workflow and target checks. For graphical applications, use Slint. Review the original UI and established Slint examples for implementation ideas. Prototype a demanding workflow that exercises the Qt/QML or LVGL features actually used. Check each idea against the reference appearance and interactions. Record proposed UX changes separately for discussion. Compare screenshots, input behavior, deployment and device footprint. If no established alternative meets the requirements, record which candidates fell short and why. Implement the missing capability as a Rust dependency and verify it with the same checks.

## Release — verify the package on each target

Use GitHub Actions for formatting, Clippy, unit and integration tests, compatibility checks and target builds. On release tags, build locked packages, install each in a clean target environment and replay an existing-user workflow with legacy data. Record cross-build, emulated run, native run and real-device results separately. Seek access to the designated hardware first. If unavailable, run the strongest available checks, including emulation. Record the environment, what it verified and any remaining limits.

Review advisories, unsafe boundaries and untrusted inputs. Generate a software bill of materials (SBOM) covering Rust and bundled native components for each shipped package. Include checksums, release notes, findings and compatibility results. Keep unresolved differences visible and qualify claims by the targets and workflows actually verified.

## Comparison — measure from the first run

Use one machine-readable reporting format across projects. Keep both revisions, commands, workload, hardware, tool versions and raw results.

| Measure | Record |
|---|---|
| Performance and resources | Compare repeated release runs on identical hardware and data. Report median and spread for relevant latency, throughput, peak memory and package size. Enforce existing device budgets. For persistent regressions, report the workload, magnitude, profiling evidence, attempted fixes and remaining unknowns. Discuss the findings with the owner before accepting the regression for release. |
| Code size | Count production, test, generated and vendored lines separately under identical counting rules. Show absolute and percentage change and identify code moved into dependencies. |
| Effort and tokens | Track elapsed time, human hours, agent runtime, model, input/output tokens and cached tokens, including retries. Document accounting and mark unavailable values unknown. |
| Outcome | Record compatibility gaps, security findings, tooling obstacles, interventions and lessons for the next rewrite. |

**Final review.** From a clean checkout, trace each required workflow and platform to reference evidence, a replayable check and a packaged result. Report measured gains, regressions and unverified cases. Keep any deviation open until resolved or explicitly accepted.
