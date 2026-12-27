#!/usr/bin/env bash
# Changes the signed update feed on the `update-feed` branch.
#
#   packaging/feed.sh release   offers the version in dist/release
#   packaging/feed.sh refresh   signs the short-lived metadata again
#   packaging/feed.sh expiry    fails if a person has to renew something soon
#
# Needs GITHUB_REPOSITORY. The first two also need push access and
# TUF_ONLINE_KEY, a private key in base64. `release` also needs
# TUF_TARGETS_KEY. `refresh` uses it if it is set.
# Writes `advanced=true` or `advanced=false` to GITHUB_OUTPUT.
set -euo pipefail

cd "$(dirname "$0")/.."
root=$PWD
branch=update-feed
remote=${FEED_REMOTE:-https://github.com/$GITHUB_REPOSITORY.git}
# shellcheck source=packaging/release.env
. packaging/release.env

heads=$(git ls-remote --heads "$remote" "$branch")
if [ "$1" != release ] && [ -z "$heads" ]; then
    echo "Nothing has been released yet."
    exit 0
fi

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
tool() {
    cargo run --quiet --locked --manifest-path "$root/packaging/tool/Cargo.toml" -- feed "$@"
}
if [ "$1" = expiry ]; then
    git clone --quiet --depth 1 --branch "$branch" "$remote" "$work/feed"
    tool expiry --feed "$work/feed" --root "$FRAMEPORT_UPDATE_ROOT"
    exit
fi

: "${TUF_ONLINE_KEY:?is missing. The feed was not changed}"
[ "$1" != release ] || : "${TUF_TARGETS_KEY:?is missing. The feed was not changed}"
umask 077
base64 --decode <<<"$TUF_ONLINE_KEY" >"$work/online.key"
keys=(--online-key "$work/online.key")
if [ -n "${TUF_TARGETS_KEY:-}" ]; then
    base64 --decode <<<"$TUF_TARGETS_KEY" >"$work/targets.key"
    keys+=(--targets-key "$work/targets.key")
fi
umask 022

change() {
    if [ "$1" = refresh ]; then
        tool refresh --feed "$work/feed" --root "$FRAMEPORT_UPDATE_ROOT" "${keys[@]}"
        message="chore(updates): renew metadata"
        return
    fi
    local version payloads=() file name platform
    version=$(packaging/version.sh)
    mkdir -p "$work/payloads"
    for platform in macos:aarch64:macos-arm64.zip windows:x86_64:windows-x64-setup.exe; do
        name=Frameport-$version-${platform##*:}
        file=$(find dist/release -name "*.$name")
        cp "$file" "$work/payloads/$name"
        payloads+=("${platform%:*}:$work/payloads/$name")
    done
    tool release --feed "$work/feed" --root "$FRAMEPORT_UPDATE_ROOT" "${keys[@]}" --version "$version" \
        --notes-url "https://github.com/$GITHUB_REPOSITORY/releases/tag/v$version" "${payloads[@]}"
    message="chore(updates): offer v$version"
}

# Another release or the renewal can be faster. Then sign again on top of it.
for attempt in 1 2 3; do
    rm -rf "$work/feed"
    heads=$(git ls-remote --heads "$remote" "$branch")
    if [ -n "$heads" ]; then
        git clone --quiet --depth 1 --branch "$branch" "$remote" "$work/feed"
    else
        git init --quiet --initial-branch "$branch" "$work/feed"
        git -C "$work/feed" remote add origin "$remote"
    fi
    change "$1"
    if [ -z "$(git -C "$work/feed" status --porcelain)" ]; then
        echo "The channel already has this version or a newer one."
        echo "advanced=false" >>"${GITHUB_OUTPUT:-/dev/null}"
        exit 0
    fi
    git -C "$work/feed" add --all
    git -C "$work/feed" -c user.name='github-actions[bot]' \
        -c user.email='41898282+github-actions[bot]@users.noreply.github.com' \
        commit --quiet --message "$message"
    if git -C "$work/feed" push --quiet origin "HEAD:$branch"; then
        echo "advanced=true" >>"${GITHUB_OUTPUT:-/dev/null}"
        echo "The feed was changed."
        exit 0
    fi
    echo "The feed changed in the meantime (attempt $attempt)."
done
echo "The feed could not be changed." >&2
exit 1
