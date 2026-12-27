#!/usr/bin/env bash
# Prints which CI jobs have something to check, as `name=true|false` lines.
# On main it compares with the last commit that passed, so work whose run was
# cancelled by a newer push is still checked. Without a base it checks all.
#
# Environment: GH_TOKEN, GITHUB_REPOSITORY, EVENT, PR_BASE, PACKAGE
set -euo pipefail

base=
if [ "$EVENT" = pull_request ]; then
    base=$PR_BASE
elif [ "$EVENT" = push ]; then
    base=$(gh run list --repo "$GITHUB_REPOSITORY" --workflow ci.yml --branch main --event push \
        --status success --limit 1 --json headSha --jq '.[0].headSha // ""')
fi
if [ -n "$base" ] && git merge-base --is-ancestor "$base" HEAD 2>/dev/null; then
    files=$(git diff --name-only "$base" HEAD)
elif [ "$EVENT" = pull_request ]; then
    files=$(git diff --name-only "$(git merge-base "$base" HEAD)" HEAD)
else
    files=
    all=true
fi

changed() {
    if [ "${all:-false}" = true ] || grep -qE "$1" <<<"$files"; then echo true; else echo false; fi
}

shared='^\.github/(workflows/ci\.yml|actions/)|^packaging/ci-plan\.sh'
rust='^(crates|apps|xtask|schemas|skills|examples|\.cargo)/|^Cargo\.|^rust-toolchain|^docs/command-reference|^packaging/smoke'
echo "rust=$(changed "$shared|$rust")"
echo "python=$(changed "$shared|^python/")"
echo "bridge=$(changed "$shared|^bridge/")"
echo "tools=$(changed "$shared|^packaging/(tool|tests|publish)|^crates/(core|update)/")"
# Two release builds, the slowest jobs. Ordinary code changes do not need them.
if [ "$EVENT" = workflow_dispatch ]; then
    echo "package=${PACKAGE:-false}"
else
    files=$(grep -vE '^packaging/(tool|tests|notes|updates)/|^packaging/(ci-plan|publish|feed|new-root|setup-github|collect|sbom)\.sh$' <<<"$files" || true)
    all=false
    echo "package=$(changed '^packaging/')"
fi
