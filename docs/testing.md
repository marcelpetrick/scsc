# Testing

One script runs every check: `localPipeline.sh` in the root of the repository. CI calls the same script, so a pass on your computer predicts the result of CI.

## Run everything

1. Install these programs once: `git`, `curl`, `tar`, `jq`, a C compiler (`cc`), [rustup](https://rustup.rs), and Chrome or Chromium for the end-to-end tests.
2. Run `./localPipeline.sh`.
3. Read the last line. `Pipeline passed` means that every step is good. `Pipeline FAILED in step: ...` names the first step that failed; the reason stands above it. The steps after it did not run.

The first run needs the internet. rustup installs the Rust version from `rust-toolchain.toml`, Cargo fetches the crates from `Cargo.lock`, and the script fetches the missing checking tools into `.pipeline-tools`. It compares each download with a SHA-256 checksum. A tool in the right version on your `PATH` is used as it is. Downloads work on Linux x86_64; elsewhere, install the tools yourself.

To remove the fetched tools, delete the folder `.pipeline-tools`.

| Setting | Effect |
|---|---|
| `PIPELINE_PART="lint test"` | Runs only these parts. Names are in the next table. |
| `PIPELINE_INSTALL=0` | Installs and fetches no tools. The script fails if one is missing. |

## What each part checks

| Part | Step | Fails when |
|---|---|---|
| all | Tool check | A tool is missing or has another version than the pinned one |
| `lint` | No Python or JavaScript (REQ-016) | The repository holds such a file, a script that starts Python or Node, or a `package.json` or `pyproject.toml` |
| `lint` | SPDX headers | A Rust, shell, HTML, CSS or YAML file does not name its license in the first five lines |
| `lint` | shellcheck, actionlint, ryl, rumdl | A shell script, workflow, YAML file or Markdown file has a finding |
| `lint` | cargo fmt, clippy | The format differs, or clippy warns; for the native crates, and for the dashboard on WebAssembly |
| `supply` | cargo-deny | A dependency has a license that is not in `deny.toml`, a known security problem, or another source than crates.io |
| `sbom` | cargo-cyclonedx | The list of all dependencies (SBOM) cannot be written to `target/sbom` |
| `test` | Tests | A unit or integration test fails |
| `test` | Line coverage | Fewer than 99 % of the lines ran in the tests |
| `build` | `cargo xtask build` | The dashboard does not have exactly its four files, or the program reports another version than `Cargo.toml` |
| `build` | Smoke test | The release program cannot write demo data, or its server does not return the four files and `/api/info`, or it accepts a foreign `Host` header (REQ-015) |
| `e2e` | End-to-end tests | A user journey in a real browser fails. The step says `SKIPPED` as long as `crates/scsc-e2e` does not exist |

Every Cargo step uses `--locked`: an outdated `Cargo.lock` is an error.

Tests never use the internet. Tests that need it are marked `#[ignore]` and run only by hand:

```sh
cargo test --package scsc -- --ignored
```

This does a real speed check and transfers data. There are no mutation tests ([D-009](decisions.md)).

## Line coverage

The script divides the executed lines by the lines that can be executed, without rounding: 9899 of 10000 lines fail. It lists each line that did not run. The minimum and all exceptions stand together at the top of `localPipeline.sh`:

| Not counted | Reason |
|---|---|
| `crates/scsc-web/src/ui/` | Drawing and events. This code runs only in a browser; the end-to-end tests cover it ([D-010](decisions.md)). All other modules of `scsc-web` are pure and count. |
| `xtask` | Build steps, not part of the program. The `build` part runs them for real. |
| Tests: modules behind `#[cfg(test)]` and `tests` folders | Tests are not production code. Counting them would make the result look better than it is. |
| `crates/scsc/build.rs` | Runs while building, where coverage cannot be measured. The smoke test compares the files that it embeds. |

Put calculations of the dashboard next to `ui`, not into it, so that they count.

## CI

`.github/workflows/ci.yml` runs on every push to a branch and on every pull request, with four jobs side by side: `lint`, `dependencies` (`supply` and `sbom`), `test`, and `build` (`build` and `e2e`). It needs no secrets.

## Release

1. Set the version in the root `Cargo.toml`, run `./localPipeline.sh`, commit, and wait until CI is green on `main`.
2. Tag that commit `v<version>` and push the tag. This starts `.github/workflows/release.yml`.
3. Open the release page. The release is complete when it lists two programs (`.tar.gz`), three SBOM files (`.cdx.json`), `CHANGELOG.md` and `SHA256SUMS`.

The workflow stops at once if the tag differs from the version in `Cargo.toml`. It publishes only after all CI jobs passed on the tagged commit and both programs passed the smoke test on their own kind of processor. The programs are built on Ubuntu 22.04 and need glibc 2.35 or newer. The changelog comes from the Conventional Commits since the version tag before.

To check a download, put it next to `SHA256SUMS` and run `sha256sum --check --ignore-missing SHA256SUMS`. It prints `OK`.

To see the changelog of a local tag: `.github/scripts/release.sh changelog v<version>`.

## Versions

| What | Where it is pinned |
|---|---|
| Rust | `rust-toolchain.toml` |
| Crates | `Cargo.lock` |
| Checking tools, with checksums | `check_tools` in `localPipeline.sh` |
| Actions, as full commit IDs | `.github/workflows/` |

Rust 1.101.0 came out on 2026-12-24, two days before the pipeline was written. The project stays on 1.100.1 until the full pipeline has passed with 1.101.0.
