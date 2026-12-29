#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Runs every check of the project and stops at the first failure. CI calls the same script.
# See docs/testing.md.
#
#   ./localPipeline.sh                             everything
#   PIPELINE_PART="lint test" ./localPipeline.sh   only these parts: lint supply sbom unit test build e2e
#   PIPELINE_INSTALL=0 ./localPipeline.sh          download no tools, fail if one is missing

set -Eeuo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")"

readonly ALL_PARTS="lint supply sbom unit test build e2e"
readonly TOOLS_DIR=$PWD/.pipeline-tools
readonly WEB_TARGET=wasm32-unknown-unknown
readonly RELEASE_TARGETS=(x86_64-unknown-linux-gnu aarch64-unknown-linux-gnu)
readonly DASHBOARD_FILES=(index.html style.css scsc_web.js scsc_web_bg.wasm)
readonly SCSC=target/release/scsc
# In the order of "LC_ALL=C sort".
readonly ARCHIVE_FILES=(LICENSE README.md RUST-LIBRARY-LICENSES.html THIRD-PARTY-LICENSES.txt scsc scsc.service)

# Line and branch coverage: the smallest share of each in percent, and all that is left out (D-010).
readonly COVERAGE_MIN=99
# Build steps. They are not part of the program, and the build part runs them for real.
readonly COVERAGE_EXCLUDED_CRATES=(xtask)
# Browser glue: drawing and events. It runs only in a browser, so the end-to-end tests cover it.
# All other modules of scsc-web are pure and count.
readonly COVERAGE_GLUE='crates/scsc-web/src/ui/*.rs'
# Tests are left out as well: files, modules, functions and impl blocks behind #[cfg(test)], see
# test_code.

parts=${PIPELINE_PART:-$ALL_PARTS}
parts=${parts//,/ }
install=${PIPELINE_INSTALL:-1}
current_step="start"
workdir=""
server_pid=""

die() {
    printf 'error: %s\n' "$*" >&2
    exit 1
}

step() {
    current_step=$1
    printf '\n==> %s\n' "$current_step"
}

has_part() {
    [[ " $parts " == *" $1 "* ]]
}

# --- Cleaning up ---

is_our_server() {
    # The pids 0, 1 and -1 reach foreign processes. The job list holds only children of this shell.
    [[ $server_pid =~ ^[0-9]+$ ]] && ((server_pid > 1)) && grep -qx "$server_pid" <<<"$(jobs -pr)"
}

stop_server() {
    if is_our_server; then
        kill "$server_pid" || true
        for _ in {1..50}; do
            is_our_server || break
            sleep 0.1
        done
        if is_our_server; then
            kill -KILL "$server_pid" || true
        fi
        wait "$server_pid" 2>/dev/null || true
    fi
    server_pid=""
}

finish() {
    local status=$?
    trap - EXIT
    stop_server
    if [[ -n $workdir ]]; then
        rm -rf -- "$workdir"
    fi
    if ((status == 0)); then
        printf '\nPipeline passed: %s\n' "$parts"
    else
        printf '\nPipeline FAILED in step: %s\n' "$current_step" >&2
    fi
    exit "$status"
}

# --- Tools ---

need_command() {
    command -v "$1" >/dev/null || die "$1 is missing; please install it"
}

# Prints the version text of a pinned tool, or nothing if it is missing.
tool_version() {
    command -v "$1" >/dev/null || return 0
    case $1 in
        actionlint) actionlint -version ;;
        cargo-llvm-cov) cargo-llvm-cov llvm-cov --version ;;
        cargo-cyclonedx) cargo-cyclonedx cyclonedx --version ;;
        *) "$1" --version ;;
    esac
}

has_version() {
    local text
    hash -r
    text=$(tool_version "$1") || return 1
    grep -qwF -- "$2" <<<"$text"
}

