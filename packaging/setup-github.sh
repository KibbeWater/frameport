#!/usr/bin/env bash
# Prepares the GitHub repository for releases. Safe to run again.
#
#   packaging/setup-github.sh DIR
#
# DIR has the update keys. It is created with new keys if the project has none.
# Needs `gh`, signed in as an owner of the repository. The private keys go from
# DIR to the encrypted secrets of GitHub and are never shown.
set -euo pipefail

[ $# -eq 1 ] || { echo "Usage: packaging/setup-github.sh DIR" >&2 && exit 1; }
root=$(cd "$(dirname "$0")/.." && pwd)
repo=${GITHUB_REPOSITORY:-KibbeWater/frameport}
api() { gh api --silent -H "Accept: application/vnd.github+json" "$@"; }

[ "$(gh api "repos/$repo" --jq .permissions.admin)" = true ] || { echo "gh is not signed in as an owner of $repo." >&2 && exit 1; }
[ -e "$root/packaging/updates/root.json" ] || "$root/packaging/new-root.sh" "$1"
keys=$(cd "$1" && pwd)
cmp -s "$keys/root.json" "$root/packaging/updates/root.json" ||
    { echo "The keys in this folder do not belong to packaging/updates/root.json." >&2 && exit 1; }

# environment NAME REVIEWED PATTERN...   A pattern is TYPE:NAME.
environment() {
    local name=$1 reviewers=null present pattern
    [ "$2" = no ] || reviewers=$(gh api user --jq '[{type: "User", id: .id}]')
    shift 2
    api --method PUT "repos/$repo/environments/$name" --input - <<END
{"reviewers": $reviewers, "deployment_branch_policy": {"protected_branches": false, "custom_branch_policies": true}}
END
    present=$(gh api "repos/$repo/environments/$name/deployment-branch-policies" \
        --jq '.branch_policies[] | (.type // "branch") + ":" + .name')
    for pattern in "$@"; do
        grep -qxF -- "$pattern" <<<"$present" ||
            api --method POST "repos/$repo/environments/$name/deployment-branch-policies" \
                -f type="${pattern%%:*}" -f name="${pattern#*:}"
    done
    echo "Environment $name is ready."
}
secret() { base64 <"$keys/$3" | tr -d '\n' | gh secret set "$2" --repo "$repo" --env "$1"; }

if ! gh api "repos/$repo/pages" >/dev/null 2>&1; then
    api --method POST "repos/$repo/pages" -f build_type=workflow
fi
environment rehearsal no branch:main 'tag:v*'
environment signing yes branch:main 'tag:v*'
environment publishing yes branch:main 'tag:v*'
environment update-feed no branch:main
environment github-pages no branch:main 'tag:v*'
secret publishing TUF_TARGETS_KEY targets.key
secret publishing TUF_ONLINE_KEY online.key
secret update-feed TUF_ONLINE_KEY online.key
gh variable set FRAMEPORT_UPDATE_FEED --repo "$repo" --body enabled

if [ -z "$(gh api "repos/$repo/rulesets" --jq '.[] | select(.name == "release tags") | .id')" ]; then
    api --method POST "repos/$repo/rulesets" --input - <<'END'
{
  "name": "release tags", "target": "tag", "enforcement": "active",
  "conditions": {"ref_name": {"include": ["refs/tags/v*"], "exclude": []}},
  "rules": [{"type": "deletion"}, {"type": "update"}, {"type": "non_fast_forward"}]
}
END
fi
api --method PUT "repos/$repo/immutable-releases"
api --method PUT "repos/$repo/private-vulnerability-reporting"
echo "$repo is ready. Commit packaging/updates/root.json, then move root-1.key, root-2.key and root-3.key offline."
