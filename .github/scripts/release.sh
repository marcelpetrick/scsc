#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# The steps of a release that need more than one line. Used by release.yml and
# program.yml in .github/workflows.
#
#   release.sh check-tag <tag>          fails unless the tag is v<version in Cargo.toml>
#   release.sh check-main <commit>      fails unless the commit is on origin/main
#   release.sh package <target> <dir>   packs target/release/scsc, scsc.service, README, LICENSE
#                                       and the license texts from "cargo xtask licenses"
#   release.sh changelog <tag>          prints the changes since the version tag before this one

set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/../.."

die() {
    printf 'error: %s\n' "$*" >&2
    exit 1
}

project_version() {
    awk -F '"' '/^\[/ { here = $0 == "[workspace.package]" } here && /^version = / { print $2 }' Cargo.toml
}

check_tag() {
    local tag=$1 version
    version=$(project_version)
    [[ -n $version ]] || die "no version found in Cargo.toml"
    [[ $tag == "v$version" ]] || die "the tag is $tag, but Cargo.toml has version $version"
    printf 'Tag %s fits Cargo.toml\n' "$tag"
}

check_main() {
    local commit=$1 main=refs/remotes/origin/main
    git rev-parse --quiet --verify "$commit^{commit}" >/dev/null || die "there is no commit $commit"
    git rev-parse --quiet --verify "$main^{commit}" >/dev/null || die "origin/main is missing; fetch the whole history"
    git merge-base --is-ancestor "$commit" "$main" || die "the commit $commit is not on origin/main"
    printf 'The commit %s is on origin/main\n' "$commit"
}

package() {
    local target=$1 out=$2 name box time file
    local files=(README.md LICENSE packaging/scsc.service target/licenses/{THIRD-PARTY-LICENSES.txt,RUST-LIBRARY-LICENSES.html})
    for file in target/release/scsc "${files[@]}"; do
        [[ -s $file ]] || die "$file is missing"
    done
    name=scsc-$(project_version)-$target
    box=$(mktemp -d)
    # shellcheck disable=SC2064 # the folder of now, not of the time when the script ends
    trap "rm -rf -- '$box'" EXIT
    mkdir -p "$box/$name" "$out"
    install -m 755 target/release/scsc "$box/$name/scsc"
    install -m 644 "${files[@]}" "$box/$name/"
    # Same commit, same archive: fixed order, owner and time.
    time=$(git log -1 --format=%ct)
    tar -C "$box" --sort=name --owner=0 --group=0 --numeric-owner --mtime="@$time" -cf - "$name" |
        gzip -n -9 >"$out/$name.tar.gz"
    printf '%s\n' "$out/$name.tar.gz"
}

# Prints the version tag before the given one, or nothing for the first release.
previous_tag() {
    git rev-parse --quiet --verify "$1^" >/dev/null || return 0
    git describe --tags --abbrev=0 --match 'v[0-9]*' "$1^" 2>/dev/null || true
}

print_section() {
    local title=$1
    shift
    if (($# > 0)); then
        printf '\n## %s\n\n' "$title"
        printf -- '- %s\n' "$@"
    fi
}

changelog() {
    local tag=$1 before range=$1 commit subject line
    local breaking=() features=() fixes=() faster=() others=()
    local pattern='^([a-z]+)(\(([^()]+)\))?(!)?: (.+)$'
    [[ $(git rev-parse --is-shallow-repository) == false ]] || die "the whole history is needed"
    git rev-parse --quiet --verify "$tag^{commit}" >/dev/null || die "there is no tag $tag"
    before=$(previous_tag "$tag")
    if [[ -n $before ]]; then
        range=$before..$tag
    fi
    while IFS= read -r commit; do
        subject=$(git log -1 --format=%s "$commit")
        if [[ $subject =~ $pattern ]]; then
            line="${BASH_REMATCH[5]} ($(git log -1 --format=%h "$commit"))"
            if [[ -n ${BASH_REMATCH[3]} ]]; then
                line="**${BASH_REMATCH[3]}:** $line"
            fi
            if [[ -n ${BASH_REMATCH[4]} ]] ||
                grep -qE '^BREAKING[ -]CHANGE: ' <<<"$(git log -1 --format=%b "$commit")"; then
                breaking+=("$line")
            fi
            case ${BASH_REMATCH[1]} in
                feat) features+=("$line") ;;
                fix) fixes+=("$line") ;;
                perf) faster+=("$line") ;;
                *) others+=("$line") ;;
            esac
        else
            others+=("$subject ($(git log -1 --format=%h "$commit"))")
        fi
    done < <(git rev-list --no-merges "$range")

    printf '# SCSC %s\n' "$tag"
    if [[ -n $before ]]; then
        printf '\nChanges since %s.\n' "$before"
    else
        printf '\nFirst release.\n'
    fi
    print_section "Breaking changes" "${breaking[@]}"
    print_section "New" "${features[@]}"
    print_section "Fixed" "${fixes[@]}"
    print_section "Faster" "${faster[@]}"
    print_section "Other changes" "${others[@]}"
}

usage() {
    die "usage: release.sh check-tag <tag> | check-main <commit> | package <target> <dir> | changelog <tag>"
}

case "${1:-} $#" in
    "check-tag 2") check_tag "$2" ;;
    "check-main 2") check_main "$2" ;;
    "package 3") package "$2" "$3" ;;
    "changelog 2") changelog "$2" ;;
    *) usage ;;
esac