# need_tool <name> <version> <sha256> <url>: takes the exact version from the PATH, or
# downloads the program of the project's own release page into .pipeline-tools.
need_tool() {
    local name=$1 version=$2 sha256=$3 url=$4
    if has_version "$name" "$version"; then
        return
    fi
    [[ $install == 1 ]] || die "$name $version is missing, and PIPELINE_INSTALL is $install"
    [[ $(uname -sm) == "Linux x86_64" ]] || die "$name $version is missing; please install it by hand"
    printf 'Fetching %s %s\n' "$name" "$version"
    local box=$workdir/$name
    mkdir -p "$box/content" "$TOOLS_DIR"
    curl --proto '=https' --proto-redir '=https' --fail --silent --show-error --location \
        --retry 3 --output "$box/archive" "$url"
    printf '%s  %s\n' "$sha256" "$box/archive" | sha256sum --check --quiet
    tar -xf "$box/archive" -C "$box/content"
    local program
    program=$(find "$box/content" -type f -name "$name" -print -quit)
    [[ -n $program ]] || die "the archive of $name does not hold the program"
    install -m 755 "$program" "$TOOLS_DIR/$name"
    has_version "$name" "$version" || die "$name does not report version $version"
}

need_rust() {
    need_command rustup
    if [[ $install == 1 ]]; then
        # Without a name this installs what rust-toolchain.toml asks for.
        rustup toolchain install --no-self-update
    else
        export RUSTUP_AUTO_INSTALL=0
    fi
    local wanted found
    wanted=$(sed -n 's/^channel = "\(.*\)"$/\1/p' rust-toolchain.toml)
    found=$(rustc --version | cut -d ' ' -f 2)
    [[ -n $wanted && $found == "$wanted" ]] || die "Rust $wanted is needed, but $found is active"
    grep -qxF "rust-version = \"${wanted%.*}\"" Cargo.toml ||
        die "rust-version in Cargo.toml does not fit Rust $wanted in rust-toolchain.toml"
    [[ -d $(rustc --print target-libdir --target "$WEB_TARGET") ]] ||
        die "the Rust target $WEB_TARGET is missing"
    printf 'Rust %s with %s\n' "$found" "$WEB_TARGET"
}

check_tools() {
    step "tool check"
    local name github=https://github.com
    for name in git curl tar sha256sum cc; do
        need_command "$name"
    done
    need_rust
    if has_part lint; then
        need_tool shellcheck 0.12.0 \
            11b3672390576d2dc9d7172d52d51a90f917100b07e0f840a1a96bcc6bc9294e \
            $github/koalaman/shellcheck/releases/download/v0.12.0/shellcheck-v0.12.0.linux.x86_64.tar.gz
        need_tool actionlint 1.7.12 \
            8aca8db96f1b94770f1b0d72b6dddcb1ebb8123cb3712530b08cc387b349a3d8 \
            $github/rhysd/actionlint/releases/download/v1.7.12/actionlint_1.7.12_linux_amd64.tar.gz
        need_tool rumdl 0.4.4 \
            790ee6380c6dc5488f66eb8bfdcf0148132641cd797db89f2b7ad75a950f88c0 \
            $github/rvben/rumdl/releases/download/v0.4.4/rumdl-v0.4.4-x86_64-unknown-linux-musl.tar.gz
        need_tool ryl 0.31.0 \
            4634fe2b986b3b22f39e5cc4f5f2c5e00bb2af4c4861aa0c0a5c721da51149f0 \
            $github/owenlamont/ryl/releases/download/v0.31.0/ryl-x86_64-unknown-linux-musl.tar.gz
    fi
    if has_part supply; then
        need_tool cargo-deny 0.22.3 \
            f035cdae94653ba549241b4ef9e442b35649e9f7f5c1ee462381571763a9ff8c \
            $github/EmbarkStudios/cargo-deny/releases/download/0.22.3/cargo-deny-0.22.3-x86_64-unknown-linux-musl.tar.gz
    fi
    if has_part sbom; then
        need_command jq
        need_tool cargo-cyclonedx 0.5.10 \
            528be9dd99ae522c3ee14fb881fd0cbf51767e8f12b74248f437e6a66b1a3c1b \
            $github/CycloneDX/cyclonedx-rust-cargo/releases/download/cargo-cyclonedx-0.5.10/cargo-cyclonedx-x86_64-unknown-linux-musl.tar.xz
    fi
    if has_part test; then
        need_tool cargo-llvm-cov 0.9.4 \
            bbb821cd0a04d712d80a667724b86139373fdf534e51cdbf158ece6d90613267 \
            $github/taiki-e/cargo-llvm-cov/releases/download/v0.9.4/cargo-llvm-cov-x86_64-unknown-linux-musl.tar.gz
    fi
}

