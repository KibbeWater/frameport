#!/usr/bin/env bash
# Turns verified packages into the exact set of files on a GitHub release.
#
#   packaging/collect.sh SBOM.json
#
# Reads dist/packages. Writes dist/release and dist/notes.md. Files that start
# with a digest are for the updater, see docs/updates.md.
set -euo pipefail

cd "$(dirname "$0")/.."
version=$(packaging/version.sh)
# shellcheck source=packaging/release.env
. packaging/release.env
dmg=Frameport-$version-macos-arm64.dmg
zip=Frameport-$version-macos-arm64.zip
setup=Frameport-$version-windows-x64-setup.exe
out=dist/release
rm -rf "$out"
mkdir -p "$out"

# People need to know what the warnings mean, and how to open the app anyway.
first_start() {
    if [ "$FRAMEPORT_MACOS_SIGNING$FRAMEPORT_WINDOWS_SIGNING" = onon ]; then return; fi
    printf '## First start\n\nCompare the checksum of your download with the file SHA256SUMS before you open it.\n\n'
    if [ "$FRAMEPORT_MACOS_SIGNING" = off ]; then
        echo "- **macOS:** Apple has not checked this app. Open it once, then choose *Open Anyway* in System Settings, Privacy & Security."
    fi
    if [ "$FRAMEPORT_WINDOWS_SIGNING" = off ]; then
        echo "- **Windows:** the installer has no publisher. If SmartScreen appears, choose *More info*, then *Run anyway*."
    fi
    printf '\nThis is needed once. Later versions install from inside the app, which checks them with the update keys of this project.\n'
}

digest() { sha256sum "$1" | cut -d ' ' -f 1; }
cp "dist/packages/$dmg" "dist/packages/$setup" "$out/"
for mod in scene-api-$version scene-api-$version-sources example-scene-$version; do
    cp "dist/packages/frameport-$mod.jar" "$out/"
done
for payload in "$zip" "$setup"; do
    cp "dist/packages/$payload" "$out/$(digest "dist/packages/$payload").$payload"
done
cp "$1" "$out/frameport-$version-sbom.cdx.json"
git archive --format=zip --prefix=frameport/ -o "$out/frameport-skill-$version.zip" HEAD:skills/frameport
(cd "$out" && sha256sum -- * >../SHA256SUMS && mv ../SHA256SUMS .)

{
    if [ -s "packaging/notes/$version.md" ]; then cat "packaging/notes/$version.md"; fi
    cat <<END

## Downloads

| System | File |
| --- | --- |
| macOS 13 or newer, Apple silicon | \`$dmg\` |
| Windows 10 (1809) or newer, x64 | \`$setup\` |
| Agent skill only | \`frameport-skill-$version.zip\` |
| For mods that stage scenes | \`frameport-scene-api-$version.jar\`, \`frameport-example-scene-$version.jar\` |

$(first_start)
The files that start with a long number are for automatic updates. \`SHA256SUMS\` has the checksum of each file. To see that this repository built a file:

\`\`\`sh
gh attestation verify FILE --repo ${GITHUB_REPOSITORY:-KibbeWater/frameport}
\`\`\`
END
} >dist/notes.md
