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
| `lint` | SPDX headers | A Rust, shell, HTML, CSS or YAML file or a systemd unit does not name its license in the first five lines |
| `lint` | shellcheck, actionlint, ryl, rumdl | A shell script, workflow, YAML file or Markdown file has a finding |
| `lint` | cargo fmt, clippy | The format differs, or clippy warns; for the native crates, and for the dashboard on WebAssembly |
| `supply` | cargo-deny | A dependency has a license that is not in `deny.toml`, a known security problem, or another source than crates.io |
| `sbom` | cargo-cyclonedx | The list of all dependencies (SBOM) cannot be written to `target/sbom` |
| `unit`, `test` | Unit and integration tests | A unit or integration test fails. `unit` runs only this step and needs no checking tool; with both parts, the step runs once. |
| `test` | Line and branch coverage | Fewer than 99 % of the lines ran in the tests, or they took fewer than 99 % of the branches |
| `build` | `cargo xtask build` | The dashboard does not have exactly its four files, or the program reports another version than `Cargo.toml` |
| `build` | Smoke test | The release program cannot write demo data, or its server does not return the four files and `/api/info`, or it accepts a foreign `Host` header (REQ-015) |
| `build` | License texts | A crate in the program or the dashboard has no license text and no written exception in `xtask/src/licenses.rs` |
| `build` | Release archive | The archive does not hold exactly the program, `scsc.service`, `README.md`, `LICENSE` and the two files with the license texts |
| `e2e` | End-to-end tests | A user journey through the release program in a real browser fails |

Every Cargo step uses `--locked`: an outdated `Cargo.lock` is an error.

## Run single tests

```sh
cargo test
```

This runs the tests of the program. It needs neither a browser nor the dashboard. `cargo test --workspace` also runs the end-to-end tests. For these, run `cargo xtask build` first and install Chrome or Chromium; without them the tests fail and say what is missing.

| Setting | Effect on the end-to-end tests |
|---|---|
| `CHROME=/path/to/browser` | Uses this browser, not the first known one that starts |
| `SCSC_BIN=/path/to/scsc` | Tests this program, not `target/release/scsc` |

To take the pictures in `docs/img` again after a change of the dashboard:

```sh
cargo xtask build
cargo run --package scsc-e2e --example screenshots
```

The test of a read-only mount, `a_database_on_a_read_only_mount_can_be_read`, needs user namespaces. Where the system forbids them, it passes without a check and prints a line that starts with "skipped". To see it, run `cargo test --package scsc --test cli read_only_mount`.

Tests never use the internet. Tests that need it are marked `#[ignore]` and run only by hand:

```sh
cargo test --package scsc -- --ignored
```

This does a real speed check and transfers data. There are no mutation tests ([D-009](decisions.md)).

## Line and branch coverage

The script divides the executed lines by the lines that can be executed, without rounding: 9899 of 10000 lines fail. It lists each line that did not run. The same rule holds for branches: each condition must have been true in one test and false in another. The script lists the line of each branch that no test took. Stable Rust cannot count branches yet, so the script sets `RUSTC_BOOTSTRAP=1` for this measurement alone ([D-021](decisions.md)). The minimum and the exceptions stand together at the top of `localPipeline.sh`. The one for `build.rs` stands only in this table:

| Not counted | Reason |
|---|---|
| `crates/scsc-web/src/ui/` | Drawing and events. This code runs only in a browser; the end-to-end tests cover it ([D-010](decisions.md)). All other modules of `scsc-web` are pure and count. |
| `xtask` | Build steps, not part of the program. The `build` part runs them for real. |
| Tests: modules, functions and `impl` blocks behind `#[cfg(test)]`, and `tests` folders | Tests are not production code. Counting them would make the result look better than it is. |
| `crates/scsc/build.rs` | Runs while building, where coverage cannot be measured. The smoke test compares the files that it embeds. |

Put calculations of the dashboard next to `ui`, not into it, so that they count.

## CI

`.github/workflows/ci.yml` runs on every push to a branch and on every pull request, with four jobs side by side: `lint`, `dependencies` (`supply` and `sbom`), `test`, and `build` (`build` and `e2e`). It needs no secrets.

On `main`, on branches that start with `wip/v` and on pull requests to `main`, it also runs `.github/workflows/program.yml`. On x86_64 and on aarch64, this runs the unit and integration tests (`unit`), builds the program, runs the smoke test (`build`) and packs the program. The release uses the same file, so a failure on one of the two shows up before the tag. The archives of such a run stay on its page for 7 days; CI never publishes them.

The end-to-end tests run only on x86_64. They test the dashboard in a browser, and the dashboard is WebAssembly: it is compiled for the browser, not for the processor of the program. What depends on the processor is the program, and on aarch64 the unit and integration tests and the smoke test check it. The smoke test also checks that the program delivers the files of the dashboard and answers `/api/info`.

After a green run on `main`, `.github/workflows/badges.yml` writes the measured coverage to the branch `badges`. The README shows the values from there. Nobody edits this branch by hand.

## Release

1. Set the version in the root `Cargo.toml`, run `./localPipeline.sh`, commit, and wait until CI is green on `main`, with both `program` jobs.
2. Ask the owner for the release and wait for the yes. Without it, set no tag.
3. Tag that commit `v<version>` and push the tag. This starts `.github/workflows/release.yml`.
4. Open the release page. The release is complete when it lists two programs (`.tar.gz`), three SBOM files (`.cdx.json`), `CHANGELOG.md` and `SHA256SUMS`.

The workflow stops at once if the tag differs from the version in `Cargo.toml`, or if the tagged commit is not on `main`. It publishes only after all CI jobs passed on the tagged commit, and after the unit and integration tests and the smoke test passed on both kinds of processor. The programs are built on Ubuntu 22.04 and need glibc 2.35 or newer. The changelog comes from the Conventional Commits since the version tag before.

Each archive holds the program, `scsc.service`, `README.md`, `LICENSE`, `THIRD-PARTY-LICENSES.txt` with the license texts of all crates in the program and the dashboard, and `RUST-LIBRARY-LICENSES.html` for the standard library of Rust. `cargo xtask licenses` writes the last two into `target/licenses`.

If a job fails for a reason outside the project, such as a lost connection, use "Re-run failed jobs" on the page of the run. If the last job already created a release, delete that release first, but keep the tag.

GitHub removes the Ubuntu 22.04 runners on 2027-04-17, and switches them off for some hours on 2027-03-23, 03-30, 04-06 and 04-13. Before that, change the runners in `.github/workflows/program.yml` to `ubuntu-24.04` and `ubuntu-24.04-arm`. The programs then need glibc 2.39; correct the README as well.

To check a download, put it next to `SHA256SUMS` and run `sha256sum --check --ignore-missing SHA256SUMS`. It prints `OK`.

To see the changelog of a local tag: `.github/scripts/release.sh changelog v<version>`.

## Versions

| What | Where it is pinned |
|---|---|
| Rust | `rust-toolchain.toml`; `rust-version` in `Cargo.toml` must fit, and `localPipeline.sh` compares them |
| Crates | `Cargo.lock` |
| Checking tools, with checksums | `check_tools` in `localPipeline.sh` |
| Actions, as full commit IDs | `.github/workflows/` |