# --- Lint ---

# All files of the project that match, also new ones that are not committed yet; NUL between them.
project_files() {
    local file
    git ls-files -z --cached --others --exclude-standard -- "$@" |
        while IFS= read -r -d '' file; do
            if [[ -f $file ]]; then
                printf '%s\0' "$file"
            fi
        done
}

# lint_files <pattern> <command...>: runs the command once with all files that match.
lint_files() {
    local pattern=$1 files
    shift
    mapfile -d '' -t files < <(project_files "$pattern")
    ((${#files[@]} > 0)) || die "no file matches $pattern"
    "$@" "${files[@]}"
}

check_rust_only() {
    local file line found=0
    while IFS= read -r -d '' file; do
        printf 'not allowed: %s\n' "$file" >&2
        found=1
    done < <(project_files ':(icase)*.py' ':(icase)*.py[iwx]' ':(icase)*.ipynb' \
        ':(icase)*.[cm]js' ':(icase)*.js' ':(icase)*.jsx' ':(icase)*.[cm]ts' ':(icase)*.ts' \
        ':(icase)*.tsx' ':(glob)**/package.json' ':(glob)**/pyproject.toml')
    while IFS= read -r -d '' file; do
        line=""
        IFS= read -r line < <(head -c 200 -- "$file" | tr -d '\0') || true
        if [[ $line =~ ^\#!.*(python|node|deno|bun) ]]; then
            printf 'not allowed: %s starts with %s\n' "$file" "$line" >&2
            found=1
        fi
    done < <(project_files)
    ((found == 0)) || die "all code is written in Rust (REQ-016)"
}

check_spdx() {
    local file missing=0
    while IFS= read -r -d '' file; do
        if ! grep -qF 'SPDX-License-Identifier: GPL-3.0-or-later' < <(head -n 5 -- "$file"); then
            printf 'no SPDX header: %s\n' "$file" >&2
            missing=1
        fi
    done < <(project_files '*.rs' '*.sh' '*.html' '*.css' '*.yml' '*.yaml' '*.service')
    ((missing == 0)) || die "each source file starts with SPDX-License-Identifier: GPL-3.0-or-later"
}

run_lint() {
    step "no Python or JavaScript (REQ-016)"
    check_rust_only
    step "SPDX headers"
    check_spdx
    step "shell scripts (shellcheck)"
    lint_files '*.sh' shellcheck
    step "workflows (actionlint)"
    lint_files '.github/workflows/*.yml' actionlint
    step "YAML (ryl)"
    RYL_NO_CACHE=1 lint_files '*.y*ml' ryl check
    step "Markdown (rumdl)"
    lint_files '*.md' rumdl check
    step "cargo fmt"
    cargo fmt --all --check
    step "clippy, native"
    cargo clippy --locked --workspace --exclude scsc-web --all-targets -- -D warnings
    step "clippy, scsc-web for the browser"
    cargo clippy --locked --package scsc-web --target "$WEB_TARGET" --all-targets -- -D warnings
}

# --- Dependencies ---

run_supply() {
    step "licenses and advisories (cargo-deny)"
    cargo-deny --locked check
}

# write_sbom <crate> <target> <file>
write_sbom() {
    # The tool writes one file next to each Cargo.toml of the workspace, so work on a copy.
    local copy=$workdir/sbom
    rm -rf -- "$copy"
    mkdir -p "$copy" target/sbom
    project_files Cargo.toml Cargo.lock crates xtask | xargs -0 cp --parents -t "$copy"
    (cd "$copy" && cargo-cyclonedx cyclonedx --quiet --format json --spec-version 1.5 \
        --target "$2" --override-filename bom)
    cmp Cargo.lock "$copy/Cargo.lock" || die "Cargo.lock is not up to date"
    jq --exit-status --arg name "$1" \
        '.bomFormat == "CycloneDX" and .metadata.component.name == $name and (.components | length > 0)' \
        "$copy/crates/$1/bom.json" >/dev/null || die "the SBOM of $1 is not complete"
    # The temporary folder says nothing to the reader and differs in each run.
    sed "s|$copy|/scsc|g" "$copy/crates/$1/bom.json" >"target/sbom/$3"
    printf 'target/sbom/%s\n' "$3"
}

run_sbom() {
    step "software bill of materials (cargo-cyclonedx)"
    local target
    rm -rf target/sbom
    for target in "${RELEASE_TARGETS[@]}"; do
        write_sbom scsc "$target" "scsc-$target.cdx.json"
    done
    # The dashboard is inside the program, but it is not a dependency that Cargo knows.
    write_sbom scsc-web "$WEB_TARGET" scsc-dashboard.cdx.json
}

# --- Tests ---

# Prints "file, first line, last line" for all test code. Relies on the layout of rustfmt: a
# module, function or impl block ends with a brace that is indented like its #[cfg(test)]. What
# does not look like that counts as production code, so that nothing is left out by mistake.
test_code() {
    # shellcheck disable=SC2016 # awk, not the shell, reads the dollar signs
    project_files 'crates/*.rs' | xargs -0 awk -v OFS='\t' '
        function module_dir(file) {
            if (file ~ /\/(mod|lib|main)\.rs$/) sub(/\/[^\/]*$/, "", file)
            else sub(/\.rs$/, "", file)
            return file
        }
        FNR == 1 { marked = 0; head = 0; body = 0 }
        body { if ($0 == indent "}" || index($0, indent "} //") == 1) { print FILENAME, start, FNR; body = 0 } next }
        /^ *#\[cfg\(test\)\]$/ { marked = FNR; head = 0; indent = $0; sub(/#.*/, "", indent); next }
        marked && /^ *(#\[|\/\/)/ { next }
        marked && /^(pub(\([a-z]+\))? )?mod [a-z0-9_]+;$/ {
            name = $NF
            sub(/;$/, "", name)
            print module_dir(FILENAME) "/" name ".rs", 1, 1e9
            print module_dir(FILENAME) "/" name "/mod.rs", 1, 1e9
        }
        marked && /^ *(pub(\([a-z]+\))? )?((const |async )*fn |impl[ <]|mod )/ { head = 1; start = marked }
        # The head of a function can take several lines, and its body can be empty.
        head && substr($0, 1, length(indent)) == indent {
            text = substr($0, length(indent) + 1)
            if (!marked && text !~ /^( |[)>{]|where$)/) head = 0
            else if (text ~ /^ /) next
            else if (text ~ /\{$/) { head = 0; body = 1 }
            else if (text ~ /\}$/) { head = 0; print FILENAME, start, FNR }
            else if (text ~ /;$/) head = 0
        }
        { marked = 0 }
    '
}

browser_glue() {
    project_files "$COVERAGE_GLUE" | tr '\0' '\n'
}

# Reads an lcov report and compares whole numbers, so nothing is rounded up to the minimum.
# Also writes the two values for the badges of the README (D-021).
check_coverage() {
    local report=$1 results=target/coverage
    mkdir -p "$results"
    test_code >"$workdir/test_code"
    browser_glue >"$workdir/glue"
    sed 's/^/not counted, browser glue: /' "$workdir/glue"
    awk -F '\t' -v root="$PWD/" -v min="$COVERAGE_MIN" -v results="$results" '
        function is_test(file, line,    n) {
            for (n = 1; n <= ranges[file]; n++)
                if (line >= first[file, n] && line <= last[file, n]) return 1
            return 0
        }
        # Cuts and never rounds up: 98.999 must not look like 99.
        function result(name, hit, all,    share) {
            if (!all) { print "error: the report holds no " name " of the project"; exit 1 }
            printf "%s coverage: %d of %d, minimum %d %%\n", name, hit, all, min
            share = sprintf("%.1f", int(hit * 1000 / all) / 10)
            printf "{\"schemaVersion\":1,\"label\":\"%s coverage\",\"message\":\"%s %%\",\"color\":\"%s\"}\n", \
                name, share, (hit * 100 < all * min ? "red" : "brightgreen") > (results "/" name ".json")
            if (hit * 100 < all * min) { print "error: " name " coverage is too low"; failed = 1 }
        }
        FILENAME == ARGV[1] { n = ++ranges[$1]; first[$1, n] = $2; last[$1, n] = $3; next }
        FILENAME == ARGV[2] { glue[$1] = 1; next }
        /^SF:/ {
            file = substr($0, 4)
            counts = index(file, root) == 1
            file = substr(file, length(root) + 1)
            if (file in glue) counts = 0
            next
        }
        counts && /^DA:/ {
            split(substr($0, 4), part, ",")
            line = part[1] + 0
            if (is_test(file, line)) next
            if (!((file, line) in hits)) { eligible++; hits[file, line] = 0 }
            if (part[2] > 0 && !hits[file, line]) { executed++; hits[file, line] = 1 }
            if (!(file in seen)) { seen[file] = 1; files[++file_count] = file }
            if (line > longest[file]) longest[file] = line
        }
        # The same branch can stand there several times: once for each program that holds it.
        counts && /^BRDA:/ {
            split(substr($0, 6), part, ",")
            if (is_test(file, part[1] + 0)) next
            key = file SUBSEP part[1] SUBSEP part[2] SUBSEP part[3]
            if (!(key in taken)) { branches++; taken[key] = 0; place[branches] = key }
            if (part[4] != "-" && part[4] > 0 && !taken[key]) { taken_count++; taken[key] = 1 }
        }
        END {
            for (n = 1; n <= file_count; n++) {
                file = files[n]
                missed = ""
                for (line = 1; line <= longest[file]; line++)
                    if ((file, line) in hits && !hits[file, line]) missed = missed " " line
                if (missed != "") print "not executed: " file ":" missed
            }
            for (n = 1; n <= branches; n++) {
                if (taken[place[n]]) continue
                split(place[n], part, SUBSEP)
                print "branch not taken: " part[1] ":" part[2] " (" part[4] ")"
            }
            result("line", executed, eligible)
            result("branch", taken_count, branches)
            exit failed
        }
    ' "$workdir/test_code" "$workdir/glue" "$report"
}

run_unit() {
    step "tests"
    cargo test --locked --workspace --exclude scsc-e2e
}

run_coverage() {
    local crate excluded=(--exclude scsc-e2e)
    step "line and branch coverage"
    for crate in "${COVERAGE_EXCLUDED_CRATES[@]}"; do
        excluded+=(--exclude "$crate")
    done
    # Stable Rust cannot count branches yet. This variable allows it in the pinned version, and
    # only for this measurement: tests and releases are built without it (D-021).
    RUSTC_BOOTSTRAP=1 cargo llvm-cov --branch --locked --workspace "${excluded[@]}" \
        --lcov --output-path "$workdir/lcov.info"
    check_coverage "$workdir/lcov.info"
}

# --- Program ---

project_version() {
    awk -F '"' '/^\[/ { here = $0 == "[workspace.package]" } here && /^version = / { print $2 }' Cargo.toml
}

run_build() {
    step "build (cargo xtask build)"
    local name found
    cargo run --locked --quiet --package xtask -- build
    for name in "${DASHBOARD_FILES[@]}"; do
        [[ -s web/dist/$name ]] || die "the build did not write web/dist/$name"
    done
    [[ $(find web/dist -type f | wc -l) == "${#DASHBOARD_FILES[@]}" ]] ||
        die "web/dist holds more than the four files"
    found=$("$SCSC" --version)
    [[ $found == "scsc $(project_version)" ]] || die "the program reports '$found', not the version in Cargo.toml"
    printf '%s\n' "$found"
}

free_port() {
    local port
    for _ in {1..50}; do
        port=$((RANDOM % 20000 + 20000))
        if ! (: <"/dev/tcp/127.0.0.1/$port") 2>/dev/null; then
            printf '%s\n' "$port"
            return
        fi
    done
    die "no free port found"
}

fetch() {
    curl --noproxy '*' --silent --show-error --max-time 10 "$@"
}

wait_for_server() {
    for _ in {1..100}; do
        is_our_server || die "the server ended: $(<"$workdir/server.log")"
        if fetch --fail --output /dev/null "$1/api/info" 2>/dev/null; then
            return
        fi
        sleep 0.1
    done
    die "the server did not answer within 10 seconds: $(<"$workdir/server.log")"
}

run_smoke() {
    step "smoke test of the release program"
    local db=$workdir/demo.db answer=$workdir/answer port url name status
    [[ -x $SCSC ]] || die "$SCSC is missing"
    "$SCSC" demo "$db"
    port=$(free_port)
    url=http://127.0.0.1:$port
    "$SCSC" --db "$db" serve --port "$port" >"$workdir/server.log" 2>&1 &
    server_pid=$!
    wait_for_server "$url"

    fetch --fail --output "$answer" "$url/"
    cmp "$answer" web/dist/index.html
    for name in "${DASHBOARD_FILES[@]:1}"; do
        fetch --fail --output "$answer" "$url/$name"
        cmp "$answer" "web/dist/$name"
    done
    fetch --fail --output "$answer" "$url/api/info"
    grep -qF "\"version\":\"$(project_version)\"" "$answer" || die "/api/info: wrong version"
    grep -qE '"measurement_count":[1-9]' "$answer" || die "/api/info: no checks in the demo data"
    status=$(fetch --output /dev/null --write-out '%{http_code}' --header 'Host: example.com' "$url/api/info")
    [[ $status == 4?? ]] || die "a foreign Host header got status $status (REQ-015)"
    stop_server
    printf 'The dashboard and /api/info answer; a foreign Host header is refused.\n'
}

run_archive() {
    step "license texts (cargo xtask licenses)"
    cargo run --locked --quiet --package xtask -- licenses
    step "release archive"
    local box=$workdir/archive target name files text
    target=$(rustc --print host-tuple)
    name=scsc-$(project_version)-$target
    .github/scripts/release.sh package "$target" "$box"
    tar -xzf "$box/$name.tar.gz" -C "$box"
    files=$(cd "$box/$name" && find . -type f -size +0 -printf '%P\n' | LC_ALL=C sort)
    [[ $files == "$(printf '%s\n' "${ARCHIVE_FILES[@]}")" ]] ||
        die "the archive holds other files than expected: $files"
    # One from the program, one from the dashboard, and the note of SQLite.
    for text in 'Used by: .*rusqlite ' 'Used by: .*wasm-bindgen ' 'The author disclaims copyright'; do
        grep -q -- "$text" "$box/$name/THIRD-PARTY-LICENSES.txt" || die "no license text for: $text"
    done
    "$box/$name/scsc" --version
}

run_e2e() {
    step "end-to-end tests"
    cargo test --locked --package scsc-e2e
}

# --- Order ---

trap finish EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

check_parts() {
    local part
    [[ -n ${parts// /} ]] || die "PIPELINE_PART is empty"
    for part in $parts; do
        [[ " $ALL_PARTS " == *" $part "* ]] || die "unknown part '$part'; known: $ALL_PARTS"
    done
}

check_parts
workdir=$(mktemp -d)
PATH=$TOOLS_DIR:$PATH
check_tools
if has_part lint; then run_lint; fi
if has_part supply; then run_supply; fi
if has_part sbom; then run_sbom; fi
# "test" is "unit" plus the coverage, so "unit test" does not run "unit" twice.
if has_part unit || has_part test; then run_unit; fi
if has_part test; then run_coverage; fi
if has_part build || has_part e2e; then run_build; fi
if has_part build; then
    run_smoke
    run_archive
fi
if has_part e2e; then run_e2e; fi
