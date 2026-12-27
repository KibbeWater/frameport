#!/usr/bin/env bash
# Publishes dist/release as the GitHub release of an existing tag.
#
#   packaging/publish.sh v1.2.3
#
# Needs GH_TOKEN, GITHUB_REPOSITORY and GITHUB_SHA. It can run again after a
# failure. A draft is completed. A published release is never changed: it has
# to hold exactly these files, or this fails.
set -euo pipefail

cd "$(dirname "$0")/.."
tag=$1
version=${tag#v}
repo=$GITHUB_REPOSITORY
fail() { echo "$1" >&2 && exit 1; }

# The tag may have moved since the build started.
object=$(gh api "repos/$repo/git/ref/tags/$tag" --jq '.object.type + " " + .object.sha')
if [ "${object% *}" = tag ]; then
    object=$(gh api "repos/$repo/git/tags/${object#* }" --jq '.object.type + " " + .object.sha')
fi
[ "$object" = "commit $GITHUB_SHA" ] || fail "$tag does not point to the commit that was built."

(cd dist/release && sha256sum --check --quiet --strict SHA256SUMS)
wanted=$(cd dist/release && sha256sum -- * | awk '{print $2 " sha256:" $1}' | LC_ALL=C sort)

# Drafts are only in the list, not at the address of their tag.
find_release() {
    gh api --paginate "repos/$repo/releases?per_page=100" --jq ".[] | select(.tag_name == \"$tag\")" | jq -s .
}
assets() {
    jq -r '.[0].assets[] | select(.state == "uploaded") | .name + " " + .digest' <<<"$1" | LC_ALL=C sort
}

release=$(find_release)
[ "$(jq length <<<"$release")" -le 1 ] || fail "There are several releases for $tag. Delete the wrong drafts."
if [ "$(jq length <<<"$release")" -eq 0 ]; then
    kind=()
    [ "$version" = "${version%%-*}" ] || kind=(--prerelease)
    gh release create "$tag" --repo "$repo" --draft --verify-tag --title "Frameport $version" \
        --notes-file dist/notes.md ${kind[@]+"${kind[@]}"}
    # The list can lag behind for a moment.
    for _ in $(seq 30); do
        release=$(find_release)
        [ "$(jq length <<<"$release")" -eq 0 ] || break
        sleep 2
    done
    [ "$(jq length <<<"$release")" -eq 1 ] || fail "The new draft did not appear. Run this again."
fi

if [ "$(jq -r '.[0].draft' <<<"$release")" = true ]; then
    # Files of an earlier attempt may differ or be incomplete.
    while read -r name; do
        gh release delete-asset "$tag" "$name" --repo "$repo" --yes
    done < <(jq -r --arg wanted "$wanted" '($wanted | split("\n")) as $w | .[0].assets[]
        | select(.state != "uploaded" or (.name + " " + (.digest // "") | IN($w[]) | not)) | .name' <<<"$release")
    present=$(assets "$(find_release)")
    while read -r line; do
        grep -qxF -- "$line" <<<"$present" || gh release upload "$tag" "dist/release/${line% *}" --repo "$repo"
    done <<<"$wanted"
    for _ in $(seq 30); do
        present=$(assets "$(find_release)")
        [ "$present" != "$wanted" ] || break
        sleep 2
    done
    [ "$present" = "$wanted" ] || fail "The draft does not hold the expected files."

    # The front page shows the highest stable version, not the last one built.
    latest=false
    if [ "$version" = "${version%%-*}" ]; then
        highest=$(gh api --paginate "repos/$repo/releases?per_page=100" \
            --jq '.[] | select(.draft or .prerelease | not) | .tag_name' | { cat && echo "$tag"; } | sort -V | tail -n 1)
        [ "$highest" != "$tag" ] || latest=true
    fi
    gh release edit "$tag" --repo "$repo" --draft=false --latest="$latest"
else
    [ "$(assets "$release")" = "$wanted" ] ||
        fail "$tag is already published with other files. Fix it with a new version."
    echo "$tag is already published with these files."
fi

# As a user, without the token.
downloads=$(mktemp -d)
trap 'rm -rf "$downloads"' EXIT
while read -r line; do
    curl --fail --silent --show-error --location --proto '=https' --retry 8 --retry-all-errors \
        --output "$downloads/${line% *}" "https://github.com/$repo/releases/download/$tag/${line% *}"
done <<<"$wanted"
(cd "$downloads" && sha256sum --check --quiet --strict SHA256SUMS)
echo "$tag is public and its downloads are correct."
