#!/usr/bin/env bash
# Writes one CycloneDX inventory of everything in the macOS and Windows builds.
#
#   packaging/sbom.sh OUT.json
#
# Needs cargo-cyclonedx and jq.
set -euo pipefail

cd "$(dirname "$0")/.."
version=$(packaging/version.sh)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
# The tool writes next to every manifest, so it works on a copy.
mkdir "$work/source" "$work/parts"
git ls-files -z --cached --others --exclude-standard | while IFS= read -r -d '' file; do
    [ ! -f "$file" ] || printf '%s\0' "$file"
done | tar -cf - --null -T - | tar -xf - -C "$work/source"

for target in aarch64-apple-darwin x86_64-pc-windows-msvc; do
    (cd "$work/source" && cargo cyclonedx -qq --format json --spec-version 1.5 --no-build-deps \
        --target "$target" --override-filename bom --manifest-path crates/cli/Cargo.toml)
    for part in crates/cli apps/desktop; do
        cp "$work/source/$part/bom.json" "$work/parts/$target-$(basename "$part").json"
    done
done

here=$(cd "$work/source" && pwd -P)
jq -s --arg version "$version" --arg here "path+file://$here/" '
    {
        bomFormat: .[0].bomFormat, specVersion: .[0].specVersion, version: 1,
        metadata: {
            component: {
                type: "application", "bom-ref": "frameport", name: "Frameport", version: $version,
                licenses: [{license: {id: "MIT"}}]
            }
        },
        components: ([.[] | .components[], (.metadata.component | del(.components))]
            | unique_by(."bom-ref")),
        dependencies: ([.[].dependencies[]] | group_by(.ref)
            | map({ref: .[0].ref, dependsOn: (map(.dependsOn // []) | add | unique)}))
    }
    # Names and addresses of authors are not needed to identify a package.
    | del(.components[] | .author, .authors)
    # Neither the place of this copy nor local download addresses belong here.
    | walk(if type == "string" then split($here) | join("frameport:") | sub("\\?download_url=file:.*$"; "") else . end)
' "$work"/parts/*.json >"$1"

if grep -qE 'file:|/Users/|/home/' "$1"; then
    echo "The inventory contains a local path." >&2
    exit 1
fi
